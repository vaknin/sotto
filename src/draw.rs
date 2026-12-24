//! The pill at the bottom of the screen.

use crate::theme::Theme;
use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use tiny_skia::{Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};

/// The surface is a little larger than the pill, so the pill can grow without resizing it.
pub const WIDTH: u32 = 460;
pub const HEIGHT: u32 = 40;
const PILL: f32 = 32.0;
const SIZE: f32 = 12.0;
/// See-through enough to read what is underneath.
const SHADE: f32 = 0.5;
const BAR: f32 = 2.5;
const PITCH: f32 = 4.5;
/// Width of the waveform.
const WAVE: f32 = 112.0;
/// Microphone blocks in one bar, and how many of those arrive in a second.
const PER_BAR: f64 = 2.0;
const RATE: f64 = crate::audio::RATE as f64 / crate::audio::BLOCK as f64;

#[derive(Clone, PartialEq, Debug)]
pub enum Kind {
    /// The microphone is waking up.
    Starting,
    Listening,
    /// Recording, but nothing is coming in.
    Deaf,
    Finishing,
    /// Ready, but holding back while keys are being pressed in another window.
    Waiting,
    Done(String),
    Problem(String),
}

#[derive(Clone)]
pub struct View {
    pub kind: Kind,
    /// Where the text will go, shown once another window has the focus.
    pub target: Option<String>,
    pub started: Instant,
    pub since: Instant,
}

impl View {
    /// How long a closing message stays.
    pub fn lifetime(&self) -> Option<Duration> {
        match self.kind {
            Kind::Done(_) => Some(Duration::from_millis(1100)),
            Kind::Problem(_) => Some(Duration::from_millis(5000)),
            _ => None,
        }
    }
}

pub fn font() -> Option<FontVec> {
    for want in ["Inter:medium", "sans-serif"] {
        let out = std::process::Command::new("fc-match").args(["-f", "%{file}", want]).output().ok()?;
        let path = String::from_utf8_lossy(&out.stdout).to_string();
        if let Some(f) = std::fs::read(path).ok().and_then(|b| FontVec::try_from_vec_and_index(b, 0).ok()) {
            return Some(f);
        }
    }
    None
}

/// How loud each block of the recording was: the last few, and how many there were in all.
#[derive(Default, Clone)]
pub struct Levels {
    last: VecDeque<f32>,
    total: u64,
}

impl Levels {
    pub fn push(&mut self, level: f32) {
        self.last.push_back(level);
        self.total += 1;
        if self.last.len() > 80 {
            self.last.pop_front();
        }
    }

    /// The louder block of a bar, or nothing if it isn't there (any more).
    fn bar(&self, n: i64) -> Option<f32> {
        let first = self.total as i64 - self.last.len() as i64;
        let at = |k: i64| usize::try_from(k - first).ok().and_then(|k| self.last.get(k)).copied();
        let k = n * PER_BAR as i64;
        at(k).map(|a| at(k + 1).map_or(a, |b| a.max(b)))
    }
}

pub struct Painter {
    pub theme: Theme,
    font: Option<FontVec>,
    width: f32,
    /// Where the waveform's right edge is, in blocks. It glides along behind the microphone,
    /// whose blocks arrive in uneven bursts.
    head: f64,
    last: Instant,
    /// Text that was drawn before; it rarely changes from one frame to the next.
    labels: HashMap<(String, [u8; 3]), Pixmap>,
}

fn color(c: [u8; 3], a: f32) -> Color {
    Color::from_rgba(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, a.clamp(0.0, 1.0)).unwrap()
}

fn round(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = r * 0.5523;
    let mut p = PathBuilder::new();
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    p.line_to(x + r, y + h);
    p.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    p.close();
    p.finish()
}

