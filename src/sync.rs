//! Shares the history between devices through OneDrive, with no server.
//!
//! `%APPDATA%\Lernzeit` stays the master copy. Each device copies its own `study.jsonl`,
//! `listening.jsonl` and `corrections.jsonl` into `OneDrive\Lernzeit\<device>\` after every change and only
//! reads the folders of the other devices, so every file has exactly one writer and
//! OneDrive never has a conflict to solve. A `device.json` in each folder names the
//! Windows installation it belongs to, so a renamed PC keeps its folder and two PCs with
//! the same name get `NAME` and `NAME-2`.

use crate::core::Core;
use crate::edit::Correction;
use crate::store::{read_lines, write_atomic, Listen, Study, SyncState};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use windows::core::{w, HSTRING, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY,
};

/// The files a device shares. Settings, the running stretch and covers stay local.
pub const SHARED: [&str; 3] = ["study.jsonl", "listening.jsonl", "corrections.jsonl"];
const DEVICE: &str = "device.json";
/// How often the other devices' files are checked for changes.
const CHECK_EVERY: Duration = Duration::from_secs(60);

/// Where this device could sync to: the `Lernzeit` folder in OneDrive, and who it is.
#[derive(Clone, Debug)]
pub struct Plan {
    pub root: PathBuf,
    pub name: String,
    pub id: String,
}

impl Plan {
    /// The plan for this PC, when OneDrive is set up. Checks every configured OneDrive
    /// folder (`OneDriveConsumer`, `OneDrive`, `OneDriveCommercial`, and accounts listed
    /// under `HKCU\Software\Microsoft\OneDrive\Accounts`) and picks the one that already
    /// holds other devices' Lernzeit folders. On a tie, the earlier source wins, so a
    /// personal account is preferred when no shared history exists yet.
    ///
    /// A test run with its own `LERNZEIT_HOME` syncs only to `LERNZEIT_ONEDRIVE`, so its
    /// made-up history never reaches the real OneDrive folder, where this PC's real copy
    /// of Lernzeit would take it for its own.
    pub fn detect() -> Option<Self> {
        let name = std::env::var("COMPUTERNAME").ok().map(|n| folder_name(&n)).filter(|n| !n.is_empty()).unwrap_or_else(|| "PC".into());
        let id = machine_guid().unwrap_or_else(|| name.clone());
        let candidates = if std::env::var_os("LERNZEIT_HOME").is_some() {
            env_dirs(&["LERNZEIT_ONEDRIVE"])
        } else {
            onedrive_dirs()
        };
        let root = choose_root(&candidates, &id)?;
        Some(Self { root, name, id })
    }
}

/// Existing OneDrive folders for this Windows account, in priority order, deduplicated.
fn onedrive_dirs() -> Vec<PathBuf> {
    let mut dirs = env_dirs(&["OneDriveConsumer", "OneDrive", "OneDriveCommercial"]);
    dirs.extend(registry_onedrive_dirs());
    dedup_dirs(dirs)
}

fn env_dirs(names: &[&str]) -> Vec<PathBuf> {
    names.iter().filter_map(std::env::var_os).map(PathBuf::from).filter(|p| p.is_dir()).collect()
}

/// Every `UserFolder` registered under `HKCU\Software\Microsoft\OneDrive\Accounts\*`.
fn registry_onedrive_dirs() -> Vec<PathBuf> {
    let mut accounts = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\OneDrive\Accounts"), None, KEY_READ, &mut accounts) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut subkeys = Vec::new();
    let mut name = [0u16; 256];
    for index in 0.. {
        let mut len = name.len() as u32;
        let read = unsafe { RegEnumKeyExW(accounts, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
        if read != ERROR_SUCCESS {
            break;
        }
        subkeys.push(String::from_utf16_lossy(&name[..len as usize]));
    }
    subkeys.sort();
    let mut dirs = Vec::new();
    for subkey in subkeys {
        let mut key = HKEY::default();
        if unsafe { RegOpenKeyExW(accounts, &HSTRING::from(subkey), None, KEY_READ, &mut key) } == ERROR_SUCCESS {
            if let Some(folder) = read_reg_sz(key, w!("UserFolder")) {
                let path = PathBuf::from(folder);
                if path.is_dir() {
                    dirs.push(path);
                }
            }
            unsafe {
                let _ = RegCloseKey(key);
            }
        }
    }
    unsafe {
        let _ = RegCloseKey(accounts);
    }
    dirs
}

fn read_reg_sz(key: HKEY, value: windows::core::PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 520];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    let read = unsafe { RegGetValueW(key, None, value, RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size)) };
    if read != ERROR_SUCCESS {
        return None;
    }
    let text = String::from_utf16_lossy(&buffer[..size as usize / 2]);
    let s = text.trim_end_matches('\0').trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn dedup_dirs(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for dir in dirs {
        let key = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone()).to_string_lossy().to_lowercase();
        if !seen.contains(&key) {
            seen.push(key);
            out.push(dir);
        }
    }
    out
}

