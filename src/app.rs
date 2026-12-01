//! The one page: the radar loop full-screen, and the 3-day forecast on Tab.

use crate::config::{Config, Source, ZOOM_MAX, ZOOM_MIN};
use crate::exe;
use crate::helper::{FRAME_H, FRAME_W};
use crate::wx;
use gh0st_app::cycle;
use gh0st_app::gfx::{Canvas, Rect};
use gh0st_app::prelude::*;
use std::path::PathBuf;

const W: usize = FRAME_W as usize;
const H: usize = FRAME_H as usize;
/// Ticks the newest frame stays up before the loop starts again.
const LAST_HOLD: u32 = 3;
/// New radar every 10 minutes, the rate RainViewer makes it.
const REFRESH_MS: u64 = 10 * 60 * 1000;

const C_VIEW: u32 = 1;
const C_PLAY: u32 = 2;
const C_RELOAD: u32 = 3;
const C_ZOOM: u32 = 4;
const C_GPS: u32 = 5;
const C_PLACE: u32 = 6;
const C_UNITS: u32 = 7;

const ASK_PLACE: u32 = 1;

const ZOOM_NAMES: [&str; 5] = ["Continent", "Country", "Wide", "Region", "Local"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Radar,
    Forecast,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Finding {
    Gps,
    Place,
}

struct Frame {
    label: String,
    px: Vec<u16>,
}

#[derive(Default)]
struct Now {
    temp: String,
    feels: String,
    code: u32,
    wind: String,
    humidity: String,
    day: bool,
}

struct Day {
    label: String,
    code: u32,
    hi: String,
    lo: String,
    pop: String,
}

#[derive(Default)]
struct Forecast {
    now: Option<Now>,
    days: Vec<Day>,
    celsius: bool,
    /// When the services were down: the time of the saved copy shown.
    stale: Option<String>,
}

pub struct App {
    dir: PathBuf,
    cfg: Config,
    view: View,
    front: bool,

    // Finding the location.
    loc_job: Option<Job>,
    finding: Finding,
    loc_status: Option<String>,
    loc_err: Option<String>,
    found: Option<(f64, f64, String)>,

    // The radar loop.
    radar_job: Option<Job>,
    radar_status: Option<String>,
    radar_err: Option<String>,
    incoming: Vec<Frame>,
    frames: Vec<Frame>,
    idx: usize,
    dwell: u32,
    playing: bool,
    anim: Option<Timer>,
    marker: (i32, i32),

    // The forecast.
    fc_job: Option<Job>,
    fc_new: Forecast,
    fc: Option<Forecast>,
    fc_err: Option<String>,

    refresh: Option<Timer>,
}

impl App {
    pub fn new() -> Self {
        App {
            dir: PathBuf::new(),
            cfg: Config::default(),
            view: View::Radar,
            front: true,
            loc_job: None,
            finding: Finding::Gps,
            loc_status: None,
            loc_err: None,
            found: None,
            radar_job: None,
            radar_status: None,
            radar_err: None,
            incoming: Vec::new(),
            frames: Vec::new(),
            idx: 0,
            dwell: 0,
            playing: true,
            anim: None,
            marker: (W as i32 / 2, H as i32 / 2),
            fc_job: None,
            fc_new: Forecast::default(),
            fc: None,
            fc_err: None,
            refresh: None,
        }
    }

    fn cache(&self) -> String {
        self.dir.join("cache").to_string_lossy().into_owned()
    }

    // ------------------------------------------------------------ jobs

    fn locate(&mut self, cx: &mut Cx) {
        let exe = exe();
        let baud = self.cfg.gps_baud.to_string();
        self.finding = Finding::Gps;
        self.found = None;
        self.loc_err = None;
        self.loc_status = Some("Looking for a GPS receiver".into());
        self.loc_job = Some(cx.spawn(&[exe.as_str(), "--locate", self.cfg.gps_device.as_str(), baud.as_str()]));
        cx.redraw();
    }

    fn geocode(&mut self, query: &str, cx: &mut Cx) {
        let exe = exe();
        self.finding = Finding::Place;
        self.found = None;
        self.loc_err = None;
        self.loc_status = Some(format!("Looking up {query}"));
        self.loc_job = Some(cx.spawn(&[exe.as_str(), "--geocode", query]));
        cx.redraw();
    }

    fn load_all(&mut self, cx: &mut Cx) {
        self.load_radar(cx);
        self.load_forecast(cx);
    }

    fn load_radar(&mut self, cx: &mut Cx) {
        let Some((lat, lon)) = self.cfg.location() else { return };
        let exe = exe();
        let (lat, lon) = (format!("{lat:.4}"), format!("{lon:.4}"));
        let (z, n) = (self.cfg.zoom.to_string(), self.cfg.frames.to_string());
        let cache = self.cache();
        let (map, key) = (self.cfg.map.clone(), self.cfg.carto_key.clone());
        self.incoming.clear();
        self.radar_err = None;
        self.radar_status = Some("Loading radar".into());
        // A job still running for an older zoom or place is ignored: only
        // the newest one's lines are read.
        self.radar_job = Some(cx.spawn(&[
            exe.as_str(),
            "--radar",
            lat.as_str(),
            lon.as_str(),
            z.as_str(),
            n.as_str(),
            cache.as_str(),
            map.as_str(),
            key.as_str(),
        ]));
        cx.redraw();
    }

    fn load_forecast(&mut self, cx: &mut Cx) {
        let Some((lat, lon)) = self.cfg.location() else { return };
        let exe = exe();
        let (lat, lon) = (format!("{lat:.4}"), format!("{lon:.4}"));
        let unit = if self.cfg.celsius { "c" } else { "f" };
        self.fc_new = Forecast {
            celsius: self.cfg.celsius,
            ..Forecast::default()
        };
        self.fc_err = None;
        let cache = self.cache();
        self.fc_job = Some(cx.spawn(&[
            exe.as_str(),
            "--forecast",
            lat.as_str(),
            lon.as_str(),
            unit,
            cache.as_str(),
        ]));
    }

    /// The loop's timer runs only while it shows something moving.
    fn animate(&mut self, cx: &mut Cx) {
        let want = self.view == View::Radar && self.playing && self.front && self.frames.len() > 1;
        match (want, self.anim) {
            (true, None) => self.anim = Some(cx.every(self.cfg.speed_ms)),
            (false, Some(t)) => {
                cx.cancel(t);
                self.anim = None;
            }
            _ => {}
        }
    }

    fn step(&mut self, d: i32, cx: &mut Cx) {
        if self.frames.is_empty() {
            return;
        }
        self.playing = false;
        self.idx = cycle(self.idx, d, self.frames.len());
        self.animate(cx);
        cx.redraw();
    }

    fn zoom(&mut self, d: i32, cx: &mut Cx) {
        let z = (self.cfg.zoom as i32 + d).clamp(ZOOM_MIN as i32, ZOOM_MAX as i32) as u8;
        if z == self.cfg.zoom {
            cx.toast(if d > 0 { "Closest zoom" } else { "Widest zoom" });
            return;
        }
        self.cfg.zoom = z;
        self.cfg.save(&self.dir);
        self.load_radar(cx);
    }

    fn located(&mut self, lat: f64, lon: f64, name: String, cx: &mut Cx) {
        let moved = match self.cfg.location() {
            // About a kilometre: GPS jitter shouldn't reload everything.
            Some((a, b)) => (a - lat).abs() > 0.01 || (b - lon).abs() > 0.01,
            None => true,
        };
        if self.finding == Finding::Place {
            self.cfg.source = Source::Place;
        }
        self.cfg.lat = Some(lat);
        self.cfg.lon = Some(lon);
        self.cfg.name = name;
        self.cfg.save(&self.dir);
        if moved {
            self.frames.clear();
            self.idx = 0;
            self.fc = None;
            self.load_all(cx);
        }
    }

    fn ask_place(&mut self, cx: &mut Cx) {
        let d = Dialog::text("Set location", "City, ZIP, or lat,lon").line("Like: Boston, MA  ·  19103  ·  40.7,-74.0");
        cx.ask(ASK_PLACE, d);
    }

    // ------------------------------------------------------------ drawing

    fn draw_radar(&self, ui: &mut Ui) {
        let a = ui.area();
        let t = *ui.theme();
        let Some(frame) = self.frames.get(self.idx) else {
            return self.draw_waiting(ui);
        };
        let c = ui.canvas();
        c.blit565(a.x, a.y, W as i32, H as i32, W, &frame.px);

        // You are here: a dot with a thin dark edge, smaller as the map
        // zooms out so it doesn't cover a whole county.
        let (mx, my) = ((a.x + self.marker.0) as f32 + 0.5, (a.y + self.marker.1) as f32 + 0.5);
        let r = match self.cfg.zoom {
            7 => 3.5,
            6 => 3.0,
            5 => 2.5,
            _ => 2.0,
        };
        c.circle(mx, my, r + 1.5, t.c.bg);
        c.circle(mx, my, r, t.c.accent);

        // Place and time on a strip across the top.
        let f = t.f.small;
        let strip = Rect::new(a.x, a.y, a.w, f.line + 4);
        c.fill_alpha(strip, t.c.bg, 170);
        let base = a.y + 2 + f.ascent;
        let time = &frame.label;
        let tw = f.measure(time);
        let right = a.x + a.w - t.m.margin;
        f.draw(c, right - tw, base, time, t.c.fg);
        let name = if self.cfg.name.is_empty() {
            "Radar"
        } else {
            self.cfg.name.as_str()
        };
        f.draw_elided(
            c,
            a.x + t.m.margin,
            base,
            name,
            right - tw - 10 - a.x - t.m.margin,
            t.c.fg,
        );

        // Where the loop is: one tick per frame, the newest on the right.
        let n = self.frames.len() as i32;
        let (gap, tick_w) = (2, 8);
        let span = n * tick_w + (n - 1) * gap;
        let mut x = a.x + (a.w - span) / 2;
        let y = strip.y + strip.h + 2;
        for i in 0..n {
            let col = if i as usize == self.idx { t.c.accent } else { t.c.border };
            c.fill(Rect::new(x, y, tick_w, 3), col);
            x += tick_w + gap;
        }

        // Status and credits just above the chips.
        let foot = a.y + a.h - t.m.hint_h - 4;
        let note = if let Some(s) = &self.radar_status {
            format!("{s}…")
        } else if let (Some(s), Finding::Gps) = (&self.loc_status, self.finding) {
            format!("GPS: {s}…")
        } else if let Some(e) = &self.radar_err {
            e.clone()
        } else if !self.playing {
            "Paused  ·  ←/→ step".to_string()
        } else {
            String::new()
        };
        let credit = if self.cfg.map == "carto" {
            "RainViewer · ©OSM ©CARTO"
        } else {
            "RainViewer · ©OpenStreetMap"
        };
        let cw = f.measure(credit);
        let row = Rect::new(a.x, foot - f.ascent - 2, a.w, f.line + 2);
        c.fill_alpha(row, t.c.bg, 150);
        f.draw(c, right - cw, foot, credit, t.c.muted);
        if !note.is_empty() {
            let tone = if self.radar_err.is_some() && self.radar_status.is_none() {
                t.c.warning
            } else {
                t.c.fg
            };
            f.draw_elided(
                c,
                a.x + t.m.margin,
                foot,
                &note,
                right - cw - 10 - a.x - t.m.margin,
                tone,
            );
        }
    }

    /// No picture yet: what's happening, or what to do.
    fn draw_waiting(&self, ui: &mut Ui) {
        let a = ui.area();
        let t = *ui.theme();
        ui.canvas().fill(a, t.c.bg);
        // Keep the message clear of the chips at the foot.
        ui.space(t.m.bar_h);
        if self.cfg.location().is_none() {
            if let Some(s) = &self.loc_status {
                ui.message("globe", &format!("{s}…"));
            } else {
                let why = self.loc_err.as_deref().unwrap_or("Radar needs to know where you are");
                ui.notice(
                    "globe",
                    Some(Tone::Info),
                    "Where are you?",
                    why,
                    &[("L", "set location"), ("G", "GPS")],
                );
            }
        } else if let Some(e) = self.radar_err.as_deref().filter(|_| self.radar_status.is_none()) {
            ui.notice("cloud", Some(Tone::Warning), "No radar", e, &[("R", "try again")]);
        } else {
            let s = self.radar_status.as_deref().unwrap_or("Loading radar");
            ui.message("cloud", &format!("{s}…"));
        }
    }

    fn draw_forecast(&self, ui: &mut Ui) {
        let a = ui.area();
        let t = *ui.theme();
        let Some(fc) = &self.fc else {
            if self.cfg.location().is_none() {
                return self.draw_waiting(ui);
            }
            match &self.fc_err {
                Some(e) if self.fc_job.is_none() => {
                    ui.notice("cloud", Some(Tone::Warning), "No forecast", e, &[("R", "try again")])
                }
                _ => ui.message("sun", "Getting the forecast…"),
            }
            return;
        };
        let deg = "°";
        let c: &mut Canvas = ui.canvas();
        let m = t.m.margin + 2;

        // Now: icon, temperature, then the details.
        let top = a.y + 4;
        if let Some(now) = &fc.now {
            wx::icon(c, &t, now.code, now.day, a.x + m + 16, top + 18, 15);
            let big = t.f.big;
            let tx = a.x + m + 38;
            let end = big.draw(c, tx, top + big.ascent + 2, &format!("{}{deg}", now.temp), t.c.fg);
            let x2 = end + 10;
            let b = t.f.body_bold;
            b.draw_elided(c, x2, top + b.ascent, wx::words(now.code), a.x + a.w - m - x2, t.c.fg);
            let s = t.f.small;
            let wind = if fc.celsius { "km/h" } else { "mph" };
            let line = format!("Feels {}{deg} · {} {wind} · {}%", now.feels, now.wind, now.humidity);
            s.draw_elided(c, x2, top + b.line + s.ascent, &line, a.x + a.w - m - x2, t.c.soft());
        }

        // Three days, one card each.
        let gap = 5;
        let cy = top + 42;
        let ch = a.y + a.h - cy - 4;
        let cw = (a.w - 2 * m - 2 * gap) / 3;
        for (i, d) in fc.days.iter().take(3).enumerate() {
            let x = a.x + m + i as i32 * (cw + gap);
            let card = Rect::new(x, cy, cw, ch);
            c.pane(card, t.m.radius, t.c.surface);
            let sb = t.f.small_bold;
            let lw = sb.measure(&d.label);
            sb.draw(c, x + (cw - lw) / 2, cy + 3 + sb.ascent, &d.label, t.c.soft());
            let iy = cy + 3 + sb.line + 12;
            wx::icon(c, &t, d.code, true, x + cw / 2, iy, 12);
            let body = t.f.body_bold;
            let temps = format!("{}{deg} / {}{deg}", d.hi, d.lo);
            let tw = body.measure(&temps);
            let ty = iy + 14 + body.ascent;
            body.draw(c, x + (cw - tw) / 2, ty, &temps, t.c.fg);
            if d.pop != "-" {
                let s = t.f.small;
                let rain = format!("Rain {}%", d.pop);
                let rw = s.measure(&rain);
                let col = if d.pop.parse::<u32>().unwrap_or(0) >= 40 {
                    t.c.info
                } else {
                    t.c.muted
                };
                s.draw(c, x + (cw - rw) / 2, (ty + 3 + s.ascent).min(cy + ch - 3), &rain, col);
            }
        }
    }
}

impl Page for App {
    fn title(&self) -> &str {
        match self.view {
            View::Radar => "Radar",
            View::Forecast => "Forecast",
        }
    }

    fn icon(&self) -> &str {
        "cloud"
    }

    fn context(&self) -> Option<&str> {
        (!self.cfg.name.is_empty()).then_some(self.cfg.name.as_str())
    }

    fn status(&self) -> Option<(&str, Tone)> {
        if self.view == View::Forecast && self.fc.as_ref().map(|f| f.stale.is_some()).unwrap_or(false) {
            Some(("OLD", Tone::Warning))
        } else if self.loc_job.is_some() && self.finding == Finding::Gps {
            Some(("GPS…", Tone::Info))
        } else if self.cfg.source == Source::Gps && self.cfg.location().is_some() {
            Some(("GPS", Tone::Ok))
        } else {
            None
        }
    }

    fn about(&self) -> &str {
        "Animated rain and snow radar for the last 1-2 hours around you, and a 3-day forecast on Tab. \
         Left and Right step through the frames; Up and Down zoom. \
         Location comes from a GPS receiver (a USB or serial NMEA GPS, or gpsd), or a place you set with L. \
         Radar: RainViewer (rainviewer.com). Map: © OpenStreetMap contributors (© CARTO with map=carto). \
         Forecast: Open-Meteo.com. Place names: Open-Meteo and OpenStreetMap Nominatim."
    }

    fn bars(&self) -> Bars {
        match self.view {
            // The map takes the whole screen; the chips lie over its foot.
            View::Radar => Bars::actions().over(),
            View::Forecast => Bars::top(),
        }
    }

    fn start(&mut self, cx: &mut Cx) {
        self.dir = cx.data_dir();
        // Carry settings over from when this app was called Radar Zero.
        let old = self.dir.with_file_name("radar-zero").join("radar.conf");
        let new = self.dir.join("radar.conf");
        if !new.exists() && old.exists() {
            let _ = std::fs::copy(&old, &new);
        }
        self.cfg = Config::load(&self.dir);
        if self.cfg.location().is_some() {
            self.load_all(cx);
        }
        if self.cfg.source == Source::Gps {
            self.locate(cx);
        }
        self.refresh = Some(cx.every(REFRESH_MS));
    }

    fn draw(&self, ui: &mut Ui) {
        match self.view {
            View::Radar => self.draw_radar(ui),
            View::Forecast => self.draw_forecast(ui),
        }
    }

    fn commands(&self, c: &mut Commands) {
        let radar = self.view == View::Radar;
        c.group("View");
        c.add(if radar {
            Command::action(C_VIEW, "3-day forecast")
                .keys("tab")
                .chip(5, "sun", "3-Day")
        } else {
            Command::action(C_VIEW, "Radar").keys("tab").chip(5, "globe", "Radar")
        });
        let play = Command::action(C_PLAY, if self.playing { "Pause loop" } else { "Play loop" }).keys("space");
        let play = match (radar, self.playing) {
            (false, _) => play,
            (true, true) => play.chip(6, "pause", "Pause"),
            (true, false) => play.chip(6, "play", "Play"),
        };
        c.add(play.enabled(radar && self.frames.len() > 1));
        c.add(
            Command::action(C_RELOAD, "Reload")
                .keys("r")
                .chip(7, "refresh-cw", "Reload"),
        );
        let zi = (self.cfg.zoom - ZOOM_MIN) as usize;
        c.add(Command::choice(C_ZOOM, "Radar zoom", ZOOM_NAMES[zi.min(ZOOM_NAMES.len() - 1)]).keys("- ="));
        c.group("Location");
        c.add(Command::action(C_GPS, "Use GPS").keys("g"));
        c.add(Command::action(C_PLACE, "Set location").keys("l").opens());
        c.group("Units");
        c.add(Command::toggle(C_UNITS, "Celsius", self.cfg.celsius).keys("u"));
    }

    fn command(&mut self, id: u32, step: Step, cx: &mut Cx) {
        match id {
            C_VIEW => {
                self.view = if self.view == View::Radar {
                    View::Forecast
                } else {
                    View::Radar
                };
                if self.view == View::Forecast && self.fc.is_none() && self.fc_job.is_none() {
                    self.load_forecast(cx);
                }
            }
            C_PLAY => {
                self.playing = !self.playing;
                self.dwell = 0;
            }
            C_RELOAD => {
                if self.cfg.location().is_none() {
                    self.ask_place(cx);
                } else {
                    self.load_all(cx);
                }
            }
            C_ZOOM => self.zoom(if step == Step::Prev { -1 } else { 1 }, cx),
            C_GPS => {
                self.cfg.source = Source::Gps;
                self.cfg.save(&self.dir);
                self.locate(cx);
            }
            C_PLACE => self.ask_place(cx),
            C_UNITS => {
                self.cfg.celsius = !self.cfg.celsius;
                self.cfg.save(&self.dir);
                self.load_forecast(cx);
            }
            _ => {}
        }
        self.animate(cx);
        cx.redraw();
    }

    fn key(&mut self, key: Key, cx: &mut Cx) {
        if self.view != View::Radar {
            return;
        }
        match key {
            Key::Left => self.step(-1, cx),
            Key::Right => self.step(1, cx),
            Key::Up => self.zoom(1, cx),
            Key::Down => self.zoom(-1, cx),
            Key::Enter if self.cfg.location().is_none() => self.ask_place(cx),
            _ => {}
        }
    }

    fn back(&mut self, cx: &mut Cx) -> bool {
        // Esc on the forecast goes back to the radar first.
        if self.view == View::Forecast {
            self.view = View::Radar;
            self.animate(cx);
            cx.redraw();
            return false;
        }
        true
    }

    fn answer(&mut self, id: u32, answer: Answer, cx: &mut Cx) {
        if let (ASK_PLACE, Answer::Yes(text)) = (id, answer) {
            let q = text.trim().to_string();
            if !q.is_empty() {
                self.geocode(&q, cx);
            }
        }
    }

    fn timer(&mut self, timer: Timer, cx: &mut Cx) {
        if Some(timer) == self.anim {
            let n = self.frames.len();
            if n > 1 {
                if self.dwell > 0 {
                    self.dwell -= 1;
                } else {
                    self.idx = (self.idx + 1) % n;
                    if self.idx == n - 1 {
                        self.dwell = LAST_HOLD;
                    }
                }
            }
            cx.redraw();
        } else if Some(timer) == self.refresh {
            if self.radar_job.is_none() {
                self.load_all(cx);
            }
        }
    }

    fn job(&mut self, job: Job, event: JobEvent, cx: &mut Cx) {
        if Some(job) == self.loc_job {
            match event {
                JobEvent::Line(line) => {
                    let p: Vec<&str> = line.split('\t').collect();
                    match p.as_slice() {
                        ["status", s, ..] => self.loc_status = Some(s.to_string()),
                        ["loc", lat, lon, name, ..] => {
                            if let (Ok(a), Ok(b)) = (lat.parse(), lon.parse()) {
                                self.found = Some((a, b, name.to_string()));
                            }
                        }
                        ["err", e, ..] => self.loc_err = Some(e.to_string()),
                        _ => {}
                    }
                }
                JobEvent::Done(_) => {
                    self.loc_job = None;
                    self.loc_status = None;
                    match self.found.take() {
                        Some((lat, lon, name)) => {
                            if self.finding == Finding::Place {
                                cx.toast_tone(Tone::Ok, &name);
                            } else {
                                cx.toast_tone(Tone::Ok, &format!("GPS fix: {name}"));
                            }
                            self.located(lat, lon, name, cx);
                        }
                        None => {
                            let e = self
                                .loc_err
                                .clone()
                                .unwrap_or_else(|| "Couldn't find the location".into());
                            if self.finding == Finding::Place {
                                cx.toast_tone(Tone::Critical, &e);
                            } else if self.cfg.location().is_some() {
                                // Keep the last place; say why it didn't move.
                                cx.toast(&e);
                            }
                        }
                    }
                }
            }
        } else if Some(job) == self.radar_job {
            match event {
                JobEvent::Line(line) => {
                    let p: Vec<&str> = line.split('\t').collect();
                    match p.as_slice() {
                        ["status", s, ..] => self.radar_status = Some(s.to_string()),
                        ["marker", x, y, ..] => {
                            if let (Ok(x), Ok(y)) = (x.parse(), y.parse()) {
                                self.marker = (x, y);
                            }
                        }
                        ["frame", _time, label, path, ..] => {
                            if let Some(px) = read565(path) {
                                self.incoming.push(Frame {
                                    label: label.to_string(),
                                    px,
                                });
                            }
                        }
                        ["err", e, ..] => self.radar_err = Some(e.to_string()),
                        _ => {}
                    }
                }
                JobEvent::Done(_) => {
                    self.radar_job = None;
                    self.radar_status = None;
                    if !self.incoming.is_empty() {
                        self.frames = std::mem::take(&mut self.incoming);
                        // Open on the newest picture; the loop goes on from there.
                        self.idx = self.frames.len() - 1;
                        self.dwell = LAST_HOLD;
                        self.radar_err = None;
                    } else if self.radar_err.is_none() {
                        self.radar_err = Some("No radar came back".into());
                    }
                    self.animate(cx);
                }
            }
        } else if Some(job) == self.fc_job {
            match event {
                JobEvent::Line(line) => {
                    let p: Vec<&str> = line.split('\t').collect();
                    match p.as_slice() {
                        ["now", temp, feels, code, wind, hum, day, ..] => {
                            self.fc_new.now = Some(Now {
                                temp: temp.to_string(),
                                feels: feels.to_string(),
                                code: code.parse().unwrap_or(3),
                                wind: wind.to_string(),
                                humidity: hum.to_string(),
                                day: *day != "0",
                            })
                        }
                        ["day", label, code, hi, lo, pop, ..] => self.fc_new.days.push(Day {
                            label: label.to_string(),
                            code: code.parse().unwrap_or(3),
                            hi: hi.to_string(),
                            lo: lo.to_string(),
                            pop: pop.to_string(),
                        }),
                        ["stale", when, ..] => self.fc_new.stale = Some(when.to_string()),
                        ["err", e, ..] => self.fc_err = Some(e.to_string()),
                        _ => {}
                    }
                }
                JobEvent::Done(_) => {
                    self.fc_job = None;
                    if !self.fc_new.days.is_empty() {
                        if let Some(when) = &self.fc_new.stale {
                            cx.toast_tone(
                                Tone::Warning,
                                &format!("Forecast services are down; showing the {when} forecast"),
                            );
                        }
                        self.fc = Some(std::mem::take(&mut self.fc_new));
                    } else if self.fc_err.is_none() {
                        self.fc_err = Some("No forecast came back".into());
                    }
                }
            }
        }
        cx.redraw();
    }

    fn front(&mut self, front: bool, cx: &mut Cx) {
        self.front = front;
        self.animate(cx);
    }

    fn network_changed(&mut self, cx: &mut Cx) {
        // Back online after a failure: try again by itself.
        if self.radar_err.is_some() && self.radar_job.is_none() && self.cfg.location().is_some() {
            self.load_all(cx);
        }
    }
}

/// A frame file the helper wrote: raw RGB565, little-endian.
fn read565(path: &str) -> Option<Vec<u16>> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() != W * H * 2 {
        return None;
    }
    Some(
        bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect(),
    )
}