/// An upright bar with round ends, drawn straight into the pixels: a path for each of them took
/// most of the time of a frame. `x` and `middle` are its centre.
fn bar(pix: &mut Pixmap, scale: f32, x: f32, middle: f32, width: f32, height: f32, c: [u8; 3], alpha: f32) {
    let (x, middle, r) = (x * scale, middle * scale, width * scale / 2.0);
    let straight = (height * scale / 2.0 - r).max(0.0);
    let (w, h) = (pix.width() as i32, pix.height() as i32);
    let data = pix.data_mut();
    let rows = (middle - straight - r).floor() as i32..=(middle + straight + r).ceil() as i32;
    for py in rows.filter(|y| (0..h).contains(y)) {
        let dy = ((py as f32 + 0.5 - middle).abs() - straight).max(0.0);
        for px in ((x - r).floor() as i32..=(x + r).ceil() as i32).filter(|x| (0..w).contains(x)) {
            let dx = px as f32 + 0.5 - x;
            let a = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0) * alpha;
            if a <= 0.0 {
                continue;
            }
            let i = ((py * w + px) * 4) as usize;
            for k in 0..3 {
                data[i + k] = (c[k] as f32 * a + data[i + k] as f32 * (1.0 - a)) as u8;
            }
            data[i + 3] = (255.0 * a + data[i + 3] as f32 * (1.0 - a)) as u8;
        }
    }
}

/// How far to move towards a goal in `dt` seconds, the same at any frame rate.
fn ease(dt: f32, speed: f32) -> f32 {
    1.0 - (-dt * speed).exp()
}

impl Painter {
    pub fn new() -> Self {
        Painter { theme: crate::theme::load(), font: font(), width: 0.0, head: 0.0, last: Instant::now(), labels: HashMap::new() }
    }

    /// Called when the pill appears: picks up theme changes and starts at the right width.
    pub fn reset(&mut self) {
        self.theme = crate::theme::load();
        self.width = 0.0;
        self.head = 0.0;
        self.last = Instant::now();
        self.labels.clear();
    }

    fn measure(&self, text: &str, size: f32) -> f32 {
        let Some(f) = &self.font else { return 0.0 };
        let f = f.as_scaled(PxScale::from(size));
        text.chars().map(|c| f.h_advance(f.glyph_id(c))).sum()
    }

