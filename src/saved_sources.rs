//! The dashboard's last forecast and radar, kept on the user storage, so a
//! start (an install, a crash restart, a boot) shows them, marked stale as
//! they age (Miqat's "as of"), until its own fetch lands; and a start soon
//! after a fetch doesn't fetch again. One small file beside `miqat.toml`
//! (a few KiB of forecast and a radar PNG), rewritten after each fetch
//! that brought something new: never on `/var/local`, whose partition is
//! small.
//!
//! The forecast is kept as Open-Meteo sent it and decoded again by Miqat's
//! own decoder; the radar as a grayscale PNG. A file of another version or
//! place, or one that doesn't decode in full, is ignored.
use base64::Engine;
use chrono::{DateTime, Utc};
use miqat::config::Config;
use miqat::radar::RadarImage;
use miqat::sources::{Forecast, Saved, Snapshot};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Bumped whenever the file's meaning changes: an older one is ignored.
const VERSION: u32 = 1;

/// What the forecast and radar were fetched for: the forecast's request
/// (the place, its time zone and the units) and the radar's zoom.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Place {
    forecast: String,
    zoom: u8,
}

impl Place {
    fn of(config: &Config) -> Self {
        Self {
            forecast: miqat::weather::request_url(&config.location, &config.weather),
            zoom: config.radar.zoom.level(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    place: Place,
    weather: Option<WeatherFile>,
    radar: Option<RadarFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WeatherFile {
    fetched_at: DateTime<Utc>,
    /// Open-Meteo's answer, as it came.
    body: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RadarFile {
    fetched_at: DateTime<Utc>,
    observed_at: DateTime<Utc>,
    /// The radar over its basemap, a grayscale PNG, in base64.
    png: String,
}

/// Why a file was ignored.
#[derive(Debug, PartialEq, Eq)]
pub enum Ignored {
    /// Not JSON of this shape: cut short, or written by something else.
    Unreadable(String),
    /// Written by another version of the format.
    Version(u32),
    /// Fetched for another place, units or map.
    Place,
    /// Its forecast or radar doesn't decode.
    Corrupt(String),
}

impl std::fmt::Display for Ignored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ignored::Unreadable(why) => write!(f, "unreadable ({why})"),
            Ignored::Version(version) => write!(f, "of format {version}, not {VERSION}"),
            Ignored::Place => write!(f, "for another place or units"),
            Ignored::Corrupt(why) => write!(f, "corrupt ({why})"),
        }
    }
}

/// `text`, a saved file, for `config`'s place.
pub fn decode(text: &str, config: &Config) -> Result<Saved, Ignored> {
    let file: File =
        serde_json::from_str(text).map_err(|error| Ignored::Unreadable(error.to_string()))?;
    if file.version != VERSION {
        return Err(Ignored::Version(file.version));
    }
    if file.place != Place::of(config) {
        return Err(Ignored::Place);
    }
    let corrupt = |error: anyhow::Error| Ignored::Corrupt(format!("{error:#}"));
    let weather = file
        .weather
        .map(|w| Forecast::decode(&w.body, w.fetched_at, config.location.timezone))
        .transpose()
        .map_err(corrupt)?;
    let radar = file.radar.map(radar).transpose().map_err(corrupt)?;
    Ok(Saved { weather, radar })
}

fn radar(file: RadarFile) -> anyhow::Result<Snapshot<RadarImage>> {
    let png = base64::engine::general_purpose::STANDARD.decode(&file.png)?;
    let rgba = miqat::image::Rgba::decode_png(&png)?;
    let map = rgba.map_to_gray(|[luma, _, _, _]| luma);
    anyhow::ensure!(
        (map.width, map.height) == miqat::layout::RADAR_SIZE,
        "a radar of {} × {}",
        map.width,
        map.height
    );
    Ok(Snapshot {
        data: RadarImage {
            observed_at: file.observed_at,
            map,
        },
        fetched_at: file.fetched_at,
    })
}

/// `saved`, fetched for `config`'s place, as the file holds it.
pub fn encode(saved: &Saved, config: &Config) -> anyhow::Result<String> {
    let radar = saved
        .radar
        .as_ref()
        .map(|radar| -> anyhow::Result<RadarFile> {
            Ok(RadarFile {
                fetched_at: radar.fetched_at,
                observed_at: radar.data.observed_at,
                png: base64::engine::general_purpose::STANDARD.encode(radar.data.map.encode_png()?),
            })
        })
        .transpose()?;
    let file = File {
        version: VERSION,
        place: Place::of(config),
        weather: saved.weather.as_ref().map(|forecast| WeatherFile {
            fetched_at: forecast.fetched_at(),
            body: forecast.body().to_owned(),
        }),
        radar,
    };
    Ok(serde_json::to_string(&file)?)
}

/// The saved forecast and radar at `path` for `config`'s place; nothing
/// if there are none, or the file is ignored (and logged).
pub fn load(path: &Path, config: &Config) -> Saved {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Saved::default(),
        Err(error) => {
            crate::log!("kindil: saved weather {}: {error}", path.display());
            return Saved::default();
        }
    };
    decode(&text, config).unwrap_or_else(|ignored| {
        crate::log!(
            "kindil: saved weather {} is {ignored}; ignored",
            path.display()
        );
        Saved::default()
    })
}

/// Writes `saved` to `path`, then renames it into place: a power cut or a
/// computer taking the storage never leaves half a file there.
pub fn save(path: &Path, saved: &Saved, config: &Config) -> anyhow::Result<()> {
    let text = encode(saved, config)?;
    let temp = path.with_extension("json.new");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        toml::from_str(include_str!("../examples/miqat.toml")).unwrap()
    }

