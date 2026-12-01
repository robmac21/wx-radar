//! Blocking work, run as a child process of the UI (`cx.spawn`), so the UI
//! never waits. Downloads go through `curl` and pictures through `ffmpeg`,
//! both already on Gh0st OS, so the app links no TLS or image library.
//!
//! Output lines (tab separated):
//!   status <text>                             progress, for the UI to show
//!   loc    <lat> <lon> <name>                 from --locate / --geocode
//!   frame  <unix time> <label> <file>         from --radar, oldest first
//!   marker <x> <y>                            where the location is on a frame
//!   now    <temp> <feels> <code> <wind> <humidity> <is_day>
//!   day    <label> <code> <hi> <lo> <rain %|-> <wind>
//!   asof   <label>                            when the forecast was made
//!   err    <message>                          on failure

use crate::json::{self, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const UA: &str = "wx-radar/0.1 (+https://github.com/robmac21/wx-radar)";
const TILE: i64 = 256;
pub const FRAME_W: i64 = 320;
pub const FRAME_H: i64 = 170;
/// How long downloaded radar and finished frames stay in the cache.
const KEEP_SECS: u64 = 4 * 3600;

pub fn main(args: &[String]) -> i32 {
    let a = |i: usize| args.get(i).map(|s| s.as_str()).unwrap_or("");
    let result = match a(0) {
        "--radar" => radar(a(1), a(2), a(3), a(4), a(5), a(6), a(7)),
        "--forecast" => forecast(a(1), a(2), a(3) == "c", a(4)),
        "--geocode" => geocode(&args[1..].join(" ")),
        "--locate" => locate(a(1), a(2)),
        other => Err(format!("unknown option {other}")),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            say(&["err", &e]);
            1
        }
    }
}

/// Prints one protocol line. Tabs and newlines would break it.
fn say(fields: &[&str]) {
    let parts: Vec<String> = fields.iter().map(|f| f.replace(['\t', '\n', '\r'], " ")).collect();
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", parts.join("\t"));
    let _ = out.flush();
}

fn num(s: &str, what: &str) -> Result<f64, String> {
    s.trim().parse::<f64>().map_err(|_| format!("bad {what}: {s}"))
}

// ---------------------------------------------------------------- downloads

/// GET one URL with curl. Errors read like curl's own, shortened.
fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--compressed",
            "--max-time",
            "20",
            "--retry",
            "3",
            "--retry-delay",
            "2",
            "-A",
            UA,
            url,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("curl is missing ({e})"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim().trim_start_matches("curl: ");
    Err(match out.status.code() {
        Some(6) | Some(7) => "No internet connection".to_string(),
        Some(28) => "The weather service timed out".to_string(),
        _ if err.contains("429") => "The weather service is busy (too many requests); try again soon".to_string(),
        _ if [" 500", " 502", " 503", " 504"].iter().any(|c| err.contains(c)) => {
            "The weather service is down for the moment; try again in a few minutes".to_string()
        }
        _ if err.is_empty() => "Download failed".to_string(),
        _ => format!("Download failed: {err}"),
    })
}

fn fetch_json(url: &str) -> Result<Value, String> {
    json::parse(&fetch(url)?).map_err(|_| "The weather service sent an unreadable reply".to_string())
}

fn is_png(path: &Path) -> bool {
    let mut head = [0u8; 8];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .map(|_| head == *b"\x89PNG\r\n\x1a\n")
        .unwrap_or(false)
}

/// Downloads many files with one curl, two at a time (OpenStreetMap's tile
/// policy asks for no more). A file lands under
/// its name only once it is a whole PNG, so a failed or partial download
/// never poisons the cache.
fn fetch_pngs(jobs: &[(String, PathBuf)]) {
    if jobs.is_empty() {
        return;
    }
    let pid = std::process::id();
    let mut args: Vec<String> = [
        "-fsS",
        "--parallel",
        "--parallel-max",
        "2",
        "--max-time",
        "30",
        "--retry",
        "2",
        "-A",
        UA,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let mut parts = Vec::new();
    for (url, path) in jobs {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let part = path.with_extension(format!("part{pid}"));
        args.push(url.clone());
        args.push("-o".into());
        args.push(part.to_string_lossy().into_owned());
        parts.push((part, path));
    }
    let _ = Command::new("curl")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    for (part, path) in parts {
        if is_png(&part) {
            let _ = std::fs::rename(&part, path);
        } else {
            let _ = std::fs::remove_file(&part);
        }
    }
}

/// Percent-encodes a query value.
fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------- time

/// "3:40 PM" in the device's time zone.
fn clock(t: u64) -> String {
    // SAFETY: localtime_r fills the zeroed struct we pass and keeps nothing.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let tt = t as libc::time_t;
        libc::localtime_r(&tt, &mut tm);
        tm
    };
    hm12(tm.tm_hour as u32, tm.tm_min as u32)
}

fn hm12(h: u32, m: u32) -> String {
    let (h12, ap) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    format!("{h12}:{m:02} {ap}")
}

