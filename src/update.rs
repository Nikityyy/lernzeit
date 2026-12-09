//! Updates itself from the GitHub releases, without an installer, a prompt or admin
//! rights.
//!
//! - A thread asks GitHub for the latest release at start and then every hour. If it is
//!   newer, it downloads the plain `Lernzeit.exe` next to the running one and checks it
//!   against the release's SHA-256.
//! - The app swaps when nobody is looking (see `App`): Windows lets a running exe be
//!   renamed, so the running one becomes `Lernzeit.old.exe` and the download takes its
//!   name. The old process writes its state to `handover.json` and starts the new exe,
//!   which picks up the timer exactly where it was, then signals that it is ready.
//!   Only then does the old process quit. If the new exe does not get ready, the old one
//!   puts itself back and keeps running.
//! - Only an installed copy updates itself, so a build run from elsewhere is left alone.

use crate::core::Snapshot;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WAIT_OBJECT_0};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows::Win32::System::Registry::{RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE, GWL_STYLE, WINDOWPLACEMENT, WINDOW_EX_STYLE,
    WINDOW_STYLE,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const FEED: &str = "https://api.github.com/repos/Nikityyy/lernzeit/releases/latest";
const ASSET: &str = "Lernzeit.exe";
/// Inno Setup's uninstall entry for Lernzeit, which also says where it is installed.
const UNINSTALL: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{2A701653-C73D-4887-A903-07A7295AB5EF}_is1");
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// How long the new version may take to start before the old one takes over again.
const READY_WITHIN: u32 = 20_000;

// ---------------------------------------------------------------------- Checking

/// A downloaded and verified update, waiting for a quiet moment.
#[derive(Clone, Debug, PartialEq)]
pub struct Staged {
    pub version: String,
    pub exe: PathBuf,
}

/// The background check. `staged` turns `Some` once an update is ready to swap in.
pub struct Updater {
    staged: Arc<Mutex<Option<Staged>>>,
}

impl Updater {
    /// Starts checking, if this copy is the installed one. `ready` runs once an update
    /// is staged, to wake the UI.
    pub fn start(enabled: impl Fn() -> bool + Send + 'static, ready: impl Fn() + Send + 'static) -> Self {
        let staged = Arc::new(Mutex::new(None));
        // A test run with its own feed updates wherever it runs.
        let dir = if std::env::var_os("LERNZEIT_UPDATE_FEED").is_some() { std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_path_buf())) } else { installed_dir() };
        if let Some(dir) = dir {
            let slot = staged.clone();
            std::thread::spawn(move || loop {
                let wait = if !enabled() {
                    CHECK_EVERY
                } else {
                    match check(&feed(), &dir) {
                        Ok(Some(update)) => {
                            *slot.lock().unwrap() = Some(update);
                            ready();
                            return;
                        }
                        Ok(None) => CHECK_EVERY,
                        Err(e) => {
                            eprintln!("update: {e}");
                            RETRY_AFTER
                        }
                    }
                };
                std::thread::sleep(wait);
            });
        }
        Self { staged }
    }

    pub fn staged(&self) -> Option<Staged> {
        self.staged.lock().unwrap().clone()
    }

    /// Forgets an update whose start failed, so it is not tried again in this run.
    pub fn discard(&self) {
        if let Some(staged) = self.staged.lock().unwrap().take() {
            let _ = std::fs::remove_file(staged.exe);
        }
    }
}

/// `LERNZEIT_UPDATE_FEED` points at another release feed, for testing.
fn feed() -> String {
    std::env::var("LERNZEIT_UPDATE_FEED").unwrap_or_else(|_| FEED.to_owned())
}

/// The folder Lernzeit is installed in, if this exe is the installed one.
fn installed_dir() -> Option<PathBuf> {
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

/// Downloads the latest release into `dir` if it is newer than this one.
fn check(feed: &str, dir: &Path) -> Result<Option<Staged>, String> {
    let release: Release = serde_json::from_slice(&get(feed)?).map_err(|e| format!("feed: {e}"))?;
    let version = release.tag_name.trim_start_matches('v').to_owned();
    if release.draft || release.prerelease || !newer(&version, VERSION) {
        return Ok(None);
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
/// whether it was minimized.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Window {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub minimized: bool,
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
    std::fs::write(&state, serde_json::to_vec(handover).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;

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

    let ready = unsafe { CreateEventW(None, true, false, &ready_event()) }.map_err(|e| e.to_string())?;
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
            // The new process sets the event after loading everything, then waits for
            // this one to quit before it opens its window. One that quits instead has
            // failed, so there is no need to wait out the time limit.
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

/// After any start: removes what an update left behind and keeps the version in the
/// Windows app list current.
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
        if installed_dir().is_some() && registry_string(UNINSTALL, w!("DisplayVersion")).is_some_and(|v| v != VERSION) {
            let value: Vec<u16> = VERSION.encode_utf16().chain([0]).collect();
            unsafe {
                let _ = RegSetKeyValueW(HKEY_CURRENT_USER, UNINSTALL, w!("DisplayVersion"), REG_SZ.0, Some(value.as_ptr().cast()), (value.len() * 2) as u32);
            }
        }
    });
}

fn registry_string(key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 512];
    let mut size = (buffer.len() * 2) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size)) }.ok().ok()?;
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

// ---------------------------------------------------------------------- When to swap

/// Whether swapping now would go unnoticed: the window is hidden or in the background,
/// or nobody has touched the PC for a minute.
pub fn quiet_moment(window: Option<HWND>) -> bool {
    let Some(window) = window else { return true };
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() || GetForegroundWindow() != window {
            return true;
        }
        let mut input = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        GetLastInputInfo(&mut input).as_bool() && GetTickCount().wrapping_sub(input.dwTime) >= 60_000
    }
}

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
        // A minimized window sits far off screen; its placement still knows where it
        // goes when restored (in work-area coordinates, which match the screen's unless
        // the taskbar is on the top or the left).
        let mut outer = RECT::default();
        if minimized {
            let mut placement = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            GetWindowPlacement(window, &mut placement).ok()?;
            outer = placement.rcNormalPosition;
        } else {
            GetWindowRect(window, &mut outer).ok()?;
        }
        // eframe places the outer frame and sizes the inside, so take the frame off.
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
    fn hashes_like_sha256sum() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
