//! Colours and small drawn widgets, modelled on Apple's dark system design: a black
//! background, grey cards with 12 point corners, one accent colour.

use super::geom::{v2, Color, Rect, V2};
use super::kit::{id, regular, semibold, Align, Column, Key, Response, Shape, Ui};
use crate::win::gfx::{Font, Image};
use std::rc::Rc;

/// The app's colours. It is always dark.
pub mod color {
    use crate::ui::geom::Color;

    pub const BACKGROUND: Color = Color::hex(0x000000);
    pub const CARD: Color = Color::hex(0x1C1C1E);
    pub const LABEL: Color = Color::hex(0xFFFFFF);
    pub const SECONDARY: Color = Color::hex(0x98989F);
    pub const TERTIARY: Color = Color::hex(0x5A5A5F);
    pub const SEPARATOR: Color = Color::hex(0x38383A);
    pub const FILL: Color = Color::hex(0x2C2C2E);
    pub const FILL_HOVER: Color = Color::hex(0x3A3A3C);
    pub const SELECTED: Color = Color::hex(0x636366);
    pub const SWITCH_OFF: Color = Color::hex(0x39393D);
    pub const ACCENT: Color = Color::hex(0xFC3C5A);
    pub const ACCENT_HOVER: Color = Color::hex(0xFF5470);
}

/// Space between widgets stacked in a column, and side by side.
pub const SPACING: f32 = 3.0;
pub const SPACING_X: f32 = 8.0;
/// The least height of a row of widgets side by side.
pub const ROW_MIN: f32 = 18.0;

/// A line of text on its own row of `col`, at its left.
pub fn label(ui: &mut Ui, col: &mut Column, text: &str, font: Font, color: Color) -> Rect {
    let rect = col.next(ui.row_height(font));
    ui.text(rect.min, Align::LEFT_TOP, text, font, color)
}

/// A line of text on its own row of `col`, centred.
pub fn label_centered(ui: &mut Ui, col: &mut Column, text: &str, font: Font, color: Color) -> Rect {
    let rect = col.next(ui.row_height(font));
    ui.text(v2(rect.center().x, rect.top()), Align(0.5, 0.0), text, font, color)
}

/// A card with 16 points of padding around what `add` lays out in it.
pub fn card(ui: &mut Ui, col: &mut Column, add: impl FnOnce(&mut Ui, &mut Column)) -> Rect {
    frame(ui, col, 16.0, SPACING, add)
}

/// Row metrics of an inset grouped list, as in iOS Settings.
pub const ROW_HEIGHT: f32 = 44.0;
pub const ROW_INSET: f32 = 16.0;

/// A card of tappable rows with no padding of its own: each row is exactly
/// `ROW_HEIGHT` tall, and the hairlines between rows run from the text to the card's edge.
pub fn list(ui: &mut Ui, col: &mut Column, add: impl FnOnce(&mut Ui, &mut Column)) -> Rect {
    frame(ui, col, 0.0, 0.0, add)
}

fn frame(ui: &mut Ui, col: &mut Column, margin: f32, spacing: f32, add: impl FnOnce(&mut Ui, &mut Column)) -> Rect {
    let background = ui.shapes.len();
    let mut inner = Column::new(col.x + margin, col.y + margin, col.width - 2.0 * margin, spacing);
    add(ui, &mut inner);
    let rect = col.next(inner.bottom - col.y + margin);
    // Behind the contents, which are now laid out.
    ui.shapes.insert(background, Shape::Rect(rect, [12.0; 4], color::CARD));
    rect
}

/// Row `index` of `count` in a `list`. Returns the inset content rect and the response.
/// A pressed row darkens, rounded to match the card at the top and bottom.
pub fn row(ui: &mut Ui, col: &mut Column, key: impl std::hash::Hash, index: usize, count: usize, clickable: bool) -> (Rect, Response) {
    let rect = col.next(ROW_HEIGHT);
    let response = ui.interact(id(key), rect);
    if clickable && response.down {
        let (top, bottom) = (if index == 0 { 12.0 } else { 0.0 }, if index + 1 == count { 12.0 } else { 0.0 });
        ui.rect_corners(rect, [top, top, bottom, bottom], color::FILL);
    }
    if index > 0 {
        ui.hline(rect.left() + ROW_INSET, rect.right(), rect.top() + 0.5, color::SEPARATOR);
    }
    if clickable {
        ui.hand(&response);
    }
    (rect.shrink2(v2(ROW_INSET, 0.0)), response)
}

