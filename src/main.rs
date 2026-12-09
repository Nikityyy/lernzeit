#![windows_subsystem = "windows"]

mod app;
mod autostart;
mod clock;
mod core;
mod export;
mod icon;
mod spotify;
mod stats;
mod store;
mod sync;
mod taskbar;
mod theme;
mod tray;
mod update;

use std::sync::{Arc, Mutex};
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject};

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

fn main() -> eframe::Result {
    // Set when an update started this process to take over from the previous version.
    let handover = update::take_handover();
    // The event asks the existing egui instance to restore its own viewport, which
    // clears any pending close request as well as showing the native window.
    let restore_event = unsafe { CreateEventW(None, false, false, &restore_event_name()) }.expect("restore event");
    // Keep this handle alive for the full eframe run so later launches find this instance.
    let instance = unsafe { CreateMutexW(None, true, &HSTRING::from(instance_name())) }.expect("instance mutex");
    let previous_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if previous_running && handover.is_none() {
        unsafe {
            let _ = SetEvent(restore_event);
            let _ = CloseHandle(restore_event);
            let _ = CloseHandle(instance);
        }
        return Ok(());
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
    autostart::refresh();
    let mut core = core::Core::new(store);
    match &handover {
        Some(handover) => core.take_over(handover.core, spotify::now()),
        None => core.continue_today(spotify::now()),
    }
    let core = Arc::new(Mutex::new(core));
    if previous_running {
        // The previous version quits once it knows this one is ready, which hands over
        // the instance mutex.
        update::signal_ready();
        let wait = unsafe { WaitForSingleObject(instance, 30_000) };
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            return Ok(());
        }
    }
    update::tidy_up();

    let hidden = std::env::args().any(|a| a == "--hidden");
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Lernzeit")
        .with_inner_size([400.0, 720.0])
        .with_min_inner_size([360.0, 600.0])
        .with_icon(Arc::new(eframe::egui::IconData { rgba: icon::rgba(64), width: 64, height: 64 }))
        .with_visible(!hidden);
    // After an update the window opens where the previous version's was.
    if let Some(window) = handover.as_ref().and_then(|h| h.window) {
        viewport = viewport
            .with_position([window.x, window.y])
            .with_inner_size([window.width, window.height]);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let result = eframe::run_native("Lernzeit", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, core, restore_event, handover)))));
    unsafe {
        let _ = CloseHandle(restore_event);
        let _ = CloseHandle(instance);
    }
    result
}
