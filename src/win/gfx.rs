//! Drawing with Direct2D and text with DirectWrite. Both ship with Windows, so the
//! app carries no renderer or fonts of its own. Everything renders on the CPU into a
//! bitmap the window copies to the screen: there is no GPU context to hold memory.
//!
//! Coordinates are in points; `begin` scales them to the display's pixels.

use crate::ui::geom::{v2, Color, Rect, V2};
use std::cell::RefCell;
use std::collections::HashMap;
use windows::core::{w, Interface};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Weight {
    Light,
    Regular,
    Semibold,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Font {
    pub size: f32,
    pub weight: Weight,
}

/// A decoded image: premultiplied BGRA rows.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Segoe UI's line metrics in font units of 2048 per em, the same for all its weights.
const ASCENT: f32 = 2210.0 / 2048.0;
const DESCENT: f32 = 514.0 / 2048.0;

type TextKey = (String, u32, Weight);

pub struct Gfx {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: Option<ID2D1DCRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    formats: RefCell<HashMap<(u32, Weight), IDWriteTextFormat>>,
    /// Layouts of the text drawn in this and the last frame.
    texts: RefCell<HashMap<TextKey, (IDWriteTextLayout, bool)>>,
    bitmaps: HashMap<u64, ID2D1Bitmap>,
    /// The frame, kept for repainting the window without drawing it again.
    dc: HDC,
    dib: HBITMAP,
    size: (i32, i32),
    ppp: f32,
    text_params: Option<IDWriteRenderingParams>,
}

impl Gfx {
    pub fn new() -> Option<Self> {
        unsafe {
            let d2d = D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
            let dwrite = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok()?;
            let text_params = rendering_params(&dwrite);
            Some(Self {
                d2d,
                dwrite,
                target: None,
                brush: None,
                formats: RefCell::default(),
                texts: RefCell::default(),
                bitmaps: HashMap::new(),
                dc: CreateCompatibleDC(None),
                dib: HBITMAP::default(),
                size: (0, 0),
                ppp: 1.0,
                text_params,
            })
        }
    }

    /// Rounds a coordinate to the nearest pixel edge.
    pub fn snap(&self, x: f32) -> f32 {
        (x * self.ppp).round() / self.ppp
    }

    pub fn snap_rect(&self, r: Rect) -> Rect {
        Rect::from_min_max(v2(self.snap(r.min.x), self.snap(r.min.y)), v2(self.snap(r.max.x), self.snap(r.max.y)))
    }

    /// The height of a line of text, rounded to whole pixels like the layout around it.
    pub fn row_height(&self, size: f32) -> f32 {
        let ui = |x: f32| (x * 32.0).round() / 32.0;
        self.snap(ui(size * ASCENT) + ui(size * DESCENT))
    }

    /// Starts a frame of `width` x `height` pixels. Returns false when there is nothing
    /// to draw on.
    pub fn begin(&mut self, width: i32, height: i32, ppp: f32) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        self.ppp = ppp;
        unsafe {
            if self.size != (width, height) {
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
                let Ok(dib) = CreateDIBSection(Some(self.dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else { return false };
                SelectObject(self.dc, dib.into());
                if !self.dib.is_invalid() {
                    let _ = DeleteObject(self.dib.into());
                }
                self.dib = dib;
                self.size = (width, height);
            }
            if self.target.is_none() && !self.create_target() {
                return false;
            }
            let Some(target) = &self.target else { return false };
            let rect = RECT { left: 0, top: 0, right: width, bottom: height };
            if target.BindDC(self.dc, &rect).is_err() {
                return false;
            }
            target.BeginDraw();
            target.SetTransform(&Matrix3x2 { M11: ppp, M12: 0.0, M21: 0.0, M22: ppp, M31: 0.0, M32: 0.0 });
            // Black, like the page drawn over it and the window before the first frame.
            target.Clear(Some(&color_f(Color::rgb(0, 0, 0))));
        }
        true
    }

    fn create_target(&mut self) -> bool {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        unsafe {
            let Ok(target) = self.d2d.CreateDCRenderTarget(&props) else { return false };
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            if let Some(params) = &self.text_params {
                target.SetTextRenderingParams(params);
            }
            self.brush = target.CreateSolidColorBrush(&color_f(Color::WHITE), None).ok();
            self.target = Some(target);
            self.bitmaps.clear();
        }
        self.brush.is_some()
    }

    /// Finishes the frame and copies it to `window`.
    pub fn end(&mut self, window: HWND) {
        if let Some(target) = &self.target {
            if unsafe { target.EndDraw(None, None) }.is_err() {
                // The target is lost: make a new one next frame.
                self.target = None;
            }
        }
        self.texts.borrow_mut().retain(|_, (_, used)| std::mem::take(used));
        unsafe {
            let dc = GetDC(Some(window));
            self.present(dc);
            ReleaseDC(Some(window), dc);
        }
    }

    /// Copies the last frame to `dc`.
    pub fn present(&self, dc: HDC) {
        unsafe {
            let _ = BitBlt(dc, 0, 0, self.size.0, self.size.1, Some(self.dc), 0, 0, SRCCOPY);
        }
    }

    /// Frees the frame and everything cached for drawing it, while the window is
    /// hidden. The next `begin` makes them again.
    pub fn release(&mut self) {
        self.target = None;
        self.brush = None;
        self.bitmaps.clear();
        self.texts.get_mut().clear();
        self.formats.get_mut().clear();
        unsafe {
            // The bitmap is selected into the DC, so the DC goes first.
            let _ = DeleteDC(self.dc);
            self.dc = CreateCompatibleDC(None);
            if !self.dib.is_invalid() {
                let _ = DeleteObject(self.dib.into());
            }
        }
        self.dib = HBITMAP::default();
        self.size = (0, 0);
    }

    pub fn frame_size(&self) -> (i32, i32) {
        self.size
    }

    fn brush(&self, color: Color) -> Option<&ID2D1SolidColorBrush> {
        let brush = self.brush.as_ref()?;
        unsafe { brush.SetColor(&color_f(color)) };
        Some(brush)
    }

    fn target(&self) -> Option<&ID2D1DCRenderTarget> {
        self.target.as_ref()
    }

    pub fn rect(&self, rect: Rect, radius: f32, color: Color) {
        self.rect_corners(rect, [radius; 4], color);
    }

    /// A rectangle with its corners rounded by `[top left, top right, bottom right, bottom left]`.
    pub fn rect_corners(&self, rect: Rect, radii: [f32; 4], color: Color) {
        let (Some(target), Some(brush)) = (self.target(), self.brush(color)) else { return };
        let rect = self.snap_rect(rect);
        let max = rect.width().min(rect.height()) / 2.0;
        let radii = radii.map(|r| r.min(max).max(0.0));
        unsafe {
            if radii.iter().all(|&r| r == radii[0]) {
                let r = radii[0];
                if r == 0.0 {
                    target.FillRectangle(&rect_f(rect), brush);
                } else {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect_f(rect), radiusX: r, radiusY: r }, brush);
                }
            } else if let Some(path) = self.rounded_path(rect, radii) {
                target.FillGeometry(&path, brush, None);
            }
        }
    }

    fn rounded_path(&self, rect: Rect, [tl, tr, br, bl]: [f32; 4]) -> Option<ID2D1PathGeometry> {
        let arc = |to: V2, r: f32| D2D1_ARC_SEGMENT {
            point: vec(to),
            size: D2D_SIZE_F { width: r, height: r },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: D2D1_ARC_SIZE_SMALL,
        };
        let Rect { min, max } = rect;
        self.path(|sink| unsafe {
            sink.BeginFigure(vec(v2(min.x + tl, min.y)), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(vec(v2(max.x - tr, min.y)));
            sink.AddArc(&arc(v2(max.x, min.y + tr), tr));
            sink.AddLine(vec(v2(max.x, max.y - br)));
            sink.AddArc(&arc(v2(max.x - br, max.y), br));
            sink.AddLine(vec(v2(min.x + bl, max.y)));
            sink.AddArc(&arc(v2(min.x, max.y - bl), bl));
            sink.AddLine(vec(v2(min.x, min.y + tl)));
            sink.AddArc(&arc(v2(min.x + tl, min.y), tl));
        })
    }

    /// A closed figure drawn by `build`, which begins it.
    fn path(&self, build: impl FnOnce(&ID2D1GeometrySink)) -> Option<ID2D1PathGeometry> {
        unsafe {
            let path = self.d2d.CreatePathGeometry().ok()?;
            let sink = path.Open().ok()?;
            build(&sink);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close().ok()?;
            Some(path)
        }
    }

    pub fn circle(&self, center: V2, radius: f32, color: Color) {
        let (Some(target), Some(brush)) = (self.target(), self.brush(color)) else { return };
        unsafe { target.FillEllipse(&D2D1_ELLIPSE { point: vec(center), radiusX: radius, radiusY: radius }, brush) };
    }

    pub fn circle_stroke(&self, center: V2, radius: f32, width: f32, color: Color) {
        let (Some(target), Some(brush)) = (self.target(), self.brush(color)) else { return };
        unsafe { target.DrawEllipse(&D2D1_ELLIPSE { point: vec(center), radiusX: radius, radiusY: radius }, brush, width, None) };
    }

    pub fn line(&self, a: V2, b: V2, width: f32, color: Color) {
        let (Some(target), Some(brush)) = (self.target(), self.brush(color)) else { return };
        unsafe { target.DrawLine(vec(a), vec(b), brush, width, None) };
    }

    /// A horizontal hairline, sharp on the pixel grid.
    pub fn hline(&self, x0: f32, x1: f32, y: f32, color: Color) {
        let px = 1.0 / self.ppp;
        let top = self.snap(y - 0.5);
        self.rect(Rect::from_min_max(v2(x0, top), v2(x1, top + px.max(1.0))), 0.0, color);
    }

    /// A filled polygon, outlined with `stroke` to round it out.
    pub fn polygon(&self, points: &[V2], stroke: f32, color: Color) {
        let (Some(target), Some(brush)) = (self.target(), self.brush(color)) else { return };
        let Some(path) = self.path(|sink| unsafe {
            sink.BeginFigure(vec(points[0]), D2D1_FIGURE_BEGIN_FILLED);
            for p in &points[1..] {
                sink.AddLine(vec(*p));
            }
        }) else {
            return;
        };
        unsafe {
            target.FillGeometry(&path, brush, None);
            target.DrawGeometry(&path, brush, stroke, None);
        }
    }

    /// An image filling `rect`, with rounded corners. `id` names it for reuse.
    pub fn image(&mut self, id: u64, image: &Image, rect: Rect, radius: f32) {
        let Some(target) = self.target.clone() else { return };
        let rect = self.snap_rect(rect);
        unsafe {
            let bitmap = match self.bitmaps.entry(id) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let props = D2D1_BITMAP_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                        dpiX: 96.0,
                        dpiY: 96.0,
                    };
                    let size = D2D_SIZE_U { width: image.width, height: image.height };
                    let Ok(bitmap) = target.CreateBitmap(size, Some(image.pixels.as_ptr().cast()), image.width * 4, &props) else { return };
                    entry.insert(bitmap)
                }
            };
            let props = D2D1_BITMAP_BRUSH_PROPERTIES {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            };
            let Ok(brush) = target.CreateBitmapBrush(&*bitmap, Some(&props), None) else { return };
            let (sx, sy) = (rect.width() / image.width as f32, rect.height() / image.height as f32);
            brush.SetTransform(&Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: rect.min.x, M32: rect.min.y });
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect_f(rect), radiusX: radius, radiusY: radius }, &brush);
        }
    }

    pub fn push_clip(&self, rect: Rect) {
        if let Some(target) = self.target() {
            unsafe { target.PushAxisAlignedClip(&rect_f(self.snap_rect(rect)), D2D1_ANTIALIAS_MODE_ALIASED) };
        }
    }

    pub fn pop_clip(&self) {
        if let Some(target) = self.target() {
            unsafe { target.PopAxisAlignedClip() };
        }
    }

    fn format(&self, size: f32, weight: Weight) -> Option<IDWriteTextFormat> {
        let key = (size.to_bits(), weight);
        if let Some(format) = self.formats.borrow().get(&key) {
            return Some(format.clone());
        }
        let weight_value = match weight {
            Weight::Light => DWRITE_FONT_WEIGHT_LIGHT,
            Weight::Regular => DWRITE_FONT_WEIGHT_NORMAL,
            Weight::Semibold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        };
        let format = unsafe {
            self.dwrite
                .CreateTextFormat(w!("Segoe UI"), None, weight_value, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("de-de"))
                .ok()?
        };
        unsafe {
            let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        self.formats.borrow_mut().insert(key, format.clone());
        Some(format)
    }

    fn layout(&self, text: &str, font: Font) -> Option<IDWriteTextLayout> {
        let key = (text.to_owned(), font.size.to_bits(), font.weight);
        if let Some((layout, used)) = self.texts.borrow_mut().get_mut(&key) {
            *used = true;
            return Some(layout.clone());
        }
        let format = self.format(font.size, font.weight)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe { self.dwrite.CreateTextLayout(&wide, &format, f32::MAX, f32::MAX).ok()? };
        self.texts.borrow_mut().insert(key, (layout.clone(), true));
        Some(layout)
    }

    /// The width of `text` and the height of its lines.
    pub fn measure(&self, text: &str, font: Font) -> V2 {
        let lines = text.split('\n').count().max(1) as f32;
        let width = self
            .layout(text, font)
            .and_then(|layout| unsafe {
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut metrics).ok()?;
                Some(metrics.widthIncludingTrailingWhitespace)
            })
            .unwrap_or(0.0);
        v2(width, self.row_height(font.size) * lines)
    }

    /// Draws `text` with the top left of its first line at `pos`, the baseline on a
    /// whole pixel.
    pub fn text(&self, pos: V2, text: &str, font: Font, color: Color) {
        let (Some(target), Some(brush)) = (self.target(), self.brush(color)) else { return };
        let Some(layout) = self.layout(text, font) else { return };
        let ascent = font.size * ASCENT;
        let origin = v2(self.snap(pos.x), self.snap(pos.y + ascent) - ascent);
        unsafe {
            if text.contains('\n') {
                // Lines as tall as the layout around them expects.
                let row = self.row_height(font.size);
                let _ = layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, row, ascent);
            }
            target.DrawTextLayout(vec(origin), &layout, brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
    }
}

impl Drop for Gfx {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            if !self.dib.is_invalid() {
                let _ = DeleteObject(self.dib.into());
            }
        }
    }
}

/// Light text on a dark background reads thinner, so it gets extra contrast. Measured
/// against the previous renderer: these values match its text best.
fn rendering_params(dwrite: &IDWriteFactory) -> Option<IDWriteRenderingParams> {
    let factory: IDWriteFactory1 = dwrite.cast().ok()?;
    let params = unsafe { factory.CreateCustomRenderingParams(2.2, 0.0, 3.0, 0.0, DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC).ok()? };
    params.cast().ok()
}

fn vec(p: V2) -> Vector2 {
    Vector2 { X: p.x, Y: p.y }
}

fn rect_f(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.min.x, top: r.min.y, right: r.max.x, bottom: r.max.y }
}

fn color_f(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c.r as f32 / 255.0, g: c.g as f32 / 255.0, b: c.b as f32 / 255.0, a: c.a as f32 / 255.0 }
}

