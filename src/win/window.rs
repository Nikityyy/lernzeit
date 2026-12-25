//! The app's window: it turns window messages into [`Input`], runs a frame when one
//! is due and paints it with Direct2D when its content can have changed.
//!
//! `App::logic` also runs while the window is hidden or minimized, and restoring the
//! window steals the foreground from the tray.

use super::gfx::Gfx;
use crate::ui::geom::{v2, Rect, V2};
use crate::ui::kit::{self, Input, Key, State, Ui};
use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmSetWindowAttribute, DWMWA_CLOAK, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// What the window runs.
pub trait App {
    /// Runs every frame, also while the window is hidden or minimized.
    fn logic(&mut self);
    /// Lays out and draws the window's contents in `screen`.
    fn ui(&mut self, ui: &mut Ui, screen: Rect);
    /// The user closed the window. Returns whether to quit; otherwise it hides.
    fn close_requested(&mut self) -> bool;
    /// The PC is going to sleep.
    fn suspend(&mut self);
    /// Runs once before the process quits, including at Windows shutdown.
    fn exit(&mut self);
}

pub struct Options {
    pub title: &'static str,
    /// The client area, in points.
    pub size: V2,
    pub min_size: V2,
    /// The outer top-left corner, in points. Windows picks one when `None`.
    pub position: Option<V2>,
    pub visible: bool,
    pub maximized: bool,
    /// Takes the foreground when it opens, even if Windows would not give it.
    pub in_front: bool,
}

/// What other parts of the app, also on other threads, ask of the window.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Command {
    /// Show, restore and bring to the front.
    Show,
    Minimize,
    /// Quit the app.
    Close,
}

/// Asks the window for a frame or a [`Command`], from any thread.
#[derive(Clone)]
pub struct Waker {
    window: isize,
    due: Arc<Mutex<Due>>,
    commands: Arc<Mutex<Vec<Command>>>,
}

/// When the next frame runs, and from when a frame should also redraw the window.
#[derive(Default)]
struct Due {
    frame: Option<Instant>,
    paint: Option<Instant>,
}

impl Due {
    fn now() -> Self {
        let now = Instant::now();
        Self { frame: Some(now), paint: Some(now) }
    }
}

impl Waker {
    pub fn repaint(&self) {
        self.repaint_after(Duration::ZERO);
    }

    /// Asks for a frame that redraws the window, after `delay`.
    pub fn repaint_after(&self, delay: Duration) {
        self.wake_after(delay, true);
    }

    /// Asks for a frame that only runs `App::logic`, after `delay`. Drawing the window
    /// costs far more, so this is for checks that seldom change what it shows.
    pub fn tick_after(&self, delay: Duration) {
        self.wake_after(delay, false);
    }

    fn wake_after(&self, delay: Duration, paint: bool) {
        let at = Instant::now() + delay;
        let mut due = self.due.lock().unwrap();
        if paint && due.paint.is_none_or(|p| at < p) {
            due.paint = Some(at);
        }
        if due.frame.is_none_or(|f| at < f) {
            due.frame = Some(at);
            drop(due);
            self.post();
        }
    }

    pub fn command(&self, command: Command) {
        self.commands.lock().unwrap().push(command);
        self.repaint();
    }

    fn post(&self) {
        post_wake(HWND(self.window as _));
    }
}

/// Wakes the message loop to run a frame.
const WM_WAKE: u32 = WM_APP + 1;

fn post_wake(window: HWND) {
    unsafe { let _ = PostMessageW(Some(window), WM_WAKE, WPARAM(0), LPARAM(0)); }
}
const FRAME_TIMER: usize = 1;
const TRIM_TIMER: usize = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

struct Shell {
    window: Cell<HWND>,
    waker: RefCell<Option<Waker>>,
    app: RefCell<Option<Box<dyn App>>>,
    input: RefCell<Input>,
    state: RefCell<State>,
    gfx: RefCell<Gfx>,
    start: Instant,
    due: Arc<Mutex<Due>>,
    commands: Arc<Mutex<Vec<Command>>>,
    in_frame: Cell<bool>,
    min_size: V2,
    hand_cursor: Cell<bool>,
    tracking_mouse: Cell<bool>,
    quitting: Cell<bool>,
}