/// Day of the week of a "YYYY-MM-DD" date, 0 = Sunday (Sakamoto's method).
fn weekday(date: &str) -> Option<usize> {
    let mut it = date.split('-').map(|p| p.parse::<i64>());
    let (mut y, m, d) = (it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?);
    if !(1..=12).contains(&m) {
        return None;
    }
    const T: [i64; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    if m < 3 {
        y -= 1;
    }
    Some(((y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d) % 7) as usize)
}

// ---------------------------------------------------------------- map math

/// Web Mercator: the location in world pixels at zoom `z`, 256-pixel tiles.
pub fn world_px(lat: f64, lon: f64, z: u8) -> (f64, f64) {
    let n = (TILE << z) as f64;
    let lat = lat.clamp(-85.0511, 85.0511).to_radians();
    let x = (lon + 180.0) / 360.0 * n;
    let y = (1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / std::f64::consts::PI) / 2.0 * n;
    (x, y)
}

/// The tiles under a frame centred on (lat, lon): the first tile's column
/// and row, how many of each, and where the frame starts inside them.
#[derive(Debug, PartialEq)]
pub struct View {
    pub z: u8,
    pub tx0: i64,
    pub ty0: i64,
    pub cols: i64,
    pub rows: i64,
    pub off_x: i64,
    pub off_y: i64,
    /// The location on the frame.
    pub mark_x: i64,
    pub mark_y: i64,
    /// The frame's top-left in world pixels: names the cached frames.
    pub px0: i64,
    pub py0: i64,
}

pub fn view(lat: f64, lon: f64, z: u8) -> View {
    let (wx, wy) = world_px(lat, lon, z);
    let px0 = (wx - (FRAME_W / 2) as f64).round() as i64;
    let py0 = (wy - (FRAME_H / 2) as f64).round() as i64;
    let tx0 = px0.div_euclid(TILE);
    let ty0 = py0.div_euclid(TILE);
    let off_x = px0 - tx0 * TILE;
    let off_y = py0 - ty0 * TILE;
    View {
        z,
        tx0,
        ty0,
        cols: (off_x + FRAME_W + TILE - 1) / TILE,
        rows: (off_y + FRAME_H + TILE - 1) / TILE,
        off_x,
        off_y,
        mark_x: (wx - px0 as f64).round() as i64,
        mark_y: (wy - py0 as f64).round() as i64,
        px0,
        py0,
    }
}

impl View {
    /// Each tile in reading order: (x, y), x wrapped round the world, or
    /// None above the top or below the bottom of the map.
    pub fn tiles(&self) -> Vec<Option<(i64, i64)>> {
        let n = 1i64 << self.z;
        let mut out = Vec::new();
        for r in 0..self.rows {
            for c in 0..self.cols {
                let y = self.ty0 + r;
                out.push((0..n).contains(&y).then(|| ((self.tx0 + c).rem_euclid(n), y)));
            }
        }
        out
    }
}

// ---------------------------------------------------------------- radar

/// The map under the radar.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Basemap {
    /// OpenStreetMap's own tiles, darkened here to sit behind the radar.
    Osm,
    /// CARTO Dark Matter: needs a (free) key since 2026.
    Carto,
}

