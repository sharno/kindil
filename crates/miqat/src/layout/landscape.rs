//! The dashboard on its side: [`super::HEIGHT`] wide, [`super::WIDTH`] tall
//! (less a host's bar). The same content as portrait, rearranged rather than
//! squeezed: a header strip across the top (the clock and dates on the left,
//! the next prayer under them, its countdown large on the right), then the
//! six prayers down a left column and the weather in a right column (the
//! hourly strip, the current conditions, and tomorrow or the radar), with
//! the rain line across the foot.
//!
//! The header is a strip of whole rows, as in portrait, so a minute's tick
//! still redraws only its rows ([`super::header_svg`]); positions don't move
//! with a host's bar, which only takes from the margin under the rain line.

use chrono::{DateTime, Datelike, Utc};
use chrono_tz::Tz;

use super::{
    Conditions, Frame, MARGIN, MUTED, RADAR_SIZE, RowState, bar, clock_parts, countdown, degrees,
    hour_cell, hour_cell_big, icon, next_hours, numeric_width, prayer_cell, radar_card, rain_line,
    text, tomorrow, wind_arrow,
};
use crate::hijri::HijriDate;
use crate::sources::Snapshot;
use crate::weather::Weather;

/// The page's width: the panel's long side.
const WIDTH: f64 = super::HEIGHT as f64;
const RIGHT: f64 = WIDTH - MARGIN;

/// The rows the header draws in (its divider included), and nothing else
/// does.
pub(super) const HEADER_HEIGHT: u32 = 212;
/// The header's divider, the last thing in it.
const HEADER_RULE: f64 = 208.0;
const _: () = assert!(HEADER_RULE + 1.0 < HEADER_HEIGHT as f64);

/// The left column: the six prayers, one under another.
const PRAYERS_TOP: f64 = 222.0;
/// The next prayer's highlight starts 3 px into the timetable: below the header.
const _: () = assert!(PRAYERS_TOP + 3.0 > HEADER_HEIGHT as f64);
const PRAYER_ROW: f64 = 66.0;
const PRAYERS_BOTTOM: f64 = PRAYERS_TOP + 6.0 * PRAYER_ROW;

/// The right column, beside a rule between the two.
const COLUMN_RULE: f64 = 388.0;
const WEATHER_LEFT: f64 = 412.0;
/// Six hourly cells across the weather column; the last one's chance of
/// rain (up to 80 right of its middle, at 50) ends by the margin.
const HOUR_STEP: f64 = 90.0;
const _: () = assert!(WEATHER_LEFT + 5.0 * HOUR_STEP + 50.0 + 80.0 <= RIGHT);

/// The radar raster's corner when rain is expected; the card is drawn over it.
pub(super) const RADAR_LEFT: i64 = RIGHT as i64 - RADAR_SIZE.0 as i64;
pub(super) const RADAR_TOP: i64 = 342;

/// The tallest landscape page (no host bar) and the shortest
/// ([`super::Page::MAX_INSET`] rows under one) both fit everything: the
/// radar card and the prayers end above the rain line.
const FOOTER_CLEARANCE: f64 = 44.0;
const SHORTEST: f64 = (super::WIDTH - super::Page::MAX_INSET) as f64;
const _: () = assert!(PRAYERS_BOTTOM + FOOTER_CLEARANCE <= SHORTEST - 22.0);
const _: () =
    assert!((RADAR_TOP + RADAR_SIZE.1 as i64 + 2) as f64 + FOOTER_CLEARANCE <= SHORTEST - 22.0);

/// The clock and dates on the left, the next prayer's names under them, and
/// the countdown, the largest thing on the page, on the right.
pub(super) fn header(frame: &Frame) -> String {
    let tz = frame.config.location.timezone;
    let upcoming = frame.prayers.upcoming(frame.now);
    let (english, arabic) = upcoming.prayer.names(frame.prayers.date.weekday());
    let hijri = HijriDate::from_gregorian(
        frame.prayers.islamic_date(frame.now),
        frame.config.prayer.hijri_offset_days,
    );
    let date = frame
        .now
        .with_timezone(&tz)
        .format("%A, %-d %B")
        .to_string();
    let (clock, suffix) = clock_parts(frame.now, tz, frame.config.display.clock);
    // The names end by x 320 ("Jumu'ah" at 72 px); the widest countdown,
    // "in 10h 59m" at 140 px, starts right of x 370.
    [
        text(MARGIN - 4.0, 70.0, 72, &clock).weight(700).to_string(),
        suffix.map_or_else(String::new, |s| {
            text(MARGIN + 4.0 + numeric_width(&clock, 72.0), 70.0, 21, s)
                .weight(600)
                .to_string()
        }),
        text(RIGHT, 40.0, 22, &date).weight(600).end().to_string(),
        text(RIGHT, 70.0, 22, &hijri.english())
            .weight(600)
            .end()
            .to_string(),
        text(MARGIN, 120.0, 30, arabic).weight(600).to_string(),
        text(MARGIN - 2.0, 190.0, 72, english)
            .weight(700)
            .to_string(),
        countdown_hero(RIGHT, 190.0, &countdown(frame.now, upcoming.at)),
        bar(0.0, HEADER_RULE - 1.0, WIDTH, 2.0),
    ]
    .concat()
}

