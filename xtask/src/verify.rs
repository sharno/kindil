//! `cargo xtask verify`: the formal models in verify/ (TLA+, checked with
//! everystate), and the traces kindil's tests record (src/trace.rs)
//! checked against them. See docs/DEVELOP.md, "Formal models".
use anyhow::{bail, Context};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// What a configuration is expected to say.
#[derive(Clone, Copy)]
enum Expect {
    Holds,
    /// A finding on the current code: the model keeps the property, and
    /// the check fails until the code is fixed. Then it holds, and this
    /// becomes `Holds`. (None is open now; the next one lands here.)
    #[allow(dead_code)]
    Fails(&'static str),
}

/// Every model configuration: the module, the .cfg, what it should say.
const CHECKS: &[(&str, &str, Expect)] = &[
    ("Sleep", "Sleep", Expect::Holds),
    ("Sleep", "SleepDoze", Expect::Holds),
    ("Sleep", "SleepUsb", Expect::Holds),
    ("Sleep", "SleepOpen", Expect::Holds),
    // Failed on 0.15.0; holds since a nap or sleep the app left is cancelled.
    ("Sleep", "SleepRaces", Expect::Holds),
    // Failed on 0.15.0; holds since the press count decides alarm or button.
    ("Sleep", "SleepNearAlarm", Expect::Holds),
    // Failed on 0.15.0; holds since only an armed alarm can be the alarm.
    ("Sleep", "SleepAlarmFails", Expect::Holds),
    // Failed on 0.15.0; holds since power::sleep looks for a charger before powering off.
    ("Sleep", "SleepPowerOff", Expect::Holds),
    // Failed on 0.15.0; holds since a nap ends on a monotonic deadline.
    ("Sleep", "SleepNapClock", Expect::Holds),
    // Whether a cable wakes a suspended PW1 is unmeasured; since the check alarm
    // is armed on a charger too, it holds either way.
    ("Sleep", "SleepCableQuiet", Expect::Holds),
    ("Launcher", "Launcher", Expect::Holds),
    // Failed on 0.15.0; holds since the commit copies, then renames over.
    ("Launcher", "LauncherCommitCut", Expect::Holds),
    ("Boot", "Boot", Expect::Holds),
    // Failed on 0.15.0; holds since the guard counts a boot before the overlays.
    ("Boot", "BootDark", Expect::Holds),
];

/// Where the tests record their traces.
const TRACES: &str = "target/verify/traces";
/// A UI test's trace: up to this many of the model's steps go unlogged
/// before each event (a host's nap, an alarm, a timer firing).
const UI_HIDDEN: &str = "3";

fn installed() -> bool {
    Command::new("everystate")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

/// A field of everystate's -json result, as written.
fn field<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let at = json.rfind(&format!("\"{key}\":"))? + key.len() + 3;
    let rest = &json[at..];
    let rest = rest.strip_prefix('"').unwrap_or(rest);
    let end = rest.find(['"', ',', '}']).unwrap_or(rest.len());
    Some(&rest[..end])
}

/// A part of `verify`.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Part {
    /// Every configuration of every model
    Models,
    /// The traces the tests record, against the models
    Traces,
}

pub fn verify(part: Option<Part>) -> anyhow::Result<()> {
    if !installed() {
        println!(
            "everystate isn't installed: skipping the formal models \
             (cargo install everystate, or npm i -g everystate; `nix develop` has it)"
        );
        return Ok(());
    }
    match part {
        Some(Part::Models) => models(),
        Some(Part::Traces) => conformance(),
        // One after the other: beside the traces' checks the models took
        // twice as long on CI's four cores.
        None => models().and_then(|()| conformance()),
    }
}

