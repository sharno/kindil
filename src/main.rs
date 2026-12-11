use clap::{Parser, Subcommand};
use kindil::config::Config;
use kindil::host::Simulated;
use kindil::system::Touches;
#[cfg(feature = "kindle")]
use kindil::ui::Presented;
use kindil::ui::{App, Execution, Exit, Options, Panel};
use slint::ComponentHandle;
use std::path::PathBuf;
use std::sync::Arc;

/// kindil · قنديل — prayer-time dashboard and reader for the Kindle Paperwhite.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Settings file [default: /mnt/us/kindil/kindil.toml when present]
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Override the Miqat settings file
    #[arg(long, global = true)]
    miqat_config: Option<PathBuf>,
    /// Override the books directory
    #[arg(long, global = true)]
    books: Option<PathBuf>,
    /// Override where on-device choices are saved
    #[arg(long, global = true)]
    prefs: Option<PathBuf>,
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// Render every screen to DIR/*.ppm with a simulated device
    Preview { dir: PathBuf },
    /// Interactive window with a simulated device
    #[cfg(feature = "desktop")]
    Desktop,
    /// Run on the Kindle; start it from the KUAL launcher, which stops and
    /// restarts Amazon's UI around it
    #[cfg(feature = "kindle")]
    Kindle,
    /// Print kernel uevents (power button, USB cable) as they arrive, with
    /// every field; after each USB one, the cable, LUN, gadget and mounts
    Uevents {
        /// Only the USB cable, controller, gadget and charger
        #[arg(long)]
        usb: bool,
    },
    /// Print the fuel gauge read from the chip beside the driver's cached
    /// values (src/gauge.rs), once or every SECS seconds of the wall clock,
    /// so it keeps time through suspends
    Gauge {
        #[arg(long, value_name = "SECS")]
        every: Option<u64>,
    },
    /// Suspend once for SECONDS through doze's checked step (the wake alarm
    /// armed and read back first), for device tests
    #[cfg(feature = "kindle")]
    Nap { seconds: u64 },
    /// Install the uploaded release bundle, rolling back unless it comes up
    /// (run on the Kindle by `cargo xtask release`)
    Install { id: String },
    /// Bring the Kindle back online after experiment PID ends, or at
    /// DEADLINE seconds (run on the Kindle by `cargo xtask run`)
    Lifeline { deadline: u64, pid: i32 },
    /// Whether kindil starts at boot (KUAL's menu runs this; Settings →
    /// Power has the same choice), with a fresh count of failed boots
    /// Write the launcher this kindil carries to /var/local/kindil/launcher
    /// (start.sh and boot.sh run this when no launcher runs there)
    #[cfg(feature = "kindle")]
    Launcher,
    #[cfg(feature = "kindle")]
    #[command(name = "boot-mode")]
    StartAtBoot { mode: StartAtBoot },
}

/// `kindil boot-mode`'s choices.
#[cfg(feature = "kindle")]
#[derive(Clone, Copy, clap::ValueEnum)]
enum StartAtBoot {
    /// Boot to Amazon's UI
    Off,
    /// Start kindil once Amazon's UI is up
    On,
    /// Start kindil without Amazon's UI
    Standalone,
}

impl Cli {
    fn config(&self) -> anyhow::Result<Config> {
        let config = Config::load(self.config.as_deref())?;
        kindil::logging::set_zone(config.timezone);
        Ok(Config {
            miqat_config: self.miqat_config.clone().unwrap_or(config.miqat_config),
            books: self.books.clone().unwrap_or(config.books),
            prefs: self.prefs.clone().unwrap_or(config.prefs),
            ..config
        })
    }
}

/// Simulated runs never write next to the device's real preferences, or
/// its saved weather.
fn scratch_prefs(cli: &Cli, config: Config, dir: &std::path::Path) -> Config {
    Config {
        prefs: cli
            .prefs
            .clone()
            .unwrap_or_else(|| dir.join("kindil-prefs.toml")),
        saved_sources: dir.join("kindil-weather.json"),
        ..config
    }
}

