//! The "Mit Windows starten" setting: a value under HKCU\...\Run that starts Lernzeit
//! hidden in the tray.

use crate::update::{installed_dir, registry_string};
use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_ANY,
};

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

pub fn enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, w!("Lernzeit"), RRF_RT_ANY, None, None, None).is_ok() }
}

pub fn set(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let command: Vec<u16> = format!("\"{}\" --hidden", exe.display()).encode_utf16().chain([0]).collect();
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER, RUN, w!("Lernzeit"), REG_SZ.0,
                Some(command.as_ptr().cast()), (command.len() * 2) as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Lernzeit"));
        }
    }
}

/// Keeps the startup entry pointing at the installed copy, or at this one if the exe it
/// names is gone because it was moved. Running another copy once leaves it alone, as
/// does a test run with its own `LERNZEIT_HOME`.
pub fn refresh() {
    let Some(command) = registry_string(RUN, w!("Lernzeit")) else { return };
    let gone = command.split('"').nth(1).is_none_or(|exe| !std::path::Path::new(exe).exists());
    if (gone || installed_dir().is_some()) && std::env::var_os("LERNZEIT_HOME").is_none() {
        set(true);
    }
}