/// --radar LAT LON ZOOM FRAMES CACHE_DIR [osm|carto] [CARTO_KEY]
fn radar(lat: &str, lon: &str, z: &str, frames: &str, cache: &str, map: &str, key: &str) -> Result<(), String> {
    let map = if map == "carto" && !key.trim().is_empty() {
        Basemap::Carto
    } else {
        Basemap::Osm
    };
    let tag = if map == Basemap::Carto { "carto" } else { "osm" };
    let (lat, lon) = (num(lat, "latitude")?, num(lon, "longitude")?);
    let z: u8 = z
        .parse()
        .unwrap_or(6)
        .clamp(crate::config::ZOOM_MIN, crate::config::ZOOM_MAX);
    let frames: usize = frames.parse().unwrap_or(10).clamp(2, 13);
    let cache = PathBuf::from(cache);
    std::fs::create_dir_all(cache.join("frames")).map_err(|e| format!("Can't write the cache: {e}"))?;
    prune(&cache);
    // Version 0.1.0 kept CARTO tiles here; without a key they carry a watermark.
    let _ = std::fs::remove_dir_all(cache.join("base"));

    say(&["status", "Checking for new radar"]);
    let maps = fetch_json("https://api.rainviewer.com/public/weather-maps.json")?;
    let host = maps["host"]
        .as_str()
        .unwrap_or("https://tilecache.rainviewer.com")
        .to_string();
    let mut past: Vec<(u64, String)> = maps["radar"]["past"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| Some((f["time"].as_u64()?, f["path"].as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    if past.is_empty() {
        return Err("RainViewer has no radar right now".into());
    }
    past.sort();
    let past = &past[past.len().saturating_sub(frames)..];

    let v = view(lat, lon, z);
    let tiles = v.tiles();
    let empty = plain_tile(&cache, "empty.png", "black@0.0")?;
    let blank = plain_tile(&cache, "blank.png", "0x0e1116")?;

    // Fetch what isn't cached: the map once, radar once per frame.
    let base_path = |x: i64, y: i64| cache.join(format!("maps/{tag}/{z}/{x}/{y}.png"));
    let radar_path = |t: u64, x: i64, y: i64| cache.join(format!("radar/{t}/{z}/{x}/{y}.png"));
    let frame_path = |t: u64| cache.join(format!("frames/{tag}_{z}_{}_{}_{t}.565", v.px0, v.py0));
    let mut want = Vec::new();
    for (i, xy) in tiles.iter().flatten().enumerate() {
        let (x, y) = *xy;
        let p = base_path(x, y);
        if !p.exists() {
            let url = match map {
                Basemap::Osm => format!("https://tile.openstreetmap.org/{z}/{x}/{y}.png"),
                Basemap::Carto => {
                    let s = ["a", "b", "c", "d"][i % 4];
                    format!(
                        "https://{s}.basemaps.cartocdn.com/rastertiles/dark_all/{z}/{x}/{y}.png?key={}",
                        enc(key.trim())
                    )
                }
            };
            want.push((url, p));
        }
    }
    for (t, path) in past {
        if frame_path(*t).exists() {
            continue;
        }
        for &(x, y) in tiles.iter().flatten() {
            let p = radar_path(*t, x, y);
            if !p.exists() {
                want.push((format!("{host}{path}/256/{z}/{x}/{y}/2/1_1.png"), p));
            }
        }
    }
    if !want.is_empty() {
        say(&["status", &format!("Downloading {} map pieces", want.len())]);
        fetch_pngs(&want);
    }

    say(&["marker", &v.mark_x.to_string(), &v.mark_y.to_string()]);
    let mut made = 0;
    for (i, (t, _)) in past.iter().enumerate() {
        let out = frame_path(*t);
        if !out.exists() {
            say(&["status", &format!("Drawing frame {} of {}", i + 1, past.len())]);
            let base: Vec<PathBuf> = tiles
                .iter()
                .map(|xy| match xy {
                    Some((x, y)) if base_path(*x, *y).exists() => base_path(*x, *y),
                    _ => blank.clone(),
                })
                .collect();
            let mut layer = Vec::new();
            let mut whole = true;
            for xy in &tiles {
                match xy {
                    Some((x, y)) => {
                        let p = radar_path(*t, *x, *y);
                        whole &= p.exists();
                        layer.push(p);
                    }
                    None => layer.push(empty.clone()),
                }
            }
            // A frame with a hole would show rain stopping where it didn't.
            if !whole || compose(&v, &base, &layer, &out, map == Basemap::Osm).is_err() {
                continue;
            }
            // Its tiles are in the frame now.
            let _ = std::fs::remove_dir_all(cache.join(format!("radar/{t}/{z}")));
            let _ = std::fs::remove_dir(cache.join(format!("radar/{t}")));
        }
        say(&["frame", &t.to_string(), &clock(*t), &out.to_string_lossy()]);
        made += 1;
    }
    if made == 0 {
        return Err("Couldn't download the radar; try again in a minute".into());
    }
    Ok(())
}

/// A 256x256 tile of one colour, made once.
fn plain_tile(cache: &Path, name: &str, colour: &str) -> Result<PathBuf, String> {
    let p = cache.join(name);
    if !is_png(&p) {
        let ok = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!("color=c={colour}:s=256x256,format=rgba"))
            .args(["-frames:v", "1"])
            .arg(&p)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return Err("ffmpeg is missing or failed".into());
        }
    }
    Ok(p)
}

/// The xstack layout for a grid of 256-pixel tiles.
pub fn layout(cols: i64, rows: i64) -> String {
    let mut cells = Vec::new();
    for r in 0..rows {
        for c in 0..cols {
            cells.push(format!("{}_{}", c * TILE, r * TILE));
        }
    }
    cells.join("|")
}

/// Stitches the map and the radar, lays one on the other, cuts out the
/// frame and writes it as raw RGB565, ready for blit565.
fn compose(v: &View, base: &[PathBuf], layer: &[PathBuf], out: &Path, darken: bool) -> Result<(), String> {
    let n = base.len();
    let lay = layout(v.cols, v.rows);
    let mut args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for p in base.iter().chain(layer) {
        args.push("-i".into());
        args.push(p.to_string_lossy().into_owned());
    }
    let ins = |from: usize| (from..from + n).map(|i| format!("[{i}]")).collect::<String>();
    // OpenStreetMap is a light map: invert it and turn the hues back, the
    // usual "dark mode" trick, so water stays blue-ish and labels go light.
    let dark = if darken {
        ",negate,hue=h=180:s=0.45,eq=brightness=0.05:contrast=0.85"
    } else {
        ""
    };
    let graph = format!(
        "{}xstack=inputs={n}:layout={lay},format=rgb24{dark}[b];\
         {}xstack=inputs={n}:layout={lay},format=rgba[r];\
         [b][r]overlay=0:0,crop={FRAME_W}:{FRAME_H}:{}:{},format=rgb565le",
        ins(0),
        ins(n),
        v.off_x,
        v.off_y
    );
    let tmp = out.with_extension(format!("part{}", std::process::id()));
    args.extend([
        "-filter_complex".into(),
        graph,
        "-frames:v".into(),
        "1".into(),
        "-f".into(),
        "rawvideo".into(),
    ]);
    args.push(tmp.to_string_lossy().into_owned());
    let ok = Command::new("ffmpeg")
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    if ok && size == (FRAME_W * FRAME_H * 2) as u64 {
        std::fs::rename(&tmp, out).map_err(|e| e.to_string())
    } else {
        let _ = std::fs::remove_file(&tmp);
        Err("ffmpeg couldn't draw the frame".into())
    }
}

/// Drops radar and frames older than KEEP_SECS. The map tiles stay: they
/// don't change.
fn prune(cache: &Path) {
    let old = |p: &Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|age| age.as_secs() > KEEP_SECS)
            .unwrap_or(false)
    };
    for sub in ["frames", "radar"] {
        let Ok(dir) = std::fs::read_dir(cache.join(sub)) else {
            continue;
        };
        for e in dir.flatten() {
            let p = e.path();
            if old(&p) {
                let _ = if p.is_dir() {
                    std::fs::remove_dir_all(&p)
                } else {
                    std::fs::remove_file(&p)
                };
            }
        }
    }
}

// ---------------------------------------------------------------- forecast

type Lines = Vec<Vec<String>>;

/// --forecast LAT LON f|c [CACHE_DIR]: Open-Meteo first; for a US place the
/// National Weather Service if Open-Meteo is down; else the last forecast
/// that came through (up to a day old), marked as such.
fn forecast(lat: &str, lon: &str, celsius: bool, cache: &str) -> Result<(), String> {
    let (lat, lon) = (num(lat, "latitude")?, num(lon, "longitude")?);
    let key = format!("{lat:.2},{lon:.2},{}", if celsius { "c" } else { "f" });
    let file = (!cache.is_empty()).then(|| PathBuf::from(cache).join("forecast.txt"));
    let first = open_meteo_forecast(lat, lon, celsius);
    let got = match first {
        Ok(lines) => Ok(lines),
        Err(e) => nws_forecast(lat, lon, celsius).map_err(|_| e),
    };
    match got {
        Ok(lines) => {
            if let Some(f) = &file {
                save_forecast(f, &key, &lines);
            }
            print_lines(&lines);
            Ok(())
        }
        Err(e) => match file.as_deref().and_then(|f| load_forecast(f, &key)) {
            Some((when, lines)) => {
                print_lines(&lines);
                say(&["stale", &clock(when)]);
                Ok(())
            }
            None => Err(e),
        },
    }
}

