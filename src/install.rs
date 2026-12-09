//! Lernzeit installs and uninstalls itself, so the download is just the app.
//!
//! Run as `Lernzeit-Setup-<version>.exe` (or with `--install`), it copies itself to
//! `%LOCALAPPDATA%\Programs\Lernzeit`, adds Start menu (and optionally desktop)
//! shortcuts and registers with "Apps & features" under the key the earlier Inno Setup
//! installer used, so it replaces an existing installation in place. `--uninstall`
//! removes all of that again and keeps the study data.

use crate::update::{registry_string, UNINSTALL, VERSION};
use crate::win::window::set_cloaked;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use windows::core::{w, Interface, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{OpenMutexW, CREATE_NO_WINDOW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, MessageBoxW, SetTimer, IDOK, IDYES, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_OKCANCEL, MB_YESNO, MESSAGEBOX_STYLE};

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const LICENSE: &str = include_str!("../LICENSE");
const INSTALL_BUTTON: i32 = 100;
/// Clear of the small timer ids the task dialog uses itself.
const REVEAL_TIMER: usize = 0x4C5A;

/// Installs or uninstalls when asked to. Returns false when the app should just run.
pub fn run_if_asked() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let silent = args.iter().any(|a| a == "--silent");
    if args.iter().any(|a| a == "--uninstall") {
        uninstall(silent);
        return true;
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let name = exe.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    if args.iter().any(|a| a == "--install") || name.starts_with("lernzeit-setup") {
        install(&exe, silent);
        return true;
    }
    false
}

fn install_dir() -> PathBuf {
    registry_string(UNINSTALL, w!("InstallLocation"))
        .map(PathBuf::from)
        .or_else(|| known_folder(&FOLDERID_LocalAppData).map(|d| d.join("Programs").join("Lernzeit")))
        .unwrap_or_default()
}

fn install(source: &Path, silent: bool) {
    let dir = install_dir();
    let desktop = known_folder(&FOLDERID_Desktop).map(|d| d.join("Lernzeit.lnk"));
    let mut with_desktop = desktop.as_ref().is_some_and(|d| d.exists());
    if !silent {
        match ask_install(&dir, with_desktop) {
            Some(choice) => with_desktop = choice,
            None => return,
        }
    }
    if !wait_until_quit(silent, "Lernzeit läuft noch, möglicherweise im Infobereich neben der Uhr.\n\nWähle dort mit der rechten Maustaste auf das Lernzeit-Symbol „Beenden“. Deine Sitzung wird dabei gespeichert.\n\nKlicke danach auf OK, um fortzufahren, oder auf Abbrechen.") {
        return;
    }
    let exe = dir.join("Lernzeit.exe");
    let copied = std::fs::create_dir_all(&dir)
        .and_then(|_| if same_file(source, &exe) { Ok(0) } else { std::fs::copy(source, &exe) })
        .and_then(|_| std::fs::write(dir.join("LICENSE"), LICENSE));
    if let Err(e) = copied {
        message(&format!("Lernzeit konnte nicht installiert werden:\n\n{e}"), MB_ICONWARNING);
        return;
    }
    remove_inno_leftovers(&dir);
    if let Some(programs) = known_folder(&FOLDERID_Programs) {
        shortcut(&programs.join("Lernzeit.lnk"), &exe, &dir);
    }
    if let Some(desktop) = desktop {
        if with_desktop {
            shortcut(&desktop, &exe, &dir);
        } else {
            let _ = std::fs::remove_file(desktop);
        }
    }
    register(&dir, &exe);
    // The app points the "start with Windows" entry at itself when it starts.
    let _ = std::process::Command::new(&exe).current_dir(&dir).spawn();
}

/// After an update, which only swaps the exe: keeps the "Apps & features" entry current.
/// A copy installed by the Inno Setup installer of 0.1.7 and earlier gets this app's
/// own uninstaller in place of Inno's.
pub fn refresh_registration(dir: &Path, exe: &Path) {
    let ours = registry_string(UNINSTALL, w!("UninstallString")).is_some_and(|s| s.ends_with("--uninstall"));
    if !ours {
        remove_inno_leftovers(dir);
    }
    if !ours || registry_string(UNINSTALL, w!("DisplayVersion")).is_none_or(|v| v != VERSION) {
        register(dir, exe);
    }
}

/// Files of earlier versions: a bundled font and Inno Setup's uninstaller.
fn remove_inno_leftovers(dir: &Path) {
    for old in ["FONT-LICENSE.txt", "unins000.exe", "unins000.dat"] {
        let _ = std::fs::remove_file(dir.join(old));
    }
}

/// Asks where and whether to install. Returns whether to add a desktop shortcut, or
/// `None` to cancel.
fn ask_install(dir: &Path, desktop: bool) -> Option<bool> {
    let content = HSTRING::from(format!(
        "Lernzeit wird nur für dein Windows-Konto installiert, in\n{}\n\nAdministratorrechte sind nicht nötig. Deine Lernzeiten und Einstellungen bleiben bei Updates erhalten.",
        dir.display()
    ));
    let buttons = [TASKDIALOG_BUTTON { nButtonID: INSTALL_BUTTON, pszButtonText: w!("Installieren") }];
    // The app's icon beside the heading; Windows also puts it in the title bar.
    let icon = crate::win::icon::hicon(32).unwrap_or_default();
    let mut flags = TDF_USE_HICON_MAIN;
    if desktop {
        flags |= TDF_VERIFICATION_FLAG_CHECKED;
    }
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: flags,
        Anonymous1: TASKDIALOGCONFIG_0 { hMainIcon: icon },
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: w!("Lernzeit"),
        pszMainInstruction: w!("Lernzeit installieren"),
        pszContent: PCWSTR(content.as_ptr()),
        pszVerificationText: w!("Verknüpfung auf dem Desktop"),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: INSTALL_BUTTON,
        pfCallback: Some(reveal_when_laid_out),
        ..Default::default()
    };
    let (mut button, mut checked) = (0, windows::core::BOOL::default());
    unsafe { TaskDialogIndirect(&config, Some(&mut button), None, Some(&mut checked)) }.ok()?;
    (button == INSTALL_BUTTON).then(|| checked.as_bool())
}