/// The grey chevron at the end of a row that opens something.
pub fn chevron(ui: &mut Ui, right_center: V2) {
    let c = right_center - v2(1.0, 0.0);
    ui.line(c + v2(-5.0, -6.0), c, 2.0, color::TERTIARY);
    ui.line(c, c + v2(-5.0, 6.0), 2.0, color::TERTIARY);
}

/// A button with a label. Disabled, it is faint and cannot be clicked. True when clicked.
pub fn button(ui: &mut Ui, rect: Rect, text: &str, look: ButtonLook, enabled: bool) -> bool {
    let response = ui.interact(id(("button", text)), rect);
    let (fill, hover, ink) = match look {
        ButtonLook::Plain => (color::FILL, color::FILL_HOVER, color::LABEL),
        ButtonLook::Accent => (color::ACCENT, color::ACCENT_HOVER, Color::WHITE),
        ButtonLook::Delete => (color::CARD, color::FILL, color::ACCENT),
    };
    if !enabled {
        ui.rect(rect, 10.0, color::CARD);
        ui.text(rect.center(), Align::CENTER_CENTER, text, semibold(15.0), color::TERTIARY);
        return false;
    }
    let scale = ui.animate(response.id, if response.down { 0.97 } else { 1.0 }, 0.08);
    let shown = Rect::from_center_size(rect.center(), v2(rect.width(), rect.height()) * scale);
    ui.rect(shown, 10.0, if response.hovered { hover } else { fill });
    ui.text(rect.center(), Align::CENTER_CENTER, text, semibold(15.0), ink);
    ui.hand(&response);
    response.clicked
}

#[derive(Clone, Copy, PartialEq)]
pub enum ButtonLook {
    Plain,
    Accent,
    /// Red text, for deleting.
    Delete,
}

/// Two digits of a time, with arrows above and below them. The chosen one is outlined.
/// Returns how far the arrows or the mouse wheel move it, and whether it was clicked.
pub fn digits(ui: &mut Ui, rect: Rect, key: usize, value: u32, step: i32, chosen: bool) -> (i32, bool) {
    let field = Rect::from_center_size(rect.center(), v2(rect.width(), 44.0));
    let response = ui.interact(id(("digits", key)), field);
    if chosen {
        ui.rect(field, 10.0, color::ACCENT);
        ui.rect(field.shrink(2.0), 8.0, color::FILL);
    } else {
        ui.rect(field, 10.0, if response.hovered { color::FILL_HOVER } else { color::FILL });
    }
    ui.text(field.center(), Align::CENTER_CENTER, &format!("{value:02}"), regular(24.0), color::LABEL);
    ui.hand(&response);
    let mut by = if response.hovered { ui.input.wheel.round() as i32 } else { 0 };
    let height = (rect.height() - field.height()) / 2.0;
    for (up, top) in [(true, rect.top()), (false, field.bottom())] {
        let area = Rect::from_min_size(v2(rect.left(), top), v2(rect.width(), height));
        let arrow = ui.interact(id(("arrow", key, up)), area);
        let (c, y) = (area.center(), if up { -2.5 } else { 2.5 });
        let ink = if arrow.hovered { color::LABEL } else { color::SECONDARY };
        ui.line(c + v2(-6.0, -y), c + v2(0.0, y), 2.0, ink);
        ui.line(c + v2(0.0, y), c + v2(6.0, -y), 2.0, ink);
        ui.hand(&arrow);
        if arrow.clicked {
            by += if up { step } else { -step };
        }
    }
    (by, response.clicked || by != 0)
}

