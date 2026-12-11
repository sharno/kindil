//! Remote data with its fetch time; refreshed lazily when a frame is requested.

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;

use crate::config::Config;
use crate::layout;
use crate::radar::{Basemap, RadarClient, RadarImage, Viewport};
use crate::weather::{self, Weather};

#[derive(Debug, Clone)]
pub struct Snapshot<T> {
    pub data: T,
    pub fetched_at: DateTime<Utc>,
}

/// Open-Meteo updates current conditions every 15 minutes.
pub const WEATHER_EVERY: Duration = Duration::minutes(15);
/// RainViewer publishes a frame every 10 minutes.
pub const RADAR_EVERY: Duration = Duration::minutes(10);

/// Due when missing (never `fetched_at`), old, or fetched "after" `now`:
/// the clock went back.
fn is_due(fetched_at: Option<DateTime<Utc>>, now: DateTime<Utc>, every: Duration) -> bool {
    fetched_at.is_none_or(|at| now - at >= every || now < at)
}

fn fetched_at<T>(snapshot: Option<&Snapshot<T>>) -> Option<DateTime<Utc>> {
    snapshot.map(|s| s.fetched_at)
}

/// A forecast as fetched: Open-Meteo's answer as it came, which a host
/// can keep and a restart decode again, and what it decoded to.
#[derive(Debug, Clone)]
pub struct Forecast {
    body: Arc<str>,
    snapshot: Snapshot<Weather>,
}