/// `in 9h 52m`, ending at `right`, with a small "in" so the numbers can be
/// large.
fn countdown_hero(right: f64, baseline: f64, remaining: &str) -> String {
    let (prefix, rest) = remaining.split_once(' ').unwrap_or(("", remaining));
    format!(
        r##"<text x="{right}" y="{baseline}" text-anchor="end" font-size="34" font-weight="600" fill="{MUTED}"><tspan dy="-18">{prefix} </tspan><tspan dy="18" font-size="140" font-weight="700" fill="#000">{rest}</tspan></text>"##
    )
}

/// The prayers down the left column, the weather in the right one, and the
/// rain line across the foot.
pub(super) fn body(frame: &Frame) -> String {
    let footer = f64::from(frame.page.height()) - 22.0;
    let mut body = prayers(frame);
    body += &bar(
        COLUMN_RULE - 1.0,
        PRAYERS_TOP,
        2.0,
        PRAYERS_BOTTOM - PRAYERS_TOP,
    );
    let Some(snapshot) = frame.weather else {
        return body
            + &text(
                (WEATHER_LEFT + RIGHT) / 2.0,
                (PRAYERS_TOP + PRAYERS_BOTTOM) / 2.0,
                28,
                "Weather unavailable",
            )
            .middle()
            .fill(MUTED)
            .to_string();
    };
    body += &if frame.rain_expected() {
        weather_rain(frame, snapshot)
    } else {
        weather_clear(frame, snapshot)
    };
    body += &bar(0.0, footer - 39.0, WIDTH, 2.0);
    body + &rain_line(frame, &snapshot.data, footer)
}

fn prayers(frame: &Frame) -> String {
    let weekday = frame.prayers.date.weekday();
    let upcoming = frame.prayers.upcoming(frame.now);
    frame
        .prayers
        .board(frame.now)
        .into_iter()
        .enumerate()
        .map(|(index, (salah, at))| {
            prayer_cell(
                frame,
                (MARGIN, PRAYERS_TOP + index as f64 * PRAYER_ROW, PRAYER_ROW),
                salah,
                at,
                weekday,
                RowState::of(salah, at, upcoming, frame.now),
            )
        })
        .collect()
}

/// No rain: large hourly cells, the conditions and wind side by side, and
/// tomorrow under them.
fn weather_clear(frame: &Frame, snapshot: &Snapshot<Weather>) -> String {
    let w = &snapshot.data;
    let c = Conditions::new(frame, w);
    let tz = frame.config.location.timezone;
    let clock = frame.config.display.clock;
    let wind = 780.0;
    let mut body = hourly(w, frame.now, |hour, x| {
        hour_cell_big(hour, x, PRAYERS_TOP, tz, clock)
    });
    body += &bar(WEATHER_LEFT, 375.0, RIGHT - WEATHER_LEFT, 2.0);
    body += &[
        icon(c.sky, WEATHER_LEFT - 8.0, 388.0, 104.0),
        text(516.0, 468.0, 96, &c.temperature)
            .weight(700)
            .to_string(),
        text(516.0, 508.0, 34, c.label).weight(600).to_string(),
        text(516.0, 540.0, 21, &c.feels).fill(MUTED).to_string(),
        wind_arrow(c.wind_degrees, wind, 388.0, 72.0),
        text(wind + 84.0, 436.0, 46, &c.speed)
            .weight(700)
            .to_string(),
        text(
            wind + 90.0 + numeric_width(&c.speed, 46.0),
            436.0,
            20,
            c.unit,
        )
        .to_string(),
        text(wind, 488.0, 19, &c.gusts).to_string(),
        c.range.as_ref().map_or_else(String::new, |r| {
            text(wind, 530.0, 28, r).weight(600).to_string()
        }),
    ]
    .concat();
    body += &bar(WEATHER_LEFT, 559.0, RIGHT - WEATHER_LEFT, 2.0);
    body += &tomorrow_wide(w, frame.now, tz);
    body
}

