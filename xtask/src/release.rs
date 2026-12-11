//! Installing a signed GitHub release on the Kindle.
//!
//! The release's binary is checked against the key kindil's own updater
//! trusts (`src/update.rs`) and bundled with the launcher files from the
//! release's tag. On the Kindle the release installs itself: its binary,
//! uploaded beside the bundle, runs `kindil install` (src/install.rs), which
//! rolls back unless kindil comes back up with its Wi-Fi.
//!
//! First, the release's commit must have passed CI and its Release run
//! (GitHub's API, with `GH_TOKEN` if set): a release whose tests failed
//! never reaches the Kindle. Runs still going are waited for.
use crate::device::Device;
use anyhow::{bail, ensure, Context};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const REPO: &str = "sharno/kindil";
const DEPLOY: &str = "/mnt/us/kindil-deploy";
const LOG: &str = "/var/local/kindil/deploy.log";
/// How long `kindil install` gets to show it runs: a line in the log, or
/// still running.
const LAUNCH: Duration = Duration::from_secs(30);
/// The workflows a release's commit must have passed, by their files.
const REQUIRED: [&str; 2] = [".github/workflows/ci.yml", ".github/workflows/release.yml"];
/// How often, and how long, runs still going are asked about again: CI
/// takes up to its 40 minutes.
const RUNS_POLL: Duration = Duration::from_secs(30);
const RUNS_WAIT: Duration = Duration::from_secs(60 * 60);

/// A workflow run, as GitHub's API lists it.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct Run {
    pub id: u64,
    pub name: String,
    /// The workflow's file.
    pub path: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub html_url: String,
}

#[derive(serde::Deserialize)]
struct Runs {
    workflow_runs: Vec<Run>,
}

/// Where a run is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    /// Completed otherwise: failure, cancelled, timed_out and the like.
    Failed(String),
    /// Queued, in progress, waiting.
    Going(String),
}

impl Run {
    pub fn outcome(&self) -> Outcome {
        match (self.status.as_str(), self.conclusion.as_deref()) {
            ("completed", Some("success")) => Outcome::Succeeded,
            ("completed", conclusion) => Outcome::Failed(conclusion.unwrap_or("none").to_owned()),
            (status, _) => Outcome::Going(status.to_owned()),
        }
    }
}

/// The verdict on a release's commit, from its runs.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Passed,
    /// Some still going or not yet started, none failed: these.
    Going(Vec<String>),
    /// Failed: why, one line each.
    Failed(Vec<String>),
}

/// Each [`REQUIRED`] workflow's latest run among `runs` (one commit's)
/// must have succeeded.
pub fn verdict(runs: &[Run]) -> Verdict {
    let latest = |path: &str| runs.iter().filter(|r| r.path == path).max_by_key(|r| r.id);
    let (failed, going): (Vec<String>, Vec<String>) =
        REQUIRED
            .iter()
            .fold((Vec::new(), Vec::new()), |(mut failed, mut going), path| {
                match latest(path).map(|run| (run, run.outcome())) {
                    // Runs register seconds after the push or the release:
                    // not there yet is waited for, within RUNS_WAIT.
                    None => going.push(format!("{path}: not started")),
                    Some((_, Outcome::Succeeded)) => {}
                    Some((run, Outcome::Failed(conclusion))) => {
                        failed.push(format!("{}: {conclusion}, {}", run.name, run.html_url))
                    }
                    Some((run, Outcome::Going(status))) => {
                        going.push(format!("{}: {status}, {}", run.name, run.html_url))
                    }
                }
                (failed, going)
            });
    match (failed.is_empty(), going.is_empty()) {
        (false, _) => Verdict::Failed(failed),
        (true, false) => Verdict::Going(going),
        (true, true) => Verdict::Passed,
    }
}

/// The workflow runs of `commit`.
fn runs(commit: &str) -> anyhow::Result<Vec<Run>> {
    let url =
        format!("https://api.github.com/repos/{REPO}/actions/runs?head_sha={commit}&per_page=100");
    let request = ureq::get(&url).header("Accept", "application/vnd.github+json");
    let request = match std::env::var("GH_TOKEN") {
        Ok(token) if !token.is_empty() => {
            request.header("Authorization", format!("Bearer {token}"))
        }
        _ => request,
    };
    let body = request
        .call()
        .with_context(|| format!("GET {url}"))?
        .body_mut()
        .read_to_string()?;
    let runs: Runs = serde_json::from_str(&body).context("GitHub's workflow runs")?;
    Ok(runs.workflow_runs)
}