    /// Text with a soft edge in the background colour, readable over anything.
    fn label(&mut self, pix: &mut Pixmap, scale: f32, text: &str, x: f32, middle: f32, c: [u8; 3], alpha: f32) {
        const EDGE: f32 = 2.0;
        let key = (text.to_string(), c);
        if !self.labels.contains_key(&key) {
            if self.labels.len() > 8 {
                self.labels.clear();
            }
            let w = ((self.measure(text, SIZE) + 2.0 * EDGE) * scale).ceil() as u32;
            let Some(mut own) = Pixmap::new(w.max(1), pix.height()) else { return };
            for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-0.8, -0.8), (0.8, 0.8), (-0.8, 0.8), (0.8, -0.8)] {
                self.write(&mut own, scale, text, SIZE, EDGE + dx, middle + dy, self.theme.back, 0.55);
            }
            self.write(&mut own, scale, text, SIZE, EDGE, middle, c, 1.0);
            self.labels.insert(key.clone(), own);
        }
        let how = PixmapPaint { opacity: alpha, ..PixmapPaint::default() };
        pix.draw_pixmap(((x - EDGE) * scale).round() as i32, 0, self.labels[&key].as_ref(), &how, Transform::identity(), None);
    }

    fn write(&self, pix: &mut Pixmap, scale: f32, text: &str, size: f32, x: f32, middle: f32, c: [u8; 3], alpha: f32) {
        let Some(font) = &self.font else { return };
        let f = font.as_scaled(PxScale::from(size * scale));
        let mut pen = x * scale;
        let base = middle * scale + (f.ascent() + f.descent()) / 2.0;
        let (w, h) = (pix.width() as i32, pix.height() as i32);
        let data = pix.data_mut();
        for ch in text.chars() {
            let id = f.glyph_id(ch);
            let glyph = id.with_scale_and_position(PxScale::from(size * scale), point(pen, base));
            pen += f.h_advance(id);
            let Some(o) = font.outline_glyph(glyph) else { continue };
            let b = o.px_bounds();
            o.draw(|gx, gy, cover| {
                let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if px < 0 || py < 0 || px >= w || py >= h {
                    return;
                }
                let a = (cover * alpha).clamp(0.0, 1.0);
                let i = ((py * w + px) * 4) as usize;
                for k in 0..3 {
                    data[i + k] = (c[k] as f32 * a + data[i + k] as f32 * (1.0 - a)) as u8;
                }
                data[i + 3] = (255.0 * a + data[i + 3] as f32 * (1.0 - a)) as u8;
            });
        }
    }

    pub fn paint(&mut self, pix: &mut Pixmap, scale: f32, view: &View, levels: &Levels) {
        let dt = self.last.elapsed().as_secs_f32().min(0.1);
        self.last = Instant::now();
        pix.fill(Color::TRANSPARENT);
        let t = self.theme;
        let age = view.since.elapsed().as_secs_f32();
        let life = view.started.elapsed().as_secs_f32();
        let fade = match view.lifetime() {
            Some(l) => ((l.as_secs_f32() - age) / 0.18).clamp(0.0, 1.0),
            None => (life / 0.12).clamp(0.0, 1.0),
        };
        let secs = life as u32;
        let clock = format!("{}:{:02}", secs / 60, secs % 60);
        // Between muted and full: quiet, but still legible on a see-through pill.
        let soft = std::array::from_fn(|i| ((t.muted[i] as u16 + 2 * t.text[i] as u16) / 3) as u8);
        let (label, tone) = match &view.kind {
            Kind::Starting => (String::new(), t.muted),
            Kind::Listening => (clock, soft),
            Kind::Deaf => ("Can't hear you – check the microphone".into(), t.orange),
            Kind::Finishing => ("Finishing".into(), soft),
            Kind::Waiting => ("Pastes when you stop typing".into(), soft),
            Kind::Done(s) => (s.clone(), t.text),
            Kind::Problem(s) => (s.clone(), t.orange),
        };
        let target = match (&view.kind, &view.target) {
            (Kind::Starting | Kind::Listening | Kind::Finishing | Kind::Waiting, Some(n)) => format!("→ {n}"),
            _ => String::new(),
        };
        let bars = matches!(view.kind, Kind::Starting | Kind::Listening | Kind::Finishing);
        let bars_w = if bars { WAVE + 11.0 } else { 0.0 };
        // Digits keep one width, so the pill doesn't tremble as the clock runs.
        let label_w = if view.kind == Kind::Listening { self.measure("00:00", SIZE).min(self.measure(&label, SIZE) + 5.0) } else { self.measure(&label, SIZE) };
        let target_w = if target.is_empty() { 0.0 } else { self.measure(&target, SIZE) + 9.0 };
        let want = (15.0 + 8.0 + 10.0 + bars_w + label_w + target_w + 16.0).min(WIDTH as f32 - 4.0);
        self.width = if self.width == 0.0 { want } else { self.width + (want - self.width) * ease(dt, 13.0) };
        let (w, x0) = (self.width, (WIDTH as f32 - self.width) / 2.0);
        let (y0, mid) = ((HEIGHT as f32 - PILL) / 2.0, HEIGHT as f32 / 2.0);
        let at = Transform::from_scale(scale, scale);
        let mut paint = Paint { anti_alias: true, ..Paint::default() };

        if let Some(p) = round(x0, y0, w, PILL, PILL / 2.0) {
            // Warnings matter more than what is behind them.
            let shade = if matches!(view.kind, Kind::Problem(_) | Kind::Deaf) { 0.88 } else { SHADE };
            paint.set_color(color(t.back, shade * fade));
            pix.fill_path(&p, &paint, FillRule::Winding, at, None);
        }
        if let Some(p) = round(x0 + 0.5, y0 + 0.5, w - 1.0, PILL - 1.0, PILL / 2.0) {
            paint.set_color(color(t.text, 0.16 * fade));
            pix.stroke_path(&p, &paint, &Stroke { width: 1.0, ..Stroke::default() }, at, None);
        }

        let mut x = x0 + 15.0;
        match &view.kind {
            Kind::Done(_) => {
                let mut p = PathBuilder::new();
                p.move_to(x - 0.5, mid + 0.3);
                p.line_to(x + 2.7, mid + 3.6);
                p.line_to(x + 8.6, mid - 3.4);
                paint.set_color(color(t.green, fade));
                let s = Stroke { width: 1.9, line_cap: LineCap::Round, ..Stroke::default() };
                pix.stroke_path(&p.finish().unwrap(), &paint, &s, at, None);
            }
            k => {
                let (c, a) = match k {
                    Kind::Starting => (t.muted, 0.6),
                    Kind::Listening => (t.red, 0.8 + 0.2 * (life * 3.2).cos()),
                    Kind::Deaf | Kind::Problem(_) => (t.orange, 1.0),
                    _ => (t.accent, 0.55 + 0.45 * (age * 5.0).cos()),
                };
                if let Some(p) = PathBuilder::from_circle(x + 4.0, mid, 3.9) {
                    paint.set_color(color(c, a * fade));
                    pix.fill_path(&p, &paint, FillRule::Winding, at, None);
                }
            }
        }
        x += 8.0 + 10.0;

        if bars {
            // Glide at the microphone's average pace, gently corrected towards where it really is.
            let goal = levels.total as f64 - 1.5;
            self.head += dt as f64 * RATE;
            self.head += (goal - self.head) * ease(dt, 3.0) as f64;
            if (goal - self.head).abs() > 10.0 {
                self.head = goal;
            }
            let edge = self.head.max(0.0) / PER_BAR;
            let still = view.kind != Kind::Listening;
            let (newest, shift) = if still { (0, 0.0) } else { (edge.floor() as i64, edge.fract() as f32) };
            for i in 0..=(WAVE / PITCH) as i64 {
                let left = x + WAVE - BAR - (i as f32 + shift) * PITCH;
                // Bars grow in on the right and fade out on the left.
                let born = if still { 1.0 } else { (i as f32 + shift).min(1.0) };
                let near = ((left - x + PITCH) / (3.0 * PITCH)).clamp(0.0, 1.0);
                let along = (left - x) / WAVE;
                let v = match view.kind {
                    Kind::Finishing => 0.16 + 0.34 * (0.5 + 0.5 * (age * 7.0 - along * 11.0).sin()).powi(2),
                    Kind::Starting => 0.0,
                    _ => levels.bar(newest - i).unwrap_or(0.0) * born,
                };
                let a = if view.kind == Kind::Finishing { 0.45 + 0.5 * v } else { 0.45 + 0.55 * along.clamp(0.0, 1.0) };
                let a = a * near * born * fade;
                let h = BAR + 18.0 * v;
                if a <= 0.0 {
                    continue;
                }
                let centre = left + BAR / 2.0;
                bar(pix, scale, centre, mid, BAR + 2.0, h + 2.0, t.back, 0.5 * a);
                bar(pix, scale, centre, mid, BAR, h, t.accent, a);
            }
            x += bars_w;
        }
        self.label(pix, scale, &label, x, mid, tone, fade);
        if !target.is_empty() {
            self.label(pix, scale, &target, x + label_w + 9.0, mid, t.text, fade);
        }
        // Whatever doesn't fit the pill while it is still growing stays out of sight.
        let edge = ((x0 + w) * scale) as usize + 1;
        let across = pix.width() as usize;
        if edge < across {
            for row in pix.data_mut().chunks_exact_mut(across * 4) {
                row[edge * 4..].fill(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_keep_their_blocks_as_the_recording_grows() {
        let mut l = Levels::default();
        for i in 0..200 {
            l.push(i as f32);
        }
        assert_eq!(l.bar(99), Some(199.0));
        assert_eq!(l.bar(80), Some(161.0));
        assert_eq!((l.bar(100), l.bar(10)), (None, None));
    }
}
