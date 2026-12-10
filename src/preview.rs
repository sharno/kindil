//! Headless rendering: the production window on a software framebuffer with
//! no devices, for previews and tests. The framebuffer is the panel's, and
//! the window is turned on it as the Kindle's backend turns it
//! ([`rotator`]), so [`pixels`] is what the glass shows.
use crate::orientation::{Orientation, PANEL};
use crate::ui::{App, DashboardKind, Kindil, Page, Rotate, ScreenOrientation, System};
use panel_rotation::{Point, Rotation};
use slint::platform::{
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    Platform, WindowAdapter,
};
use slint::ComponentHandle;
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

/// The panel's width and height.
pub const WIDTH: u32 = PANEL.width;
pub const HEIGHT: u32 = PANEL.height;

thread_local! {
    /// How the window is turned on the panel: per thread, as Slint's
    /// platform is, and set back upright by [`install`].
    static ROTATION: Cell<Rotation> = const { Cell::new(Rotation::None) };
}

/// The turn the app asks for, for [`crate::ui::Options::rotate`]: the next
/// [`pixels`] draws the window turned.
pub fn rotator() -> Rotate {
    Rc::new(|rotation| ROTATION.with(|r| r.set(rotation)))
}

/// How the window is turned on the panel now.
pub fn rotation() -> Rotation {
    ROTATION.with(Cell::get)
}

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    start: std::time::Instant,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> std::time::Duration {
        self.start.elapsed()
    }
}

pub fn install() -> Result<Rc<MinimalSoftwareWindow>, slint::PlatformError> {
    // A fresh buffer per frame: ReusedBuffer would leave unchanged regions
    // black in the first snapshot.
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        start: std::time::Instant::now(),
    }))
    .map_err(|e| slint::PlatformError::Other(e.to_string()))?;
    ROTATION.with(|r| r.set(Rotation::None));
    window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
    Ok(window)
}

/// The panel's pixels, [`WIDTH`] × [`HEIGHT`], with the window drawn turned
/// as the Kindle draws it. Upright, the window's own.
pub fn pixels(window: &MinimalSoftwareWindow) -> Vec<slint::Rgb8Pixel> {
    let mut pixels = vec![slint::Rgb8Pixel::default(); (WIDTH * HEIGHT) as usize];
    window.window().request_redraw();
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        renderer.set_rendering_rotation(rotation().rendering());
        renderer.render(&mut pixels, WIDTH as usize);
    });
    pixels
}

/// The window as its reader sees it, from the panel's `pixels` turned
/// `rotation`: each window pixel is the panel pixel its centre lands on
/// ([`Rotation::to_panel`]). Returns the window's width and its pixels.
pub fn upright(pixels: &[slint::Rgb8Pixel], rotation: Rotation) -> (u32, Vec<slint::Rgb8Pixel>) {
    let window = rotation.window(PANEL);
    let turned = (0..window.width * window.height)
        .map(|i| {
            let centre = Point {
                x: (i % window.width) as f32 + 0.5,
                y: (i / window.width) as f32 + 0.5,
            };
            let at = rotation.to_panel(PANEL, centre);
            pixels[at.y as usize * WIDTH as usize + at.x as usize]
        })
        .collect();
    (window.width, turned)
}

/// Binary PPM of the window as its reader sees it, upright: no image
/// encoder in the binary just for previews.
pub fn snapshot(window: &MinimalSoftwareWindow, path: &Path) -> std::io::Result<()> {
    let (width, turned) = upright(&pixels(window), rotation());
    let height = turned.len() as u32 / width;
    let header = format!("P6\n{width} {height}\n255\n");
    let body = turned.into_iter().flat_map(|p| [p.r, p.g, p.b]);
    std::fs::write(path, header.bytes().chain(body).collect::<Vec<u8>>())
}

fn pointer(window: &MinimalSoftwareWindow, event: slint::platform::WindowEvent) {
    window.window().dispatch_event(event);
    slint::platform::update_timers_and_animations();
}

/// The same pointer path the Kindle backend uses.
pub fn tap(window: &MinimalSoftwareWindow, x: f32, y: f32) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let position = slint::LogicalPosition::new(x, y);
    pointer(
        window,
        WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        },
    );
    pointer(
        window,
        WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        },
    );
}

/// A vertical finger drag, for scrolling lists.
pub fn drag(window: &MinimalSoftwareWindow, x: f32, from: f32, to: f32) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let at = |y| slint::LogicalPosition::new(x, y);
    pointer(
        window,
        WindowEvent::PointerPressed {
            position: at(from),
            button: PointerEventButton::Left,
        },
    );
    (1..=8).for_each(|step| {
        let y = from + (to - from) * step as f32 / 8.0;
        pointer(window, WindowEvent::PointerMoved { position: at(y) });
    });
    pointer(
        window,
        WindowEvent::PointerReleased {
            position: at(to),
            button: PointerEventButton::Left,
        },
    );
}