/// A small text button in grey, for something needed now and then. True when clicked.
pub fn quiet_button(ui: &mut Ui, center: V2, text: &str) -> bool {
    let size = v2(ui.text_size(text, regular(13.0)).x + 28.0, 30.0);
    let rect = Rect::from_center_size(center, size);
    let response = ui.interact(id(("quiet", text)), rect);
    ui.rect(rect, 15.0, if response.hovered { color::FILL_HOVER } else { color::CARD });
    ui.text(rect.center(), Align::CENTER_CENTER, text, regular(13.0), if response.hovered { color::LABEL } else { color::SECONDARY });
    ui.hand(&response);
    response.clicked
}

/// A round button with a chevron to the left or right. Disabled, it only shows where it
/// would be.
fn chevron_button(ui: &mut Ui, center: V2, key: impl std::hash::Hash, right: bool, enabled: bool) -> bool {
    let response = ui.interact(id(key), Rect::from_center_size(center, V2::splat(32.0)));
    if enabled {
        ui.circle(center, 14.0, if response.hovered { color::FILL_HOVER } else { color::FILL });
        ui.hand(&response);
    }
    let ink = if enabled { color::LABEL } else { color::FILL_HOVER };
    let x = if right { 2.0 } else { -2.0 };
    ui.line(center + v2(-x, -5.0), center + v2(x, 0.0), 2.0, ink);
    ui.line(center + v2(x, 0.0), center + v2(-x, 5.0), 2.0, ink);
    enabled && response.clicked
}

/// "‹  Diese Woche  ›": steps through time with the buttons and, with `keys`, the arrow
/// keys. Returns -1 for a step back, 1 for one forward and 0 for none.
pub fn stepper(ui: &mut Ui, rect: Rect, key: &str, text: &str, can_go: (bool, bool), keys: bool) -> i32 {
    ui.text(rect.center(), Align::CENTER_CENTER, text, semibold(15.0), color::LABEL);
    let back = chevron_button(ui, v2(rect.left() + 16.0, rect.center().y), (key, "back"), false, can_go.0);
    let forward = chevron_button(ui, v2(rect.right() - 16.0, rect.center().y), (key, "forward"), true, can_go.1);
    if back || (keys && can_go.0 && ui.key(Key::Left)) {
        -1
    } else if forward || (keys && can_go.1 && ui.key(Key::Right)) {
        1
    } else {
        0
    }
}

/// A small grey heading above a card.
pub fn section(ui: &mut Ui, col: &mut Column, text: &str) {
    section_with(ui, col, text, "");
}

/// A heading with something at its right, such as a total.
pub fn section_with(ui: &mut Ui, col: &mut Column, text: &str, right: &str) {
    // 24 above, 6 below: the heading belongs to the card under it.
    col.space(24.0);
    let rect = col.next(16.0);
    ui.text(rect.left_center() + v2(ROW_INSET, 0.0), Align::LEFT_CENTER, text, regular(13.0), color::SECONDARY);
    ui.text(rect.right_center() - v2(ROW_INSET, 0.0), Align::RIGHT_CENTER, right, regular(13.0), color::SECONDARY);
    col.space(6.0);
}

/// Apple's segmented control. Returns the new selection.
pub fn segmented(ui: &mut Ui, rect: Rect, labels: &[&str], selected: usize) -> usize {
    // One widget for the whole control; the pointer position picks the segment.
    let response = ui.interact(id(("segmented", labels)), rect);
    let w = rect.width() / labels.len() as f32;
    let segment_at = |p: V2| (((p.x - rect.left()) / w).max(0.0) as usize).min(labels.len() - 1);
    let chosen = match ui.input.release_pos {
        Some(p) if response.clicked => segment_at(p),
        _ => selected,
    };
    let hovered = ui.input.pointer.filter(|_| response.hovered).map(segment_at);
    ui.rect(rect, 9.0, color::FILL);
    for (i, label) in labels.iter().enumerate() {
        let seg = Rect::from_min_size(rect.min + v2(w * i as f32, 0.0), v2(w, rect.height()));
        if i == chosen {
            ui.rect(seg.shrink(2.0), 7.0, color::SELECTED);
        }
        let font = if i == chosen { semibold(13.0) } else { regular(13.0) };
        let ink = if i != chosen && hovered == Some(i) { color::SECONDARY } else { color::LABEL };
        ui.text(seg.center(), Align::CENTER_CENTER, label, font, ink);
    }
    ui.hand(&response);
    chosen
}

