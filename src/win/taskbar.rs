//! A small, movable clock in the free space on the primary Windows taskbar.

use crate::core::Run;
use crate::stats::clock;
use crate::store::Ms;
use super::window::Waker;
use std::cell::Cell;
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct TaskbarTimer {
    window: HWND,
    parent: HWND,
    instance: HINSTANCE,
    drag: Box<Drag>,
    surface: Option<Surface>,
    update_at: Option<std::time::Instant>,
}

struct Drag {
    start: Cell<Option<(i32, i32)>>,
    offset: Cell<i32>,
    max_offset: Cell<i32>,
    dpi: Cell<i32>,
    /// Where the window sits at offset 0, in the taskbar's client coordinates.
    origin: Cell<(i32, i32)>,
    changed: Cell<bool>,
    waker: Waker,
}

#[derive(PartialEq)]
struct Surface {
    size: (i32, i32),
    dpi: i32,
    text: String,
    shade: u8,
    pause: u8,
}

impl TaskbarTimer {
    pub fn new(waker: Waker) -> Self {
        let instance = unsafe { GetModuleHandleW(None).map(HINSTANCE::from).unwrap_or_default() };
        unsafe {
            let registered = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                lpszClassName: w!("LernzeitTaskbarTimer"),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hInstance: instance,
                ..Default::default()
            });
            if registered == 0 {
                eprintln!("taskbar: {}", windows::core::Error::from_thread());
            }
        }
        Self {
            window: HWND::default(),
            parent: HWND::default(),
            instance,
            drag: Box::new(Drag {
                start: Cell::new(None),
                offset: Cell::new(0),
                max_offset: Cell::new(0),
                dpi: Cell::new(96),
                origin: Cell::new((0, 0)),
                changed: Cell::new(false),
                waker,
            }),
            surface: None,
            update_at: None,
        }
    }

    pub fn moved_offset(&self) -> Option<i32> {
        self.drag.changed.replace(false).then(|| self.drag.offset.get())
    }

    pub fn update(&mut self, enabled: bool, offset: i32, run: Run, elapsed: Ms, now: Ms) {
        if !enabled {
            self.close();
            return;
        }
        let moving = self.drag.start.get().is_some();
        self.drag.waker.tick_after(std::time::Duration::from_millis(500));
        let instant = std::time::Instant::now();
        if !moving && self.update_at.is_some_and(|last| instant.duration_since(last).as_millis() < 100) {
            return;
        }
        self.update_at = Some(instant);

        let Some((parent, dpi, area)) = free_space() else {
            self.close();
            return;
        };
        let scale = |units| (units * dpi + 48) / 96;
        let height = scale(26).min(area.bottom - area.top);
        let text = clock(elapsed);
        let width = scale(24 + text.len() as i32 * 8).max(scale(66));
        if area.right - area.left < width {
            self.close();
            return;
        }

        let max_offset = (area.right - area.left - width) * 96 / dpi;
        let offset = if moving { self.drag.offset.get() } else { offset };
        let offset = offset.clamp(0, max_offset);
        self.drag.offset.set(offset);
        self.drag.max_offset.set(max_offset);
        self.drag.dpi.set(dpi);
        self.drag.origin.set((area.right - width, (area.top + area.bottom - height) / 2));
        let x = area.right - width - scale(offset);
        let y = (area.top + area.bottom - height) / 2;
        let pause = if matches!(run, Run::Paused { .. }) {
            if now.div_euclid(1500) % 2 == 0 { 180 } else { 92 }
        } else {
            0
        };
        let surface = Surface { size: (width, height), dpi, text, shade: taskbar_text_shade(), pause };

        unsafe {
            if parent != self.parent || !IsWindow(Some(self.window)).as_bool() {
                self.close();
                let window = match CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_NOACTIVATE,
                    w!("LernzeitTaskbarTimer"),
                    w!("Lernzeit-Timer"),
                    WS_CHILD,
                    x, y, width, height,
                    Some(parent), None, Some(self.instance), None,
                ) {
                    Ok(window) => window,
                    Err(error) => {
                        eprintln!("taskbar create: {error}");
                        return;
                    }
                };
                self.window = window;
                self.parent = parent;
                SetWindowLongPtrW(window, GWLP_USERDATA, (&*self.drag as *const Drag) as isize);
            }

            if self.surface.as_ref() != Some(&surface) {
                if !paint(self.window, &surface) {
                    self.close();
                    return;
                }
                self.surface = Some(surface);
            }
            let _ = SetWindowPos(self.window, Some(HWND_TOP), x, y, 0, 0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW);
        }
    }

    pub fn close(&mut self) {
        if !self.window.is_invalid() {
            unsafe { let _ = DestroyWindow(self.window); }
            self.window = HWND::default();
            self.surface = None;
            self.drag.start.set(None);
        }
    }
}

