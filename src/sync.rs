//! Shares the history between devices through OneDrive, with no server.
//!
//! `%APPDATA%\Lernzeit` stays the master copy. Each device copies its own `study.jsonl`
//! and `listening.jsonl` into `OneDrive\Lernzeit\<device>\` after every change and only
//! reads the folders of the other devices, so every file has exactly one writer and
//! OneDrive never has a conflict to solve. A `device.json` in each folder names the
//! Windows installation it belongs to, so a renamed PC keeps its folder and two PCs with
//! the same name get `NAME` and `NAME-2`.

use crate::store::{read_lines, Listen, Study};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, SystemTime};
use windows::core::w;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY};

/// The files a device shares. Settings, the running stretch and covers stay local.
pub const SHARED: [&str; 2] = ["study.jsonl", "listening.jsonl"];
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
    /// The plan for this PC, when OneDrive is set up. OneDrive sets `OneDriveConsumer`
    /// for a personal account and `OneDrive` for the default one; the personal one wins,
    /// as a school or work account may go away.
    ///
    /// A test run with its own `LERNZEIT_HOME` syncs only to `LERNZEIT_ONEDRIVE`, so its
    /// made-up history never reaches the real OneDrive folder, where this PC's real copy
    /// of Lernzeit would take it for its own.
    pub fn detect() -> Option<Self> {
        let sources: &[&str] =
            if std::env::var_os("LERNZEIT_HOME").is_some() { &["LERNZEIT_ONEDRIVE"] } else { &["OneDriveConsumer", "OneDrive"] };
        let onedrive = sources
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .find(|p| p.is_dir())?;
        let name = std::env::var("COMPUTERNAME").ok().map(|n| folder_name(&n)).filter(|n| !n.is_empty()).unwrap_or_else(|| "PC".into());
        let id = machine_guid().unwrap_or_else(|| name.clone());
        Some(Self { root: onedrive.join("Lernzeit"), name, id })
    }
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

    /// Replaces this device's shared copy of `name` with the local file.
    pub fn mirror(&self, local_dir: &Path, name: &str) {
        if let Ok(bytes) = fs::read(local_dir.join(name)) {
            let _ = write_atomic(&self.own.join(name), &bytes);
        }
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
            others.devices += 1;
            others.study.extend(read_lines::<Study>(&dir.join(SHARED[0])));
            others.listening.extend(read_lines::<Listen>(&dir.join(SHARED[1])));
        }
        others
    }
}

#[derive(Debug, Default)]
pub struct Others {
    pub study: Vec<Study>,
    pub listening: Vec<Listen>,
    pub devices: usize,
}

/// Re-reads the other devices whenever their files change, checking once a minute and
/// whenever `wake` receives. Runs until `wake`'s sender is dropped. Reading happens off
/// the UI thread, because a file OneDrive keeps only online is downloaded on first read.
pub fn watch(wake: Receiver<()>, folder: impl Fn() -> Option<Folder>, apply: impl Fn(Others)) {
    let mut seen = None;
    loop {
        match folder() {
            Some(folder) => {
                let signature = (folder.own.clone(), folder.signature());
                if seen.as_ref() != Some(&signature) {
                    apply(folder.read_others());
                    seen = Some(signature);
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

/// Writes through a temporary file, so OneDrive never uploads half a file.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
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
}
