#![windows_subsystem = "windows"]

//! Lernzeit: a study timer with Spotify sync and study statistics.
//!
//! - `core`, `store`, `stats`, `edit`, `sync`, `clock` and `export` keep, evaluate and
//!   correct the history.
//! - `spotify` follows playback; `update` replaces the app with a newer release.
//! - `ui` lays out and draws the window; `win` is everything Windows-specific: the
//!   window, Direct2D drawing, the tray icon and the taskbar timer.

mod clock;
mod core;
mod edit;
mod export;
mod install;
mod spotify;
mod stats;
mod store;
mod sync;
mod ui;
mod update;
mod win;

use std::sync::{Arc, Mutex};
use win::window::{self, Options};
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent};
use ui::geom::v2;

/// The name every per-instance kernel object starts with. A test run with its own
/// `LERNZEIT_HOME` is an instance of its own.
pub fn instance_name() -> String {
    match std::env::var("LERNZEIT_HOME") {
        Ok(home) => format!("Local\\Lernzeit-{:x}", home.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32))),
        Err(_) => "Local\\Lernzeit".to_owned(),
    }
}

pub fn restore_event_name() -> HSTRING {
    HSTRING::from(format!("{}.Restore", instance_name()))
}

fn main() {
    // COM is used for cover art, shortcuts and the media session.
    unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
    if install::run_if_asked() {
        return;
    }
    // Set when an update started this process to take over from the previous version.
    let handover = update::take_handover();
    // A second launch sets this event to bring the running instance's window back.
    let restore_event = unsafe { CreateEventW(None, false, false, &restore_event_name()) }.expect("restore event");
    // Keep this handle open while the app runs so later launches find this instance.
    let instance = unsafe { CreateMutexW(None, true, &HSTRING::from(instance_name())) }.expect("instance mutex");
    let previous_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if previous_running && handover.is_none() {
        unsafe {
            let _ = SetEvent(restore_event);
            let _ = CloseHandle(restore_event);
            let _ = CloseHandle(instance);
        }
        return;
    }

    let mut store = store::Store::open();
    if !store.settings.clock_imported {
        match clock::import() {
            clock::Import::Found(studies) => {
                for study in studies {
                    store.add_study(study);
                }
                store.settings.clock_imported = true;
            }
            clock::Import::Nothing => store.settings.clock_imported = true,
            clock::Import::Busy => {}
        }
        store.save_settings();
    }
    win::autostart::refresh();
    let mut core = core::Core::new(store);
    match &handover {
        Some(handover) => core.take_over(handover.core, spotify::now()),
        None => core.continue_today(spotify::now()),
    }
    let core = Arc::new(Mutex::new(core));
    // After an update the window opens where the previous version's was.
    let placed = handover.as_ref().and_then(|h| h.window);
    let options = Options {
        title: "Lernzeit",
        size: placed.map_or(v2(400.0, 720.0), |w| v2(w.width, w.height)),
        min_size: v2(360.0, 600.0),
        position: placed.map(|w| v2(w.x, w.y)),
        visible: !std::env::args().any(|a| a == "--hidden"),
        maximized: placed.is_some_and(|w| w.maximized),
        // An update puts the new window where the old one is: in front, if that is.
        in_front: placed.is_some_and(|w| !w.minimized) && window::lernzeit_in_front(),
    };
    let ready = || {
        // The previous version quits once this one is up. Until then its window stays,
        // so there is no gap in which Lernzeit is gone.
        if previous_running {
            update::signal_ready();
        }
        update::tidy_up();
    };
    window::run(options, |waker| Box::new(ui::App::new(waker, core, restore_event, handover)), ready);
    unsafe {
        let _ = CloseHandle(restore_event);
        let _ = CloseHandle(instance);
    }
}