fn preview(cli: &Cli, dir: &std::path::Path) -> anyhow::Result<()> {
    let config = scratch_prefs(cli, cli.config()?, dir);
    let miqat_config = config.miqat_config.clone();
    let window = kindil::preview::install()?;
    let app = App::new(Options {
        config,
        host: Arc::new(Simulated::default()),
        panel: Panel::Lcd,
        rotate: kindil::preview::rotator(),
        presented: None,
        execution: Execution::Inline,
        touches: Touches::default(),
        now: chrono::Utc::now,
    })?;
    app.refresh_now();
    let miqat = miqat_config
        .is_file()
        .then(|| miqat::config::Config::load(&miqat_config))
        .transpose()?;
    app.window.show()?;
    kindil::preview::screens(&app, &window, dir, miqat.as_ref())?;
    println!("previews: {}", dir.display());
    Ok(())
}

#[cfg(feature = "desktop")]
fn desktop(cli: &Cli) -> anyhow::Result<()> {
    let config = scratch_prefs(cli, cli.config()?, &std::env::temp_dir());
    let app = App::new(Options {
        config,
        host: Arc::new(Simulated::default()),
        panel: Panel::Lcd,
        // A desktop window only takes the turned size.
        rotate: std::rc::Rc::new(|_| {}),
        presented: None,
        execution: Execution::Background,
        touches: Touches::default(),
        now: chrono::Utc::now,
    })?;
    app.start();
    kindil::signals::quit_on_termination()?;
    app.window.run()?;
    app.shutdown();
    Ok(())
}

#[cfg(feature = "kindle")]
fn kindle(cli: &Cli) -> anyhow::Result<Exit> {
    kindil::logging::forward_log();
    use kindil::kindle::KindleHost;
    const REGULAR: &[u8] =
        include_bytes!("../crates/miqat/assets/fonts/IBMPlexSansArabic-Regular.ttf");
    let config = cli.config()?;
    let backend = slint_backend_kindle::install(REGULAR)?;
    let app = App::new(Options {
        config,
        host: Arc::new(KindleHost::open()),
        panel: Panel::Eink {
            full_refresh: backend.full_refresh_flag(),
            motion: backend.motion_flag(),
        },
        rotate: std::rc::Rc::new(backend.rotator()),
        presented: Some(Presented {
            updates: Arc::new(slint_backend_kindle::updates_sent),
            wait_idle: slint_backend_kindle::wait_for_panel,
        }),
        execution: Execution::Background,
        touches: Touches::new(backend.touch_counter()),
        now: chrono::Utc::now,
    })?;
    app.start();
    kindil::signals::quit_on_termination()?;
    app.window.run()?;
    app.shutdown();
    // Its SSH server goes with it, and its port is shut.
    kindil::ssh::stop();
    // Never left holding the charger off (a crash is caught by the next
    // start, or the launcher, src/power.rs).
    kindil::kindle::release_charging();
    // The kernel's firmware timeout back, for Amazon's Wi-Fi (src/firmware.rs).
    let _ = kindil::firmware::restore(std::path::Path::new(kindil::firmware::TIMEOUT));
    // An install asked for the new binary (src/install.rs).
    if kindil::signals::restart_asked() {
        return Ok(Exit::Restart);
    }
    Ok(app.exit())
}

/// For recording the PW1's USB events by hand (docs/USB-DRIVE-TEST.md).
fn uevents(usb_only: bool) -> anyhow::Result<()> {
    use std::io::Write;
    let listener = kindil::uevent::Listener::open()?;
    let since = std::time::Instant::now();
    println!("{:>9.3} {}", 0.0, kindil::usb::describe().trim());
    loop {
        let event = listener.next()?;
        let usb = kindil::drive::is_usb(&event);
        if usb_only && !usb {
            continue;
        }
        let at = since.elapsed().as_secs_f64();
        println!("{at:>9.3} {event}");
        if usb {
            println!(
                "{:>9} signal={:?}\n{:>9} {}",
                "",
                kindil::drive::signal(&event),
                "",
                kindil::usb::describe().trim()
            );
        }
        // Piped into tee or a file: every line as it comes.
        std::io::stdout().flush()?;
    }
}