/// Opens the window and runs until it closes. `make_app` builds the app once the
/// window exists; `ready` runs once its first frame is up.
pub fn run(options: Options, make_app: impl FnOnce(&Waker) -> Box<dyn App>, ready: impl FnOnce()) {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let Some(gfx) = Gfx::new() else { return };
    let shell = Box::new(Shell {
        window: Cell::new(HWND::default()),
        waker: RefCell::new(None),
        app: RefCell::new(None),
        input: RefCell::new(Input::default()),
        state: RefCell::new(State::default()),
        gfx: RefCell::new(gfx),
        start: Instant::now(),
        due: Arc::new(Mutex::new(Due::now())),
        commands: Arc::default(),
        in_frame: Cell::new(false),
        min_size: options.min_size,
        hand_cursor: Cell::new(false),
        tracking_mouse: Cell::new(false),
        quitting: Cell::new(false),
    });
    let Some(window) = create_window(&options, &shell) else { return };
    shell.window.set(window);
    set_dark_title_bar(window);
    let waker = Waker { window: window.0 as isize, due: shell.due.clone(), commands: shell.commands.clone() };
    *shell.waker.borrow_mut() = Some(waker.clone());
    *shell.app.borrow_mut() = Some(make_app(&waker));

    shell.frame();
    if options.visible {
        // Keep the window off the screen until its first frame is painted, so it
        // never flashes an empty frame.
        set_cloaked(window, true);
        unsafe { let _ = ShowWindow(window, if options.maximized { SW_SHOWMAXIMIZED } else { SW_SHOW }); }
        *shell.due.lock().unwrap() = Due::now();
        shell.frame();
        unsafe { let _ = DwmFlush(); }
        set_cloaked(window, false);
        if options.in_front && unsafe { GetForegroundWindow() } != window {
            unsafe { force_foreground(window) };
        }
        // Give back what starting up touched once the window has settled.
        unsafe { SetTimer(Some(window), TRIM_TIMER, 5000, None) };
    } else {
        // Starting in the tray: give back what starting up touched.
        trim_memory();
    }
    ready();
    shell.schedule();

    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    shell.exit();
}

fn create_window(options: &Options, shell: &Shell) -> Option<HWND> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // What Windows shows before the first frame: the page background.
            hbrBackground: CreateSolidBrush(COLORREF(0)),
            lpszClassName: w!("Lernzeit"),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let style = WS_OVERLAPPEDWINDOW | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
        let ex_style = WS_EX_WINDOWEDGE;
        // Size and place the window for the display it opens on.
        let system_dpi = GetDpiForSystem();
        let (x, y) = match options.position {
            Some(p) => (scaled(p.x, system_dpi), scaled(p.y, system_dpi)),
            None => (CW_USEDEFAULT, CW_USEDEFAULT),
        };
        let title: Vec<u16> = options.title.encode_utf16().chain([0]).collect();
        let window = CreateWindowExW(
            ex_style, w!("Lernzeit"), PCWSTR(title.as_ptr()), style,
            x, y, CW_USEDEFAULT, CW_USEDEFAULT,
            None, None, Some(instance), Some(shell as *const Shell as *const _),
        ).ok()?;
        let dpi = GetDpiForWindow(window).max(96);
        let outer = outer_size(options.size, dpi, style, ex_style);
        let _ = SetWindowPos(window, None, 0, 0, outer.0, outer.1, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            if let Some(icon) = super::icon::hicon(GetSystemMetrics(metric).max(16) as u32) {
                SendMessageW(window, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }
        Some(window)
    }
}

fn scaled(points: f32, dpi: u32) -> i32 {
    (points * dpi as f32 / 96.0).round() as i32
}

/// The outer size of a window whose client area is `size` points.
fn outer_size(size: V2, dpi: u32, style: WINDOW_STYLE, ex_style: WINDOW_EX_STYLE) -> (i32, i32) {
    let mut rect = RECT { left: 0, top: 0, right: scaled(size.x, dpi), bottom: scaled(size.y, dpi) };
    unsafe { let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi); }
    (rect.right - rect.left, rect.bottom - rect.top)
}

impl Shell {
    fn window(&self) -> HWND {
        self.window.get()
    }

    fn pixels_per_point(&self) -> f32 {
        unsafe { GetDpiForWindow(self.window()).max(96) as f32 / 96.0 }
    }

    fn client_size(&self) -> (i32, i32) {
        let mut rect = RECT::default();
        unsafe { let _ = GetClientRect(self.window(), &mut rect); }
        ((rect.right - rect.left).max(0), (rect.bottom - rect.top).max(0))
    }