/// Apple's switch: 51 x 31, white knob, in the accent colour when on.
pub fn switch(ui: &mut Ui, rect: Rect, key: impl std::hash::Hash, on: bool) -> Response {
    let response = ui.interact(id(&key), rect);
    let how_on = ui.animate(response.id, if on { 1.0 } else { 0.0 }, 0.18);
    ui.rect(rect, 15.5, color::SWITCH_OFF.lerp(color::ACCENT, how_on));
    let x = rect.left() + 15.5 + (rect.width() - 31.0) * how_on;
    let knob = v2(x, rect.center().y);
    ui.circle(knob + v2(0.0, 1.5), 13.5, Color::black_alpha(25));
    ui.circle(knob, 13.5, Color::WHITE);
    ui.hand(&response);
    response
}

/// A filled circle with a play or pause glyph.
pub fn play_button(ui: &mut Ui, rect: Rect, key: &str, fill: Color, hover: Color, glyph: Color, playing: bool) -> Response {
    let response = ui.interact(id(key), rect);
    let scale = ui.animate(response.id, if response.down { 0.94 } else { 1.0 }, 0.08);
    let r = rect.width() / 2.0 * scale;
    let c = rect.center();
    ui.circle(c, r, if response.hovered { hover } else { fill });
    let s = r * 0.36;
    if playing {
        // Two rounded bars.
        let (w, h, gap) = (s * 0.52, s * 1.7, s * 0.42);
        for dx in [-(gap / 2.0 + w / 2.0), gap / 2.0 + w / 2.0] {
            let bar = Rect::from_center_size(c + v2(dx, 0.0), v2(w, h));
            ui.rect(bar, (w / 2.5).floor(), glyph);
        }
    } else {
        // A triangle, nudged right so its visual centre sits on the circle's centre.
        let nudge = s * 0.18;
        let points = vec![
            c + v2(-s * 0.72 + nudge, -s * 0.95),
            c + v2(s * 0.95 + nudge, 0.0),
            c + v2(-s * 0.72 + nudge, s * 0.95),
        ];
        ui.polygon(points, s * 0.18, glyph);
    }
    ui.hand(&response);
    response
}

/// A gear, drawn: a ring with eight teeth.
pub fn gear_button(ui: &mut Ui, rect: Rect) -> Response {
    let response = ui.interact(id("gear"), rect);
    let c = rect.center();
    if response.hovered {
        ui.circle(c, 16.0, color::FILL);
    }
    for i in 0..8 {
        let dir = V2::angled(i as f32 * std::f32::consts::TAU / 8.0);
        ui.line(c + dir * 6.5, c + dir * 9.0, 3.0, color::SECONDARY);
    }
    ui.circle_stroke(c, 5.8, 2.4, color::SECONDARY);
    ui.hand(&response);
    response
}

/// What the update button looks like.
#[derive(Clone, Copy, PartialEq)]
pub enum UpdateLook {
    /// An arrow going round: look for updates.
    Look,
    /// The same, in the accent colour: something went wrong, try again.
    Retry,
    /// The arrow turns.
    Busy,
    /// A check mark: up to date.
    Done,
    /// A filled button with an arrow down: install the update.
    Install,
}

