//! Follows the Spotify desktop app through Windows' media session (the same source as the
//! volume flyout), and plays or pauses it on request. No Spotify login is needed.
//!
//! Windows reports changes as events; a thread waits for them and also checks every few
//! seconds, so it notices Spotify starting or closing.

use crate::core::{Command, Core, Track};
use crate::store::{write_atomic, Ms};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::HSTRING;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionMediaProperties as Media,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;

/// A stop must last this long before the timer pauses; a track change can look like a
/// short stop.
const SETTLE: Ms = 250;
const RESCAN: Duration = Duration::from_secs(3);
/// How long to wait when Windows does not hand out its media sessions, as can happen
/// right after signing in.
const RETRY: Duration = Duration::from_secs(10);

enum Wake {
    Changed,
    Do(Command),
}

#[derive(Clone)]
pub struct Remote(Sender<Wake>);

impl Remote {
    pub fn send(&self, command: Command) {
        let _ = self.0.send(Wake::Do(command));
    }
}

/// Starts the thread. `changed` runs after every change, to redraw the window.
pub fn start(core: Arc<Mutex<Core>>, changed: impl Fn() + Send + 'static) -> Remote {
    let (tx, rx) = channel();
    let remote = Remote(tx.clone());
    std::thread::spawn(move || {
        let manager = loop {
            match Manager::RequestAsync().and_then(|op| op.join()) {
                Ok(manager) => break manager,
                Err(e) => eprintln!("spotify: {e}"),
            }
            std::thread::sleep(RETRY);
        };
        run(manager, core, tx, rx, changed);
    });
    remote
}

fn run(manager: Manager, core: Arc<Mutex<Core>>, tx: Sender<Wake>, rx: Receiver<Wake>, changed: impl Fn()) {
    // Without the events, the check every few seconds still notices every change.
    let wake = tx.clone();
    let _ = manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        let _ = wake.send(Wake::Changed);
        Ok(())
    }));

    let mut listened: Option<(Session, HSTRING)> = None;
    let mut playing = false;
    // When Spotify stopped, while we wait to see whether it stays stopped.
    let mut stopped_at: Option<Ms> = None;
    let mut track: Option<Track> = None;
    // Where the cover of the track goes, until it is there.
    let mut cover: Option<std::path::PathBuf> = None;

    loop {
        // Find Spotify's session (Store app or classic installer) and listen to it.
        // The session is asked for anew each time, as one kept from before Spotify was
        // restarted stays silent. Its events come from the one kept in `listened`.
        let session = find_spotify(&manager);
        if session.as_ref().map(|s| &s.1) != listened.as_ref().map(|s| &s.1) {
            if let Some((s, _)) = &session {
                let (a, b) = (tx.clone(), tx.clone());
                let _ = s.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
                    let _ = a.send(Wake::Changed);
                    Ok(())
                }));
                let _ = s.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
                    let _ = b.send(Wake::Changed);
                    Ok(())
                }));
            }
            listened = session.clone();
        }

        let now = now();
        let status = session.as_ref().and_then(|(s, _)| s.GetPlaybackInfo().ok()?.PlaybackStatus().ok());
        let is_playing = status == Some(Status::Playing);
        {
            let mut core = core.lock().unwrap();
            core.spotify_found = session.is_some();
            if is_playing {
                stopped_at = None;
                if !playing {
                    playing = true;
                    core.spotify_playing(true, now);
                }
            } else if playing {
                let since = *stopped_at.get_or_insert(now);
                if now - since >= SETTLE {
                    playing = false;
                    stopped_at = None;
                    core.spotify_playing(false, since);
                }
            }
        }
        // Playback state drives the timer icon. Publish it before asking Windows for
        // media properties, whose async join can take noticeably longer to complete.
        changed();

        let media = session.as_ref().and_then(|(s, _)| s.TryGetMediaPropertiesAsync().ok()?.join().ok());
        let new_track = media.as_ref().and_then(read_track);
        if new_track != track {
            track = new_track.clone();
            let mut core = core.lock().unwrap();
            cover = new_track.as_ref().filter(|t| t.kind().is_some()).map(|t| core.store.cover_path(&t.cover_key()));
            core.spotify_track(new_track, now);
            drop(core);
            changed();
        }
        // Without the lock, as fetching a cover takes a moment. Spotify may deliver it
        // later than the title, so this tries again until it is there.
        if let (Some(path), Some(media)) = (&cover, &media) {
            if path.exists() {
                cover = None;
            } else if save_cover(media, path).is_some() {
                cover = None;
                changed();
            }
        }

        let wait = if stopped_at.is_some() { Duration::from_millis(SETTLE as u64 / 3) } else { RESCAN };
        match rx.recv_timeout(wait) {
            Ok(Wake::Do(command)) => perform(&session, command),
            Ok(Wake::Changed) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        // Several events often arrive together; handle them in one pass.
        while let Ok(extra) = rx.try_recv() {
            if let Wake::Do(command) = extra {
                perform(&session, command);
            }
        }
    }
}

fn perform(session: &Option<(Session, HSTRING)>, command: Command) {
    if let Some((s, _)) = session {
        let _ = match command {
            Command::Play => s.TryPlayAsync().and_then(|op| op.join()),
            Command::Pause => s.TryPauseAsync().and_then(|op| op.join()),
        };
    }
}

fn find_spotify(manager: &Manager) -> Option<(Session, HSTRING)> {
    let sessions = manager.GetSessions().ok()?;
    (0..sessions.Size().ok()?).find_map(|i| {
        let s = sessions.GetAt(i).ok()?;
        let id = s.SourceAppUserModelId().ok()?;
        id.to_string().to_lowercase().contains("spotify").then_some((s, id))
    })
}

fn read_track(media: &Media) -> Option<Track> {
    let track = Track {
        title: media.Title().ok()?.to_string(),
        artist: media.Artist().map(|a| a.to_string()).unwrap_or_default(),
        album: media.AlbumTitle().map(|a| a.to_string()).unwrap_or_default(),
    };
    (!track.title.is_empty()).then_some(track)
}

/// Saves the cover art that came with the track.
fn save_cover(media: &Media, path: &std::path::Path) -> Option<()> {
    let bytes = (|| -> windows::core::Result<Vec<u8>> {
        let stream = media.Thumbnail()?.OpenReadAsync()?.join()?;
        let size = stream.Size()? as u32;
        let reader = DataReader::CreateDataReader(&stream)?;
        reader.LoadAsync(size)?.join()?;
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes)?;
        Ok(bytes)
    })()
    .ok()?;
    if bytes.is_empty() {
        return None;
    }
    write_atomic(path, &bytes).ok()
}

pub fn now() -> Ms {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as Ms)
}
