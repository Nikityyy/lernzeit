//! A small immediate-mode toolkit: each frame the app lays out its widgets from the
//! top, collects what to draw and reacts to the pointer. It keeps the few things that
//! outlive a frame (animations, tooltips, scroll positions) in [`State`].

use super::geom::{v2, Color, Rect, V2};
use crate::win::gfx::{Font, Gfx, Image, Weight};
use std::collections::HashMap;
use std::rc::Rc;

/// A key that moves through a page. Space has its own field in [`Input`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    Enter,
    Escape,
    Tab,
    Digit(u32),
}

/// The pointer and keys since the last frame.
#[derive(Clone, Default)]
pub struct Input {
    pub pointer: Option<V2>,
    /// The primary button is held.
    pub down: bool,
    /// Where the primary button last went down, and up.
    pub press_pos: Option<V2>,
    pub release_pos: Option<V2>,
    pub pressed: bool,
    pub released: bool,
    /// Wheel turns, in lines; positive scrolls up.
    pub wheel: f32,
    pub space: bool,
    /// Shift was held as space went down.
    pub shift: bool,
    pub keys: Vec<Key>,
    /// Seconds since start, and when the pointer last moved.
    pub time: f64,
    pub moved_at: f64,
}

impl Input {
    /// Whether a click, key or wheel turn came in. What it changed shows only in the
    /// frame after, since widgets above the one clicked are already laid out.
    pub fn acted(&self) -> bool {
        self.pressed || self.released || self.wheel != 0.0 || self.space || !self.keys.is_empty()
    }

    /// The input without what happened once.
    pub fn settled(&self) -> Self {
        let mut settled = self.clone();
        settled.next_frame();
        settled
    }

    /// Forgets what happened once, keeping what is still true.
    pub fn next_frame(&mut self) {
        self.pressed = false;
        self.released = false;
        self.wheel = 0.0;
        self.space = false;
        self.shift = false;
        self.keys.clear();
    }
}

pub enum Shape {
    Rect(Rect, [f32; 4], Color),
    Circle(V2, f32, Color),
    CircleStroke(V2, f32, f32, Color),
    Line(V2, V2, f32, Color),
    HLine(f32, f32, f32, Color),
    Polygon(Vec<V2>, f32, Color),
    Text(V2, String, Font, Color),
    Image(u64, Rc<Image>, Rect, f32),
    Clip(Rect),
    Unclip,
}

/// What outlives a frame.
#[derive(Default)]
pub struct State {
    animations: HashMap<u64, Animation>,
    tooltip: Option<u64>,
    scroll: HashMap<u64, Scroll>,
}

struct Animation {
    from: f32,
    to: f32,
    start: f64,
    duration: f32,
}

#[derive(Default)]
struct Scroll {
    offset: f32,
    content: f32,
    drag_from: Option<(f32, f32)>,
}

#[derive(Clone, Copy)]
pub struct Response {
    pub id: u64,
    pub hovered: bool,
    /// The button went down on this widget and is still held.
    pub down: bool,
    pub clicked: bool,
}

pub struct Ui<'a> {
    pub gfx: &'a Gfx,
    pub input: &'a Input,
    pub shapes: Vec<Shape>,
    pub hand_cursor: bool,
    /// Seconds until the window needs drawing again, if it does.
    pub repaint_after: Option<f64>,
    /// The layout changed size: run the frame again before showing it.
    pub discard: bool,
    state: &'a mut State,
    clip: Rect,
    tooltip: Option<(u64, String)>,
}

pub const fn regular(size: f32) -> Font {
    Font { size, weight: Weight::Regular }
}

pub const fn semibold(size: f32) -> Font {
    Font { size, weight: Weight::Semibold }
}

pub const fn light(size: f32) -> Font {
    Font { size, weight: Weight::Light }
}

/// How text sits on its anchor point: 0 left/top, 0.5 centre, 1 right/bottom.
#[derive(Clone, Copy)]
pub struct Align(pub f32, pub f32);

impl Align {
    pub const LEFT_TOP: Align = Align(0.0, 0.0);
    pub const LEFT_CENTER: Align = Align(0.0, 0.5);
    pub const CENTER_CENTER: Align = Align(0.5, 0.5);
    pub const RIGHT_CENTER: Align = Align(1.0, 0.5);
    pub const RIGHT_TOP: Align = Align(1.0, 0.0);
    pub const CENTER_BOTTOM: Align = Align(0.5, 1.0);
}

/// Hashes anything into a widget id.
pub fn id(key: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(key)
}

impl<'a> Ui<'a> {
    pub fn new(gfx: &'a Gfx, input: &'a Input, state: &'a mut State, screen: Rect) -> Self {
        Self {
            gfx,
            input,
            shapes: Vec::new(),
            hand_cursor: false,
            repaint_after: None,
            discard: false,
            state,
            clip: screen,
            tooltip: None,
        }
    }

    pub fn key(&self, key: Key) -> bool {
        self.input.keys.contains(&key)
    }

    pub fn now(&self) -> f64 {
        self.input.time
    }