impl Drop for TaskbarTimer {
    fn drop(&mut self) {
        self.close();
    }
}

/// The timer that follows the pointer while dragging.
const DRAG_TIMER: usize = 1;

impl Drag {
    /// Follows the pointer right here rather than in the app's frames, which come
    /// slowly while the window is hidden.
    unsafe fn step(&self, window: HWND) {
        let Some((x, offset)) = self.start.get() else { return };
        // The taskbar owns the foreground while dragging, so this child cannot
        // capture the pointer after it leaves the text.
        // It reports the physical button, which is the right one for left-handed mice.
        let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON };
        if GetAsyncKeyState(button.0.into()) >= 0 {
            let _ = KillTimer(Some(window), DRAG_TIMER);
            self.start.set(None);
            self.changed.set(offset != self.offset.get());
            self.waker.tick_after(std::time::Duration::ZERO);
            return;
        }
        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor).is_ok() {
            let moved = (offset + (x - cursor.x) * 96 / self.dpi.get()).clamp(0, self.max_offset.get());
            if moved != self.offset.get() {
                self.offset.set(moved);
                let (left, top) = self.origin.get();
                let _ = SetWindowPos(window, Some(HWND_TOP), left - (moved * self.dpi.get() + 48) / 96, top, 0, 0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER);
            }
        }
    }
}

/// Coordinates relative to the primary taskbar's client area.
fn free_space() -> Option<(HWND, i32, RECT)> {
    unsafe {
        let bar = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
        let tray = FindWindowExW(Some(bar), None, w!("TrayNotifyWnd"), None).ok()?;
        let mut bounds = RECT::default();
        let mut notify = RECT::default();
        GetWindowRect(bar, &mut bounds).ok()?;
        GetWindowRect(tray, &mut notify).ok()?;
        if bounds.right - bounds.left <= bounds.bottom - bounds.top || !IsWindowVisible(bar).as_bool() {
            return None;
        }
        let dpi = (GetDpiForWindow(bar) as i32).max(96);
        let gap = 6 * dpi / 96;
        let mut left = bounds.left;
        let mut right = notify.left;
        // Explorer exposes the task buttons in the rebar. The battery app adds a
        // separate child alongside the notification area on this device.
        for class in [w!("Start"), w!("ReBarWindow32"), w!("TrayDummySearchControl")] {
            if let Ok(child) = FindWindowExW(Some(bar), None, class, None) {
                let mut rect = RECT::default();
                if GetWindowRect(child, &mut rect).is_ok() && rect.left < rect.right {
                    left = left.max(rect.right);
                }
            }
        }
        if let Ok(battery) = FindWindowExW(Some(bar), None, w!("WirelessBatteryWidget"), None) {
            let mut rect = RECT::default();
            if IsWindowVisible(battery).as_bool() && GetWindowRect(battery, &mut rect).is_ok() && rect.left < rect.right {
                if rect.left > left {
                    right = right.min(rect.left);
                } else {
                    left = left.max(rect.right);
                }
            }
        }
        let area = RECT {
            left: left - bounds.left + gap,
            right: right - bounds.left - gap,
            top: 0,
            bottom: bounds.bottom - bounds.top,
        };
        Some((bar, dpi, area))
    }
}

fn taskbar_text_shade() -> u8 {
    let mut light = 0u32;
    let mut size = 4;
    let result = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"), RRF_RT_REG_DWORD, None,
            Some((&mut light as *mut u32).cast()), Some(&mut size))
    };
    if result.is_ok() && light != 0 { 0 } else { 255 }
}