    fn time(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn request_frame(&self) {
        *self.due.lock().unwrap() = Due::now();
        post_wake(self.window());
    }

    /// Changes the input and asks for a frame to show it.
    fn input(&self, change: impl FnOnce(&mut Input)) {
        change(&mut self.input.borrow_mut());
        self.request_frame();
    }

    /// Runs `App::logic`, and `App::ui` and painting when the window can be seen and
    /// a redraw is due.
    fn frame(&self) {
        if self.in_frame.replace(true) {
            return;
        }
        let window = self.window();
        let shown = unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() };
        let paint = {
            let now = Instant::now();
            let mut due = self.due.lock().unwrap();
            let paint = shown && due.paint.is_some_and(|at| at <= now);
            if paint {
                due.paint = None;
            }
            // A later redraw keeps its frame. One that came due while hidden waits for
            // the window to show, which asks for a frame anyway.
            due.frame = due.paint.filter(|&at| at > now);
            paint
        };
        let Some(waker) = self.waker.borrow().clone() else {
            self.in_frame.set(false);
            return;
        };
        // The app is borrowed only while it runs: the commands below send window
        // messages that can start another frame.
        let Ok(mut guard) = self.app.try_borrow_mut() else {
            self.in_frame.set(false);
            return;
        };
        let Some(app) = guard.as_mut() else {
            drop(guard);
            self.in_frame.set(false);
            return;
        };
        app.logic();
        if paint {
            let ppp = self.pixels_per_point();
            let (width, height) = self.client_size();
            let screen = Rect::from_min_size(V2::default(), v2(width as f32, height as f32) * (1.0 / ppp));
            let mut input = self.input.borrow_mut();
            input.time = self.time();
            let mut gfx = self.gfx.borrow_mut();
            // Text is measured for this display before the layout runs.
            if gfx.begin(width, height, ppp) {
                let mut state = self.state.borrow_mut();
                let settled;
                let (shapes, hand, repaint) = {
                    let mut ui = Ui::new(&gfx, &input, &mut state, screen);
                    app.ui(&mut ui, screen);
                    if ui.discard {
                        // The layout measured itself: lay it out again with the new sizes,
                        // without handling the same click or key twice.
                        settled = input.settled();
                        ui.input = &settled;
                        ui.shapes.clear();
                        ui.discard = false;
                        ui.hand_cursor = false;
                        app.ui(&mut ui, screen);
                    }
                    ui.finish();
                    (std::mem::take(&mut ui.shapes), ui.hand_cursor, ui.repaint_after)
                };
                kit::paint(&mut gfx, &shapes);
                gfx.end(window);
                self.set_cursor(hand);
                if let Some(seconds) = repaint {
                    waker.repaint_after(Duration::from_secs_f64(seconds.max(0.0)));
                }
                if input.acted() {
                    waker.repaint();
                }
            }
            input.next_frame();
        }
        drop(guard);
        self.in_frame.set(false);
        let commands = std::mem::take(&mut *self.commands.lock().unwrap());
        for command in commands {
            self.command(command);
        }
    }

