//! Everything Lernzeit remembers, as small JSON files in `%APPDATA%\Lernzeit`
//! (or `LERNZEIT_HOME`, for testing).
//!
//! - `study.jsonl`: one line per stretch of study time.
//! - `listening.jsonl`: one line per stretch of music or podcast heard while studying.
//! - `corrections.jsonl`: one line per change made by hand (see `edit`).
//! - `settings.json`: the settings.
//! - `running.json`: the stretch in progress, rewritten every 30 seconds, so a crash or
//!   shutdown loses at most that much.
//! - `covers/`: album art, one file per album.
//!
//! With OneDrive, the `.jsonl` files are also shared with the user's other devices
//! (see `sync`). `study` and `listening` then hold every device's stretches. Both have the
//! corrections applied.

use crate::edit::{join, without, Corrected, Correction, Span};
use crate::sync::{Folder, Others, Shared, SHARED};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::Cell;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::hash::Hash;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Milliseconds since the Unix epoch.
pub type Ms = i64;

/// Something that covers a stretch of time.
pub trait Stretch: Clone {
    fn span(&self) -> Span;

    /// The same, for only a part of its time.
    fn part(&self, span: Span) -> Self;

    /// Whether the time makes sense: from 1970 until 2100, ending after it starts.
    /// Statistics go through every day of a stretch, which a damaged one could make
    /// millions.
    fn is_sound(&self) -> bool {
        let (start, end) = self.span();
        0 <= start && start < end && end < 4_102_444_800_000
    }
}

impl Stretch for Study {
    fn span(&self) -> Span {
        (self.start, self.end)
    }

    fn part(&self, (start, end): Span) -> Self {
        Self { start, end, ..*self }
    }
}

impl Stretch for Listen {
    fn span(&self) -> Span {
        (self.start, self.end)
    }