/// Rain is coming: smaller hourly cells, the conditions in a narrow column
/// beside the radar card, tomorrow under them.
fn weather_rain(frame: &Frame, snapshot: &Snapshot<Weather>) -> String {
    let w = &snapshot.data;
    let c = Conditions::new(frame, w);
    let tz = frame.config.location.timezone;
    let clock = frame.config.display.clock;
    let left = WEATHER_LEFT;
    let mut body = hourly(w, frame.now, |hour, x| {
        hour_cell(hour, x, PRAYERS_TOP, tz, clock)
    });
    body += &bar(left, 327.0, RIGHT - left, 2.0);
    body += &[
        icon(c.sky, left - 6.0, 340.0, 80.0),
        text(left + 84.0, 404.0, 66, &c.temperature)
            .weight(700)
            .to_string(),
        text(left + 84.0, 436.0, 26, c.label)
            .weight(600)
            .to_string(),
        text(left, 468.0, 18, &c.feels).fill(MUTED).to_string(),
        wind_arrow(c.wind_degrees, left, 482.0, 48.0),
        text(left + 58.0, 514.0, 34, &c.speed)
            .weight(700)
            .to_string(),
        text(
            left + 64.0 + numeric_width(&c.speed, 34.0),
            514.0,
            17,
            c.unit,
        )
        .to_string(),
        text(left + 58.0, 540.0, 17, &c.gusts).to_string(),
        c.range.as_ref().map_or_else(String::new, |r| {
            text(left, 574.0, 22, r).weight(600).to_string()
        }),
    ]
    .concat();
    body += &tomorrow_compact(w, frame.now, tz, left);
    body += &radar_card(frame, (RADAR_LEFT, RADAR_TOP));
    body
}

/// The next six hours across the weather column.
fn hourly(
    w: &Weather,
    now: DateTime<Utc>,
    cell: impl Fn(&crate::weather::Hour, f64) -> String,
) -> String {
    next_hours(&w.hours, now, 6)
        .iter()
        .enumerate()
        .map(|(i, hour)| cell(hour, WEATHER_LEFT + HOUR_STEP * i as f64))
        .collect()
}

/// Tomorrow across the weather column.
fn tomorrow_wide(w: &Weather, now: DateTime<Utc>, tz: Tz) -> String {
    let Some((day, hour)) = tomorrow(w, now, tz) else {
        return String::new();
    };
    [
        icon(hour.sky, WEATHER_LEFT - 4.0, 570.0, 56.0),
        text(WEATHER_LEFT + 68.0, 592.0, 22, "Tomorrow")
            .weight(600)
            .fill(MUTED)
            .to_string(),
        text(WEATHER_LEFT + 68.0, 626.0, 28, hour.sky.condition.label())
            .weight(600)
            .to_string(),
        text(
            RIGHT,
            626.0,
            36,
            &format!("H {}  L {}", degrees(day.high), degrees(day.low)),
        )
        .weight(700)
        .end()
        .to_string(),
    ]
    .concat()
}

