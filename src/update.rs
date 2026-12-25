//! Updates itself from the GitHub releases, without an installer, a prompt or admin
//! rights. It looks for updates on its own, but installs one only when asked to.
//!
//! - A thread asks GitHub for the latest release at start, then every hour, and when the
//!   window is in view and the last look is a while ago. If there is a newer one, it
//!   downloads the plain `Lernzeit.exe` next to the running one and checks it against
//!   the release's SHA-256, so installing it takes no wait.
//! - The button at the top left of the window installs it: Windows lets a running exe be
//!   renamed, so the running one becomes `Lernzeit.old.exe` and the download takes its
//!   name. The old process writes its state to `handover.json` and starts the new exe,
//!   which picks up the timer exactly where it was, opens its window over the old one
//!   and then signals that it is ready. Only then does the old process quit. If the new
//!   exe does not get ready, the old one puts itself back and keeps running.
//! - Only an installed copy updates itself, so a build run from elsewhere is left alone.

use crate::core::Snapshot;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WAIT_OBJECT_0};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, GWL_EXSTYLE, GWL_STYLE, WINDOWPLACEMENT, WINDOW_EX_STYLE,
    WINDOW_STYLE,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const FEED: &str = "https://api.github.com/repos/Nikityyy/lernzeit/releases/latest";
const ASSET: &str = "Lernzeit.exe";
/// Lernzeit's entry in "Apps & features", which also says where it is installed. The
/// key name comes from the Inno Setup installer of earlier versions.
pub const UNINSTALL: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{2A701653-C73D-4887-A903-07A7295AB5EF}_is1");
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How old the last look may be while the window is in view.
const CHECK_IN_VIEW: Duration = Duration::from_secs(15 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// How long the new version may take to start before the old one takes over again.
const READY_WITHIN: u32 = 20_000;

// ---------------------------------------------------------------------- Checking

/// A downloaded and verified update, waiting to be installed.
#[derive(Clone, Debug, PartialEq)]
pub struct Staged {
    pub version: String,
    pub exe: PathBuf,
}

/// What the update button shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// Nothing to report. Checks nobody asked for stay silent.
    Idle,
    /// Looking because the user asked.
    Checking,
    /// The user asked, and this is the latest version.
    Current,
    CheckFailed,
    Ready(Staged),
    Installing,
    InstallFailed,
}

/// How a look for updates came about.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    User,
    InView,
}

struct Shared {
    status: Status,
    looked: Instant,
}

/// The background check and what it found.
pub struct Updater {
    shared: Arc<Mutex<Shared>>,
    /// `None` when this copy does not update itself.
    ask: Option<Sender<Ask>>,
}

impl Updater {
    /// Starts looking for updates, if this copy is the installed one. `enabled` says
    /// whether to look without being asked; `changed` runs when the status changed, to
    /// wake the UI.
    pub fn start(enabled: impl Fn() -> bool + Send + 'static, changed: impl Fn() + Send + 'static) -> Self {
        // A test run with its own feed updates wherever it runs.
        let dir = if std::env::var_os("LERNZEIT_UPDATE_FEED").is_some() { std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_path_buf())) } else { installed_dir() };
        let shared = Arc::new(Mutex::new(Shared { status: Status::Idle, looked: Instant::now() }));
        let ask = dir.map(|dir| {
            let (ask, asked) = mpsc::channel();
            let shared = shared.clone();
            std::thread::spawn(move || {
                let mut wait = Duration::ZERO;
                loop {
                    let by_user = match asked.recv_timeout(wait) {
                        Ok(ask) => ask == Ask::User,
                        Err(RecvTimeoutError::Timeout) => false,
                        Err(RecvTimeoutError::Disconnected) => return,
                    };
                    wait = CHECK_EVERY;
                    if !by_user && !enabled() {
                        continue;
                    }
                    let found = check(&feed(), &dir, &shared);
                    if let Err(e) = &found {
                        eprintln!("update: {e}");
                        wait = RETRY_AFTER;
                    }
                    let mut shared = shared.lock().unwrap();
                    shared.looked = Instant::now();
                    if let Some(status) = after_check(&shared.status, found) {
                        shared.status = status;
                    }
                    drop(shared);
                    changed();
                }
            });
            ask
        });
        Self { shared, ask }
    }

    /// Whether this copy updates itself at all.
    pub fn enabled(&self) -> bool {
        self.ask.is_some()
    }

    pub fn status(&self) -> Status {
        self.shared.lock().unwrap().status.clone()
    }

    /// Looks for updates now, because the user asked.
    pub fn check_now(&self) {
        self.shared.lock().unwrap().status = Status::Checking;
        self.ask(Ask::User);
    }

    /// The window is in view: looks again if the last look is a while ago.
    pub fn in_view(&self) {
        let mut shared = self.shared.lock().unwrap();
        if shared.looked.elapsed() >= CHECK_IN_VIEW {
            shared.looked = Instant::now();
            drop(shared);
            self.ask(Ask::InView);
        }
    }

    fn ask(&self, ask: Ask) {
        if let Some(sender) = &self.ask {
            let _ = sender.send(ask);
        }
    }

    /// Takes the update to install it. The checks leave its file alone from here on.
    pub fn install(&self) -> Option<Staged> {
        let mut shared = self.shared.lock().unwrap();
        let Status::Ready(staged) = shared.status.clone() else { return None };
        shared.status = Status::Installing;
        Some(staged)
    }

    /// The update did not start. Asking again downloads it anew.
    pub fn install_failed(&self, staged: &Staged) {
        let _ = std::fs::remove_file(&staged.exe);
        self.shared.lock().unwrap().status = Status::InstallFailed;
    }
}