/// Picks the `Lernzeit` root among candidate OneDrive folders. A folder with more other
/// devices wins (even if this device accidentally created its own folder in a different
/// OneDrive); then a folder that already has this device's folder; then the earliest
/// candidate in priority order.
fn choose_root(candidates: &[PathBuf], id: &str) -> Option<PathBuf> {
    if candidates.len() <= 1 {
        return candidates.first().map(|p| p.join("Lernzeit"));
    }
    let mut best = None;
    let mut best_score = (0, false);
    for dir in candidates {
        let root = dir.join("Lernzeit");
        let score = score_root(&root, id);
        if best.is_none() || score > best_score {
            best = Some(root);
            best_score = score;
        }
    }
    best
}

fn score_root(root: &Path, id: &str) -> (usize, bool) {
    let (mut others, mut own) = (0, false);
    for dir in device_dirs(root) {
        match owner(&dir) {
            Some(other) if other == id => own = true,
            Some(_) => others += 1,
            None => {}
        }
    }
    (others, own)
}

/// This device's folder in the shared root.
#[derive(Clone, Debug, PartialEq)]
pub struct Folder {
    pub root: PathBuf,
    pub own: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Device {
    id: String,
    name: String,
}

impl Folder {
    /// Finds the folder this device made earlier, or makes one. `None` when the root
    /// cannot be written.
    pub fn claim(plan: &Plan) -> Option<Self> {
        fs::create_dir_all(&plan.root).ok()?;
        let root = plan.root.clone();
        let is_own = |dir: &PathBuf| owner(dir).as_deref() == Some(plan.id.as_str());
        // The folder named after this PC is checked first, so a normal start reads no
        // other device's files.
        if let Some(own) = std::iter::once(root.join(&plan.name)).chain(device_dirs(&root)).find(is_own) {
            return Some(Self { root, own });
        }
        for n in 1.. {
            let own = root.join(if n == 1 { plan.name.clone() } else { format!("{}-{n}", plan.name) });
            if own.exists() {
                continue;
            }
            fs::create_dir(&own).ok()?;
            let device = serde_json::to_vec_pretty(&Device { id: plan.id.clone(), name: plan.name.clone() }).ok()?;
            write_atomic(&own.join(DEVICE), &device).ok()?;
            return Some(Self { root, own });
        }
        None
    }

    /// Replaces this device's shared copy of `name` with the local file. False when it
    /// could not be written.
    pub fn mirror(&self, local_dir: &Path, name: &str) -> bool {
        match fs::read(local_dir.join(name)) {
            Ok(bytes) => write_atomic(&self.own.join(name), &bytes).is_ok(),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
    }

    /// What this device shared so far.
    pub fn read_own(&self) -> Shared {
        Shared::read(&self.own)
    }

    /// The other devices' folders.
    fn others(&self) -> impl Iterator<Item = PathBuf> + '_ {
        device_dirs(&self.root).filter(move |dir| *dir != self.own && owner(dir).is_some())
    }

    /// The size and change time of every shared file of the other devices. Reading
    /// metadata does not download a file OneDrive keeps only online.
    fn signature(&self) -> Vec<(PathBuf, u64, Option<SystemTime>)> {
        let mut files: Vec<_> = self
            .others()
            .flat_map(|dir| SHARED.map(|name| dir.join(name)))
            .filter_map(|path| fs::metadata(&path).ok().map(|m| (path, m.len(), m.modified().ok())))
            .collect();
        files.sort();
        files
    }