/// Fails unless `v<version>`'s commit passed CI and its Release run;
/// waits while they are still going.
fn passed(root: &Path, version: &str) -> anyhow::Result<()> {
    let commit = tagged_commit(root, version)?;
    let since = Instant::now();
    loop {
        match verdict(&runs(&commit)?) {
            Verdict::Passed => {
                println!("v{version} ({commit:.7}) passed CI and its Release run");
                return Ok(());
            }
            Verdict::Failed(why) => {
                bail!("v{version} ({commit:.7}) didn't pass:\n{}", why.join("\n"))
            }
            Verdict::Going(going) if since.elapsed() < RUNS_WAIT => {
                println!("waiting for v{version} ({commit:.7}): {}", going.join("; "));
                std::thread::sleep(RUNS_POLL);
            }
            Verdict::Going(going) => bail!(
                "v{version} ({commit:.7}) still not done after {} minutes: {}",
                RUNS_WAIT.as_secs() / 60,
                going.join("; ")
            ),
        }
    }
}

/// A release's binary, its signature checked.
pub struct Binary {
    pub version: String,
    pub bytes: Vec<u8>,
}

use kindil_installer::release::public_key;
/// The release key (src/update.rs's, the one the updater trusts) and its
/// check, shared with the installer.
pub use kindil_installer::release::verify;

fn download(url: &str) -> anyhow::Result<Vec<u8>> {
    let mut response = ureq::get(url)
        .call()
        .with_context(|| format!("GET {url}"))?;
    Ok(response
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_to_vec()?)
}

pub fn fetch(version: &str) -> anyhow::Result<Binary> {
    let key = public_key();
    let base = format!("https://github.com/{REPO}/releases/download/v{version}");
    let bytes = download(&format!("{base}/kindil"))?;
    let signature = String::from_utf8(download(&format!("{base}/kindil.minisig"))?)?;
    verify(&key, version, &bytes, &signature)?;
    Ok(Binary {
        version: version.to_owned(),
        bytes,
    })
}

fn git(root: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("git").arg("-C").arg(root).args(args).output()
}

/// The tag `v<version>`, fetched first if this clone lacks it (releases
/// are tagged on GitHub).
fn tag(root: &Path, version: &str) -> anyhow::Result<String> {
    let tag = format!("v{version}");
    if !git(
        root,
        &["rev-parse", "-q", "--verify", &format!("refs/tags/{tag}")],
    )?
    .status
    .success()
    {
        let refspec = format!("refs/tags/{tag}:refs/tags/{tag}");
        ensure!(
            git(root, &["fetch", "-q", "origin", &refspec])?
                .status
                .success(),
            "can't fetch {tag}"
        );
    }
    Ok(tag)
}

/// The commit `v<version>` tags.
fn tagged_commit(root: &Path, version: &str) -> anyhow::Result<String> {
    let tag = tag(root, version)?;
    let parsed = git(root, &["rev-parse", &format!("{tag}^{{commit}}")])?;
    ensure!(parsed.status.success(), "git rev-parse {tag} failed");
    Ok(String::from_utf8(parsed.stdout)?.trim().to_owned())
}

/// The launcher files at `v<version>`, as `git archive` gives them.
fn launcher_files(root: &Path, version: &str) -> anyhow::Result<Vec<u8>> {
    let tag = tag(root, version)?;
    let archive = git(root, &["archive", &tag, "kindle/extensions"])?;
    ensure!(archive.status.success(), "git archive {tag} failed");
    Ok(archive.stdout)
}

