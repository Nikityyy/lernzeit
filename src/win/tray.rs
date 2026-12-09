//! The tray icon. A click opens the window; the menu opens, pauses or quits.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Open,
    Toggle,
    Quit,
}

/// Mouse messages from the icon arrive as this message.
const WM_TRAY: u32 = WM_APP + 2;

struct State {
    on_action: Box<dyn Fn(Action)>,
    icon: HICON,
    tooltip: std::cell::RefCell<String>,
    taskbar_created: u32,
}

pub struct Tray {
    window: HWND,
    state: Box<State>,
}

impl Tray {
    /// Adds the icon. `on_action` runs on this thread.
    pub fn new(on_action: impl Fn(Action) + 'static) -> Self {
        let state = Box::new(State {
            on_action: Box::new(on_action),
            icon: crate::win::icon::hicon(32).unwrap_or_default(),
            tooltip: std::cell::RefCell::new("Lernzeit".to_owned()),
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        });
        let window = unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: instance, lpszClassName: w!("LernzeitTray"), ..Default::default() });
            // A hidden top-level window: message-only windows miss the TaskbarCreated
            // broadcast when Explorer restarts.
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("LernzeitTray"), w!(""), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(instance),
                Some(&*state as *const State as *const _)).unwrap_or_default()
        };
        let tray = Self { window, state };
        tray.notify(NIM_ADD);
        tray
    }

    fn notify(&self, message: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE) {
        notify(self.window, &self.state, message);
    }

    pub fn set_tooltip(&self, text: &str) {
        *self.state.tooltip.borrow_mut() = text.to_owned();
        self.notify(NIM_MODIFY);
    }

    /// Takes the icon out of the tray, for quitting without running the normal exit.
    pub fn remove(&mut self) {
        self.notify(NIM_DELETE);
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.notify(NIM_DELETE);
        unsafe {
            let _ = DestroyWindow(self.window);
            let _ = DestroyIcon(self.state.icon);
        }
    }
}

fn notify(window: HWND, state: &State, message: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE) {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: state.icon,
        ..Default::default()
    };
    for (slot, unit) in data.szTip.iter_mut().take(127).zip(state.tooltip.borrow().encode_utf16()) {
        *slot = unit;
    }
    unsafe { let _ = Shell_NotifyIconW(message, &data); }
}

const OPEN: usize = 1;
const TOGGLE: usize = 2;
const QUIT: usize = 3;

unsafe fn show_menu(window: HWND) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let _ = AppendMenuW(menu, MF_STRING, OPEN, w!("Lernzeit öffnen"));
    let _ = AppendMenuW(menu, MF_STRING, TOGGLE, w!("Start / Pause"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Beenden"));
    let mut cursor = POINT::default();
    let _ = GetCursorPos(&mut cursor);
    // The menu closes on a click elsewhere only if its window is in the foreground.
    let _ = SetForegroundWindow(window);
    let _ = TrackPopupMenu(menu, TPM_BOTTOMALIGN | TPM_LEFTALIGN, cursor.x, cursor.y, None, window, None);
    let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
        return DefWindowProcW(window, message, wparam, lparam);
    }
    let Some(state) = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const State).as_ref() else {
        return DefWindowProcW(window, message, wparam, lparam);
    };
    match message {
        WM_TRAY => match lparam.0 as u32 {
            WM_LBUTTONUP => (state.on_action)(Action::Open),
            WM_RBUTTONUP => show_menu(window),
            _ => {}
        },
        WM_COMMAND => match wparam.0 & 0xFFFF {
            OPEN => (state.on_action)(Action::Open),
            TOGGLE => (state.on_action)(Action::Toggle),
            QUIT => (state.on_action)(Action::Quit),
            _ => {}
        },
        // Explorer restarted: put the icon back.
        _ if message == state.taskbar_created && message != 0 => notify(window, state, NIM_ADD),
        _ => return DefWindowProcW(window, message, wparam, lparam),
    }
    LRESULT(0)
}
