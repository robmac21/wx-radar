//! Weather codes (WMO, as Open-Meteo gives them): words and small drawn
//! icons in the theme's colours.

use gh0st_app::gfx::{Canvas, Color, Theme};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sky {
    Clear,
    Partly,
    Cloudy,
    Fog,
    Drizzle,
    Rain,
    Snow,
    Storm,
}

pub fn sky(code: u32) -> Sky {
    match code {
        0 | 1 => Sky::Clear,
        2 => Sky::Partly,
        3 => Sky::Cloudy,
        45 | 48 => Sky::Fog,
        51..=57 => Sky::Drizzle,
        61..=67 | 80..=82 => Sky::Rain,
        71..=77 | 85 | 86 => Sky::Snow,
        95..=99 => Sky::Storm,
        _ => Sky::Cloudy,
    }
}

pub fn words(code: u32) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mostly clear",
        2 => "Partly cloudy",
        3 => "Cloudy",
        45 | 48 => "Fog",
        51 | 53 | 55 => "Drizzle",
        56 | 57 => "Freezing drizzle",
        61 => "Light rain",
        63 => "Rain",
        65 => "Heavy rain",
        66 | 67 => "Freezing rain",
        71 => "Light snow",
        73 => "Snow",
        75 => "Heavy snow",
        77 => "Snow grains",
        80 | 81 => "Showers",
        82 => "Heavy showers",
        85 | 86 => "Snow showers",
        95 => "Thunderstorms",
        96 | 99 => "Storms, hail",
        _ => "—",
    }
}

/// A line two pixels thick.
fn line(c: &mut Canvas, x0: f32, y0: f32, x1: f32, y1: f32, col: Color) {
    let steps = ((x1 - x0).abs().max((y1 - y0).abs()) * 2.0).ceil().max(1.0) as i32;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        c.circle(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, 0.9, col);
    }
}

fn sun(c: &mut Canvas, x: f32, y: f32, r: f32, col: Color) {
    c.circle(x, y, r * 0.55, col);
    for k in 0..8 {
        let a = k as f32 * std::f32::consts::FRAC_PI_4;
        let (s, co) = a.sin_cos();
        line(c, x + co * r * 0.78, y + s * r * 0.78, x + co * r, y + s * r, col);
    }
}

fn moon(c: &mut Canvas, x: f32, y: f32, r: f32, col: Color, bg: Color) {
    c.circle(x, y, r * 0.7, col);
    c.circle(x + r * 0.35, y - r * 0.25, r * 0.6, bg);
}

/// A cloud filling about 2r wide, its middle at (x, y).
fn cloud(c: &mut Canvas, x: f32, y: f32, r: f32, col: Color) {
    c.circle(x - r * 0.45, y + r * 0.1, r * 0.42, col);
    c.circle(x + r * 0.05, y - r * 0.15, r * 0.55, col);
    c.circle(x + r * 0.55, y + r * 0.12, r * 0.38, col);
    let (l, rr) = ((x - r * 0.45) as i32, (x + r * 0.55) as i32);
    let (top, bot) = ((y + r * 0.1) as i32, (y + r * 0.5) as i32);
    c.fill(gh0st_app::gfx::Rect::new(l, top, rr - l, bot - top), col);
}

/// Draws the icon for `code` centred on (x, y), about 2r across.
pub fn icon(c: &mut Canvas, t: &Theme, code: u32, day: bool, x: i32, y: i32, r: i32) {
    let (x, y, r) = (x as f32, y as f32, r as f32);
    let sunny = t.c.warning;
    let grey = t.c.muted;
    let white = t.c.fg;
    let wet = t.c.info;
    let body = |c: &mut Canvas, col: Color| cloud(c, x, y - r * 0.15, r * 0.95, col);
    match sky(code) {
        Sky::Clear => {
            if day {
                sun(c, x, y, r * 0.9, sunny)
            } else {
                moon(c, x, y, r, white, t.c.bg)
            }
        }
        Sky::Partly => {
            if day {
                sun(c, x - r * 0.35, y - r * 0.35, r * 0.6, sunny);
            } else {
                moon(c, x - r * 0.35, y - r * 0.4, r * 0.65, white, t.c.bg);
            }
            cloud(c, x + r * 0.15, y + r * 0.2, r * 0.75, grey);
        }
        Sky::Cloudy => body(c, grey),
        Sky::Fog => {
            for k in 0..3 {
                let yy = y - r * 0.5 + k as f32 * r * 0.5;
                let inset = if k == 1 { r * 0.2 } else { 0.0 };
                line(c, x - r * 0.85 + inset, yy, x + r * 0.85 - inset, yy, grey);
            }
        }
        Sky::Drizzle | Sky::Rain => {
            body(c, grey);
            let n = if sky(code) == Sky::Rain { 3 } else { 2 };
            for k in 0..n {
                let xx = x - r * 0.45 + k as f32 * r * 0.9 / (n - 1).max(1) as f32;
                line(c, xx, y + r * 0.5, xx - r * 0.2, y + r * 0.95, wet);
            }
        }
        Sky::Snow => {
            body(c, grey);
            for k in 0..3 {
                let xx = x - r * 0.45 + k as f32 * r * 0.45;
                let yy = y + r * 0.62 + if k == 1 { r * 0.25 } else { 0.0 };
                c.circle(xx, yy, r * 0.13, white);
            }
        }
        Sky::Storm => {
            body(c, grey);
            let pts = [(0.15, 0.35), (-0.15, 0.7), (0.1, 0.7), (-0.1, 1.05)];
            for w in pts.windows(2) {
                line(c, x + r * w[0].0, y + r * w[0].1, x + r * w[1].0, y + r * w[1].1, sunny);
            }
        }
    }
}
