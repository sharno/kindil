//! The build, test and device-script tasks, run from the repo root.
use crate::device::Device;
use anyhow::{ensure, Context};
use std::path::{Path, PathBuf};
use std::process::Command;

const TARGET: &str = "armv7-unknown-linux-musleabihf";
/// kindil's installed binary on the Kindle's user storage.
const INSTALLED: &str = "/mnt/us/extensions/kindil/bin/kindil";

pub(crate) fn run(command: &mut Command) -> anyhow::Result<()> {
    let status = command
        .status()
        .with_context(|| format!("running {command:?}"))?;
    ensure!(status.success(), "{command:?} failed ({status})");
    Ok(())
}

fn output(command: &mut Command) -> anyhow::Result<String> {
    let out = command
        .output()
        .with_context(|| format!("running {command:?}"))?;
    ensure!(out.status.success(), "{command:?} failed ({})", out.status);
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// Cargo, without what `cargo run` set for xtask itself: build scripts (ring's)
/// declare `rerun-if-env-changed` on `CARGO_MANIFEST_DIR`, `CARGO_PKG_NAME`
/// and the like, so with xtask's values they rebuild, and then rebuild
/// again for a plain `cargo`, from ring up to every crate of the workspace.
pub(crate) fn cargo() -> Command {
    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .filter(|name| from_cargo_run(name))
        .for_each(|name| {
            command.env_remove(name);
        });
    command
}

/// The variables `cargo run` sets for the program it runs, `CARGO` aside.
fn from_cargo_run(name: &str) -> bool {
    name.starts_with("CARGO_PKG_")
        || name.starts_with("CARGO_MANIFEST_")
        || matches!(
            name,
            "CARGO_CRATE_NAME" | "CARGO_BIN_NAME" | "CARGO_PRIMARY_PACKAGE"
        )
}

/// Every test suite of the workspace: cargo-nextest runs each test in its
/// own process, every suite at once, and the doctests follow (nextest
/// doesn't run them).
pub fn test() -> anyhow::Result<()> {
    run(cargo().args(["nextest", "run", "--workspace", "--locked"]))?;
    run(cargo().args(["test", "--doc", "--workspace", "--locked"]))
}

/// docs/state-machines.md from the statum machines' graphs: the app's
/// (src/state_machines.rs) and the launcher's (launcher/src/state_machines.rs).
pub fn state_machines() -> anyhow::Result<()> {
    for package in ["kindil", "launcher"] {
        run(cargo()
            .args(["test", "--locked", "--package", package])
            .args(["state_machines::docs_state_machines_is_current"])
            .env("KINDIL_WRITE_STATE_MACHINES", "1"))?;
    }
    Ok(())
}

pub fn check() -> anyhow::Result<()> {
    lint()?;
    test()
}

/// fmt --check, clippy on every target with the Kindle backend, and the
/// shims that hand over to the launcher.
pub fn lint() -> anyhow::Result<()> {
    run(cargo().args(["fmt", "--all", "--check"]))?;
    run(cargo().args([
        "clippy",
        "--locked",
        "--workspace",
        "--all-targets",
        "--features",
        "kindil/kindle",
        "--",
        "-D",
        "warnings",
    ]))?;
    run(Command::new("shellcheck").args([
        "kindle/extensions/kindil/bin/start.sh",
        "kindle/extensions/kindil/bin/boot.sh",
        "kindle/extensions/kindil/boot/install.sh",
    ]))
}

pub fn fmt() -> anyhow::Result<()> {
    run(cargo().args(["fmt", "--all"]))?;
    run(Command::new("nix").arg("fmt"))
}

/// The flake's musl-aware link driver (or ARM_CC); built if missing.
fn arm_linker() -> anyhow::Result<String> {
    if let Ok(cc) = std::env::var("ARM_CC") {
        return Ok(cc);
    }
    let out = output(Command::new("nix").args(["eval", "--raw", ".#armv7-linker.outPath"]))?;
    let cc = format!("{out}/bin/armv7l-unknown-linux-gnueabihf-gcc");
    if !Path::new(&cc).exists() {
        run(Command::new("nix").args(["build", "--no-link", ".#armv7-linker"]))?;
    }
    ensure!(
        Path::new(&cc).exists(),
        "no ARM link driver; run 'nix build .#armv7-linker' or set ARM_CC"
    );
    Ok(cc)
}

fn arm_cargo(cc: &str) -> Command {
    let flags = format!("-C linker={cc} -C target-feature=+crt-static -C link-self-contained=no");
    let mut command = cargo();
    // rustdoc doesn't read RUSTFLAGS: without its own copy, doctests link
    // Rust's musl start files on top of the linker's (duplicate _start).
    command
        .env("CC_armv7_unknown_linux_musleabihf", cc)
        .env("RUSTFLAGS", &flags)
        .env("RUSTDOCFLAGS", &flags);
    command
}

/// dist/kindil, static ARMv7, with kindil's own wpa_supplicant, its SSH
/// server and its launcher inside.
pub fn device() -> anyhow::Result<PathBuf> {
    let cc = arm_linker()?;
    // Built for size (Cargo.toml's sshd profile).
    run(arm_cargo(&cc).args([
        "build",
        "--locked",
        "--profile",
        "sshd",
        "--package",
        "sshd",
        "--target",
        TARGET,
    ]))?;
    let sshd = std::fs::canonicalize(format!("target/{TARGET}/sshd/kindil-sshd"))?;
    println!(
        "SSH server: {} ({} bytes)",
        sshd.display(),
        std::fs::metadata(&sshd)?.len()
    );
    run(arm_cargo(&cc).args([
        "build",
        "--locked",
        "--release",
        "--package",
        "launcher",
        "--target",
        TARGET,
    ]))?;
    let launcher = std::fs::canonicalize(format!("target/{TARGET}/release/launcher"))?;
    let wpa = output(Command::new("nix").args([
        "build",
        "--no-link",
        "--print-out-paths",
        ".#wpa-supplicant-device",
    ]))?;
    run(arm_cargo(&cc)
        .env("KINDIL_WPA_SUPPLICANT", format!("{wpa}/bin/wpa_supplicant"))
        .env("KINDIL_SSHD", &sshd)
        .env("KINDIL_LAUNCHER", &launcher)
        .args([
            "build",
            "--locked",
            "--release",
            "--features",
            "kindle",
            "--target",
            TARGET,
        ]))?;
    std::fs::create_dir_all("dist")?;
    let binary = PathBuf::from("dist/kindil");
    std::fs::copy(format!("target/{TARGET}/release/kindil"), &binary)?;
    let header = output(Command::new("readelf").arg("-h").arg(&binary))?;
    ensure!(
        header
            .lines()
            .any(|l| l.contains("Machine:") && l.contains("ARM")),
        "not an ARM binary"
    );
    let program = output(Command::new("readelf").arg("-l").arg(&binary))?;
    ensure!(
        !program.contains("INTERP"),
        "the binary is dynamically linked"
    );
    println!(
        "device binary: {} ({} bytes, static ARMv7)",
        binary.display(),
        std::fs::metadata(&binary)?.len()
    );
    Ok(binary)
}

/// How the ARMv7 test binaries run here.
#[derive(Clone, Copy, Debug)]
enum ArmRunner {
    /// The CPU runs 32-bit ARM itself: an ARM Linux, or an AArch64 one
    /// with AArch32 at EL0 (GitHub's arm64 runners).
    Native,
    /// User-mode emulation, from any other Linux.
    Qemu,
}

const ARM_RUNNER_VAR: &str = "CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUNNER";

/// An arm64 kernel refuses the 32-bit personality unless every CPU can run
/// AArch32 at EL0, so `setarch linux32` answers exactly that.
fn arm_runner() -> ArmRunner {
    let aarch32 = || {
        Command::new("setarch")
            .args(["linux32", "true"])
            .status()
            .is_ok_and(|status| status.success())
    };
    match std::env::consts::ARCH {
        "arm" => ArmRunner::Native,
        "aarch64" if cfg!(target_os = "linux") && aarch32() => ArmRunner::Native,
        _ => ArmRunner::Qemu,
    }
}

pub fn test_arm() -> anyhow::Result<()> {
    let cc = arm_linker()?;
    let runner = arm_runner();
    println!("ARM tests: {runner:?}");
    let with_runner = |command: &mut Command| {
        match runner {
            ArmRunner::Native => command.env_remove(ARM_RUNNER_VAR),
            ArmRunner::Qemu => command.env(ARM_RUNNER_VAR, "qemu-arm"),
        };
    };
    // They run on the computer the Kindle is plugged into, never on it.
    let host_only = [
        "--exclude",
        "kindil-installer",
        "--exclude",
        "kindil-installer-gui",
    ];
    let mut tests = arm_cargo(&cc);
    with_runner(&mut tests);
    run(tests
        .args([
            "nextest",
            "run",
            "--locked",
            "--workspace",
            "--target",
            TARGET,
        ])
        .args(host_only))?;
    let mut doctests = arm_cargo(&cc);
    with_runner(&mut doctests);
    run(doctests
        .args([
            "test",
            "--doc",
            "--locked",
            "--workspace",
            "--target",
            TARGET,
        ])
        .args(host_only))
}

pub fn sim() -> anyhow::Result<()> {
    std::fs::create_dir_all("dist/sim")?;
    run(cargo().args([
        "run",
        "--quiet",
        "--",
        "preview",
        "dist/sim",
        "--config",
        "examples/kindil.toml",
        "--books",
        "examples/books",
    ]))?;
    let ffmpeg = Command::new("ffmpeg").arg("-version").output().is_ok();
    if !ffmpeg {
        println!("(install ffmpeg to convert the PPMs to PNG)");
        return Ok(());
    }
    for entry in std::fs::read_dir("dist/sim")? {
        let ppm = entry?.path();
        if ppm.extension().is_some_and(|e| e == "ppm") {
            run(Command::new("ffmpeg")
                .args(["-loglevel", "error", "-y", "-i"])
                .arg(&ppm)
                .arg(ppm.with_extension("png")))?;
        }
    }
    println!("PNGs in dist/sim");
    Ok(())
}

pub fn desktop() -> anyhow::Result<()> {
    run(cargo().args([
        "run",
        "--features",
        "desktop",
        "--",
        "desktop",
        "--config",
        "examples/kindil.toml",
        "--books",
        "examples/books",
    ]))
}

/// Builds, then copies the launcher files and the binary to the Kindle: the
/// launcher first, the binary last and moved into place, so a half-finished
/// copy never runs a stale binary.
pub fn deploy() -> anyhow::Result<()> {
    let binary = device()?;
    install_files(&Device::from_env()?, &binary)
}

/// The launcher files, then `binary`, into /mnt/us/extensions/kindil.
pub fn install_files(device: &Device, binary: &Path) -> anyhow::Result<()> {
    let launcher = Path::new("kindle/extensions/kindil");
    let files: Vec<PathBuf> = walk(launcher)?;
    device.run("mkdir -p /mnt/us/extensions/kindil /mnt/us/kindil")?;
    for file in &files {
        let inside = file.strip_prefix(launcher)?;
        let dir =
            Path::new("/mnt/us/extensions/kindil").join(inside.parent().unwrap_or(Path::new("")));
        device.run(&format!("mkdir -p '{}'", dir.display()))?;
        device.put(&[file], &dir.display().to_string())?;
    }
    // Staged aside, then moved over the old one in a single step.
    device.run("mkdir -p /mnt/us/extensions/kindil/bin.new")?;
    device.put(&[binary], "/mnt/us/extensions/kindil/bin.new")?;
    print!(
        "{}",
        device.run(
            "chmod 755 /mnt/us/extensions/kindil/bin.new/kindil && \
             mv /mnt/us/extensions/kindil/bin.new/kindil /mnt/us/extensions/kindil/bin/kindil && \
             rmdir /mnt/us/extensions/kindil/bin.new && \
             /mnt/us/extensions/kindil/bin/kindil --version"
        )?
    );
    Ok(())
}

fn walk(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(walk(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

/// Starts `script` on the Kindle with `args`, and kindil's lifeline beside it
/// (src/lifeline.rs), which brings kindil and Wi-Fi back when it ends or at
/// `deadline` seconds. The lifeline runs as `kindil-lifeline`, a link to
/// kindil's binary, so neither it nor the experiment takes it for kindil.
///
/// The link names the installed binary on the user storage, not the copy
/// on /var/local that kindil runs: a lifeline running the copy kept its
/// inode, so the launcher's next copy found no room (2026-11-15). The
/// lifeline therefore holds the user storage while it runs: USB drive mode
/// can't take the storage until it ends (with the copy it could, and the
/// lifeline lived through it). An install or deploy may still replace the
/// binary: both move a new file into place, and the lifeline keeps the old.
pub fn run_on_device(script: &Path, deadline: u64, args: &[String]) -> anyhow::Result<()> {
    ensure!(script.is_file(), "no script {}", script.display());
    let device = Device::from_env()?;
    let name = script
        .file_name()
        .context("a script file")?
        .to_string_lossy()
        .into_owned();
    device.put(&[script], "/var/local/kindil")?;
    let quoted: Vec<String> = args.iter().map(|a| shell_quote(a)).collect();
    print!(
        "{}",
        device.run_once(&format!(
            "cd /var/local/kindil; sh /var/local/kindil/{name} {} </dev/null >/dev/null 2>&1 & pid=$!; \
             ln -sf {INSTALLED} /var/local/kindil/kindil-lifeline; \
             setsid /var/local/kindil/kindil-lifeline {deadline} $pid </dev/null \
             >>/var/local/kindil/lifeline.log 2>&1 & \
             echo \"started {name} as $pid, lifeline at {deadline} s\"",
            quoted.join(" ")
        ))?
    );
    Ok(())
}

pub fn wait(hours: u64, command: &[String]) -> anyhow::Result<()> {
    let device = Device::from_env()?;
    device.wait(hours)?;
    println!("the Kindle answered");
    let command = if command.is_empty() {
        "/var/local/kindil/kindil --version; \
         grep -v 'weather:\\|radar:\\|start/running\\|stop/waiting' /var/local/kindil/kindil.log | tail -n 20; \
         wpa_cli -i wlan0 status 2>/dev/null | grep '^ssid\\|wpa_state\\|ip_address'"
            .to_owned()
    } else {
        command.join(" ")
    };
    print!("{}", device.run(&command)?);
    Ok(())
}

/// Single-quotes `arg` for the Kindle's shell.
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c))
    {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_gets_none_of_xtasks_own_variables() {
        assert!(from_cargo_run("CARGO_MANIFEST_DIR"));
        assert!(from_cargo_run("CARGO_PKG_VERSION_MAJOR"));
        assert!(from_cargo_run("CARGO_PRIMARY_PACKAGE"));
        assert!(!from_cargo_run("CARGO"));
        assert!(!from_cargo_run("CARGO_HOME"));
        assert!(!from_cargo_run(
            "CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUNNER"
        ));
        let removed: Vec<_> = cargo()
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        // The test runs under cargo, which sets them.
        assert!(removed.contains(&"CARGO_MANIFEST_DIR".to_owned()));
        assert!(removed.iter().all(|name| from_cargo_run(name)));
    }

    #[test]
    fn quotes_only_what_needs_it() {
        assert_eq!(shell_quote("600"), "600");
        assert_eq!(shell_quote("/var/local/x.sh"), "/var/local/x.sh");
        assert_eq!(shell_quote("two words"), "'two words'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }
}