/// The status after a check, if it changes. Only a check the user asked for reports that
/// it found nothing or failed.
fn after_check(status: &Status, found: Result<Option<Staged>, String>) -> Option<Status> {
    match (status, found) {
        (Status::Installing, _) => None,
        (_, Ok(Some(staged))) => Some(Status::Ready(staged)),
        (Status::Checking, Ok(None)) => Some(Status::Current),
        (Status::Checking, Err(_)) => Some(Status::CheckFailed),
        _ => None,
    }
}

/// `LERNZEIT_UPDATE_FEED` points at another release feed, for testing.
fn feed() -> String {
    std::env::var("LERNZEIT_UPDATE_FEED").unwrap_or_else(|_| FEED.to_owned())
}

/// The folder Lernzeit is installed in, if this exe is the installed one.
pub fn installed_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    let installed = registry_string(UNINSTALL, w!("InstallLocation"))?;
    let same = |a: &Path, b: &str| a.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'));
    same(&dir, &installed).then_some(dir)
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

/// Downloads the latest release into `dir` if it is newer than this one and than an
/// update already there.
fn check(feed: &str, dir: &Path, shared: &Mutex<Shared>) -> Result<Option<Staged>, String> {
    let release: Release = serde_json::from_slice(&get(feed)?).map_err(|e| format!("feed: {e}"))?;
    let version = release.tag_name.trim_start_matches('v').to_owned();
    if release.draft || release.prerelease || !newer(&version, VERSION) {
        return Ok(None);
    }
    if let Status::Ready(staged) = &shared.lock().unwrap().status {
        if !newer(&version, &staged.version) {
            return Ok(None);
        }
    }
    let url = |name: &str| release.assets.iter().find(|a| a.name == name).map(|a| a.browser_download_url.clone());
    let (Some(exe_url), Some(hash_url)) = (url(ASSET), url(&format!("{ASSET}.sha256"))) else {
        return Ok(None);
    };
    let expected = String::from_utf8_lossy(&get(&hash_url)?).split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    let exe = get(&exe_url)?;
    if sha256(&exe) != expected {
        return Err(format!("{version}: the download does not match its checksum"));
    }
    let path = dir.join("Lernzeit.new.exe");
    // The lock keeps an older update from being installed while its file changes.
    let shared = shared.lock().unwrap();
    if shared.status == Status::Installing {
        return Ok(None);
    }
    std::fs::write(&path, exe).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Some(Staged { version, exe: path }))
}

/// Whether version `a` is newer than `b`, both like "0.1.7".
fn newer(a: &str, b: &str) -> bool {
    let parse = |v: &str| v.split('.').map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
    parse(a) > parse(b)
}