/// The task dialog shows itself before it has sized its content, which briefly draws a
/// wide title bar over a narrow white body. Keep it hidden until it has painted.
unsafe extern "system" fn reveal_when_laid_out(window: HWND, msg: TASKDIALOG_NOTIFICATIONS, _: WPARAM, _: LPARAM, _: isize) -> HRESULT {
    unsafe extern "system" fn reveal(window: HWND, _: u32, id: usize, _: u32) {
        unsafe {
            let _ = KillTimer(Some(window), id);
            let _ = UpdateWindow(window);
            let _ = DwmFlush();
        }
        set_cloaked(window, false);
    }
    if msg == TDN_DIALOG_CONSTRUCTED {
        set_cloaked(window, true);
        // Timer messages come after the pending show and paint messages.
        unsafe { SetTimer(Some(window), REVEAL_TIMER, 0, Some(reveal)) };
    }
    HRESULT(0)
}

fn uninstall(silent: bool) {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    if !silent && ask("Möchtest du Lernzeit entfernen?\n\nDeine Lernzeiten und Einstellungen bleiben erhalten.") != IDYES.0 {
        return;
    }
    if !wait_until_quit(silent, "Lernzeit läuft noch, möglicherweise im Infobereich neben der Uhr.\n\nWähle dort mit der rechten Maustaste auf das Lernzeit-Symbol „Beenden“. Klicke danach auf OK, um fortzufahren, oder auf Abbrechen.") {
        return;
    }
    // Remove only this installation's startup entry.
    let ours = format!("\"{}\" --hidden", exe.display());
    if registry_string(RUN, w!("Lernzeit")).is_some_and(|c| c.eq_ignore_ascii_case(&ours)) {
        unsafe { let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Lernzeit")); }
    }
    for folder in [&FOLDERID_Programs, &FOLDERID_Desktop] {
        if let Some(folder) = known_folder(folder) {
            let _ = std::fs::remove_file(folder.join("Lernzeit.lnk"));
        }
    }
    unsafe { let _ = RegDeleteTreeW(HKEY_CURRENT_USER, UNINSTALL); }
    for file in ["LICENSE", "Lernzeit.new.exe", "Lernzeit.old.exe"] {
        let _ = std::fs::remove_file(dir.join(file));
    }
    if !silent {
        message("Lernzeit wurde entfernt.", MB_ICONINFORMATION);
    }
    // A running exe cannot delete itself: a hidden shell does it once this one exits.
    let script = format!("ping -n 3 127.0.0.1 >nul & del /f /q \"{}\" & rmdir \"{}\"", exe.display(), dir.display());
    let _ = std::process::Command::new("cmd").raw_arg("/c").raw_arg(script).creation_flags(CREATE_NO_WINDOW.0).spawn();
}

/// Waits for a running Lernzeit to be quit. Returns false if the user cancels.
fn wait_until_quit(silent: bool, text: &str) -> bool {
    for attempt in 0.. {
        let running = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(crate::instance_name())) };
        let Ok(handle) = running else { return true };
        unsafe { let _ = CloseHandle(handle); }
        if silent {
            // Give up after 30 seconds rather than hang unseen.
            if attempt >= 60 {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            continue;
        }
        let text = HSTRING::from(text);
        if unsafe { MessageBoxW(None, &text, w!("Lernzeit"), MB_OKCANCEL | MB_ICONWARNING) } != IDOK {
            return false;
        }
    }
    false
}