    pub fn repaint_in(&mut self, seconds: f64) {
        self.repaint_after = Some(self.repaint_after.map_or(seconds, |s| s.min(seconds)));
    }

    // ------------------------------------------------------------------ Drawing

    pub fn rect(&mut self, rect: Rect, radius: f32, color: Color) {
        self.shapes.push(Shape::Rect(rect, [radius; 4], color));
    }

    pub fn rect_corners(&mut self, rect: Rect, radii: [f32; 4], color: Color) {
        self.shapes.push(Shape::Rect(rect, radii, color));
    }

    pub fn circle(&mut self, center: V2, radius: f32, color: Color) {
        self.shapes.push(Shape::Circle(center, radius, color));
    }

    pub fn circle_stroke(&mut self, center: V2, radius: f32, width: f32, color: Color) {
        self.shapes.push(Shape::CircleStroke(center, radius, width, color));
    }

    pub fn line(&mut self, a: V2, b: V2, width: f32, color: Color) {
        self.shapes.push(Shape::Line(a, b, width, color));
    }

    /// A one pixel horizontal line centred on `y`.
    pub fn hline(&mut self, x0: f32, x1: f32, y: f32, color: Color) {
        self.shapes.push(Shape::HLine(x0, x1, y, color));
    }

    pub fn polygon(&mut self, points: Vec<V2>, stroke: f32, color: Color) {
        self.shapes.push(Shape::Polygon(points, stroke, color));
    }

    pub fn image(&mut self, id: u64, image: Rc<Image>, rect: Rect, radius: f32) {
        self.shapes.push(Shape::Image(id, image, rect, radius));
    }

    pub fn text_size(&self, text: &str, font: Font) -> V2 {
        self.gfx.measure(text, font)
    }

    pub fn row_height(&self, font: Font) -> f32 {
        self.gfx.row_height(font.size)
    }

    /// Draws `text` anchored at `pos`. Returns where it went.
    pub fn text(&mut self, pos: V2, align: Align, text: &str, font: Font, color: Color) -> Rect {
        let size = self.text_size(text, font);
        let min = v2(pos.x - size.x * align.0, pos.y - size.y * align.1);
        self.shapes.push(Shape::Text(min, text.to_owned(), font, color));
        Rect::from_min_size(min, size)
    }

    // -------------------------------------------------------------- Interaction

    fn pointer_in(&self, rect: Rect, p: Option<V2>) -> bool {
        p.is_some_and(|p| rect.contains(p) && self.clip.contains(p))
    }

    /// How the pointer treats `rect` this frame.
    pub fn interact(&mut self, id: u64, rect: Rect) -> Response {
        let input = self.input;
        let pressed_here = self.pointer_in(rect, input.press_pos);
        let hovered = self.pointer_in(rect, input.pointer) && (!input.down || pressed_here);
        let down = input.down && pressed_here;
        let clicked = input.released && pressed_here && self.pointer_in(rect, input.release_pos);
        Response { id, hovered, down, clicked }
    }

    /// Shows the hand cursor over a clickable widget.
    pub fn hand(&mut self, response: &Response) {
        if response.hovered {
            self.hand_cursor = true;
        }
    }

    /// Shows `text` next to the pointer once it has rested on the widget.
    pub fn tooltip(&mut self, response: &Response, text: impl Into<String>) {
        if !response.hovered {
            return;
        }
        const DELAY: f64 = 0.5;
        let rested = self.now() - self.input.moved_at;
        if self.state.tooltip == Some(response.id) || rested >= DELAY {
            self.tooltip = Some((response.id, text.into()));
        } else {
            self.repaint_in(DELAY - rested);
        }
    }

    /// Animates towards `target` in a straight line over `duration` seconds.
    pub fn animate(&mut self, id: u64, target: f32, duration: f32) -> f32 {
        let now = self.now();
        let animation = self.state.animations.entry(id).or_insert(Animation { from: target, to: target, start: now, duration });
        let t = ((now - animation.start) as f32 / animation.duration.max(1e-6)).clamp(0.0, 1.0);
        let value = animation.from + (animation.to - animation.from) * t;
        if animation.to != target {
            *animation = Animation { from: value, to: target, start: now, duration };
            self.repaint_in(0.0);
            return value;
        }
        if t < 1.0 {
            self.repaint_in(0.0);
        }
        value
    }

    // --------------------------------------------------------------- Scrolling