unsafe fn taskbar_font(dc: HDC, dpi: i32) -> HFONT {
    let make = |size: i32, face| CreateFontW(
        -((size * dpi + 48) / 96), 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
        DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, face,
    );
    let family = "Segoe UI Variable Text";
    let font = make(13, w!("Segoe UI Variable Text"));
    let previous = SelectObject(dc, font.into());
    let mut name = [0; 32];
    let length = GetTextFaceW(dc, Some(&mut name));
    SelectObject(dc, previous);
    if length > 0 && String::from_utf16_lossy(&name).trim_end_matches('\0').eq_ignore_ascii_case(family) {
        return font;
    }
    let _ = DeleteObject(font.into());
    make(13, w!("Segoe UI"))
}

/// Render grayscale GDI text into a premultiplied-alpha bitmap so the taskbar
/// remains visible underneath it, including with Windows transparency enabled.
unsafe fn paint(window: HWND, surface: &Surface) -> bool {
    let (width, height) = surface.size;
    let scale = |units| (units * surface.dpi + 48) / 96;
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return false;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
        let _ = DeleteDC(dc);
        return false;
    };
    let old_bitmap = SelectObject(dc, bitmap.into());
    std::ptr::write_bytes(bits.cast::<u32>(), 0, (width * height) as usize);
    let font = taskbar_font(dc, surface.dpi);
    let old_font = SelectObject(dc, font.into());
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(0xFFFFFF));
    let text: Vec<u16> = surface.text.encode_utf16().collect();
    let mut extent = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &text, &mut extent);
    let text_x = (width + scale(10) - extent.cx) / 2;
    let _ = TextOutW(dc, text_x, 0, &text);
    let _ = GdiFlush();

    let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);
    // Center the visible glyphs, rather than the font's line box, on the taskbar.
    let ink = |pixel: &u32| pixel & 255 != 0;
    if let (Some(first), Some(last)) = (pixels.iter().position(ink), pixels.iter().rposition(ink)) {
        let stride = width as usize;
        let top = first / stride;
        let bottom = last / stride + 1;
        let centered = (height as usize - (bottom - top)) / 2 * stride;
        let end = centered + (bottom - top) * stride;
        pixels.copy_within(top * stride..bottom * stride, centered);
        pixels[..centered].fill(0);
        pixels[end..].fill(0);
    }
    let grab_from = if surface.pause > 0 { text_x - scale(13) } else { text_x } - scale(2);
    let grab = grab_from..text_x + extent.cx + scale(2);
    for (i, pixel) in pixels.iter_mut().enumerate() {
        let x = i as i32 % width;
        let y = i as i32 / width;
        let from_text = text_x - x;
        let bar = (scale(7)..scale(9)).contains(&from_text)
            || (scale(11)..scale(13)).contains(&from_text);
        let alpha = if bar && ((height - scale(8)) / 2..(height + scale(8)) / 2).contains(&y) {
            surface.pause as u32
        } else {
            *pixel & 255
        };
        // Windows passes clicks through fully transparent pixels of a layered window, so
        // the timer could be grabbed only on the strokes of its digits. Alpha 1 is
        // invisible but makes the whole time grabbable, not the empty space beside it.
        let alpha = if grab.contains(&x) { alpha.max(1) } else { alpha };
        let shade = u32::from(surface.shade) * alpha / 255;
        *pixel = (alpha << 24) | (shade * 0x010101);
    }
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
    let updated = UpdateLayeredWindow(window, None, None, Some(&SIZE { cx: width, cy: height }), Some(dc),
        Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
    SelectObject(dc, old_font);
    SelectObject(dc, old_bitmap);
    let _ = DeleteObject(font.into());
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(dc);
    if let Err(error) = updated {
        eprintln!("taskbar draw: {error}");
        return false;
    }
    true
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let drag = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const Drag).as_ref();
    if let Some(drag) = drag {
        let mut cursor = POINT::default();
        match message {
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONDOWN if GetCursorPos(&mut cursor).is_ok() => {
                drag.start.set(Some((cursor.x, drag.offset.get())));
                SetTimer(Some(window), DRAG_TIMER, USER_TIMER_MINIMUM, None);
                return LRESULT(0);
            }
            WM_MOUSEMOVE | WM_TIMER => {
                drag.step(window);
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(window, message, wparam, lparam)
}