/// Registers the installation with "Apps & features".
fn register(dir: &Path, exe: &Path) {
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, UNINSTALL);
    }
    let exe = exe.display().to_string();
    let size_kb = std::fs::metadata(&exe).map_or(0, |m| m.len() / 1024) as u32;
    let strings = [
        (w!("DisplayName"), "Lernzeit".to_owned()),
        (w!("DisplayVersion"), VERSION.to_owned()),
        (w!("Publisher"), "Nikita Berger".to_owned()),
        (w!("URLInfoAbout"), "https://github.com/Nikityyy/lernzeit".to_owned()),
        (w!("HelpLink"), "https://github.com/Nikityyy/lernzeit/issues".to_owned()),
        (w!("URLUpdateInfo"), "https://github.com/Nikityyy/lernzeit/releases/latest".to_owned()),
        (w!("DisplayIcon"), exe.clone()),
        (w!("InstallLocation"), format!("{}\\", dir.display())),
        (w!("UninstallString"), format!("\"{exe}\" --uninstall")),
        (w!("QuietUninstallString"), format!("\"{exe}\" --uninstall --silent")),
    ];
    for (name, value) in strings {
        let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
        unsafe {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, UNINSTALL, name, REG_SZ.0, Some(value.as_ptr().cast()), (value.len() * 2) as u32);
        }
    }
    for (name, value) in [(w!("NoModify"), 1u32), (w!("NoRepair"), 1), (w!("EstimatedSize"), size_kb)] {
        unsafe {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, UNINSTALL, name, REG_DWORD.0, Some((&value as *const u32).cast()), 4);
        }
    }
}

fn shortcut(link: &Path, target: &Path, dir: &Path) {
    unsafe {
        let Ok(shell_link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return };
        let _ = shell_link.SetPath(&HSTRING::from(target.as_os_str()));
        let _ = shell_link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()));
        if let Ok(file) = shell_link.cast::<IPersistFile>() {
            let _ = file.Save(&HSTRING::from(link.as_os_str()), true);
        }
    }
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let result = path.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(path.0 as *const _));
        result
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn ask(text: &str) -> i32 {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Lernzeit"), MB_YESNO | MB_ICONWARNING).0 }
}

fn message(text: &str, style: MESSAGEBOX_STYLE) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Lernzeit"), MB_OK | style); }
}