fn print_lines(lines: &Lines) {
    for l in lines {
        let refs: Vec<&str> = l.iter().map(|s| s.as_str()).collect();
        say(&refs);
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn save_forecast(file: &Path, key: &str, lines: &Lines) {
    let mut text = format!("{key}\t{}\n", unix_now());
    for l in lines {
        text.push_str(&l.join("\t"));
        text.push('\n');
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, text);
}

/// The saved forecast for this place and unit, if under a day old.
fn load_forecast(file: &Path, key: &str) -> Option<(u64, Lines)> {
    let text = std::fs::read_to_string(file).ok()?;
    let mut it = text.lines();
    let (k, when) = it.next()?.split_once('\t')?;
    let when: u64 = when.parse().ok()?;
    if k != key || unix_now().saturating_sub(when) > 24 * 3600 {
        return None;
    }
    let lines: Lines = it
        .filter(|l| !l.is_empty())
        .map(|l| l.split('\t').map(String::from).collect())
        .collect();
    lines
        .iter()
        .any(|l| l.first().map(|s| s == "day").unwrap_or(false))
        .then_some((when, lines))
}

fn day_label(i: usize, date: &str) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    if i == 0 {
        "Today".to_string()
    } else {
        weekday(date).map(|w| DAYS[w].to_string()).unwrap_or_else(|| "?".into())
    }
}

fn round(x: Option<f64>) -> String {
    x.map(|n| format!("{}", n.round() as i64)).unwrap_or_else(|| "-".into())
}

/// Open-Meteo (no key): now and three days.
fn open_meteo_forecast(lat: f64, lon: f64, celsius: bool) -> Result<Lines, String> {
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}\
         &current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m,is_day\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,wind_speed_10m_max\
         &temperature_unit={}&wind_speed_unit={}&timezone=auto&forecast_days=3",
        if celsius { "celsius" } else { "fahrenheit" },
        if celsius { "kmh" } else { "mph" },
    );
    let v = fetch_json(&url)?;
    if let Some(reason) = v["reason"].as_str() {
        return Err(format!("Open-Meteo: {reason}"));
    }
    let f = |x: &Value| round(x.as_f64());
    let mut out: Lines = Vec::new();
    let c = &v["current"];
    if !c.is_null() {
        out.push(vec![
            "now".into(),
            f(&c["temperature_2m"]),
            f(&c["apparent_temperature"]),
            f(&c["weather_code"]),
            f(&c["wind_speed_10m"]),
            f(&c["relative_humidity_2m"]),
            f(&c["is_day"]),
        ]);
    }
    let d = &v["daily"];
    let col = |k: &str| d[k].as_array().cloned().unwrap_or_default();
    let (dates, codes, hi, lo, pop, wind) = (
        col("time"),
        col("weather_code"),
        col("temperature_2m_max"),
        col("temperature_2m_min"),
        col("precipitation_probability_max"),
        col("wind_speed_10m_max"),
    );
    for (i, date) in dates.iter().enumerate() {
        let get = |a: &Vec<Value>| a.get(i).map(f).unwrap_or_else(|| "-".into());
        out.push(vec![
            "day".into(),
            day_label(i, date.as_str().unwrap_or("")),
            get(&codes),
            get(&hi),
            get(&lo),
            get(&pop),
            get(&wind),
        ]);
    }
    if dates.is_empty() {
        return Err("Open-Meteo sent no forecast".into());
    }
    Ok(out)
}

/// A weather code (WMO, as Open-Meteo uses) for the NWS's words.
pub fn nws_code(words: &str) -> u32 {
    let w = words.to_lowercase();
    let has = |s: &str| w.contains(s);
    if has("thunder") {
        95
    } else if has("snow") || has("flurr") || has("blizzard") {
        if has("shower") {
            85
        } else {
            73
        }
    } else if has("freezing") || has("sleet") || has("ice") {
        66
    } else if has("drizzle") {
        53
    } else if has("shower") {
        80
    } else if has("rain") {
        if has("heavy") {
            65
        } else if has("light") || has("chance") || has("slight") {
            61
        } else {
            63
        }
    } else if has("fog") || has("haze") || has("smoke") {
        45
    } else if has("partly") || has("mostly sunny") || has("mostly clear") && !has("cloudy") {
        if has("mostly sunny") || has("mostly clear") {
            1
        } else {
            2
        }
    } else if has("cloudy") || has("overcast") {
        3
    } else if has("sunny") || has("clear") || has("fair") {
        0
    } else {
        3
    }
}

/// The National Weather Service (US only, no key): the backup for
/// Open-Meteo. Its numbers come in °F and mph.
fn nws_forecast(lat: f64, lon: f64, celsius: bool) -> Result<Lines, String> {
    let pts = fetch_json(&format!("https://api.weather.gov/points/{lat:.4},{lon:.4}"))?;
    let p = &pts["properties"];
    let (Some(daily), Some(hourly)) = (p["forecast"].as_str(), p["forecastHourly"].as_str()) else {
        return Err("Not a US location".into());
    };
    let temp = |f: f64| if celsius { (f - 32.0) * 5.0 / 9.0 } else { f };
    // "10 mph" or "5 to 15 mph": the largest number.
    let speed = |s: &str| {
        let mph = s
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|n| n.parse::<f64>().ok())
            .fold(None, |m: Option<f64>, n| Some(m.map_or(n, |m| m.max(n))));
        round(mph.map(|v| if celsius { v * 1.609 } else { v }))
    };
    let mut out: Lines = Vec::new();

    let hours = fetch_json(hourly)?;
    let hp = hours["properties"]["periods"].as_array().cloned().unwrap_or_default();
    if let Some(h) = hp.first() {
        let t = h["temperature"].as_f64().map(temp);
        out.push(vec![
            "now".into(),
            round(t),
            round(t),
            nws_code(h["shortForecast"].as_str().unwrap_or("")).to_string(),
            speed(h["windSpeed"].as_str().unwrap_or("")),
            round(h["relativeHumidity"]["value"].as_f64()),
            if h["isDaytime"].as_bool() == Some(false) {
                "0"
            } else {
                "1"
            }
            .into(),
        ]);
    }

    // Twelve-hour periods: a day's high and words from its daytime
    // period, its low from the night after.
    let days = fetch_json(daily)?;
    let periods = days["properties"]["periods"].as_array().cloned().unwrap_or_default();
    let date = |v: &Value| {
        v["startTime"]
            .as_str()
            .and_then(|s| s.get(..10))
            .unwrap_or("")
            .to_string()
    };
    let mut dates: Vec<String> = Vec::new();
    for per in &periods {
        let d = date(per);
        if !d.is_empty() && !dates.contains(&d) {
            dates.push(d);
        }
    }
    for (i, d) in dates.iter().take(3).enumerate() {
        let on: Vec<&Value> = periods.iter().filter(|p| &date(p) == d).collect();
        let day = on.iter().find(|p| p["isDaytime"].as_bool() == Some(true));
        let night = on.iter().find(|p| p["isDaytime"].as_bool() == Some(false));
        // Tonight only: today's high from the hours still to come.
        let hi = day.and_then(|p| p["temperature"].as_f64()).or_else(|| {
            hp.iter()
                .filter(|h| &date(h) == d)
                .filter_map(|h| h["temperature"].as_f64())
                .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))))
        });
        let lo = night.and_then(|p| p["temperature"].as_f64());
        let words = day.or(night).and_then(|p| p["shortForecast"].as_str()).unwrap_or("");
        let pop = on
            .iter()
            .filter_map(|p| p["probabilityOfPrecipitation"]["value"].as_f64())
            .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))));
        let wind = day.or(night).and_then(|p| p["windSpeed"].as_str()).unwrap_or("");
        out.push(vec![
            "day".into(),
            day_label(i, d),
            nws_code(words).to_string(),
            round(hi.map(temp)),
            round(lo.map(temp)),
            round(pop),
            speed(wind),
        ]);
    }
    if dates.is_empty() {
        return Err("The NWS sent no forecast".into());
    }
    out.push(vec!["src".into(), "NWS".into()]);
    Ok(out)
}