    /// Sets a timer for the next frame, paced to the display while animating.
    fn schedule(&self) {
        let Some(at) = self.due.lock().unwrap().frame else {
            unsafe { let _ = KillTimer(Some(self.window()), FRAME_TIMER); }
            return;
        };
        let wait = at.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            post_wake(self.window());
        } else {
            let ms = wait.as_millis().clamp(1, u32::MAX as u128) as u32;
            unsafe { SetTimer(Some(self.window()), FRAME_TIMER, ms, None); }
        }
    }

    /// Runs the frame if it is due.
    fn wake(&self) {
        let due = self.due.lock().unwrap().frame.is_some_and(|at| at <= Instant::now());
        if due && !self.quitting.get() {
            let shown = unsafe { IsWindowVisible(self.window()).as_bool() };
            self.frame();
            // Back-to-back frames (animations) wait for the display, like a vsynced swap.
            let again = self.due.lock().unwrap().frame.is_some_and(|at| at <= Instant::now());
            if again {
                if shown {
                    unsafe { let _ = DwmFlush(); }
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        if !self.quitting.get() {
            self.schedule();
        }
    }

    fn set_cursor(&self, hand: bool) {
        if self.hand_cursor.replace(hand) != hand {
            let mut point = POINT::default();
            unsafe {
                if GetCursorPos(&mut point).is_ok() && WindowFromPoint(point) == self.window() {
                    SetCursor(Some(cursor(hand)));
                }
            }
        }
    }

    fn command(&self, command: Command) {
        let window = self.window();
        unsafe {
            match command {
                Command::Show => {
                    if !IsWindowVisible(window).as_bool() {
                        // Show a finished frame, not an empty window.
                        set_cloaked(window, true);
                        let _ = ShowWindow(window, SW_SHOW);
                        *self.due.lock().unwrap() = Due::now();
                        self.frame();
                        let _ = DwmFlush();
                        set_cloaked(window, false);
                    }
                    if IsIconic(window).as_bool() {
                        let _ = ShowWindow(window, SW_RESTORE);
                    }
                    if GetForegroundWindow() != window {
                        force_foreground(window);
                    }
                }
                Command::Minimize => {
                    let _ = ShowWindow(window, SW_MINIMIZE);
                }
                Command::Close => self.quit(),
            }
        }
        self.request_frame();
    }

    /// The window went out of sight: free the drawing resources and memory until it
    /// shows again.
    fn hidden(&self) {
        if let Ok(mut gfx) = self.gfx.try_borrow_mut() {
            gfx.release();
            trim_memory();
        }
    }

    fn quit(&self) {
        if !self.quitting.replace(true) {
            unsafe { let _ = DestroyWindow(self.window()); }
        }
    }

    fn exit(&self) {
        if let Some(mut app) = self.app.borrow_mut().take() {
            app.exit();
        }
    }

    fn point(&self, lparam: LPARAM) -> V2 {
        let x = (lparam.0 & 0xFFFF) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        v2(x, y) * (1.0 / self.pixels_per_point())
    }

    fn primary_button(&self, pressed: bool, lparam: LPARAM) {
        unsafe {
            if pressed {
                SetCapture(self.window());
            } else {
                let _ = ReleaseCapture();
            }
        }
        let pos = self.point(lparam);
        let time = self.time();
        self.input(|input| {
            input.pointer = Some(pos);
            input.down = pressed;
            if pressed {
                input.pressed = true;
                input.press_pos = Some(pos);
            } else {
                input.released = true;
                input.release_pos = Some(pos);
            }
            input.moved_at = time;
        });
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
        return DefWindowProcW(window, message, wparam, lparam);
    }
    let Some(shell) = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const Shell).as_ref() else {
        return DefWindowProcW(window, message, wparam, lparam);
    };
    match message {
        WM_WAKE => shell.wake(),
        WM_TIMER if wparam.0 == FRAME_TIMER => {
            let _ = KillTimer(Some(window), FRAME_TIMER);
            shell.wake();
        }
        WM_TIMER if wparam.0 == TRIM_TIMER => {
            let _ = KillTimer(Some(window), TRIM_TIMER);
            trim_memory();
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint);
            let current = shell.gfx.try_borrow().is_ok_and(|gfx| gfx.frame_size() == shell.client_size());
            if current {
                shell.gfx.borrow().present(dc);
            }
            let _ = EndPaint(window, &paint);
            if !current {
                shell.request_frame();
            }
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SHOWWINDOW if wparam.0 == 0 => shell.hidden(),
        WM_SIZE if wparam.0 as u32 == SIZE_MINIMIZED => shell.hidden(),
        WM_SIZE => {
            // Paint right away, also inside the modal loop while the user drags the border.
            if shell.window() == window {
                *shell.due.lock().unwrap() = Due::now();
                shell.frame();
            }
        }
        WM_GETMINMAXINFO => {
            let info = &mut *(lparam.0 as *mut MINMAXINFO);
            let style = WINDOW_STYLE(GetWindowLongPtrW(window, GWL_STYLE) as u32);
            let ex_style = WINDOW_EX_STYLE(GetWindowLongPtrW(window, GWL_EXSTYLE) as u32);
            let (w, h) = outer_size(shell.min_size, GetDpiForWindow(window).max(96), style, ex_style);
            info.ptMinTrackSize = POINT { x: w, y: h };
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let rect = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(window, None, rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE);
            shell.request_frame();
            return LRESULT(0);
        }
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            SetCursor(Some(cursor(shell.hand_cursor.get())));
            return LRESULT(1);
        }
        WM_MOUSEMOVE => {
            if !shell.tracking_mouse.replace(true) {
                let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: window, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut track);
            }
            let (pos, time) = (shell.point(lparam), shell.time());
            shell.input(|input| {
                input.pointer = Some(pos);
                input.moved_at = time;
            });
        }
        WM_MOUSELEAVE => {
            shell.tracking_mouse.set(false);
            shell.input(|input| input.pointer = None);
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => shell.primary_button(true, lparam),
        WM_LBUTTONUP => shell.primary_button(false, lparam),
        WM_CAPTURECHANGED => shell.input(|input| input.down = false),
        WM_MOUSEWHEEL => {
            let lines = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / WHEEL_DELTA as f32;
            // The wheel scrolls what is under the pointer, given in screen coordinates.
            let mut point = POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
            let _ = ScreenToClient(window, &mut point);
            let pos = v2(point.x as f32, point.y as f32) * (1.0 / shell.pixels_per_point());
            shell.input(|input| {
                input.wheel += lines;
                input.pointer = Some(pos);
            });
        }
        // Space once per press, not again while it is held.
        WM_KEYDOWN if VIRTUAL_KEY(wparam.0 as u16) == VK_SPACE && lparam.0 & (1 << 30) == 0 => {
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            shell.input(|input| {
                input.space = true;
                input.shift = shift;
            });
        }
        WM_KEYDOWN => {
            let key = match VIRTUAL_KEY(wparam.0 as u16) {
                VK_LEFT => Some(Key::Left),
                VK_RIGHT => Some(Key::Right),
                VK_UP => Some(Key::Up),
                VK_DOWN => Some(Key::Down),
                VK_RETURN => Some(Key::Enter),
                VK_ESCAPE => Some(Key::Escape),
                VK_TAB => Some(Key::Tab),
                VIRTUAL_KEY(code @ 0x30..=0x39) => Some(Key::Digit(u32::from(code) - 0x30)),
                VIRTUAL_KEY(code @ 0x60..=0x69) => Some(Key::Digit(u32::from(code) - 0x60)),
                _ => None,
            };
            if let Some(key) = key {
                shell.input(|input| input.keys.push(key));
            }
        }
        WM_CLOSE => {
            let quit = shell.app.try_borrow_mut().ok().and_then(|mut app| app.as_mut().map(|app| app.close_requested())).unwrap_or(false);
            if quit {
                shell.quit();
            } else {
                let _ = ShowWindow(window, SW_HIDE);
            }
            return LRESULT(0);
        }
        WM_TIMECHANGE => {
            crate::stats::time_zone_changed();
            shell.request_frame();
        }
        WM_POWERBROADCAST if wparam.0 as u32 == PBT_APMSUSPEND => {
            if let Some(app) = shell.app.try_borrow_mut().ok().as_mut().and_then(|app| app.as_mut()) {
                app.suspend();
            }
        }
        // Windows is shutting down: this is the last chance to save the session.
        WM_ENDSESSION if wparam.0 != 0 => shell.exit(),
        WM_DESTROY => PostQuitMessage(0),
        _ => {}
    }
    DefWindowProcW(window, message, wparam, lparam)
}