/// `f` over `items` on up to `threads` threads, the results in `items`' order.
fn par_map<T: Sync, R: Send>(items: &[T], threads: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.clamp(1, items.len().max(1)))
            .map(|_| {
                scope.spawn(|| {
                    std::iter::from_fn(|| {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        items.get(at).map(|item| (at, f(item)))
                    })
                    .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("a verify worker panicked"))
            .collect()
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, result)| result).collect()
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// One everystate run of a configuration.
struct Run {
    json: String,
    took: f64,
}

fn check(module: &str, cfg: &str, workers: bool) -> anyhow::Result<Run> {
    let mut command = Command::new("everystate");
    command.current_dir("verify").arg("-json");
    if workers {
        command.args(["-workers", "auto"]);
    }
    command.args(["-config", &format!("{cfg}.cfg"), &format!("{module}.tla")]);
    let since = Instant::now();
    let out = command.output().context("running everystate")?;
    let json = String::from_utf8_lossy(&out.stdout);
    Ok(Run {
        json: json.lines().last().unwrap_or_default().to_owned(),
        took: since.elapsed().as_secs_f64(),
    })
}

/// Liveness is checked on one thread, so each liveness configuration runs
/// beside the others, and the safety ones, on every core, one after another
/// beside them: the slowest liveness check is the whole wait.
fn models() -> anyhow::Result<()> {
    let liveness: Vec<bool> = CHECKS
        .iter()
        .map(|(_, cfg, _)| {
            std::fs::read_to_string(format!("verify/{cfg}.cfg"))
                .map(|text| text.contains("PROPERTIES"))
        })
        .collect::<Result<_, _>>()?;
    let indices =
        |live: bool| -> Vec<usize> { (0..CHECKS.len()).filter(|&i| liveness[i] == live).collect() };
    let groups: Vec<Vec<usize>> = indices(true)
        .into_iter()
        .map(|i| vec![i])
        .chain([indices(false)])
        .collect();
    let mut runs: Vec<(usize, anyhow::Result<Run>)> = par_map(&groups, groups.len(), |group| {
        group
            .iter()
            .map(|&i| {
                let (module, cfg, _) = CHECKS[i];
                (i, check(module, cfg, !liveness[i]))
            })
            .collect::<Vec<_>>()
    })
    .into_iter()
    .flatten()
    .collect();
    runs.sort_by_key(|(i, _)| *i);
    let mut wrong = Vec::new();
    for (i, run) in runs {
        let (module, cfg, expect) = CHECKS[i];
        let Run { json, took } = run?;
        let json = json.as_str();
        let status = field(json, "status").unwrap_or("?");
        let distinct = field(json, "distinct").unwrap_or("?");
        let name = field(json, "name").unwrap_or("a liveness property");
        let verdict = match (status, expect) {
            ("ok", Expect::Holds) => "holds".to_string(),
            ("ok", Expect::Fails(finding)) => {
                wrong.push(format!(
                    "{cfg}: holds now ({finding}): fixed? make it Expect::Holds"
                ));
                "HOLDS, expected to fail".to_string()
            }
            ("invariant" | "liveness" | "deadlock", Expect::Fails(finding)) => {
                format!("fails as expected: {name} ({finding})")
            }
            (_, Expect::Holds) => {
                wrong.push(format!("{cfg}: {status} {name}: {json}"));
                format!("FAILS: {status} {name}")
            }
            (_, Expect::Fails(_)) => {
                wrong.push(format!("{cfg}: {status}: {json}"));
                format!("ERROR: {status}")
            }
        };
        println!("{module:9} {cfg:18} {distinct:>9} states {took:6.1} s  {verdict}");
    }
    if !wrong.is_empty() {
        bail!("formal models:\n  {}", wrong.join("\n  "));
    }
    Ok(())
}

/// The traces the tests record, checked against verify/Sleep.tla: the
/// reducer's seeded random runs against SleepOpen (any event at any time),
/// the UI tests' runs against SleepTrace (the app's own timers, workers
/// and the host's naps and sleeps as modelled).
fn conformance() -> anyhow::Result<()> {
    let traces = Path::new(TRACES);
    let _ = std::fs::remove_dir_all(traces);
    let dir = std::fs::canonicalize(".")?.join(traces);
    // The build `cargo xtask test` made (nextest's: plain `cargo test`
    // rebuilt ring and up on Linux). A trace file is named after its test.
    crate::dev::run(
        crate::dev::cargo()
            .env("KINDIL_TRACE", &dir)
            .args(["nextest", "run", "--locked", "--workspace", "-E"])
            .arg("package(kindil) & (test(/^trace::/) | binary(slint_ui))"),
    )?;
    let mut files: Vec<_> = std::fs::read_dir(traces)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    files.sort();
    ensure_some(&files)?;
    // Each conform is one thread: as many at once as there are cores.
    let runs = par_map(&files, cores(), |file| -> anyhow::Result<_> {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let (cfg, hidden) = if name.starts_with("trace.random") {
            ("SleepOpen.cfg", "1")
        } else {
            ("SleepTrace.cfg", UI_HIDDEN)
        };
        let since = Instant::now();
        let out = Command::new("everystate")
            .current_dir("verify")
            .args(["conform", "-hidden", hidden, "-trace"])
            .arg(std::fs::canonicalize(file)?)
            .args(["-config", cfg, "Sleep.tla"])
            .output()
            .context("running everystate conform")?;
        Ok((name.into_owned(), cfg, since.elapsed().as_secs_f64(), out))
    });
    let mut wrong = Vec::new();
    for run in runs {
        let (name, cfg, took, out) = run?;
        let said = String::from_utf8_lossy(&out.stdout);
        let first = said.lines().next().unwrap_or_default();
        println!("conform {cfg:15} {took:6.1} s  {name}: {first}");
        if !out.status.success() {
            wrong.push(format!("{name}:\n{said}"));
        }
    }
    if !wrong.is_empty() {
        bail!(
            "traces that don't conform to verify/Sleep.tla:\n{}",
            wrong.join("\n")
        );
    }
    Ok(())
}

fn ensure_some(files: &[std::path::PathBuf]) -> anyhow::Result<()> {
    if files.len() < 2 {
        bail!("the tests recorded no traces in {TRACES}: is src/trace.rs called?");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_everystates_json() {
        let json = r#"{"status":"invariant","name":"TypeOK","generated":5,"distinct":4,"queue":0}"#;
        assert_eq!(field(json, "status"), Some("invariant"));
        assert_eq!(field(json, "name"), Some("TypeOK"));
        assert_eq!(field(json, "distinct"), Some("4"));
        assert_eq!(field(json, "missing"), None);
    }

    #[test]
    fn par_map_keeps_the_order_of_its_items() {
        let items: Vec<u32> = (0..50).collect();
        for threads in [0, 1, 3, 64] {
            assert_eq!(
                par_map(&items, threads, |n| n * 2),
                (0..50).map(|n| n * 2).collect::<Vec<_>>()
            );
        }
        assert!(par_map(&[] as &[u32], 4, |n| *n).is_empty());
    }

    #[test]
    fn every_configuration_is_checked() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../verify");
        let mut cfgs: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                name.strip_suffix(".cfg").map(str::to_owned)
            })
            // Only for traces.
            .filter(|cfg| cfg != "SleepTrace")
            .collect();
        cfgs.sort();
        let mut checked: Vec<String> = CHECKS.iter().map(|(_, cfg, _)| cfg.to_string()).collect();
        checked.sort();
        assert_eq!(cfgs, checked);
    }
}