    /// Everything the other devices recorded.
    pub fn read_others(&self) -> Others {
        let mut others = Others::default();
        for dir in self.others() {
            let shared = Shared::read(&dir);
            others.devices += 1;
            others.study.extend(shared.study);
            others.listening.extend(shared.listening);
            others.corrections.extend(shared.corrections);
        }
        others
    }
}

/// The history one device shared.
pub struct Shared {
    pub study: Vec<Study>,
    pub listening: Vec<Listen>,
    pub corrections: Vec<Correction>,
}

impl Shared {
    fn read(dir: &Path) -> Self {
        Self {
            study: read_lines(&dir.join(SHARED[0])),
            listening: read_lines(&dir.join(SHARED[1])),
            corrections: read_lines(&dir.join(SHARED[2])),
        }
    }
}

#[derive(Debug, Default)]
pub struct Others {
    pub study: Vec<Study>,
    pub listening: Vec<Listen>,
    pub corrections: Vec<Correction>,
    pub devices: usize,
}

/// Finds this device's shared folder, then re-reads the other devices whenever their
/// files change, checking once a minute and whenever `wake` receives. Runs until `wake`'s
/// sender is dropped. All reading happens here, off the UI thread and without the lock,
/// because a file OneDrive keeps only online is downloaded on first read.
pub fn watch(wake: Receiver<()>, core: Arc<Mutex<Core>>, changed: impl Fn()) {
    let mut seen = None;
    loop {
        let (state, mut folder) = {
            let store = &core.lock().unwrap().store;
            (store.sync_state(), store.sync_folder())
        };
        if matches!(state, SyncState::Searching | SyncState::Unavailable) {
            let found = Plan::detect().as_ref().and_then(Folder::claim).map(|folder| (folder.clone(), folder.read_own()));
            let store = &mut core.lock().unwrap().store;
            store.connect(found);
            folder = store.sync_folder();
            changed();
        }
        match folder {
            Some(folder) => {
                let signature = (folder.own.clone(), folder.signature());
                if seen.as_ref() != Some(&signature) {
                    let others = folder.read_others();
                    core.lock().unwrap().store.set_others(others);
                    seen = Some(signature);
                    changed();
                }
            }
            None => seen = None,
        }
        if let Err(RecvTimeoutError::Disconnected) = wake.recv_timeout(CHECK_EVERY) {
            return;
        }
    }
}

fn device_dirs(root: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(root).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir())
}

/// The id in a device folder's `device.json`.
fn owner(dir: &Path) -> Option<String> {
    let device: Device = serde_json::from_slice(&fs::read(dir.join(DEVICE)).ok()?).ok()?;
    Some(device.id)
}

/// A PC name made safe for a folder name.
fn folder_name(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect()
}