    const BODY: &str = include_str!("../crates/miqat/tests/fixtures/open-meteo.json");

    fn saved(config: &Config) -> Saved {
        let tz = config.location.timezone;
        let at = miqat::weather::decode(BODY, tz).unwrap().hours[0].at;
        let (width, height) = miqat::layout::RADAR_SIZE;
        Saved {
            weather: Some(Forecast::decode(BODY, at, tz).unwrap()),
            radar: Some(Snapshot {
                data: RadarImage {
                    observed_at: at - chrono::TimeDelta::minutes(4),
                    map: miqat::image::Gray {
                        width,
                        height,
                        pixels: (0..width * height).map(|i| (i % 251) as u8).collect(),
                    },
                },
                fetched_at: at,
            }),
        }
    }

    fn times(saved: &Saved) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
        (
            saved.weather.as_ref().map(Forecast::fetched_at),
            saved.radar.as_ref().map(|r| r.fetched_at),
        )
    }

    #[test]
    fn a_saved_forecast_and_radar_come_back_as_they_were() {
        let config = config();
        let saved = saved(&config);
        let text = encode(&saved, &config).unwrap();
        assert!(text.len() < 64 << 10, "{} bytes", text.len());
        let back = decode(&text, &config).unwrap();
        assert_eq!(times(&back), times(&saved));
        assert_eq!(
            back.weather.as_ref().map(Forecast::body),
            saved.weather.as_ref().map(Forecast::body)
        );
        assert_eq!(
            back.radar.map(|r| r.data),
            saved.radar.map(|r| r.data),
            "pixel for pixel"
        );
        let nothing = encode(&Saved::default(), &config).unwrap();
        let back = decode(&nothing, &config).unwrap();
        assert_eq!(times(&back), (None, None));
    }

    #[test]
    fn a_file_of_another_format_place_or_cut_short_is_ignored() {
        let config = config();
        let text = encode(&saved(&config), &config).unwrap();
        assert!(matches!(
            decode(&text[..text.len() / 2], &config),
            Err(Ignored::Unreadable(_))
        ));
        assert!(matches!(decode("", &config), Err(Ignored::Unreadable(_))));
        let older = text.replacen("\"version\":1", "\"version\":0", 1);
        assert_eq!(decode(&older, &config).err(), Some(Ignored::Version(0)));
        let mut elsewhere = config.clone();
        elsewhere.weather.temperature_unit = match config.weather.temperature_unit {
            miqat::config::TemperatureUnit::Celsius => miqat::config::TemperatureUnit::Fahrenheit,
            miqat::config::TemperatureUnit::Fahrenheit => miqat::config::TemperatureUnit::Celsius,
        };
        assert_eq!(decode(&text, &elsewhere).err(), Some(Ignored::Place));
        let file: serde_json::Value = serde_json::from_str(&text).unwrap();
        let with = |pointer: &str, value: serde_json::Value| {
            let mut file = file.clone();
            *file.pointer_mut(pointer).unwrap() = value;
            file.to_string()
        };
        for broken in [
            with("/weather/body", "{\"current\":1}".into()),
            with("/radar/png", "bm90IGEgUE5H".into()),
            with("/radar/png", "not base64!".into()),
        ] {
            assert!(
                matches!(decode(&broken, &config), Err(Ignored::Corrupt(_))),
                "{broken:.80}"
            );
        }
    }

    #[test]
    fn a_saved_file_is_loaded_and_a_missing_one_is_nothing() {
        let config = config();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("weather.json");
        assert_eq!(times(&load(&path, &config)), (None, None));
        let saved = saved(&config);
        save(&path, &saved, &config).unwrap();
        assert_eq!(times(&load(&path, &config)), times(&saved));
        assert!(!path.with_extension("json.new").exists());
        std::fs::write(&path, "{").unwrap();
        assert_eq!(times(&load(&path, &config)), (None, None));
    }
}