fn sha256(bytes: &[u8]) -> String {
    let mut out = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut out) };
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// An HTTP(S) GET through Windows' own client, which follows GitHub's redirects to its
/// download servers and uses the system proxy.
fn get(url: &str) -> Result<Vec<u8>, String> {
    let fail = |what: &str| format!("{what} {url}: {}", windows::core::Error::from_thread().message());
    let (secure, rest) = match url.split_once("://") {
        Some(("https", rest)) => (true, rest),
        Some(("http", rest)) => (false, rest),
        _ => return Err(format!("not a web address: {url}")),
    };
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
    let (host, port) = match host.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| format!("bad port in {url}"))?),
        None => (host, if secure { 443 } else { 80 }),
    };
    unsafe {
        let session = Handle(WinHttpOpen(w!("Lernzeit-Updater"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(fail("open"));
        }
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 30_000);
        let connection = Handle(WinHttpConnect(session.0, &HSTRING::from(host), port, 0));
        if connection.0.is_null() {
            return Err(fail("connect"));
        }
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = Handle(WinHttpOpenRequest(connection.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags));
        if request.0.is_null() {
            return Err(fail("request"));
        }
        let headers: Vec<u16> = "Accept: application/vnd.github+json, */*\r\n".encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).map_err(|_| fail("send"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| fail("receive"))?;
        let mut status = 0u32;
        let mut size = 4u32;
        const STATUS_CODE_NUMBER: u32 = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        WinHttpQueryHeaders(request.0, STATUS_CODE_NUMBER, PCWSTR::null(), Some((&mut status as *mut u32).cast()), &mut size, std::ptr::null_mut())
            .map_err(|_| fail("status"))?;
        if status != 200 {
            return Err(format!("{url}: HTTP {status}"));
        }
        let mut body = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut read).map_err(|_| fail("read"))?;
            if read == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&chunk[..read as usize]);
        }
    }
}

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { let _ = WinHttpCloseHandle(self.0); }
        }
    }
}

// ---------------------------------------------------------------------- Handing over

/// What the new version needs to carry on as if nothing happened.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Handover {
    pub core: Snapshot,
    /// `None` when the window was hidden in the tray.
    pub window: Option<Window>,
    pub page: u8,
    pub range: u8,
}

/// The window's outer position and inner size in logical pixels (as when restored), and
/// whether it was minimized or maximized.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Window {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub minimized: bool,
    /// Missing when handed over by 0.2.3 and earlier.
    #[serde(default)]
    pub maximized: bool,
}

fn ready_event() -> HSTRING {
    HSTRING::from(format!("{}.Ready", crate::instance_name()))
}

/// Swaps in `staged`, starts it with `handover` and waits until it is ready. On success
/// the caller must exit at once, without saving anything: the new process owns the data
/// now. On failure everything is as it was.
pub fn hand_over(staged: &Staged, handover: &Handover, data_dir: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let old = exe.with_file_name("Lernzeit.old.exe");
    let state = data_dir.join("handover.json");
    let json = serde_json::to_vec(handover).map_err(|e| e.to_string())?;

    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| format!("rename running exe: {e}"))?;
    if let Err(e) = std::fs::rename(&staged.exe, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(format!("move update in place: {e}"));
    }
    let undo = |child: Option<&mut std::process::Child>| {
        if let Some(child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&exe);
        let _ = std::fs::rename(&old, &exe);
        let _ = std::fs::remove_file(&state);
    };

    if let Err(e) = std::fs::write(&state, json) {
        undo(None);
        return Err(format!("write state: {e}"));
    }
    let ready = unsafe { CreateEventW(None, true, false, &ready_event()) }.map_err(|e| {
        undo(None);
        e.to_string()
    })?;
    let mut command = std::process::Command::new(&exe);
    command.arg("--handover").arg(&state);
    if handover.window.is_none() {
        command.arg("--hidden");
    }
    let result = match command.spawn() {
        Err(e) => {
            undo(None);
            Err(format!("start {}: {e}", staged.version))
        }
        Ok(mut child) => {
            // Its window is to come up in front, where this one is.
            unsafe { let _ = AllowSetForegroundWindow(child.id()); }
            // The new process sets the event once its window is up. One that quits
            // instead has failed, so there is no need to wait out the time limit.
            let mut waited = 0;
            let ready_in_time = loop {
                if unsafe { WaitForSingleObject(ready, 100) } == WAIT_OBJECT_0 {
                    break true;
                }
                waited += 100;
                if waited >= READY_WITHIN || child.try_wait().is_ok_and(|exit| exit.is_some()) {
                    break false;
                }
            };
            if ready_in_time {
                Ok(())
            } else {
                undo(Some(&mut child));
                Err(format!("{} did not start", staged.version))
            }
        }
    };
    unsafe { let _ = CloseHandle(ready); }
    result
}

/// In the new process: reads the state the old one left, if started for a handover.
pub fn take_handover() -> Option<Handover> {
    let mut args = std::env::args();
    args.find(|a| a == "--handover")?;
    let path = PathBuf::from(args.next()?);
    let handover = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let _ = std::fs::remove_file(&path);
    handover
}

/// In the new process: tells the old one that it can quit now.
pub fn signal_ready() {
    unsafe {
        if let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, &ready_event()) {
            let _ = SetEvent(event);
            let _ = CloseHandle(event);
        }
    }
}