/// Tomorrow in two lines under the conditions, clear of the radar card.
fn tomorrow_compact(w: &Weather, now: DateTime<Utc>, tz: Tz, left: f64) -> String {
    let Some((day, hour)) = tomorrow(w, now, tz) else {
        return String::new();
    };
    [
        icon(hour.sky, left - 4.0, 588.0, 40.0),
        text(left + 44.0, 604.0, 18, "Tomorrow")
            .weight(600)
            .fill(MUTED)
            .to_string(),
        text(
            left + 44.0,
            628.0,
            20,
            &format!(
                "{} · H {} L {}",
                hour.sky.condition.label(),
                degrees(day.high),
                degrees(day.low)
            ),
        )
        .weight(600)
        .to_string(),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::super::{Page, Shape};
    use super::*;

    #[test]
    fn a_landscape_page_is_the_panel_on_its_side() {
        let page = Page::of(Shape::Landscape, 56);
        assert_eq!((page.width(), page.height()), (1024, 702));
        assert_eq!(page.header_height(), HEADER_HEIGHT);
        assert_eq!(
            Page::of(Shape::Landscape, 0).header_height(),
            HEADER_HEIGHT,
            "the header strip doesn't move with a host's bar"
        );
        assert_eq!(page.radar_left(), 720);
        assert_eq!(page.radar_top(), 342);
        assert_eq!(Page::of(Shape::Landscape, 90), page, "no shorter than fits");
    }

    /// The glyphs of every text on a page, in page coordinates, with what
    /// it says.
    fn texts(svg: &str, options: &resvg::usvg::Options) -> Vec<(String, resvg::usvg::Rect)> {
        fn walk(group: &resvg::usvg::Group, out: &mut Vec<(String, resvg::usvg::Rect)>) {
            for node in group.children() {
                match node {
                    resvg::usvg::Node::Group(group) => walk(group, out),
                    resvg::usvg::Node::Text(text) => {
                        let said = text.chunks().iter().map(|c| c.text()).collect();
                        if let Some(glyphs) = text.flattened().abs_bounding_box() {
                            out.push((said, glyphs));
                        }
                    }
                    resvg::usvg::Node::Path(_) | resvg::usvg::Node::Image(_) => {}
                }
            }
        }
        let tree = resvg::usvg::Tree::from_str(svg, options).unwrap();
        let mut out = Vec::new();
        walk(tree.root(), &mut out);
        out
    }

    /// Through a week (Jumu'ah included), every few hours (the longest
    /// countdowns after Isha included), both clocks, with no weather, dry
    /// and with the radar, under a bar and without: every text is on the
    /// page, and no two touch.
    #[test]
    fn every_text_is_on_the_page_and_clear_of_the_others() {
        use crate::config::{ClockFormat, Config};
        use crate::prayer::DayTimes;
        use crate::weather::{Quarter, WET_MM};
        use chrono::Duration;
        let mut config: Config = toml::from_str(include_str!("../../config.example.toml")).unwrap();
        let mut dry = crate::weather::decode(
            include_str!("../../tests/fixtures/open-meteo.json"),
            config.location.timezone,
        )
        .unwrap();
        let start = dry.hours[0].at;
        let mut wet = dry.clone();
        wet.quarters = (0..400)
            .map(|i| Quarter {
                at: start + Duration::minutes(15 * i),
                precipitation_mm: WET_MM,
            })
            .collect();
        dry.quarters
            .iter_mut()
            .for_each(|q| q.precipitation_mm = 0.0);
        let snapshot = |data| Snapshot {
            data,
            fetched_at: start,
        };
        let (dry, wet) = (snapshot(dry), snapshot(wet));
        let radar = Snapshot {
            data: crate::radar::RadarImage {
                observed_at: start,
                map: crate::image::Gray {
                    width: RADAR_SIZE.0,
                    height: RADAR_SIZE.1,
                    pixels: vec![0xcc; (RADAR_SIZE.0 * RADAR_SIZE.1) as usize],
                },
            },
            fetched_at: start,
        };
        let mut options = resvg::usvg::Options::default();
        crate::render::FONTS
            .iter()
            .for_each(|font| options.fontdb_mut().load_font_data(font.to_vec()));
        let mut checked = 0;
        for clock in [ClockFormat::TwentyFourHour, ClockFormat::TwelveHour] {
            config.display.clock = clock;
            for page in [
                Page::of(Shape::Landscape, 0),
                Page::of(Shape::Landscape, 56),
            ] {
                for hours in (0..7 * 24).step_by(5) {
                    let now = start + Duration::hours(hours) + Duration::minutes(1);
                    let prayers = DayTimes::current(&config.location, &config.prayer, now).unwrap();
                    for (weather, radar) in
                        [(None, None), (Some(&dry), None), (Some(&wet), Some(&radar))]
                    {
                        let frame = Frame {
                            now,
                            config: &config,
                            prayers: &prayers,
                            weather,
                            radar,
                            page,
                        };
                        let texts = texts(&super::super::svg(&frame), &options);
                        let (width, height) = (page.width() as f32, page.height() as f32);
                        for (said, r) in &texts {
                            assert!(
                                r.left() >= 0.0
                                    && r.top() >= 0.0
                                    && r.right() <= width
                                    && r.bottom() <= height,
                                "{said:?} at {r:?} is off the {width}×{height} page at {now} ({clock:?})"
                            );
                        }
                        for (i, (a, ra)) in texts.iter().enumerate() {
                            for (b, rb) in &texts[i + 1..] {
                                let touch = ra.left() < rb.right()
                                    && rb.left() < ra.right()
                                    && ra.top() < rb.bottom()
                                    && rb.top() < ra.bottom();
                                assert!(
                                    !touch,
                                    "{a:?} at {ra:?} runs into {b:?} at {rb:?} at {now} ({clock:?}, {page:?})"
                                );
                            }
                        }
                        checked += texts.len();
                    }
                }
            }
        }
        assert!(checked > 10_000, "{checked}");
    }
}