fn cursor(hand: bool) -> HCURSOR {
    unsafe { LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).unwrap_or_default() }
}

/// Lets Windows take back the memory pages not in use. Those needed again come back
/// on their own, so this only lowers what the app holds while idle.
fn trim_memory() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe { let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX); }
}

/// Whether the window the user is working in is a Lernzeit window, of any process.
pub fn lernzeit_in_front() -> bool {
    let mut class = [0u16; 16];
    let len = unsafe { GetClassNameW(GetForegroundWindow(), &mut class) } as usize;
    String::from_utf16_lossy(&class[..len]) == "Lernzeit"
}

/// Hides a window from the screen without hiding it from Windows, so it can paint
/// its first frame unseen.
pub fn set_cloaked(window: HWND, cloaked: bool) {
    set_dwm_flag(window, DWMWA_CLOAK, cloaked);
}

/// The app is always dark, its title bar too.
fn set_dark_title_bar(window: HWND) {
    set_dwm_flag(window, DWMWA_USE_IMMERSIVE_DARK_MODE, true);
}

fn set_dwm_flag(window: HWND, attribute: DWMWINDOWATTRIBUTE, on: bool) {
    let value = BOOL::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(window, attribute, (&value as *const BOOL).cast(), std::mem::size_of::<BOOL>() as u32);
    }
}

/// Windows only lets the foreground app hand the foreground on. A tap of Alt counts
/// as input to this app, which lifts that lock (the same trick winit uses).
unsafe fn force_foreground(window: HWND) {
    let scan = MapVirtualKeyW(VK_MENU.0 as u32, MAPVK_VK_TO_VSC) as u16;
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_LMENU, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    };
    let inputs = [key(KEYEVENTF_EXTENDEDKEY), key(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)];
    SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    let _ = SetForegroundWindow(window);
}