// ---------------------------------------------------------------- places

#[rustfmt::skip]
const STATES: [(&str, &str); 51] = [
    ("AL", "Alabama"), ("AK", "Alaska"), ("AZ", "Arizona"), ("AR", "Arkansas"), ("CA", "California"),
    ("CO", "Colorado"), ("CT", "Connecticut"), ("DE", "Delaware"), ("DC", "District of Columbia"),
    ("FL", "Florida"), ("GA", "Georgia"), ("HI", "Hawaii"), ("ID", "Idaho"), ("IL", "Illinois"),
    ("IN", "Indiana"), ("IA", "Iowa"), ("KS", "Kansas"), ("KY", "Kentucky"), ("LA", "Louisiana"),
    ("ME", "Maine"), ("MD", "Maryland"), ("MA", "Massachusetts"), ("MI", "Michigan"), ("MN", "Minnesota"),
    ("MS", "Mississippi"), ("MO", "Missouri"), ("MT", "Montana"), ("NE", "Nebraska"), ("NV", "Nevada"),
    ("NH", "New Hampshire"), ("NJ", "New Jersey"), ("NM", "New Mexico"), ("NY", "New York"),
    ("NC", "North Carolina"), ("ND", "North Dakota"), ("OH", "Ohio"), ("OK", "Oklahoma"), ("OR", "Oregon"),
    ("PA", "Pennsylvania"), ("RI", "Rhode Island"), ("SC", "South Carolina"), ("SD", "South Dakota"),
    ("TN", "Tennessee"), ("TX", "Texas"), ("UT", "Utah"), ("VT", "Vermont"), ("VA", "Virginia"),
    ("WA", "Washington"), ("WV", "West Virginia"), ("WI", "Wisconsin"), ("WY", "Wyoming"),
];

/// "40.71, -74.01" (or with a space instead of the comma) as coordinates.
pub fn parse_coords(q: &str) -> Option<(f64, f64)> {
    let parts: Vec<&str> = q.split([',', ' ']).filter(|s| !s.is_empty()).collect();
    if parts.len() != 2 {
        return None;
    }
    let (lat, lon) = (parts[0].parse::<f64>().ok()?, parts[1].parse::<f64>().ok()?);
    (lat.abs() <= 90.0 && lon.abs() <= 180.0).then_some((lat, lon))
}

/// --geocode "Boston, MA" | "Orlando FL" | 19103 | "40.7,-74.0" | an address
fn geocode(q: &str) -> Result<(), String> {
    let q = q.trim();
    if q.is_empty() {
        return Err("Type a city, a ZIP code or lat,lon".into());
    }
    say(&["status", "Looking up the place"]);
    if let Some((lat, lon)) = parse_coords(q) {
        let name = place_name(lat, lon).unwrap_or_else(|| format!("{lat:.3}, {lon:.3}"));
        say(&["loc", &format!("{lat:.4}"), &format!("{lon:.4}"), &name]);
        return Ok(());
    }
    // A US ZIP code goes to a ZIP directory first: Open-Meteo lists few.
    // Open-Meteo knows place names; OpenStreetMap's Nominatim also knows
    // addresses, landmarks and postcodes, so it catches the rest.
    let found = match us_zip(q) {
        Some(zip) => zip_place(&zip)
            .or_else(|| nominatim_place(&format!("{zip}, United States")))
            .or_else(|| open_meteo_place(&zip).ok().flatten()),
        None => match open_meteo_place(q) {
            Ok(Some(hit)) => Some(hit),
            _ => nominatim_place(q),
        },
    };
    let Some((lat, lon, label)) = found else {
        return Err(format!("Couldn't find \"{q}\". Try a city and state, like Orlando, FL"));
    };
    say(&["loc", &format!("{lat:.4}"), &format!("{lon:.4}"), &label]);
    Ok(())
}

/// "33014" or "33014-1234" as its five-digit ZIP code.
pub fn us_zip(q: &str) -> Option<String> {
    let five = q.get(..5)?;
    let rest = &q[5..];
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (digits(five) && (rest.is_empty() || (rest.len() == 5 && rest.starts_with('-') && digits(&rest[1..]))))
        .then(|| five.to_string())
}

/// A US ZIP code's town and centre, from Zippopotam.us (free, no key).
fn zip_place(zip: &str) -> Option<(f64, f64, String)> {
    let v = fetch_json(&format!("https://api.zippopotam.us/us/{zip}")).ok()?;
    let p = v["places"].as_array()?.first()?.clone();
    let lat: f64 = p["latitude"].as_str()?.parse().ok()?;
    let lon: f64 = p["longitude"].as_str()?.parse().ok()?;
    let town = p["place name"].as_str().unwrap_or(zip);
    let label = match p["state"].as_str() {
        Some(s) => format!("{town}, {s}"),
        None => town.to_string(),
    };
    Some((lat, lon, label))
}