/// After any start: removes what an update left behind and keeps the installation's
/// entry in the Windows app list current.
pub fn tidy_up() {
    std::thread::spawn(|| {
        let Ok(exe) = std::env::current_exe() else { return };
        // The old process may need a moment to quit and release its exe.
        for _ in 0..30 {
            let old = exe.with_file_name("Lernzeit.old.exe");
            if !old.exists() || std::fs::remove_file(&old).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if let Some(dir) = installed_dir() {
            crate::install::refresh_registration(&dir, &exe);
        }
    });
}

pub fn registry_string(key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 512];
    let mut size = (buffer.len() * 2) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size)) }.ok().ok()?;
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

// ---------------------------------------------------------------------- The window

/// The main window of this process.
pub fn own_window() -> Option<HWND> {
    unsafe extern "system" fn find(window: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut pid = 0;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let mut title = [0u16; 16];
        let len = GetWindowTextW(window, &mut title) as usize;
        if pid == GetCurrentProcessId() && String::from_utf16_lossy(&title[..len]) == "Lernzeit" {
            *(found.0 as *mut HWND) = window;
            return false.into();
        }
        true.into()
    }
    let mut found = HWND::default();
    unsafe { let _ = EnumWindows(Some(find), LPARAM(&mut found as *mut HWND as isize)); }
    (!found.is_invalid()).then_some(found)
}

/// Where the window is, for the new version to open in the same place. `None` when
/// hidden in the tray.
pub fn window_state(window: Option<HWND>) -> Option<Window> {
    let window = window?;
    unsafe {
        if !IsWindowVisible(window).as_bool() {
            return None;
        }
        let dpi = GetDpiForWindow(window).max(96);
        let scale = dpi as f32 / 96.0;
        let minimized = IsIconic(window).as_bool();
        let maximized = IsZoomed(window).as_bool();
        // A minimized window sits far off screen and a maximized one fills it; their
        // placement still knows where they go when restored (in work-area coordinates, which match the screen's unless
        // the taskbar is on the top or the left).
        let mut outer = RECT::default();
        if minimized || maximized {
            let mut placement = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            GetWindowPlacement(window, &mut placement).ok()?;
            outer = placement.rcNormalPosition;
        } else {
            GetWindowRect(window, &mut outer).ok()?;
        }
        // The window is placed by its outer frame and sized by its inside, so take the
        // frame off.
        let mut frame = RECT::default();
        let style = WINDOW_STYLE(GetWindowLongPtrW(window, GWL_STYLE) as u32);
        let ex_style = WINDOW_EX_STYLE(GetWindowLongPtrW(window, GWL_EXSTYLE) as u32);
        AdjustWindowRectExForDpi(&mut frame, style, false, ex_style, dpi).ok()?;
        Some(Window {
            x: outer.left as f32 / scale,
            y: outer.top as f32 / scale,
            width: ((outer.right - outer.left) - (frame.right - frame.left)) as f32 / scale,
            height: ((outer.bottom - outer.top) - (frame.bottom - frame.top)) as f32 / scale,
            minimized,
            maximized,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer("0.1.10", "0.1.9"));
        assert!(newer("0.2.0", "0.1.7"));
        assert!(!newer("0.1.7", "0.1.7"));
        assert!(!newer("0.1.6", "0.1.7"));
    }

    #[test]
    fn only_a_check_you_asked_for_reports_back() {
        let staged = |v: &str| Staged { version: v.into(), exe: "x".into() };
        let failed = || Err("offline".to_owned());
        assert_eq!(after_check(&Status::Idle, Ok(None)), None);
        assert_eq!(after_check(&Status::Idle, failed()), None);
        assert_eq!(after_check(&Status::Checking, Ok(None)), Some(Status::Current));
        assert_eq!(after_check(&Status::Checking, failed()), Some(Status::CheckFailed));
        assert_eq!(after_check(&Status::Idle, Ok(Some(staged("9.0.0")))), Some(Status::Ready(staged("9.0.0"))));
        let ready = Status::Ready(staged("9.0.0"));
        assert_eq!(after_check(&ready, failed()), None, "an update found stays offered while offline");
        assert_eq!(after_check(&ready, Ok(Some(staged("9.0.1")))), Some(Status::Ready(staged("9.0.1"))));
        assert_eq!(after_check(&Status::Installing, Ok(Some(staged("9.0.1")))), None);
    }

    #[test]
    fn reads_a_handover_from_an_older_version() {
        let old = r#"{"core":{"run":{"Running":{"since":5}}},"window":{"x":1.0,"y":2.0,"width":400.0,"height":720.0,"minimized":false},"page":1,"range":2}"#;
        let handover: Handover = serde_json::from_str(old).unwrap();
        assert!(!handover.window.unwrap().maximized);
    }

    #[test]
    fn hashes_like_sha256sum() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
