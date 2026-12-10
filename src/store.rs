//! Everything Lernzeit remembers, as small JSON files in `%APPDATA%\Lernzeit`
//! (or `LERNZEIT_HOME`, for testing).
//!
//! - `study.jsonl`: one line per stretch of study time.
//! - `listening.jsonl`: one line per stretch of music or podcast heard while studying.
//! - `settings.json`: the settings.
//! - `running.json`: the stretch in progress, rewritten every 30 seconds, so a crash or
//!   shutdown loses at most that much.
//! - `covers/`: album art, one file per album.
//!
//! With OneDrive, the two `.jsonl` files are also shared with the user's other devices
//! (see `sync`). `study` and `listening` then hold every device's stretches.

use crate::sync::{Folder, Others, Plan, SHARED};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::hash::Hash;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// Milliseconds since the Unix epoch.
pub type Ms = i64;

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

#[derive(Serialize, Deserialize)]
struct Running {
    start: Ms,
    seen: Ms,
}

/// What the sync switch in Settings shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncState {
    /// No OneDrive on this PC, or its folder cannot be written.
    Unavailable,
    Off,
    /// Syncing, with this many devices including this one.
    On { devices: usize },
}

pub struct Store {
    dir: PathBuf,
    /// This device's stretches, as in its own files.
    own_study: Vec<Study>,
    own_listening: Vec<Listen>,
    others: Others,
    /// Every device's stretches, each once, oldest first.
    pub study: Vec<Study>,
    pub listening: Vec<Listen>,
    pub settings: Settings,
    plan: Option<Plan>,
    folder: Option<Folder>,
}

impl Store {
    pub fn open() -> Self {
        let dir = std::env::var_os("LERNZEIT_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("Lernzeit")))
            .unwrap_or_else(|| PathBuf::from("Lernzeit"));
        Self::open_with(dir, Plan::detect())
    }

    #[cfg(test)]
    pub fn open_at(dir: PathBuf) -> Self {
        Self::open_with(dir, None)
    }

    pub fn open_with(dir: PathBuf, plan: Option<Plan>) -> Self {
        let _ = fs::create_dir_all(dir.join("covers"));
        let mut store = Self {
            own_study: read_lines(&dir.join(SHARED[0])),
            own_listening: read_lines(&dir.join(SHARED[1])),
            others: Others::default(),
            study: Vec::new(),
            listening: Vec::new(),
            settings: fs::read(dir.join("settings.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default(),
            dir,
            plan,
            folder: None,
        };
        store.merge();
        if !store.settings.sync_off {
            store.start_sync();
        }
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
        if study.end - study.start >= 1000 {
            append(&self.dir.join(SHARED[0]), &study);
            self.own_study.push(study);
            add_once(&mut self.study, study, |s| s.start);
            self.mirror(SHARED[0]);
        }
    }

    pub fn add_listen(&mut self, listen: Listen) {
        if listen.end - listen.start >= 1000 {
            append(&self.dir.join(SHARED[1]), &listen);
            self.own_listening.push(listen.clone());
            add_once(&mut self.listening, listen, |l| l.start);
            self.mirror(SHARED[1]);
        }
    }

    pub fn save_settings(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(&self.settings) {
            let _ = fs::write(self.dir.join("settings.json"), json);
        }
    }

    pub fn mark_running(&self, start: Ms, seen: Ms) {
        if let Ok(json) = serde_json::to_vec(&Running { start, seen }) {
            let _ = fs::write(self.dir.join("running.json"), json);
        }
    }

    pub fn clear_running(&self) {
        let _ = fs::remove_file(self.dir.join("running.json"));
    }

    // ------------------------------------------------------------------ Sync

    pub fn sync_state(&self) -> SyncState {
        match (&self.plan, &self.folder) {
            (_, Some(_)) => SyncState::On { devices: 1 + self.others.devices },
            (Some(_), None) if self.settings.sync_off => SyncState::Off,
            _ => SyncState::Unavailable,
        }
    }

    pub fn set_sync(&mut self, on: bool) {
        self.settings.sync_off = !on;
        self.save_settings();
        if on {
            self.start_sync();
        } else {
            self.folder = None;
            self.others = Others::default();
            self.merge();
        }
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

    /// Claims this device's shared folder, takes back anything in it that the local
    /// files lack (after `%APPDATA%` was lost, say), then shares the local files.
    fn start_sync(&mut self) {
        let Some(folder) = self.plan.as_ref().and_then(Folder::claim) else { return };
        let study: Vec<Study> = read_lines(&folder.own.join(SHARED[0]));
        let listening: Vec<Listen> = read_lines(&folder.own.join(SHARED[1]));
        adopt(&self.dir.join(SHARED[0]), &mut self.own_study, study);
        adopt(&self.dir.join(SHARED[1]), &mut self.own_listening, listening);
        for name in SHARED {
            folder.mirror(&self.dir, name);
        }
        self.folder = Some(folder);
        self.merge();
    }

    fn mirror(&self, name: &str) {
        if let Some(folder) = &self.folder {
            folder.mirror(&self.dir, name);
        }
    }

    fn merge(&mut self) {
        self.study = unique(self.own_study.iter().chain(&self.others.study).copied(), |s| s.start);
        self.listening = unique(self.own_listening.iter().chain(&self.others.listening).cloned(), |l| l.start);
    }
}

/// Appends the items of `shared` that `own` lacks, to the file and to `own`.
fn adopt<T: Clone + Eq + Hash + Serialize>(path: &Path, own: &mut Vec<T>, shared: Vec<T>) {
    let known: HashSet<T> = own.iter().cloned().collect();
    for item in unique(shared.into_iter().filter(|item| !known.contains(item)), |_| 0) {
        append(path, &item);
        own.push(item);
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

pub(crate) fn read_lines<T: for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
    let Ok(file) = fs::File::open(path) else { return Vec::new() };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str(&line).ok())
        .collect()
}

fn append<T: Serialize>(path: &Path, value: &T) {
    let Ok(mut line) = serde_json::to_string(value) else { return };
    line.push('\n');
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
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

    fn study(start: Ms, end: Ms) -> Study {
        Study { start, end, imported: false }
    }

    fn song(start: Ms, title: &str) -> Listen {
        Listen { start, end: start + 5000, kind: Kind::Song, title: title.into(), artist: "A".into(), album: String::new() }
    }

    fn device(root: &Path, name: &str) -> Store {
        let plan = Plan { root: root.to_path_buf(), name: name.into(), id: name.to_lowercase() };
        Store::open_with(test_dir(), Some(plan))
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
        let plan = Plan { root: root.clone(), name: "PC".into(), id: "pc".into() };
        let store = Store::open_with(dir, Some(plan));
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
        let plan = Plan { root: root.clone(), name: "PC".into(), id: "pc".into() };
        Store::open_with(dir, Some(plan));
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
        refresh(&mut a);
        assert_eq!(a.study, vec![study(0, 60_000)]);
    }

    #[test]
    fn without_onedrive_sync_is_unavailable() {
        assert_eq!(Store::open_at(test_dir()).sync_state(), SyncState::Unavailable);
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