/// For comparing the chip with the driver's cache by hand (src/gauge.rs).
fn gauge(every: Option<u64>) -> anyhow::Result<()> {
    use kindil::gauge::{read, Cached, Window, DIR};
    use std::io::Write;
    let show = |value: Option<String>| value.unwrap_or_else(|| "?".into());
    let mut last: Option<i64> = None;
    loop {
        let now = chrono::Utc::now();
        if last.is_none_or(|at| now.timestamp() >= at + every.unwrap_or(0) as i64) {
            last = Some(now.timestamp());
            let cached = Cached::read(std::path::Path::new(DIR));
            let fresh = match read(&Window::default()) {
                Ok(reading) => format!(
                    "{}% {} mAh {} mA {} °F",
                    reading.percent, reading.charge.0, reading.current, reading.temperature
                ),
                Err(error) => format!("failed: {error:#}"),
            };
            println!(
                "{} chip {fresh} | cached {}% {} mAh {} mA {} °F",
                now.format("%Y-%m-%dT%H:%M:%SZ"),
                show(cached.percent.map(|p| p.to_string())),
                show(cached.charge.map(|c| c.0.to_string())),
                show(cached.current.map(|c| c.to_string())),
                show(cached.temperature.map(|t| t.to_string())),
            );
            std::io::stdout().flush()?;
            if every.is_none() {
                return Ok(());
            }
        }
        // Short sleeps: they don't count the time suspended, the clock does.
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

fn main() -> std::process::ExitCode {
    // Run as udhcpc's hook (a link named kindil-dhcp): no command line.
    let mut args = std::env::args();
    let name = args.next().unwrap_or_default();
    let called = std::path::Path::new(&name).file_name();
    if called == Some(std::ffi::OsStr::new(kindil::dhcp::NAME)) {
        kindil::dhcp::hook(&args.next().unwrap_or_default());
        return std::process::ExitCode::SUCCESS;
    }
    // Run as `kindil-lifeline DEADLINE PID` (a link `cargo xtask run`
    // makes), so it is told apart from kindil.
    if called == Some(std::ffi::OsStr::new(kindil::lifeline::NAME)) {
        let Some((deadline, pid)) = kindil::lifeline::parse(&args.collect::<Vec<_>>()) else {
            kindil::log!("usage: {} DEADLINE PID", kindil::lifeline::NAME);
            return std::process::ExitCode::from(2);
        };
        kindil::lifeline::lifeline(deadline, pid);
        return std::process::ExitCode::SUCCESS;
    }
    let cli = Cli::parse();
    let result = match &cli.mode {
        Mode::Preview { dir } => preview(&cli, dir).map(|()| Exit::Quit),
        #[cfg(feature = "desktop")]
        Mode::Desktop => desktop(&cli).map(|()| Exit::Quit),
        #[cfg(feature = "kindle")]
        Mode::Kindle => kindle(&cli),
        Mode::Uevents { usb } => uevents(*usb).map(|()| Exit::Quit),
        Mode::Gauge { every } => gauge(*every).map(|()| Exit::Quit),
        #[cfg(feature = "kindle")]
        Mode::Nap { seconds } => kindil::kindle::test_nap(*seconds).map(|()| Exit::Quit),
        Mode::Install { id } => kindil::install::install(
            id,
            &kindil::install::Paths::default(),
            &kindil::install::Timing::default(),
            &kindil::install::Device,
        )
        .map(|()| Exit::Quit),
        #[cfg(feature = "kindle")]
        Mode::Launcher => kindil::launcher::install(std::path::Path::new(kindil::launcher::PATH))
            .map(|wrote| {
                println!(
                    "launcher {}",
                    if wrote { "written" } else { "already there" }
                );
                Exit::Quit
            }),
        #[cfg(feature = "kindle")]
        Mode::StartAtBoot { mode } => {
            use kindil::host::{Boot, Host};
            let boot = match mode {
                StartAtBoot::Off => Boot::Off,
                StartAtBoot::On => Boot::AfterAmazon,
                StartAtBoot::Standalone => Boot::Standalone,
            };
            kindil::kindle::KindleHost::open()
                .set_boot_start(boot)
                .map(|()| {
                    println!("start at boot: {boot:?}");
                    Exit::Quit
                })
        }
        Mode::Lifeline { deadline, pid } => {
            kindil::lifeline::lifeline(std::time::Duration::from_secs(*deadline), *pid);
            Ok(Exit::Quit)
        }
    };
    match result {
        Ok(Exit::Quit) => std::process::ExitCode::SUCCESS,
        Ok(Exit::Restart) => std::process::ExitCode::from(kindil::update::RESTART_EXIT_CODE),
        Err(error) => {
            kindil::log!("kindil: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
