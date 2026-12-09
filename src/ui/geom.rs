//! Points, rectangles and colours, in points (1/96 inch) like the rest of the UI.

use std::ops::{Add, AddAssign, Mul, Neg, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V2 {
    pub x: f32,
    pub y: f32,
}

pub const fn v2(x: f32, y: f32) -> V2 {
    V2 { x, y }
}

impl V2 {
    pub fn splat(v: f32) -> Self {
        v2(v, v)
    }

    pub fn angled(angle: f32) -> Self {
        v2(angle.cos(), angle.sin())
    }
}

impl Add for V2 {
    type Output = V2;
    fn add(self, o: V2) -> V2 {
        v2(self.x + o.x, self.y + o.y)
    }
}

impl AddAssign for V2 {
    fn add_assign(&mut self, o: V2) {
        *self = *self + o;
    }
}

impl Sub for V2 {
    type Output = V2;
    fn sub(self, o: V2) -> V2 {
        v2(self.x - o.x, self.y - o.y)
    }
}

impl Neg for V2 {
    type Output = V2;
    fn neg(self) -> V2 {
        v2(-self.x, -self.y)
    }
}

impl Mul<f32> for V2 {
    type Output = V2;
    fn mul(self, s: f32) -> V2 {
        v2(self.x * s, self.y * s)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub min: V2,
    pub max: V2,
}

impl Rect {
    pub fn from_min_max(min: V2, max: V2) -> Self {
        Self { min, max }
    }

    pub fn from_min_size(min: V2, size: V2) -> Self {
        Self { min, max: min + size }
    }

    pub fn from_center_size(center: V2, size: V2) -> Self {
        Self { min: center - size * 0.5, max: center + size * 0.5 }
    }

    pub fn width(&self) -> f32 {
        self.max.x - self.min.x
    }

    pub fn height(&self) -> f32 {
        self.max.y - self.min.y
    }

    pub fn left(&self) -> f32 {
        self.min.x
    }

    pub fn right(&self) -> f32 {
        self.max.x
    }

    pub fn top(&self) -> f32 {
        self.min.y
    }

    pub fn bottom(&self) -> f32 {
        self.max.y
    }

    pub fn center(&self) -> V2 {
        (self.min + self.max) * 0.5
    }

    pub fn left_center(&self) -> V2 {
        v2(self.min.x, self.center().y)
    }

    pub fn right_center(&self) -> V2 {
        v2(self.max.x, self.center().y)
    }

    pub fn contains(&self, p: V2) -> bool {
        p.x >= self.min.x && p.x < self.max.x && p.y >= self.min.y && p.y < self.max.y
    }

    pub fn shrink2(&self, d: V2) -> Self {
        Self { min: self.min + d, max: self.max - d }
    }

    pub fn shrink(&self, d: f32) -> Self {
        self.shrink2(V2::splat(d))
    }

    pub fn expand(&self, d: f32) -> Self {
        self.shrink(-d)
    }

    pub fn translate(&self, d: V2) -> Self {
        Self { min: self.min + d, max: self.max + d }
    }

    pub fn intersect(&self, o: &Rect) -> Self {
        Self {
            min: v2(self.min.x.max(o.min.x), self.min.y.max(o.min.y)),
            max: v2(self.max.x.min(o.max.x), self.max.y.min(o.max.y)),
        }
    }
}

/// An sRGB colour with straight alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const WHITE: Color = Color::rgb(255, 255, 255);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn hex(rgb: u32) -> Self {
        Self::rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
    }

    pub const fn gray(v: u8) -> Self {
        Self::rgb(v, v, v)
    }

    pub const fn black_alpha(a: u8) -> Self {
        Self { r: 0, g: 0, b: 0, a }
    }

    /// Mixes towards `to` by `t` in 0..=1.
    pub fn lerp(self, to: Color, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Self { r: mix(self.r, to.r), g: mix(self.g, to.g), b: mix(self.b, to.b), a: mix(self.a, to.a) }
    }
}