    /// A vertically scrolling area. `content` lays out from the given top and returns
    /// where it ended.
    pub fn scroll(&mut self, id: u64, rect: Rect, content: impl FnOnce(&mut Ui, f32) -> f32) {
        const LINE: f32 = 40.0;
        let input = self.input;
        let hovered = self.pointer_in(rect, input.pointer);
        let mut scroll = std::mem::take(self.state.scroll.entry(id).or_default());
        let max = (scroll.content - rect.height()).max(0.0);
        if hovered && input.wheel != 0.0 && max > 0.0 {
            scroll.offset = (scroll.offset - input.wheel * LINE).clamp(0.0, max);
        }

        // The handle, which can be dragged.
        let track = Rect::from_min_max(v2(rect.right() - 10.0, rect.top()), rect.max);
        let length = if scroll.content > 0.0 { (rect.height() * rect.height() / scroll.content).max(12.0) } else { 0.0 };
        let bar = self.interact(id ^ 1, track);
        if let (true, Some(p)) = (bar.down, input.pointer) {
            let (start_y, start_offset) = *scroll.drag_from.get_or_insert((p.y, scroll.offset));
            let per_point = if rect.height() > length { max / (rect.height() - length) } else { 0.0 };
            scroll.offset = (start_offset + (p.y - start_y) * per_point).clamp(0.0, max);
        } else {
            scroll.drag_from = None;
        }
        scroll.offset = scroll.offset.clamp(0.0, max);

        let outer_clip = self.clip;
        self.clip = rect.intersect(&outer_clip);
        self.shapes.push(Shape::Clip(self.clip));
        // Whole pixels, so text and shapes, which round to the pixel grid on their own,
        // move together.
        let top = rect.top() - self.gfx.snap(scroll.offset);
        let end = content(self, top);
        self.shapes.push(Shape::Unclip);
        self.clip = outer_clip;
        let content_height = end - top;
        if (content_height - scroll.content).abs() > 0.5 {
            scroll.content = content_height;
            self.repaint_in(0.0);
        }

        if max > 0.0 && (hovered || bar.down) {
            let y = rect.top() + (rect.height() - length) * (scroll.offset / max);
            let width = if bar.hovered || bar.down { 6.0 } else { 2.0 };
            let handle = Rect::from_min_max(v2(rect.right() - width, y), v2(rect.right(), y + length));
            self.rect(handle, width / 2.0, Color::gray(131));
        }
        *self.state.scroll.entry(id).or_default() = scroll;
    }

    /// Ends the frame: draws the tooltip on top and keeps what the next frame needs.
    pub fn finish(&mut self) {
        let shown = self.tooltip.take();
        self.state.tooltip = shown.as_ref().map(|(id, _)| *id);
        let now = self.now();
        self.state.animations.retain(|_, a| now - a.start < a.duration as f64 + 60.0);
        let (Some((_, text)), Some(pointer)) = (shown, self.input.pointer) else { return };
        let font = regular(12.5);
        let size = self.text_size(&text, font);
        let screen = self.clip;
        let margin = v2(8.0, 6.0);
        let mut min = pointer + v2(12.0, 16.0);
        min.x = min.x.min(screen.right() - size.x - 2.0 * margin.x - 4.0).max(screen.left() + 4.0);
        if min.y + size.y + 2.0 * margin.y > screen.bottom() {
            min.y = pointer.y - size.y - 2.0 * margin.y - 8.0;
        }
        let frame = Rect::from_min_size(min, size + margin * 2.0);
        // A soft shadow, a thin outline, then the box.
        for (spread, alpha) in [(4.0, 14), (2.5, 25), (1.0, 39)] {
            self.rect(frame.expand(spread).translate(v2(3.0, 5.0)), 6.0 + spread, Color::black_alpha(alpha));
        }
        self.rect(frame.expand(1.0), 7.0, Color::gray(60));
        self.rect(frame, 6.0, Color::gray(27));
        self.shapes.push(Shape::Text(min + margin, text, font, Color::gray(140)));
    }
}

/// Paints the shapes in order.
pub fn paint(gfx: &mut Gfx, shapes: &[Shape]) {
    for shape in shapes {
        match shape {
            Shape::Rect(rect, radii, color) => gfx.rect_corners(*rect, *radii, *color),
            Shape::Circle(c, r, color) => gfx.circle(*c, *r, *color),
            Shape::CircleStroke(c, r, w, color) => gfx.circle_stroke(*c, *r, *w, *color),
            Shape::Line(a, b, w, color) => gfx.line(*a, *b, *w, *color),
            Shape::HLine(x0, x1, y, color) => gfx.hline(*x0, *x1, *y, *color),
            Shape::Polygon(points, w, color) => gfx.polygon(points, *w, *color),
            Shape::Text(pos, text, font, color) => gfx.text(*pos, text, *font, *color),
            Shape::Image(id, image, rect, radius) => gfx.image(*id, image, *rect, *radius),
            Shape::Clip(rect) => gfx.push_clip(*rect),
            Shape::Unclip => gfx.pop_clip(),
        }
    }
}

/// Lays widgets out top to bottom, like a column, with `spacing` after each one.
#[derive(Clone, Copy)]
pub struct Column {
    pub x: f32,
    pub width: f32,
    pub y: f32,
    pub spacing: f32,
    /// Where the last widget ended.
    pub bottom: f32,
}

impl Column {
    pub fn new(x: f32, y: f32, width: f32, spacing: f32) -> Self {
        Self { x, width, y, spacing, bottom: y }
    }

    /// Takes the next `height` points of the full width.
    pub fn next(&mut self, height: f32) -> Rect {
        let rect = Rect::from_min_size(v2(self.x, self.y), v2(self.width, height));
        self.bottom = rect.bottom();
        self.y = rect.bottom() + self.spacing;
        rect
    }

    pub fn space(&mut self, amount: f32) {
        self.y += amount;
    }

    pub fn left(&self) -> f32 {
        self.x
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }
}