impl Forecast {
    /// Open-Meteo's answer `body`, fetched at `fetched_at`, for a place in
    /// `timezone`; an answer that doesn't decode is an error.
    pub fn decode(body: &str, fetched_at: DateTime<Utc>, timezone: Tz) -> anyhow::Result<Self> {
        Ok(Self {
            body: body.into(),
            snapshot: Snapshot {
                data: weather::decode(body, timezone)?,
                fetched_at,
            },
        })
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    pub fn fetched_at(&self) -> DateTime<Utc> {
        self.snapshot.fetched_at
    }
}

/// What a restart can show until its first fetch lands: the last forecast
/// and the last radar, each with its fetch time, so the page marks them
/// stale as it would have.
#[derive(Debug, Clone, Default)]
pub struct Saved {
    pub weather: Option<Forecast>,
    pub radar: Option<Snapshot<RadarImage>>,
}

/// Cheap enough to clone (an agent, a basemap and a radar frame of
/// [`layout::RADAR_SIZE`]): a host can fetch on a copy while it draws with
/// the original.
#[derive(Clone)]
pub struct Sources {
    agent: ureq::Agent,
    radar: RadarClient,
    viewport: Viewport,
    weather: Option<Forecast>,
    radar_state: RadarState,
}

/// Radar needs the static basemap first; it is fetched once per process.
#[derive(Clone)]
enum RadarState {
    /// Before the basemap: only a radar restored from an earlier run.
    NoBasemap {
        restored: Option<Snapshot<RadarImage>>,
    },
    Ready {
        basemap: Basemap,
        latest: Option<Snapshot<RadarImage>>,
    },
}

impl Sources {
    pub fn new(config: &Config) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(20)))
            .user_agent(concat!("miqat/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        let (width, height) = layout::RADAR_SIZE;
        Self {
            radar: RadarClient::new(agent.clone()),
            agent,
            viewport: Viewport::centered(&config.location, config.radar.zoom, width, height),
            weather: None,
            radar_state: RadarState::NoBasemap { restored: None },
        }
    }

    /// Sources for `config` that show `saved` until their own fetches
    /// replace it; it is due as its fetch times say.
    pub fn restored(config: &Config, saved: Saved) -> Self {
        Self {
            weather: saved.weather,
            radar_state: RadarState::NoBasemap {
                restored: saved.radar,
            },
            ..Self::new(config)
        }
    }

    /// What [`Self::restored`] takes: the forecast and radar shown now.
    pub fn saved(&self) -> Saved {
        Saved {
            weather: self.weather.clone(),
            radar: self.radar().cloned(),
        }
    }

    pub fn weather(&self) -> Option<&Snapshot<Weather>> {
        self.weather.as_ref().map(|forecast| &forecast.snapshot)
    }

    /// Radar already drawn over the basemap.
    pub fn radar(&self) -> Option<&Snapshot<RadarImage>> {
        match &self.radar_state {
            RadarState::NoBasemap { restored } => restored.as_ref(),
            RadarState::Ready { latest, .. } => latest.as_ref(),
        }
    }

    /// Whether [`Self::refresh`] at `now` would fetch anything.
    pub fn due(&self, now: DateTime<Utc>) -> bool {
        let radar = match &self.radar_state {
            RadarState::NoBasemap { .. } => true,
            RadarState::Ready { latest, .. } => {
                is_due(fetched_at(latest.as_ref()), now, RADAR_EVERY)
            }
        };
        is_due(fetched_at(self.weather()), now, WEATHER_EVERY) || (self.rain_expected(now) && radar)
    }

    fn rain_expected(&self, now: DateTime<Utc>) -> bool {
        self.weather()
            .is_some_and(|snapshot| snapshot.data.rain_expected(now))
    }

    /// Refetches whatever is due. A failed fetch keeps the previous snapshot, so the
    /// dashboard shows aging data rather than nothing; it is retried on the next frame.
    pub fn refresh(&mut self, config: &Config, now: DateTime<Utc>) {
        if is_due(fetched_at(self.weather()), now, WEATHER_EVERY) {
            let url = weather::request_url(&config.location, &config.weather);
            let fetched = self
                .agent
                .get(&url)
                .call()
                .and_then(|mut r| r.body_mut().read_to_string())
                .map_err(anyhow::Error::from)
                .and_then(|body| Forecast::decode(&body, now, config.location.timezone));
            match fetched {
                Ok(forecast) => self.weather = Some(forecast),
                Err(e) => eprintln!("weather: {e:#}"),
            }
        }
        let rain = self.rain_expected(now);
        let state = std::mem::replace(
            &mut self.radar_state,
            RadarState::NoBasemap { restored: None },
        );
        self.radar_state = if rain {
            self.refresh_radar(self.load_basemap(state), now)
        } else {
            state
        };
    }

    fn load_basemap(&self, state: RadarState) -> RadarState {
        match state {
            RadarState::NoBasemap { restored } => match self.radar.basemap(&self.viewport) {
                // The restored radar stays until the first one drawn over
                // this run's basemap replaces it.
                Ok(basemap) => RadarState::Ready {
                    basemap,
                    latest: restored,
                },
                Err(e) => {
                    eprintln!("basemap: {e:#}");
                    RadarState::NoBasemap { restored }
                }
            },
            ready @ RadarState::Ready { .. } => ready,
        }
    }

    fn refresh_radar(&self, state: RadarState, now: DateTime<Utc>) -> RadarState {
        match state {
            RadarState::Ready { basemap, latest }
                if is_due(fetched_at(latest.as_ref()), now, RADAR_EVERY) =>
            {
                let latest = match self.radar.latest(&self.viewport, &basemap) {
                    Ok(data) => Some(Snapshot {
                        data,
                        fetched_at: now,
                    }),
                    Err(e) => {
                        eprintln!("radar: {e:#}");
                        latest
                    }
                };
                RadarState::Ready { basemap, latest }
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_when_missing_or_old() {
        let now = Utc::now();
        assert!(is_due(None, now, WEATHER_EVERY));
        let fresh = Some(now - Duration::minutes(5));
        assert!(!is_due(fresh, now, WEATHER_EVERY));
        assert!(is_due(fresh, now + Duration::minutes(10), WEATHER_EVERY));
        // The clock set back past the fetch: refetched, not kept for a day.
        assert!(is_due(fresh, now - Duration::minutes(10), WEATHER_EVERY));
    }

    fn config() -> Config {
        toml::from_str(include_str!("../config.example.toml")).unwrap()
    }

    /// The fixture's forecast, its rain set to `mm`, as fetched at its
    /// first hour.
    fn forecast(config: &Config, mm: f64) -> Forecast {
        let body = include_str!("../tests/fixtures/open-meteo.json");
        let tz = config.location.timezone;
        let at = weather::decode(body, tz).unwrap().hours[0].at;
        let mut forecast = Forecast::decode(body, at, tz).unwrap();
        forecast
            .snapshot
            .data
            .quarters
            .iter_mut()
            .for_each(|q| q.precipitation_mm = mm);
        forecast
    }

    #[test]
    fn due_when_refresh_would_fetch() {
        let config = config();
        let mut sources = Sources::new(&config);
        let dry = forecast(&config, 0.0);
        let now = dry.fetched_at();
        assert!(sources.due(now), "no weather yet");
        sources.weather = Some(dry);
        assert!(!sources.due(now), "fresh, and no rain: no radar");
        assert!(sources.due(now + WEATHER_EVERY));
        // Rain on the way: the radar, and first its basemap.
        sources.weather = Some(forecast(&config, crate::weather::WET_MM));
        assert!(sources.due(now));
    }

    /// A restart shows the last forecast and radar until its own fetches
    /// land, due as their fetch times say.
    #[test]
    fn restored_sources_show_what_was_saved_and_are_due_by_its_age() {
        let config = config();
        let dry = forecast(&config, 0.0);
        let now = dry.fetched_at();
        let radar = Snapshot {
            data: RadarImage {
                observed_at: now,
                map: crate::image::Gray::filled(2, 2, 0x80),
            },
            fetched_at: now,
        };
        let restored = Sources::restored(
            &config,
            Saved {
                weather: Some(dry.clone()),
                radar: Some(radar.clone()),
            },
        );
        assert_eq!(restored.weather().map(|s| s.fetched_at), Some(now));
        assert_eq!(
            restored.weather().map(|s| &s.data),
            Some(&dry.snapshot.data)
        );
        assert_eq!(restored.radar().map(|s| &s.data), Some(&radar.data));
        assert!(!restored.due(now + Duration::minutes(5)), "a crash restart");
        assert!(restored.due(now + WEATHER_EVERY));
        let saved = restored.saved();
        assert_eq!(
            saved.weather.map(|f| f.body().to_owned()),
            Some(dry.body().to_owned())
        );
        assert_eq!(saved.radar.map(|r| r.data), Some(radar.data));
        assert!(Forecast::decode("{}", now, config.location.timezone).is_err());
    }
}