/// The update button, the counterpart of the gear.
pub fn update_button(ui: &mut Ui, rect: Rect, look: UpdateLook) -> Response {
    use std::f32::consts::TAU;
    let response = ui.interact(id("update"), rect);
    let c = rect.center();
    let clickable = look != UpdateLook::Busy;
    if look == UpdateLook::Install {
        let scale = ui.animate(response.id, if response.down { 0.94 } else { 1.0 }, 0.08);
        ui.circle(c, 14.0 * scale, if response.hovered { color::ACCENT_HOVER } else { color::ACCENT });
        ui.line(c + v2(0.0, -6.5), c + v2(0.0, 5.0), 2.2, Color::WHITE);
        ui.line(c + v2(-4.8, 1.0), c + v2(0.7, 6.5), 2.2, Color::WHITE);
        ui.line(c + v2(4.8, 1.0), c + v2(-0.7, 6.5), 2.2, Color::WHITE);
        ui.hand(&response);
        return response;
    }
    if response.hovered && clickable {
        ui.circle(c, 16.0, color::FILL);
        ui.hand(&response);
    }
    if look == UpdateLook::Done {
        check(ui, c + v2(6.0, 0.5), color::SECONDARY);
        return response;
    }
    let ink = if look == UpdateLook::Retry { color::ACCENT } else { color::SECONDARY };
    let turn = if look == UpdateLook::Busy {
        ui.repaint_in(0.0);
        (ui.now() % 1.0) as f32 * TAU
    } else {
        0.0
    };
    // Most of a circle, clockwise from the upper right, with a gap for the arrowhead.
    const RADIUS: f32 = 7.2;
    const STEPS: usize = 40;
    let (from, length) = (turn, TAU * 0.82);
    let at = |i: usize| c + V2::angled(from + length * i as f32 / STEPS as f32) * RADIUS;
    for i in 0..STEPS {
        // Each piece reaches a little into the next, which closes the seams.
        let (a, b) = (at(i), at(i + 1));
        ui.line(a, b + (b - a) * 0.2, 2.2, ink);
    }
    let end = V2::angled(from + length);
    let ahead = v2(-end.y, end.x);
    let base = c + end * RADIUS;
    ui.polygon(vec![base + end * 3.6, base + ahead * 5.0, base - end * 3.6], 0.8, ink);
    response
}

/// "‹ Zurück", in the accent colour like an iOS back button.
pub fn back_button(ui: &mut Ui, bar: Rect) -> Response {
    let width = ui.text_size("Zurück", regular(15.0)).x + 16.0;
    let rect = Rect::from_min_size(bar.min, v2(width, bar.height()));
    let response = ui.interact(id("back"), rect);
    let ink = if response.hovered { color::ACCENT_HOVER } else { color::ACCENT };
    let (x, y) = (rect.left() + 2.0, rect.center().y);
    ui.line(v2(x + 6.0, y - 6.0), v2(x, y), 2.2, ink);
    ui.line(v2(x, y), v2(x + 6.0, y + 6.0), 2.2, ink);
    ui.text(v2(x + 14.0, y), Align::LEFT_CENTER, "Zurück", regular(15.0), ink);
    ui.hand(&response);
    response
}

/// A thin line between rows of a card.
pub fn separator(ui: &mut Ui, col: &mut Column, indent: f32) {
    let rect = col.next(1.0);
    ui.hline(rect.left() + indent, rect.right(), rect.center().y, color::SEPARATOR);
}

/// A cover image with rounded corners, or a grey square with a note when there is none.
pub fn cover(ui: &mut Ui, rect: Rect, image: Option<(u64, Rc<Image>)>) {
    let radius = (rect.width() / 7.0).floor();
    match image {
        Some((key, image)) => ui.image(key, image, rect, radius),
        None => {
            ui.rect(rect, radius, color::FILL);
            // A music note.
            let c = rect.center();
            let s = rect.width() / 40.0;
            ui.circle(c + v2(-3.0, 5.0) * s, 3.4 * s, color::TERTIARY);
            ui.line(c + v2(0.2, 5.0) * s, c + v2(0.2, -7.0) * s, 1.8 * s, color::TERTIARY);
            ui.line(c + v2(0.2, -7.0) * s, c + v2(5.5, -5.0) * s, 1.8 * s, color::TERTIARY);
        }
    }
}

/// Text cut with "…" so it fits in `width`.
pub fn fit(ui: &Ui, text: &str, font: Font, width: f32) -> String {
    let measure = |s: &str| ui.text_size(s, font).x;
    if measure(text) <= width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let candidate: String = chars[..mid].iter().collect::<String>() + "…";
        if measure(&candidate) <= width { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_owned() + "…"
}

/// A check mark ending at `at`, for the chosen row of a list.
pub fn check(ui: &mut Ui, at: V2, color: Color) {
    ui.line(at + v2(-12.0, 0.0), at + v2(-7.5, 4.5), 2.2, color);
    ui.line(at + v2(-7.5, 4.5), at + v2(0.0, -5.5), 2.2, color);
}