    fn part(&self, (start, end): Span) -> Self {
        Self { start, end, ..self.clone() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Study {
    pub start: Ms,
    pub end: Ms,
    /// Taken over from the focus sessions of the Windows Clock app.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub imported: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Song,
    Podcast,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Listen {
    pub start: Ms,
    pub end: Ms,
    pub kind: Kind,
    pub title: String,
    /// The artist of a song, or the show of a podcast episode.
    pub artist: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub album: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SpaceMode {
    #[default]
    Both,
    TimerOnly,
    MusicOnly,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    pub space: SpaceMode,
    /// What space pauses with Shift held.
    pub shift_space: SpaceMode,
    pub clock_imported: bool,
    pub spotify_pauses_timer: bool,
    pub hide_taskbar_timer: bool,
    pub taskbar_timer_offset: i32,
    pub sync_off: bool,
    pub auto_update_off: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            space: SpaceMode::Both,
            shift_space: SpaceMode::MusicOnly,
            clock_imported: false,
            spotify_pauses_timer: false,
            hide_taskbar_timer: false,
            taskbar_timer_offset: 0,
            sync_off: false,
            auto_update_off: false,
        }
    }
}

impl Settings {
    /// Reads each setting on its own, so one that this version does not know, or that is
    /// damaged, leaves the others as they are.
    fn read(json: &[u8]) -> Self {
        let mut settings = Self::default();
        let Ok(saved) = serde_json::from_slice::<serde_json::Map<String, Value>>(json) else { return settings };
        for (key, value) in saved {
            let Ok(Value::Object(mut all)) = serde_json::to_value(&settings) else { break };
            all.insert(key, value);
            if let Ok(read) = serde_json::from_value(Value::Object(all)) {
                settings = read;
            }
        }
        settings
    }
}

#[derive(Serialize, Deserialize)]
struct Running {
    start: Ms,
    seen: Ms,
}

/// What the sync switch in Settings shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncState {
    /// Looking for OneDrive.
    Searching,
    /// No OneDrive on this PC, or its folder cannot be written.
    Unavailable,
    Off,
    /// Syncing, with this many devices including this one.
    On { devices: usize },
}

pub struct Store {
    dir: PathBuf,
    /// This device's stretches, as in its own files.
    own_study: Log<Study>,
    own_listening: Log<Listen>,
    own_corrections: Log<Correction>,
    others: Others,
    corrected: Corrected,
    /// Every device's stretches, each once, corrected, oldest first.
    pub study: Vec<Study>,
    pub listening: Vec<Listen>,
    pub settings: Settings,
    folder: Option<Folder>,
    /// Whether the sync thread has looked for OneDrive yet.
    searched: bool,
    /// A shared copy could not be written, as OneDrive may hold it for a moment.
    mirror_again: Cell<bool>,
}

impl Store {
    pub fn open() -> Self {
        let dir = std::env::var_os("LERNZEIT_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("Lernzeit")))
            .unwrap_or_else(|| PathBuf::from("Lernzeit"));
        Self::open_at(dir)
    }

    pub fn open_at(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(dir.join("covers"));
        let mut store = Self {
            own_study: Log::open(dir.join(SHARED[0])),
            own_listening: Log::open(dir.join(SHARED[1])),
            own_corrections: Log::open(dir.join(SHARED[2])),
            corrected: Corrected::default(),
            others: Others::default(),
            study: Vec::new(),
            listening: Vec::new(),
            settings: fs::read(dir.join("settings.json")).map(|b| Settings::read(&b)).unwrap_or_default(),
            dir,
            folder: None,
            searched: false,
            mirror_again: Cell::new(false),
        };
        store.merge();
        // A stretch that was running when Lernzeit stopped ends where it was last seen.
        if let Some(running) = fs::read(store.dir.join("running.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Running>(&b).ok())
        {
            store.add_study(Study { start: running.start, end: running.seen, imported: false });
            store.clear_running();
        }
        store
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cover_path(&self, key: &str) -> PathBuf {
        self.dir.join("covers").join(format!("{key}.img"))
    }

    pub fn add_study(&mut self, study: Study) {
        if study.is_sound() && study.end - study.start >= 1000 {
            self.own_study.push(study);
            if self.own_study.unsaved > 0 {
                // Keep it where the next start finds it, until it can be saved.
                self.write_running(study.start, study.end);
            }
            for part in self.counted(&study) {
                add_once(&mut self.study, part, |s| s.start);
            }
            self.mirror(&SHARED[..1]);
        }
    }

    pub fn add_listen(&mut self, listen: Listen) {
        if listen.is_sound() && listen.end - listen.start >= 1000 {
            for part in self.counted(&listen) {
                add_once(&mut self.listening, part, |l| l.start);
            }
            self.own_listening.push(listen);
            self.mirror(&SHARED[1..2]);
        }
    }

    /// Makes changes by hand: each time counts as studied, or does not.
    pub fn correct(&mut self, changes: &[(bool, Span)], now: Ms) {
        // Later than every correction so far, even if a clock was ahead.
        let at = self.corrections().map(|c| c.at.saturating_add(1)).max().unwrap_or(now).max(now);
        for &(studied, (start, end)) in changes {
            let correction = Correction { at, studied, start, end };
            if correction.is_sound() {
                self.own_corrections.push(correction);
            }
        }
        self.mirror(&SHARED[2..]);
        self.merge();
    }

    pub fn save_settings(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(&self.settings) {
            let _ = write_atomic(&self.dir.join("settings.json"), &json);
        }
    }

    pub fn mark_running(&self, start: Ms, seen: Ms) {
        // The file still holds a stretch that could not be saved.
        if self.own_study.unsaved == 0 {
            self.write_running(start, seen);
        }
    }

    fn write_running(&self, start: Ms, seen: Ms) {
        if let Ok(json) = serde_json::to_vec(&Running { start, seen }) {
            let _ = write_atomic(&self.dir.join("running.json"), &json);
        }
    }

    pub fn clear_running(&self) {
        if self.own_study.unsaved == 0 {
            let _ = fs::remove_file(self.dir.join("running.json"));
        }
    }

    /// Whether something waits to be written once more.
    pub fn unfinished(&self) -> bool {
        self.unsaved() || self.mirror_again.get()
    }

    /// Whether something could not be written, such as when the disk is full.
    pub fn unsaved(&self) -> bool {
        self.own_study.unsaved > 0 || self.own_listening.unsaved > 0 || self.own_corrections.unsaved > 0
    }

    /// Tries again to write what could not be written. True when that worked.
    pub fn save_again(&mut self) -> bool {
        if !self.unfinished() {
            return false;
        }
        self.own_study.save();
        self.own_listening.save();
        self.own_corrections.save();
        self.mirror_again.set(false);
        self.mirror(&SHARED);
        !self.unsaved()
    }

    // ------------------------------------------------------------------ Sync

    pub fn sync_state(&self) -> SyncState {
        match &self.folder {
            _ if self.settings.sync_off => SyncState::Off,
            Some(_) => SyncState::On { devices: 1 + self.others.devices },
            None if self.searched => SyncState::Unavailable,
            None => SyncState::Searching,
        }
    }

    /// Turns sync on or off. The sync thread connects once it is on.
    pub fn set_sync(&mut self, on: bool) {
        self.settings.sync_off = !on;
        self.save_settings();
        self.folder = None;
        self.searched = false;
        self.others = Others::default();
        self.merge();
    }

    /// This device's shared folder, while syncing.
    pub fn sync_folder(&self) -> Option<Folder> {
        self.folder.clone()
    }

    /// Takes in what the other devices recorded. Ignored once sync is off, as a read
    /// may finish after the switch was turned off.
    pub fn set_others(&mut self, others: Others) {
        if self.folder.is_none() {
            return;
        }
        self.others = others;
        self.merge();
    }

    /// Stands in for a read of the other devices, without a shared folder.
    #[cfg(test)]
    pub fn set_others_for_test(&mut self, study: Vec<Study>) {
        self.others.study = study;
        self.merge();
    }

    /// Starts syncing with this device's shared folder, or notes that there is none.
    /// Takes back anything in it that the local files lack (after `%APPDATA%` was lost,
    /// say), then shares the local files.
    pub fn connect(&mut self, folder: Option<(Folder, Shared)>) {
        // Sync may have been turned off while the folder was read.
        if self.settings.sync_off {
            return;
        }
        self.searched = true;
        let Some((folder, shared)) = folder else { return };
        self.own_study.adopt(shared.study);
        self.own_listening.adopt(shared.listening);
        self.own_corrections.adopt(shared.corrections);
        self.folder = Some(folder);
        self.mirror(&SHARED);
        self.merge();
    }

    /// Copies the named files into this device's shared folder.
    fn mirror(&self, names: &[&str]) {
        if let Some(folder) = &self.folder {
            for name in names {
                if !folder.mirror(&self.dir, name) {
                    self.mirror_again.set(true);
                }
            }
        }
    }

    fn merge(&mut self) {
        self.corrected = Corrected::new(self.corrections().copied().collect());
        let recorded = unique(self.own_study.items.iter().chain(&self.others.study).copied(), |s| s.start);
        self.study = recorded.iter().flat_map(|s| self.counted(s)).collect();
        // Added time that was also recorded is there already.
        let known = join(self.study.iter().map(Stretch::span).collect());
        let added = self.corrected.added.iter().flat_map(|&span| without(span, &known));
        self.study.extend(added.map(|(start, end)| Study { start, end, imported: false }));
        self.study.sort_by_key(|s| s.start);
        let heard = unique(self.own_listening.items.iter().chain(&self.others.listening).cloned(), |l| l.start);
        self.listening = heard.iter().flat_map(|l| self.counted(l)).collect();
    }

    fn corrections(&self) -> impl Iterator<Item = &Correction> {
        self.own_corrections.items.iter().chain(&self.others.corrections)
    }

    /// The parts of a recorded stretch that no correction took out.
    fn counted<T: Stretch>(&self, stretch: &T) -> Vec<T> {
        without(stretch.span(), &self.corrected.removed).into_iter().map(|span| stretch.part(span)).collect()
    }
}

/// A file with one JSON value per line, and its values.
struct Log<T> {
    path: PathBuf,
    items: Vec<T>,
    /// How many of the last items are not in the file yet.
    unsaved: usize,
}

impl<T: Stretch + Clone + Eq + Hash + Serialize + for<'de> Deserialize<'de>> Log<T> {
    fn open(path: PathBuf) -> Self {
        Self { items: read_lines(&path), path, unsaved: 0 }
    }

    fn push(&mut self, item: T) {
        self.items.push(item);
        self.unsaved += 1;
        self.save();
    }

    fn save(&mut self) {
        if self.unsaved > 0 && append(&self.path, &self.items[self.items.len() - self.unsaved..]).is_ok() {
            self.unsaved = 0;
        }
    }

    /// Adds the items of `shared` that are missing here.
    fn adopt(&mut self, shared: Vec<T>) {
        let known: HashSet<T> = self.items.iter().cloned().collect();
        let missing = unique(shared.into_iter().filter(|item| !known.contains(item)), |_| 0);
        self.unsaved += missing.len();
        self.items.extend(missing);
        self.save();
    }
}

/// Each item once, sorted by `key`.
fn unique<T: Clone + Eq + Hash>(items: impl Iterator<Item = T>, key: impl Fn(&T) -> Ms) -> Vec<T> {
    let mut seen = HashSet::new();
    let mut items: Vec<T> = items.filter(|item| seen.insert(item.clone())).collect();
    items.sort_by_key(|item| key(item));
    items
}

/// Adds `item` to the sorted `items` unless it is there already.
fn add_once<T: Eq>(items: &mut Vec<T>, item: T, key: impl Fn(&T) -> Ms) {
    let at = items.partition_point(|other| key(other) <= key(&item));
    if !items[..at].iter().rev().take_while(|other| key(other) == key(&item)).any(|other| *other == item) {
        items.insert(at, item);
    }
}

/// The values in a file with one per line. A damaged line costs only itself.
pub(crate) fn read_lines<T: Stretch + for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
    let bytes = fs::read(path).unwrap_or_default();
    bytes.split(|&b| b == b'\n').filter_map(|line| serde_json::from_slice(line).ok()).filter(T::is_sound).collect()
}

fn append<T: Serialize>(path: &Path, values: &[T]) -> io::Result<()> {
    let mut lines = Vec::new();
    let mut file = OpenOptions::new().create(true).read(true).append(true).open(path)?;
    // A write that was cut short left half a line, which must not swallow the next one.
    if file.seek(SeekFrom::End(0))? > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            lines.push(b'\n');
        }
    }
    for value in values {
        serde_json::to_writer(&mut lines, value)?;
        lines.push(b'\n');
    }
    file.write_all(&lines)?;
    file.sync_data()
}

/// Replaces a file in one step, so a crash leaves the old or the new one, never half of
/// it, and OneDrive never uploads half a file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let mut file = fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_data()?;
    drop(file);
    fs::rename(&tmp, path)
}

/// A fresh, empty data folder for one test.
#[cfg(test)]
pub fn test_dir() -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir()
        .join("lernzeit-tests")
        .join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::Plan;

    fn study(start: Ms, end: Ms) -> Study {
        Study { start, end, imported: false }
    }

    fn song(start: Ms, title: &str) -> Listen {
        Listen { start, end: start + 5000, kind: Kind::Song, title: title.into(), artist: "A".into(), album: String::new() }
    }

    fn device(root: &Path, name: &str) -> Store {
        synced(root, name, test_dir())
    }

    /// Opens the store in `dir` and connects it like the sync thread does.
    fn synced(root: &Path, name: &str, dir: PathBuf) -> Store {
        let mut store = Store::open_at(dir);
        connect(&mut store, root, name);
        store
    }

    fn connect(store: &mut Store, root: &Path, name: &str) {
        let plan = Plan { root: root.to_path_buf(), name: name.into(), id: name.to_lowercase() };
        store.connect(Folder::claim(&plan).map(|folder| (folder.clone(), folder.read_own())));
    }

    /// What another device sees once it reads the shared folder again.
    fn refresh(store: &mut Store) {
        let others = store.sync_folder().unwrap().read_others();
        store.set_others(others);
    }

    #[test]
    fn two_devices_see_each_others_history() {
        let root = test_dir();
        let mut laptop = device(&root, "LAPTOP");
        let mut desktop = device(&root, "DESKTOP");
        laptop.add_study(study(0, 60_000));
        laptop.add_listen(song(0, "One"));
        desktop.add_study(study(100_000, 160_000));
        refresh(&mut laptop);
        refresh(&mut desktop);
        assert_eq!(laptop.study, vec![study(0, 60_000), study(100_000, 160_000)]);
        assert_eq!(desktop.study, laptop.study);
        assert_eq!(desktop.listening, vec![song(0, "One")]);
        assert_eq!(laptop.sync_state(), SyncState::On { devices: 2 });
        // Each device writes only its own files.
        assert_eq!(read_lines::<Study>(&laptop.dir.join("study.jsonl")), vec![study(0, 60_000)]);
        assert_eq!(read_lines::<Study>(&root.join("DESKTOP").join("study.jsonl")), vec![study(100_000, 160_000)]);
    }

    #[test]
    fn existing_history_is_shared_on_first_sync() {
        let root = test_dir();
        let dir = test_dir();
        let mut local = Store::open_at(dir.clone());
        local.add_study(study(0, 60_000));
        drop(local);
        let store = synced(&root, "PC", dir);
        assert_eq!(read_lines::<Study>(&root.join("PC").join("study.jsonl")), vec![study(0, 60_000)]);
        assert_eq!(store.study, vec![study(0, 60_000)]);
    }

    #[test]
    fn a_device_takes_its_history_back_after_losing_appdata() {
        let root = test_dir();
        let mut pc = device(&root, "PC");
        pc.add_study(study(0, 60_000));
        drop(pc);
        let fresh = device(&root, "PC");
        assert_eq!(fresh.study, vec![study(0, 60_000)]);
        assert_eq!(read_lines::<Study>(&fresh.dir.join("study.jsonl")), vec![study(0, 60_000)]);
        assert_eq!(read_lines::<Study>(&root.join("PC").join("study.jsonl")), vec![study(0, 60_000)], "not overwritten");
    }

    #[test]
    fn a_deleted_shared_folder_comes_back() {
        let root = test_dir();
        let mut pc = device(&root, "PC");
        pc.add_study(study(0, 60_000));
        fs::remove_dir_all(&root).unwrap();
        let dir = pc.dir.clone();
        drop(pc);
        synced(&root, "PC", dir);
        assert_eq!(read_lines::<Study>(&root.join("PC").join("study.jsonl")), vec![study(0, 60_000)]);
    }

    #[test]
    fn the_same_stretch_from_two_devices_counts_once() {
        let root = test_dir();
        let mut a = device(&root, "A");
        let mut b = device(&root, "B");
        a.add_study(study(0, 60_000));
        b.add_study(study(0, 60_000));
        refresh(&mut a);
        assert_eq!(a.study, vec![study(0, 60_000)]);
        a.add_study(study(0, 60_000));
        assert_eq!(a.study, vec![study(0, 60_000)], "adding a known stretch keeps it once");
    }

    #[test]
    fn a_correction_reaches_the_device_that_recorded_the_session() {
        let root = test_dir();
        let mut laptop = device(&root, "LAPTOP");
        let mut desktop = device(&root, "DESKTOP");
        laptop.add_study(study(0, 60_000));
        laptop.add_listen(song(10_000, "One"));
        refresh(&mut desktop);
        desktop.correct(&[(false, (12_000, 60_000)), (true, (70_000, 80_000))], 100_000);
        refresh(&mut laptop);
        let corrected = vec![study(0, 12_000), study(70_000, 80_000)];
        assert_eq!((&laptop.study, &desktop.study), (&corrected, &corrected));
        assert_eq!((laptop.listening[0].start, laptop.listening[0].end), (10_000, 12_000), "the music goes with it");
        // It lasts, and a correction made later wins even when this clock is behind.
        let mut laptop = synced(&root, "LAPTOP", laptop.dir.clone());
        refresh(&mut laptop);
        assert_eq!(laptop.study, corrected);
        laptop.correct(&[(true, (12_000, 60_000))], 90_000);
        refresh(&mut desktop);
        assert_eq!(desktop.listening, vec![song(10_000, "One")]);
        assert_eq!(join(desktop.study.iter().map(Stretch::span).collect()), vec![(0, 60_000), (70_000, 80_000)]);
    }

    #[test]
    fn switching_sync_off_keeps_only_this_device() {
        let root = test_dir();
        let mut a = device(&root, "A");
        let mut b = device(&root, "B");
        b.add_study(study(0, 60_000));
        refresh(&mut a);
        let late = a.sync_folder().unwrap().read_others();
        a.set_sync(false);
        assert!(a.study.is_empty());
        a.set_others(late);
        assert!(a.study.is_empty(), "a read that finishes after switching off is dropped");
        assert_eq!(a.sync_state(), SyncState::Off);
        a.set_sync(true);
        connect(&mut a, &root, "A");
        refresh(&mut a);
        assert_eq!(a.study, vec![study(0, 60_000)]);
    }

    #[test]
    fn without_onedrive_sync_is_unavailable() {
        let mut store = Store::open_at(test_dir());
        assert_eq!(store.sync_state(), SyncState::Searching);
        store.connect(None);
        assert_eq!(store.sync_state(), SyncState::Unavailable);
    }

    #[test]
    fn damaged_lines_cost_only_themselves() {
        let dir = test_dir();
        let mut store = Store::open_at(dir.clone());
        for i in 0..3 {
            store.add_study(study(i * 100_000, i * 100_000 + 60_000));
        }
        let file = dir.join("study.jsonl");
        let mut bytes = fs::read(&file).unwrap();
        bytes[3] = 0xFF;
        bytes.extend(b"{\"start\":5,\"end\":9223372036854775807}\n{\"start\":900000,\"en");
        fs::write(&file, bytes).unwrap();
        let mut store = Store::open_at(dir.clone());
        assert_eq!(store.study.len(), 2, "the first line is damaged, one ends in the far future, the last is cut off");
        store.add_study(study(1_000_000, 1_060_000));
        assert_eq!(Store::open_at(dir).study.len(), 3, "what comes after the cut line is kept");
    }

    #[test]
    fn what_cannot_be_saved_is_kept_and_saved_later() {
        let dir = test_dir();
        let mut store = Store::open_at(dir.clone());
        // A folder in the file's place makes every write fail.
        let blocked = dir.join("study.jsonl");
        fs::create_dir(&blocked).unwrap();
        store.mark_running(0, 30_000);
        store.add_study(study(0, 60_000));
        store.clear_running();
        assert!(store.unsaved() && !store.save_again());
        store.mark_running(70_000, 80_000);
        fs::remove_dir(&blocked).unwrap();
        assert_eq!(Store::open_at(dir.clone()).study, vec![study(0, 60_000)], "the next start still finds it");
        fs::remove_file(&blocked).unwrap();
        assert!(store.save_again() && !store.unsaved());
        assert_eq!(Store::open_at(dir).study, vec![study(0, 60_000)]);
    }

    #[test]
    fn one_unknown_setting_leaves_the_others() {
        let read = Settings::read(br#"{"space":"some-future-mode","sync-off":true,"shift-space":"timer-only","other":1}"#);
        assert_eq!((read.space, read.shift_space, read.sync_off), (SpaceMode::Both, SpaceMode::TimerOnly, true));
    }

    #[test]
    fn keeps_stretches_sorted_when_adding() {
        let mut items = vec![study(0, 1), study(10, 11)];
        add_once(&mut items, study(5, 6), |s| s.start);
        add_once(&mut items, study(10, 11), |s| s.start);
        add_once(&mut items, study(10, 12), |s| s.start);
        assert_eq!(items, vec![study(0, 1), study(5, 6), study(10, 11), study(10, 12)]);
    }
}