/// The bundle `kindil install` unpacks: `extensions/kindil/...` with
/// `binary` as `bin/kindil`, gzipped; with its SHA-256, which it checks.
pub fn bundle(launcher: &[u8], binary: &[u8]) -> anyhow::Result<(Vec<u8>, String)> {
    let mut out = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    out.mode(tar::HeaderMode::Deterministic);
    for entry in tar::Archive::new(launcher).entries()? {
        let mut entry = entry?;
        // Files only: unpacking makes their directories, and git archive's
        // directory entries would include `kindle/` itself, empty once
        // stripped.
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path()?.into_owned();
        let Ok(inside) = path.strip_prefix("kindle") else {
            continue;
        };
        // The release's own binary goes in below, never a stale one.
        if inside == Path::new("extensions/kindil/bin/kindil") {
            continue;
        }
        let mut header = entry.header().clone();
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut data)?;
        out.append_data(&mut header, inside, data.as_slice())?;
    }
    let mut header = tar::Header::new_gnu();
    header.set_size(binary.len() as u64);
    header.set_mode(0o755);
    header.set_entry_type(tar::EntryType::Regular);
    out.append_data(&mut header, "extensions/kindil/bin/kindil", binary)?;
    let bundle = out.into_inner()?.finish()?;
    let sum = Sha256::digest(&bundle)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok((bundle, sum))
}

/// What `kindil install` logged for run `id`: done, rolled back or failed,
/// if yet.
pub fn outcome(log: &str, id: &str) -> Option<Result<String, String>> {
    let prefix = format!("install {id}: ");
    let lines: Vec<&str> = log.lines().filter(|line| line.contains(&prefix)).collect();
    let summary = lines.join("\n");
    lines.iter().rev().find_map(|line| {
        let said = line.split_once(&prefix)?.1;
        if said.starts_with("done") {
            Some(Ok(summary.clone()))
        } else if said.starts_with("rolled back") || said.starts_with("failed") {
            Some(Err(summary.clone()))
        } else {
            None
        }
    })
}

pub fn install(
    root: &Path,
    version: &str,
    rollback: Option<&str>,
    hours: u64,
) -> anyhow::Result<()> {
    let device = Device::from_env()?;
    passed(root, version)?;
    let new = fetch(version)?;
    let (bundle, sum) = bundle(&launcher_files(root, version)?, &new.bytes)?;
    let work = tempdir()?;
    let mut files = vec![
        write(&work, "bundle.tgz", &bundle)?,
        write(&work, "bundle.sha256", format!("{sum}\n").as_bytes())?,
        write(&work, "kindil.install", &new.bytes)?,
    ];
    if let Some(rollback) = rollback {
        files.push(write(&work, "kindil.rollback", &fetch(rollback)?.bytes)?);
    }
    println!(
        "v{} bundled and verified; waiting for the Kindle",
        new.version
    );
    device.wait(hours)?;
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs()
        .to_string();
    device.run(&format!(
        "mkdir -p {DEPLOY} && rm -f {DEPLOY}/kindil.rollback"
    ))?;
    let paths: Vec<&Path> = files.iter().map(|p| p.as_path()).collect();
    device.put(&paths, DEPLOY)?;
    // The log's directory first: on a Kindle kindil never ran on, the
    // redirect would fail and the install never start.
    let launched = device.run_once(&format!(
        "mkdir -p /var/local/kindil && chmod 755 {DEPLOY}/kindil.install && \
         {{ setsid {DEPLOY}/kindil.install install {id} </dev/null >>{LOG} 2>&1 & \
         echo \"launched $!\"; }}"
    ))?;
    let pid = launched
        .lines()
        .find_map(|line| line.strip_prefix("launched "))
        .and_then(|pid| pid.trim().parse::<u32>().ok())
        .with_context(|| format!("couldn't launch kindil install on the Kindle: {launched}"))?;
    started(&device, &id, pid)?;
    println!("installing v{} (run {id})", new.version);
    // The Kindle drops off the network while kindil restarts: keep asking.
    let since = Instant::now();
    while since.elapsed() < Duration::from_secs(15 * 60) {
        if let Ok(log) = device.run(&format!("grep 'install {id}: ' {LOG}")) {
            match outcome(&log, &id) {
                Some(Ok(summary)) => {
                    println!("{summary}");
                    return Ok(());
                }
                Some(Err(summary)) => bail!("{summary}"),
                None => {}
            }
        }
        std::thread::sleep(Duration::from_secs(10));
    }
    bail!("no outcome after 15 minutes; see /var/local/kindil/deploy.log on the Kindle")
}

/// Whether install `id` got going, from its lines in the log and, after
/// them, "alive" or "gone" for its process: Ok(true) if it did, Ok(false)
/// if it can't be told yet, Err with what it said if it ended first.
pub fn launch(said: &str, id: &str) -> Result<bool, String> {
    let prefix = format!("install {id}: ");
    if said.lines().any(|line| line.contains(&prefix)) {
        return Ok(true);
    }
    if said.lines().any(|line| line.trim() == "gone") {
        let said: Vec<&str> = said.lines().filter(|l| l.trim() != "gone").collect();
        return Err(said.join("\n"));
    }
    Ok(false)
}