/// Splits "Springfield, IL", "Orlando FL" or "Albany New York" into the
/// place and the state, region or country after it (a US state written as
/// its two letters becomes its full name).
pub fn split_place(q: &str) -> (String, String) {
    let full = |s: &str| {
        STATES
            .iter()
            .find(|(ab, name)| ab.eq_ignore_ascii_case(s) || name.eq_ignore_ascii_case(s))
            .map(|(_, name)| name.to_string())
    };
    if let Some((a, b)) = q.split_once(',') {
        let b = b.trim();
        return (a.trim().to_string(), full(b).unwrap_or_else(|| b.to_string()));
    }
    // No comma: a state at the end, in one or two words.
    let words: Vec<&str> = q.split_whitespace().collect();
    for n in [2, 1] {
        if words.len() > n {
            let tail = words[words.len() - n..].join(" ");
            if let Some(state) = full(&tail) {
                return (words[..words.len() - n].join(" "), state);
            }
        }
    }
    (q.to_string(), String::new())
}

/// Open-Meteo's place search: a name, or a US ZIP code.
fn open_meteo_place(q: &str) -> Result<Option<(f64, f64, String)>, String> {
    let (name, hint) = split_place(q);
    let zip = name.len() == 5 && name.bytes().all(|b| b.is_ascii_digit());
    let mut url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=10&language=en&format=json",
        enc(&name)
    );
    if zip {
        url.push_str("&countryCode=US");
    }
    let v = fetch_json(&url)?;
    let results = v["results"].as_array().cloned().unwrap_or_default();
    let low = hint.to_lowercase();
    let pick = if low.is_empty() {
        results.first()
    } else {
        // A state or country was given: only a result there will do.
        results.iter().find(|r| {
            ["admin1", "admin2", "country", "country_code"]
                .iter()
                .any(|k| r[*k].as_str().map(|s| s.to_lowercase() == low).unwrap_or(false))
        })
    };
    let Some(pick) = pick else { return Ok(None) };
    let (Some(lat), Some(lon)) = (pick["latitude"].as_f64(), pick["longitude"].as_f64()) else {
        return Ok(None);
    };
    let place = pick["name"].as_str().unwrap_or(&name);
    let area = if pick["country_code"].as_str() == Some("US") {
        pick["admin1"].as_str()
    } else {
        pick["country"].as_str()
    };
    let label = match area {
        Some(a) if !a.is_empty() && a != place => format!("{place}, {a}"),
        _ => place.to_string(),
    };
    Ok(Some((lat, lon, label)))
}