/// Every screen, in a fixed state, as `<dir>/<name>.ppm`, upright and then
/// held on its side (`<name>-landscape.ppm`); `miqat` lays out the
/// dashboard's fixture pages, with the radar too.
pub fn screens(
    app: &App,
    window: &MinimalSoftwareWindow,
    dir: &Path,
    miqat: Option<&miqat::config::Config>,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    [
        (Orientation::Portrait, ""),
        (Orientation::LandscapeLeft, "-landscape"),
    ]
    .into_iter()
    .try_for_each(|(orientation, suffix)| {
        let k = app.window.global::<Kindil>();
        k.invoke_choose_orientation(ScreenOrientation::from(orientation));
        let page = crate::dashboards::page(orientation);
        let noon = chrono::DateTime::from_timestamp(1_794_398_400, 0)
            .ok_or_else(|| anyhow::anyhow!("fixture instant"))?;
        let frames = miqat
            .map(|config| {
                anyhow::Ok((
                    crate::dashboards::preview(config, (noon, page))?,
                    crate::dashboards::preview_rain(config, (noon, page))?,
                ))
            })
            .transpose()?;
        shoot(
            app,
            window,
            &|name| dir.join(format!("{name}{suffix}.ppm")),
            frames,
        )
    })?;
    app.window
        .global::<Kindil>()
        .invoke_choose_orientation(ScreenOrientation::Portrait);
    Ok(())
}

/// Every screen once, each to the file `path` names; `frames` is the
/// dashboard's page, and its page with rain on the way.
fn shoot(
    app: &App,
    window: &MinimalSoftwareWindow,
    path: &dyn Fn(&str) -> std::path::PathBuf,
    frames: Option<(miqat::image::Gray, miqat::image::Gray)>,
) -> anyhow::Result<()> {
    let k = app.window.global::<Kindil>();
    let shot = |name: &str| snapshot(window, &path(name));
    k.set_clock("09:41".into());
    k.set_date("Thursday 12 November".into());

    let rain = frames.map(|(page, rain)| {
        app.set_miqat(page);
        rain
    });
    k.set_dashboard(DashboardKind::Miqat);
    k.invoke_go(Page::Dashboard);
    shot("dashboard-miqat")?;
    k.set_panel_open(true);
    shot("dashboard-miqat-panel")?;
    k.set_panel_open(false);
    k.set_chrome_visible(true);
    shot("dashboard-miqat-tabs")?;
    k.set_chrome_visible(false);
    if let Some(rain) = rain {
        app.set_miqat(rain);
        shot("dashboard-miqat-rain")?;
    }
    k.set_dashboard(DashboardKind::Clock);
    k.invoke_go(Page::Dashboard);
    shot("dashboard-clock")?;

    k.invoke_go(Page::Library);
    shot("library")?;
    if slint::Model::row_count(&k.get_books()) > 0 {
        k.set_selected_book(0);
        shot("library-actions")?;
        k.set_selected_book(-1);
        k.invoke_open_book(0);
        k.invoke_next_page();
        shot("reader")?;
        k.set_panel_open(true);
        shot("reader-panel")?;
        k.set_panel_open(false);
    }

    k.invoke_go(Page::Settings);
    shot("settings")?;
    [
        (Page::Display, "settings-display"),
        (Page::Prayer, "settings-prayer"),
        (Page::Wifi, "settings-wifi"),
        (Page::Remote, "settings-remote"),
        (Page::Power, "settings-power"),
        (Page::Updates, "settings-updates"),
        (Page::About, "settings-about"),
    ]
    .into_iter()
    .try_for_each(|(page, name)| {
        k.invoke_go(page);
        shot(name)
    })?;

    // The Asr choices, below the methods.
    k.invoke_go(Page::Prayer);
    let size = window.window().size();
    let (x, y) = (size.width as f32 / 2.0, size.height as f32);
    drag(window, x, y * 0.84, y * 0.16);
    drag(window, x, y * 0.84, y * 0.16);
    shot("settings-prayer-asr")?;

    // Settings → Location: a search, the internet-address lookup's question,
    // and typed coordinates with the time zones matching what was typed.
    k.invoke_go(Page::Location);
    shot("settings-location")?;
    k.invoke_go(Page::PlaceSearch);
    k.set_place_query("Amsterdam".into());
    k.invoke_search_places("Amsterdam".into());
    shot("settings-location-search")?;
    k.invoke_choose_place(0);
    shot("settings-location-search-confirm")?;
    k.invoke_go(Page::Location);
    k.invoke_locate_by_ip();
    shot("settings-location-ip")?;
    k.invoke_go(Page::Coordinates);
    k.set_typed_latitude("21.4225".into());
    k.set_typed_longitude("39.8262".into());
    k.set_typed_zone("Riy".into());
    k.invoke_filter_zones("Riy".into());
    shot("settings-location-coordinates")?;
    k.set_typed_zone("".into());
    k.set_typed_latitude("".into());
    k.set_typed_longitude("".into());

    k.invoke_go(Page::Networks);
    k.invoke_scan_networks();
    shot("networks")?;
    k.set_join_ssid("Home".into());
    k.set_join_open(true);
    shot("networks-join")?;
    k.set_join_open(false);
    k.invoke_go(Page::Dashboard);

    [
        (System::Asleep, "asleep"),
        (System::UsbDrive, "usb-drive"),
        (System::Off, "off"),
    ]
    .into_iter()
    .try_for_each(|(system, name)| {
        k.set_system(system);
        shot(name)
    })?;
    k.set_system(System::App);
    Ok(())
}