/// Waits up to LAUNCH for install `id` (process `pid`) to log a line, and
/// fails at once if it exits without one: a binary that won't run on the
/// Kindle, a full disk.
fn started(device: &Device, id: &str, pid: u32) -> anyhow::Result<()> {
    let since = Instant::now();
    loop {
        // The log after the process check: a line written as it exits is
        // still seen.
        let asked = device.run_once(&format!(
            "if kill -0 {pid} 2>/dev/null; then s=alive; else s=gone; fi; \
             grep 'install {id}: ' {LOG} || tail -n 5 {LOG} 2>/dev/null; echo $s"
        ));
        // The install restarts kindil, and its Wi-Fi with it: the Kindle
        // dropping off now is the install at work. Its outcome is waited
        // for next, through such gaps.
        let Ok(said) = asked else {
            println!("the Kindle dropped off as the install got going; waiting for its outcome");
            return Ok(());
        };
        match launch(&said, id) {
            Ok(true) => return Ok(()),
            Err(said) => bail!("kindil install {id} exited at once; the log ends:\n{said}"),
            Ok(false) if since.elapsed() >= LAUNCH => {
                // Still running: the backup of a large extension can take a
                // while on the PW1.
                println!("kindil install {id} runs but hasn't logged yet");
                return Ok(());
            }
            Ok(false) => std::thread::sleep(Duration::from_secs(2)),
        }
    }
}