/// The id Windows gave this installation. It survives reinstalling Lernzeit and losing
/// `%APPDATA%`, so the device finds its folder again and takes its history back.
fn machine_guid() -> Option<String> {
    let mut buffer = [0u16; 64];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Cryptography"),
            w!("MachineGuid"),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if read != ERROR_SUCCESS {
        return None;
    }
    let text = String::from_utf16_lossy(&buffer[..size as usize / 2]);
    let id = text.trim_end_matches('\0').trim().to_owned();
    (!id.is_empty()).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(root: &Path, name: &str, id: &str) -> Plan {
        Plan { root: root.to_path_buf(), name: name.into(), id: id.into() }
    }

    #[test]
    fn same_name_on_another_device_gets_a_suffix() {
        let root = crate::store::test_dir();
        let a = Folder::claim(&plan(&root, "PC", "a")).unwrap();
        let b = Folder::claim(&plan(&root, "PC", "b")).unwrap();
        assert_eq!(a.own, root.join("PC"));
        assert_eq!(b.own, root.join("PC-2"));
        assert_eq!(Folder::claim(&plan(&root, "PC", "b")).unwrap(), b, "a device finds its folder again");
        assert_eq!(Folder::claim(&plan(&root, "RENAMED", "a")).unwrap(), a, "a renamed PC keeps its folder");
    }

    #[test]
    fn reads_only_the_other_devices() {
        let root = crate::store::test_dir();
        let a = Folder::claim(&plan(&root, "A", "a")).unwrap();
        let b = Folder::claim(&plan(&root, "B", "b")).unwrap();
        fs::write(a.own.join("study.jsonl"), "{\"start\":0,\"end\":5000}\n").unwrap();
        fs::write(b.own.join("study.jsonl"), "{\"start\":9000,\"end\":12000}\nhalf a li").unwrap();
        fs::create_dir(root.join("not a device")).unwrap();
        let others = a.read_others();
        assert_eq!(others.devices, 1);
        assert_eq!(others.study, vec![Study { start: 9000, end: 12000, imported: false }]);
        assert!(others.listening.is_empty());
    }

    #[test]
    fn names_are_safe_for_folders() {
        assert_eq!(folder_name("DESKTOP-K91"), "DESKTOP-K91");
        assert_eq!(folder_name("Anna's PC/2"), "AnnasPC2");
    }

    #[test]
    fn reads_the_machine_guid() {
        assert!(machine_guid().is_some_and(|id| id.len() >= 32));
    }

    #[test]
    fn chooses_onedrive_with_other_devices_over_wrong_own_folder() {
        let wrong = crate::store::test_dir();
        let right = crate::store::test_dir();
        Folder::claim(&plan(&wrong.join("Lernzeit"), "LAPTOP", "laptop")).unwrap();
        Folder::claim(&plan(&right.join("Lernzeit"), "DESKTOP", "desktop")).unwrap();

        let chosen = choose_root(&[wrong, right.clone()], "laptop").unwrap();
        assert_eq!(chosen, right.join("Lernzeit"));
    }

    #[test]
    fn chooses_onedrive_with_most_other_devices_then_own_then_priority() {
        let first = crate::store::test_dir();
        let second = crate::store::test_dir();
        let third = crate::store::test_dir();
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::create_dir_all(&third).unwrap();

        // No shared device folders anywhere (even if `second` has an unrelated `Lernzeit` folder):
        // priority order wins.
        fs::create_dir_all(second.join("Lernzeit").join("notes")).unwrap();
        assert_eq!(choose_root(&[first.clone(), second.clone()], "me").unwrap(), first.join("Lernzeit"));

        // If only `second` has this device's folder, keep using it.
        Folder::claim(&plan(&second.join("Lernzeit"), "ME", "me")).unwrap();
        assert_eq!(choose_root(&[first.clone(), second.clone()], "me").unwrap(), second.join("Lernzeit"));

        // Another OneDrive with one other device beats `second` (which has only `me`).
        Folder::claim(&plan(&third.join("Lernzeit"), "A", "a")).unwrap();
        assert_eq!(choose_root(&[first.clone(), second.clone(), third.clone()], "me").unwrap(), third.join("Lernzeit"));

        // Adding the same other device to `second` makes `second` win because it also has `me`.
        Folder::claim(&plan(&second.join("Lernzeit"), "A", "a")).unwrap();
        assert_eq!(choose_root(&[first.clone(), second.clone(), third.clone()], "me").unwrap(), second.join("Lernzeit"));

        // More other devices wins regardless of `own`.
        Folder::claim(&plan(&first.join("Lernzeit"), "A", "a")).unwrap();
        Folder::claim(&plan(&first.join("Lernzeit"), "B", "b")).unwrap();
        assert_eq!(choose_root(&[third, second, first.clone()], "me").unwrap(), first.join("Lernzeit"));
    }

    #[test]
    fn dedup_dirs_keeps_first_occurrence_case_insensitively() {
        let dir = crate::store::test_dir();
        fs::create_dir_all(&dir).unwrap();
        let upper = PathBuf::from(dir.to_string_lossy().to_uppercase());
        let other = crate::store::test_dir();
        fs::create_dir_all(&other).unwrap();
        let deduped = dedup_dirs(vec![dir.clone(), upper, other.clone()]);
        assert_eq!(deduped, vec![dir, other]);
    }
}
