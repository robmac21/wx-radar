//! Settings kept in `<app data dir>/radar.conf`, one `key=value` per line.
//!
//!   source=gps          gps: find the location with a GPS receiver
//!                       place: use the place typed in (Set location)
//!   lat=40.0000         last known location, filled in by the app
//!   lon=-75.0000
//!   name=Philadelphia, Pennsylvania
//!   zoom=6              radar zoom, 3 (continent) to 7 (local)
//!   frames=10           radar frames in the loop, 2 to 13 (10 minutes apart)
//!   speed_ms=500        time each frame shows
//!   celsius=0           1 = °C and km/h, 0 = °F and mph
//!   map=osm             osm: OpenStreetMap, darkened (no key needed)
//!                       carto: CARTO Dark Matter, needs carto_key
//!   carto_key=          a free key from carto.com/basemaps/apikey
//!   gps_device=         empty: try gpsd, USB (ttyACM0, ttyUSB0), then the
//!                       Cap header (ttyS0, its 5 V turned on as needed)
//!   gps_baud=0          serial speed; 0 tries 115200 (M5Stack Caps) and 9600

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Gps,
    Place,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub source: Source,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub name: String,
    pub zoom: u8,
    pub frames: u8,
    pub speed_ms: u64,
    pub celsius: bool,
    pub map: String,
    pub carto_key: String,
    pub gps_device: String,
    pub gps_baud: u32,
}

pub const ZOOM_MIN: u8 = 3;
/// RainViewer's free tiles stop at zoom 7.
pub const ZOOM_MAX: u8 = 7;

impl Default for Config {
    fn default() -> Self {
        Config {
            source: Source::Gps,
            lat: None,
            lon: None,
            name: String::new(),
            zoom: 6,
            frames: 10,
            speed_ms: 500,
            celsius: false,
            map: "osm".to_string(),
            carto_key: String::new(),
            gps_device: String::new(),
            gps_baud: 0,
        }
    }
}

impl Config {
    fn file(dir: &Path) -> PathBuf {
        dir.join("radar.conf")
    }

    pub fn load(dir: &Path) -> Config {
        let mut c = Config::default();
        let Ok(text) = std::fs::read_to_string(Self::file(dir)) else {
            return c;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "source" => c.source = if v == "place" { Source::Place } else { Source::Gps },
                "lat" => c.lat = v.parse().ok().filter(|x: &f64| x.abs() <= 90.0),
                "lon" => c.lon = v.parse().ok().filter(|x: &f64| x.abs() <= 180.0),
                "name" => c.name = v.to_string(),
                "zoom" => c.zoom = v.parse().unwrap_or(6).clamp(ZOOM_MIN, ZOOM_MAX),
                "frames" => c.frames = v.parse().unwrap_or(10).clamp(2, 13),
                "speed_ms" => c.speed_ms = v.parse().unwrap_or(500).clamp(100, 3000),
                "celsius" => c.celsius = v == "1" || v == "true",
                "map" => c.map = if v == "carto" { "carto".into() } else { "osm".into() },
                "carto_key" => c.carto_key = v.to_string(),
                "gps_device" => c.gps_device = v.to_string(),
                "gps_baud" => c.gps_baud = v.parse().unwrap_or(0),
                _ => {}
            }
        }
        if c.lat.is_none() || c.lon.is_none() {
            c.lat = None;
            c.lon = None;
        }
        c
    }

    pub fn save(&self, dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        let num = |v: Option<f64>| v.map(|x| format!("{x:.4}")).unwrap_or_default();
        let text = format!(
            "source={}\nlat={}\nlon={}\nname={}\nzoom={}\nframes={}\nspeed_ms={}\ncelsius={}\nmap={}\ncarto_key={}\ngps_device={}\ngps_baud={}\n",
            if self.source == Source::Place { "place" } else { "gps" },
            num(self.lat),
            num(self.lon),
            self.name.replace(['\n', '\r'], " "),
            self.zoom,
            self.frames,
            self.speed_ms,
            if self.celsius { 1 } else { 0 },
            self.map,
            self.carto_key,
            self.gps_device,
            self.gps_baud
        );
        let _ = std::fs::write(Self::file(dir), text);
    }

    pub fn location(&self) -> Option<(f64, f64)> {
        Some((self.lat?, self.lon?))
    }
}