/// OpenStreetMap's Nominatim search, one request: addresses, landmarks,
/// postcodes, and places Open-Meteo doesn't list.
fn nominatim_place(q: &str) -> Option<(f64, f64, String)> {
    let url = format!(
        "https://nominatim.openstreetmap.org/search?q={}&format=jsonv2&limit=1&addressdetails=1&accept-language=en",
        enc(q)
    );
    let v = fetch_json(&url).ok()?;
    let hit = v.as_array()?.first()?.clone();
    let lat: f64 = hit["lat"].as_str()?.parse().ok()?;
    let lon: f64 = hit["lon"].as_str()?.parse().ok()?;
    let a = &hit["address"];
    let town = ["city", "town", "village", "hamlet", "suburb", "municipality", "county"]
        .iter()
        .find_map(|k| a[*k].as_str());
    let area = if a["country_code"].as_str() == Some("us") {
        a["state"].as_str()
    } else {
        a["country"].as_str()
    };
    let label = match (town, area) {
        (Some(t), Some(s)) => format!("{t}, {s}"),
        (Some(t), None) => t.to_string(),
        _ => hit["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(q).to_string(),
    };
    Some((lat, lon, label))
}

/// The town at a point, from OpenStreetMap's Nominatim (one request, as its
/// policy allows). None when offline or nothing is there.
fn place_name(lat: f64, lon: f64) -> Option<String> {
    let url = format!(
        "https://nominatim.openstreetmap.org/reverse?format=jsonv2&lat={lat:.4}&lon={lon:.4}&zoom=10&accept-language=en"
    );
    let v = fetch_json(&url).ok()?;
    let a = &v["address"];
    let town = ["city", "town", "village", "hamlet", "municipality", "county"]
        .iter()
        .find_map(|k| a[*k].as_str())?;
    let area = if a["country_code"].as_str() == Some("us") {
        a["state"].as_str()
    } else {
        a["country"].as_str()
    };
    Some(match area {
        Some(s) => format!("{town}, {s}"),
        None => town.to_string(),
    })
}

// ---------------------------------------------------------------- GPS

/// --locate [DEVICE] [BAUD]: a fix from gpsd if it runs, else NMEA straight
/// from a serial GPS: a USB dongle (ttyACM0 or ttyUSB0), or an M5Stack Cap
/// such as the Cap LoRa868 / LoRa-1262 on the top header (serial0, 115200).
fn locate(device: &str, baud: &str) -> Result<(), String> {
    let baud: u32 = baud.parse().unwrap_or(0);
    // A Cap's GPS powers up cold each time: the first fix takes 25 s or more.
    let deadline = Instant::now() + Duration::from_secs(90);
    say(&["status", "Looking for a GPS receiver"]);

    let mut fix = gpsd(deadline);
    let mut err = None;
    if fix.is_none() {
        let devices: Vec<String> = if device.is_empty() {
            // Gh0st OS makes no /dev/serial0 link; the Cap's UART is ttyS0
            // (the mini UART on GPIO14/15). Each port is tried once.
            let mut seen: Vec<PathBuf> = Vec::new();
            [
                "/dev/ttyACM0",
                "/dev/ttyACM1",
                "/dev/ttyUSB0",
                "/dev/ttyUSB1",
                "/dev/serial0",
                "/dev/ttyS0",
                "/dev/ttyAMA0",
            ]
            .iter()
            .filter(|d| match std::fs::canonicalize(d) {
                Ok(real) if !seen.contains(&real) => {
                    seen.push(real);
                    true
                }
                _ => false,
            })
            .map(|d| d.to_string())
            .collect()
        } else {
            vec![device.to_string()]
        };
        for d in devices {
            let cap = is_header_uart(&d);
            // The top header's 5 V is off until something turns it on.
            let powered = if cap { cap_power(true) } else { false };
            if powered {
                say(&["status", "Powering the Cap's GPS"]);
                std::thread::sleep(Duration::from_millis(1500));
            }
            // Try the speed set in radar.conf first, then the usual two:
            // 115200 for M5Stack's Caps, 9600 for most other receivers.
            let mut speeds = vec![baud];
            speeds.extend(if cap { [115200, 9600] } else { [9600, 115200] });
            speeds.retain(|&b| b > 0);
            speeds.dedup();
            let mut got = Ok(None);
            for (i, &b) in speeds.iter().enumerate() {
                if speeds[..i].contains(&b) {
                    continue;
                }
                say(&["status", &format!("Listening on {} at {b}", short(&d))]);
                got = serial_fix(&d, b, deadline);
                // Ok(None) after hearing NMEA means no fix in time: stop.
                if !matches!(got, Err(Listen::Silent)) {
                    break;
                }
            }
            if powered {
                cap_power(false);
            }
            match got {
                Ok(Some(f)) => {
                    fix = Some(f);
                    break;
                }
                Ok(None) => err = Some("No GPS fix yet. Try near a window or outside, or set a location".to_string()),
                Err(Listen::Failed(e)) => err = Some(e),
                Err(Listen::Silent) => {}
            }
            if Instant::now() >= deadline {
                break;
            }
        }
    }
    let Some((lat, lon)) = fix else {
        return Err(err.unwrap_or_else(|| "No GPS receiver found. Plug one in, or set a location".to_string()));
    };
    say(&["status", "Got a fix; naming the place"]);
    let name = place_name(lat, lon).unwrap_or_else(|| format!("{lat:.3}, {lon:.3}"));
    say(&["loc", &format!("{lat:.4}"), &format!("{lon:.4}"), &name]);
    Ok(())
}

fn short(dev: &str) -> &str {
    dev.trim_start_matches("/dev/")
}

/// The UART on the top header, where Caps sit: GPIO14/15, which Gh0st keeps
/// on serial0.
fn is_header_uart(dev: &str) -> bool {
    let real = std::fs::canonicalize(dev).unwrap_or_else(|_| PathBuf::from(dev));
    let name = real.to_string_lossy();
    dev.ends_with("serial0") || name.ends_with("ttyS0") || name.ends_with("ttyAMA0")
}

/// Turns the top header's 5 V on or off (M5Stack's `ext_5v_out` switch,
/// writable by the gpio group). Returns true when `on` turned it on, so it
/// can go back off once the fix is in.
fn cap_power(on: bool) -> bool {
    let p = Path::new("/sys/class/leds/ext_5v_out/brightness");
    let was_on = std::fs::read_to_string(p).map(|s| s.trim() != "0").unwrap_or(true);
    if on && was_on {
        return false;
    }
    std::fs::write(p, if on { "1" } else { "0" }).is_ok() && on
}

/// Asks gpsd on localhost:2947 for a 2D or 3D fix.
fn gpsd(deadline: Instant) -> Option<(f64, f64)> {
    let addr: SocketAddr = "127.0.0.1:2947".parse().ok()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(400)).ok()?;
    say(&["status", "Waiting for a fix from gpsd"]);
    s.write_all(b"?WATCH={\"enable\":true,\"json\":true};\n").ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut lines = BufReader::new(s).lines();
    let stop = deadline.min(Instant::now() + Duration::from_secs(30));
    while Instant::now() < stop {
        let Some(Ok(line)) = lines.next() else { continue };
        let Ok(v) = json::parse(line.as_bytes()) else { continue };
        if v["class"].as_str() == Some("TPV") && v["mode"].as_u64().unwrap_or(0) >= 2 {
            if let (Some(lat), Some(lon)) = (v["lat"].as_f64(), v["lon"].as_f64()) {
                return Some((lat, lon));
            }
        }
    }
    None
}

enum Listen {
    /// Nothing that looks like NMEA: no GPS here, or the wrong speed.
    Silent,
    /// The port can't be used, and why.
    Failed(String),
}

