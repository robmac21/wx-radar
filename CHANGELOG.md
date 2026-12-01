# Changelog

## 0.1.3 (2026-12-01)

- **The forecast keeps working when Open-Meteo is down.** Failed downloads
  are retried a few times; for US locations the National Weather Service
  forecast is used as a backup.
- If both are down, the last forecast that came through (up to a day old)
  is shown, with an "OLD" tag in the top bar and a note saying when it is
  from.
- Server errors read as "The weather service is down for the moment; try
  again in a few minutes" instead of curl's raw message.

## 0.1.2 (2026-11-30)

- **Typed locations are found far more often.** US ZIP codes (including
  ZIP+4) are looked up in Zippopotam.us first; Open-Meteo lists few.
- A state without a comma works: "Orlando FL", "Albany New York".
- When Open-Meteo has no match, OpenStreetMap's Nominatim search is tried,
  which also knows street addresses, landmarks and postcodes.
- A state or country after the name must match: "Springfield, OH" no longer
  lands in another state's Springfield.

## 0.1.1 (2026-11-30)

- **M5Stack Cap LoRa868 / Cap LoRa-1262 GPS support.** WX Radar now finds
  the Cap's GNSS on the top header (`/dev/ttyS0`, 115200 baud). Gh0st OS has
  no `/dev/serial0` link, so the port is checked directly.
- The app switches on the header's 5 V (`ext_5v_out`) while it looks for a
  fix and switches it off again afterwards.
- Serial GPS speed is detected: 115200 (Caps) and 9600 are both tried.
  `gps_baud=0` in `radar.conf` means automatic.
- GPS search waits up to 90 s, long enough for a cold start.
- The radar's bottom line shows GPS progress while searching, and a
  "GPS fix: <place>" message appears when it locks on.

## 0.1.0 (2026-11-29)

- First release: animated RainViewer radar loop over a darkened
  OpenStreetMap map, 3-day forecast from Open-Meteo, location from GPS or a
  typed city, ZIP code or lat,lon.