fn tempdir() -> anyhow::Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join(format!("kindil-xtask-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> anyhow::Result<std::path::PathBuf> {
    let path = dir.join(name);
    std::fs::write(&path, bytes)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GitHub's runs of one commit, as `runs` decodes them: newest first.
    fn decoded(json: &str) -> Vec<Run> {
        serde_json::from_str::<Runs>(json).unwrap().workflow_runs
    }

    fn run(id: u64, workflow: &str, status: &str, conclusion: Option<&str>) -> String {
        let (name, path) = match workflow {
            "ci" => ("CI", ".github/workflows/ci.yml"),
            _ => ("Release", ".github/workflows/release.yml"),
        };
        let conclusion = conclusion.map_or("null".into(), |c| format!("\"{c}\""));
        format!(
            r#"{{"id":{id},"name":"{name}","path":"{path}","event":"push","status":"{status}",
               "conclusion":{conclusion},"html_url":"https://github.com/x/{id}","run_attempt":1}}"#
        )
    }

    fn runs_of(runs: &[String]) -> Vec<Run> {
        decoded(&format!(
            r#"{{"total_count":{},"workflow_runs":[{}]}}"#,
            runs.len(),
            runs.join(",")
        ))
    }

    /// 0.23.0's CI timed out on ARM while a shell loop of `gh run watch`
    /// went on to `cargo xtask release` regardless: the release now asks
    /// GitHub itself.
    #[test]
    fn a_release_needs_its_commits_ci_and_release_runs_to_have_passed() {
        let ok = |id, w| run(id, w, "completed", Some("success"));
        assert_eq!(
            verdict(&runs_of(&[ok(2, "release"), ok(1, "ci")])),
            Verdict::Passed
        );
        // The timeout cancels the job: cancelled.
        let timed_out = runs_of(&[
            ok(2, "release"),
            run(1, "ci", "completed", Some("cancelled")),
        ]);
        assert_eq!(
            verdict(&timed_out),
            Verdict::Failed(vec!["CI: cancelled, https://github.com/x/1".into()])
        );
        let going = runs_of(&[ok(2, "release"), run(1, "ci", "in_progress", None)]);
        assert_eq!(
            verdict(&going),
            Verdict::Going(vec!["CI: in_progress, https://github.com/x/1".into()])
        );
        // A failure is final, whatever else still runs.
        let both = runs_of(&[
            run(2, "release", "completed", Some("failure")),
            run(1, "ci", "queued", None),
        ]);
        assert!(matches!(verdict(&both), Verdict::Failed(why) if why.len() == 1));
        // 0.24.0: asked right after the push, neither run had registered.
        assert_eq!(
            verdict(&runs_of(&[ok(1, "ci")])),
            Verdict::Going(vec![".github/workflows/release.yml: not started".into()])
        );
        assert!(matches!(verdict(&[]), Verdict::Going(why) if why.len() == 2));
        // The latest run of a workflow counts: a run again that passed.
        let again = runs_of(&[
            ok(3, "ci"),
            ok(2, "release"),
            run(1, "ci", "completed", Some("failure")),
        ]);
        assert_eq!(verdict(&again), Verdict::Passed);
    }

    #[test]
    fn rejects_a_signature_that_doesnt_match() {
        let signature = "untrusted comment: x\nRUQ=\ntrusted comment: kindil v1.0.0\nAAAA\n";
        assert!(verify(&public_key(), "1.0.0", b"kindil", signature).is_err());
    }

    fn launcher() -> Vec<u8> {
        let mut out = tar::Builder::new(Vec::new());
        // Directory entries, as git archive writes them.
        for dir in ["kindle/", "kindle/extensions/", "kindle/extensions/kindil/"] {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header.set_mode(0o755);
            out.append_data(&mut header, dir, std::io::empty()).unwrap();
        }
        for (path, body) in [
            ("kindle/extensions/kindil/menu.json", "{}"),
            ("kindle/extensions/kindil/bin/start.sh", "#!/bin/sh\n"),
            ("kindle/extensions/kindil/bin/kindil", "a stale binary"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            out.append_data(&mut header, path, body.as_bytes()).unwrap();
        }
        out.into_inner().unwrap()
    }

    #[test]
    fn bundles_the_launcher_with_the_release_binary() {
        let (bundle, sum) = bundle(&launcher(), b"the release").unwrap();
        assert_eq!(sum.len(), 64);
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bundle.as_slice()));
        let mut found: Vec<(String, String, u32)> = archive
            .entries()
            .unwrap()
            .map(|entry| {
                let mut entry = entry.unwrap();
                let path = entry.path().unwrap().display().to_string();
                let mode = entry.header().mode().unwrap();
                let mut body = String::new();
                std::io::Read::read_to_string(&mut entry, &mut body).unwrap();
                (path, body, mode)
            })
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                (
                    "extensions/kindil/bin/kindil".into(),
                    "the release".into(),
                    0o755
                ),
                (
                    "extensions/kindil/bin/start.sh".into(),
                    "#!/bin/sh\n".into(),
                    0o644
                ),
                ("extensions/kindil/menu.json".into(), "{}".into(), 0o644),
            ]
        );
        // The same inputs, the same bundle.
        assert_eq!(super::bundle(&launcher(), b"the release").unwrap().1, sum);
    }

    #[test]
    fn tells_whether_the_install_got_going() {
        assert_eq!(launch("alive\n", "7"), Ok(false), "too early to tell");
        assert_eq!(
            launch(
                "2026-11-15 00:12:25 install 7: installing kindil 0.9.1\ngone\n",
                "7"
            ),
            Ok(true),
            "it said something: the outcome tells the rest"
        );
        assert_eq!(
            launch("sh: kindil.install: not found\ngone\n", "7"),
            Err("sh: kindil.install: not found".into())
        );
        assert_eq!(
            launch("x install 6: done: kindil 0.9.0\ngone\n", "7"),
            Err("x install 6: done: kindil 0.9.0".into()),
            "another run's lines don't count"
        );
    }

    #[test]
    fn reads_the_installs_outcome() {
        let log = "2026-11-15 00:12:25 install 7: installing kindil 0.9.1\n\
                   2026-11-15 00:13:27 install 6: done: kindil 0.9.0\n\
                   2026-11-15 00:13:27 install 7: up 21 s after installing\n";
        assert_eq!(outcome(log, "7"), None, "still going");
        let done = format!("{log}2026-11-15 00:14:27 install 7: done: kindil 0.9.1\n");
        assert!(matches!(outcome(&done, "7"), Some(Ok(summary)) if summary.lines().count() == 3));
        let back = format!("{log}2026-11-15 00:16:27 install 7: rolled back to kindil 0.9.0\n");
        assert!(matches!(outcome(&back, "7"), Some(Err(_))));
        assert!(matches!(
            outcome("x install 9: failed: checksum mismatch\n", "9"),
            Some(Err(_))
        ));
    }
}