/// Reads NMEA from a serial device until a valid RMC or GGA fix, or the
/// deadline. Reads time out every second (`min 0 time 10`), so the reading
/// thread notices when it should stop and never holds the port.
fn serial_fix(dev: &str, baud: u32, deadline: Instant) -> Result<Option<(f64, f64)>, Listen> {
    // Raw mode at the receiver's speed; USB CDC devices ignore the speed.
    let _ = Command::new("stty")
        .args(["-F", dev, &baud.to_string(), "raw", "-echo", "min", "0", "time", "10"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let mut f = std::fs::File::open(dev).map_err(|e| {
        Listen::Failed(if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!("No permission to read {dev}. Run: sudo usermod -aG dialout $USER, then reboot")
        } else {
            format!("Can't open {dev}: {e}")
        })
    })?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<String>();
    let halt = stop.clone();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        let mut line = Vec::new();
        while !halt.load(std::sync::atomic::Ordering::Relaxed) {
            let n = match f.read(&mut buf) {
                // A timed-out read gives 0; so does a pipe at its end.
                Ok(0) => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            for &b in &buf[..n] {
                if b == b'\n' {
                    if tx.send(String::from_utf8_lossy(&line).into_owned()).is_err() {
                        return;
                    }
                    line.clear();
                } else if line.len() < 200 {
                    line.push(b);
                }
            }
        }
    });
    let mut heard = false;
    // A port that sends no NMEA for 4 s has no GPS on it at this speed.
    let quiet_until = Instant::now() + Duration::from_secs(4);
    let result = loop {
        let now = Instant::now();
        let until = if heard { deadline } else { deadline.min(quiet_until) };
        let Some(wait) = until.checked_duration_since(now).filter(|d| !d.is_zero()) else {
            break if heard { Ok(None) } else { Err(Listen::Silent) };
        };
        match rx.recv_timeout(wait) {
            Ok(line) => {
                let line = line.trim();
                // Wrong speeds give bytes too, but never a "$GP..." sentence.
                if line.starts_with('$') && line.len() > 6 && line.is_ascii() {
                    if !heard {
                        heard = true;
                        say(&[
                            "status",
                            &format!("GPS found on {}; waiting for satellites", short(dev)),
                        ]);
                    }
                    if let Some(fix) = nmea_fix(line) {
                        break Ok(Some(fix));
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break if heard { Ok(None) } else { Err(Listen::Silent) };
            }
        }
    };
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(rx);
    let _ = reader.join();
    result
}

/// A position from one NMEA sentence: RMC with status A, or GGA with a fix.
/// The checksum must match when there is one.
pub fn nmea_fix(line: &str) -> Option<(f64, f64)> {
    let body = line.strip_prefix('$')?;
    let (data, sum) = match body.split_once('*') {
        Some((d, s)) => (d, Some(s.trim())),
        None => (body, None),
    };
    if let Some(sum) = sum {
        let want = u8::from_str_radix(sum.get(..2)?, 16).ok()?;
        if data.bytes().fold(0u8, |a, b| a ^ b) != want {
            return None;
        }
    }
    let f: Vec<&str> = data.split(',').collect();
    let kind = f.first()?.get(2..)?;
    let (lat, ns, lon, ew) = match kind {
        "RMC" if f.get(2) == Some(&"A") => (f.get(3)?, f.get(4)?, f.get(5)?, f.get(6)?),
        "GGA" if f.get(6).and_then(|q| q.parse::<u8>().ok()).unwrap_or(0) > 0 => {
            (f.get(2)?, f.get(3)?, f.get(4)?, f.get(5)?)
        }
        _ => return None,
    };
    let deg = |v: &str, digits: usize| -> Option<f64> {
        let d: f64 = v.get(..digits)?.parse().ok()?;
        let m: f64 = v.get(digits..)?.parse().ok()?;
        Some(d + m / 60.0)
    };
    let mut la = deg(lat, 2)?;
    let mut lo = deg(lon, 3)?;
    if *ns == "S" {
        la = -la;
    }
    if *ew == "W" {
        lo = -lo;
    }
    Some((la, lo))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nmea() {
        let rmc = "$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6A";
        let (la, lo) = nmea_fix(rmc).unwrap();
        assert!((la - 48.1173).abs() < 1e-4 && (lo - 11.516_666).abs() < 1e-4);
        let body = "GPGGA,123519,4807.038,N,01131.000,W,1,08,0.9,545.4,M,46.9,M,,";
        let sum = body.bytes().fold(0u8, |a, b| a ^ b);
        let (_, lo) = nmea_fix(&format!("${body}*{sum:02X}")).unwrap();
        assert!((lo + 11.516_666).abs() < 1e-4);
        assert!(nmea_fix("$GPRMC,123519,V,,,,,,,230394,,*00").is_none());
        assert!(nmea_fix("$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*00").is_none());
    }

    #[test]
    fn tiles_cover_the_frame() {
        for &(lat, lon) in &[(39.95, -75.16), (0.0, 179.99), (-33.9, 151.2), (84.9, 0.0)] {
            for z in 3..=7 {
                let v = view(lat, lon, z);
                assert!(v.off_x + FRAME_W <= v.cols * TILE && v.off_y + FRAME_H <= v.rows * TILE);
                assert_eq!(v.tiles().len() as i64, v.cols * v.rows);
                assert!((v.mark_x - FRAME_W / 2).abs() <= 1 && (v.mark_y - FRAME_H / 2).abs() <= 1);
            }
        }
        // Philadelphia at zoom 6 is in tile 18, 24.
        let (x, y) = world_px(39.95, -75.16, 6);
        assert_eq!(((x / 256.0) as i64, (y / 256.0) as i64), (18, 24));
    }

    #[test]
    fn coords_and_days() {
        assert_eq!(parse_coords("40.5, -74.25"), Some((40.5, -74.25)));
        assert_eq!(parse_coords("Boston, MA"), None);
        assert_eq!(weekday("2026-11-29"), Some(0)); // a Sunday
        assert_eq!(hm12(0, 5), "12:05 AM");
        assert_eq!(hm12(15, 40), "3:40 PM");
        assert_eq!(layout(3, 2), "0_0|256_0|512_0|0_256|256_256|512_256");
        assert_eq!(enc("St. Louis, MO"), "St.%20Louis%2C%20MO");
        let s = |q: &str| split_place(q);
        assert_eq!(s("Orlando FL"), ("Orlando".into(), "Florida".into()));
        assert_eq!(s("Springfield, IL"), ("Springfield".into(), "Illinois".into()));
        assert_eq!(s("Albany New York"), ("Albany".into(), "New York".into()));
        assert_eq!(s("Paris, France"), ("Paris".into(), "France".into()));
        assert_eq!(s("Miami Lakes"), ("Miami Lakes".into(), String::new()));
        assert_eq!(s("33014"), ("33014".into(), String::new()));
        assert_eq!(us_zip("33014"), Some("33014".into()));
        assert_eq!(us_zip("33014-1234"), Some("33014".into()));
        assert_eq!(us_zip("3301"), None);
        assert_eq!(us_zip("Miami"), None);
        assert_eq!(nws_code("Chance Showers And Thunderstorms"), 95);
        assert_eq!(nws_code("Mostly Sunny"), 1);
        assert_eq!(nws_code("Partly Cloudy"), 2);
        assert_eq!(nws_code("Mostly Cloudy"), 3);
        assert_eq!(nws_code("Light Rain"), 61);
        assert_eq!(nws_code("Rain Showers Likely"), 80);
        assert_eq!(nws_code("Snow"), 73);
        assert_eq!(nws_code("Clear"), 0);
        assert_eq!(nws_code("Patchy Fog"), 45);
    }
}
