{
  description = "kindil (قنديل): Slint dashboard and reader for Kindle PW1";
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Builds the dependencies in a derivation of their own, keyed on the
    # Cargo files alone: a change to kindil's code rebuilds kindil, not them.
    crane.url = "github:ipetkov/crane";
  };
  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      crane,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forSystems = nixpkgs.lib.genAttrs systems;
      perSystem =
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          # Official prebuilt Rust + ARM musl std: no source-built cross rustc/GCC.
          rust = pkgs.rust-bin.stable."1.99.1".default.override {
            extensions = [
              "clippy"
              "rustfmt"
            ];
            targets = [ "armv7-unknown-linux-musleabihf" ];
          };
          platform = pkgs.makeRustPlatform {
            cargo = rust;
            rustc = rust;
          };
          craneLib = (crane.mkLib pkgs).overrideToolchain (_: rust);
          linker = pkgs.runCommand "kindil-arm-musl-linker" { } ''
            mkdir -p $out/bin
            cat > $out/bin/armv7l-unknown-linux-gnueabihf-gcc <<'EOF'
            #!${pkgs.runtimeShell}
            # cc-rs passes a Rust/LLVM triple which Zig spells differently.
            # The final explicit target wins, including the old kernel baseline.
            exec ${pkgs.zig}/bin/zig cc "$@" -target arm-linux.2.6.31-musleabihf -mcpu=cortex_a8
            EOF
            chmod +x $out/bin/armv7l-unknown-linux-gnueabihf-gcc
          '';
          target = "armv7-unknown-linux-musleabihf";
          # The TLA+ model checker `cargo xtask verify` runs (verify/), from
          # crates.io: not in nixpkgs.
          everystate = platform.buildRustPackage rec {
            pname = "everystate";
            version = "0.4.0";
            src = pkgs.fetchCrate {
              inherit pname version;
              hash = "sha256-j6T1hgQtYAZCWRolTuM4iRh4cii6CThD9OcKWEClN9s=";
            };
            cargoHash = "sha256-uY/kWX4pCX4RSCMI7WUGnyqkJ6pqnOIF+3A20Tp2Bwg=";
            doCheck = false;
          };
          # kindil's own wpa_supplicant: nixpkgs' pinned upstream source, built
          # with the same Zig cross compiler into one static binary. Only what
          # the PW1 needs: its wireless-extensions driver, WPA/WPA2 personal,
          # the control socket kindil talks to, and built-in crypto (no
          # OpenSSL, libnl or D-Bus).
          wpaSupplicant = pkgs.stdenv.mkDerivation {
            pname = "wpa_supplicant-device";
            inherit (pkgs.wpa_supplicant) version src;
            nativeBuildInputs = [ pkgs.zig ];
            dontConfigure = true;
            config = ''
              CONFIG_DRIVER_WEXT=y
              CONFIG_CTRL_IFACE=y
              CONFIG_BACKEND=file
              CONFIG_NO_CONFIG_WRITE=y
              CONFIG_L2_PACKET=linux
              CONFIG_ELOOP=eloop
              CONFIG_TLS=internal
              CONFIG_CRYPTO=internal
              CONFIG_INTERNAL_LIBTOMMATH=y
            '';
            # Not CONFIG_NO_WPA_PASSPHRASE: besides the wpa_passphrase tool it
            # drops PBKDF2, and with it every typed (quoted) password.
            passAsFile = [ "config" ];
            buildPhase = ''
              runHook preBuild
              export ZIG_GLOBAL_CACHE_DIR="$TMPDIR/zig-global-cache"
              export ZIG_LOCAL_CACHE_DIR="$TMPDIR/zig-local-cache"
              cd wpa_supplicant
              cp "$configPath" .config
              # From the environment: the Makefile appends its include paths,
              # which make variables on the command line would override.
              export CFLAGS="-Os -MMD -Wall" LDFLAGS="-static -s"
              make -j"$NIX_BUILD_CORES" \
                CC="${linker}/bin/armv7l-unknown-linux-gnueabihf-gcc" \
                wpa_supplicant wpa_cli
              runHook postBuild
            '';
            installPhase = ''
              mkdir -p $out/bin
              install -m755 wpa_supplicant wpa_cli $out/bin/
            '';
            dontStrip = true;
            dontFixup = true;
            meta.license = pkgs.lib.licenses.bsd3;
          };
          # The packages don't run the tests: `cargo xtask test`, `test-arm`
          # and `verify` do, in CI's jobs (docs/DEVELOP.md, "CI").
          common = {
            pname = "kindil";
            # Not lib.cleanSource: the flake's source is git's files already.
            src = ./.;
            strictDeps = true;
            doCheck = false;
            meta.license = pkgs.lib.licenses.mit;
          };
          host = craneLib.buildPackage (
            common
            // {
              cargoArtifacts = craneLib.buildDepsOnly (
                common
                // {
                  # The release build's dependencies alone, not `cargo check`'s too.
                  buildPhaseCargoCommand = "cargo build --locked --release";
                }
              );
            }
          );
          deviceCommon = common // {
            pname = "kindil-device";
            RUSTFLAGS = "-C linker=${linker}/bin/armv7l-unknown-linux-gnueabihf-gcc -C target-feature=+crt-static -C link-self-contained=no";
            CC_armv7_unknown_linux_musleabihf = "${linker}/bin/armv7l-unknown-linux-gnueabihf-gcc";
            preBuild = ''
              # Nix's sandbox HOME is intentionally unwritable. Zig needs a
              # writable cache for its musl/CRT artifacts as well as ring C.
              export ZIG_GLOBAL_CACHE_DIR="$TMPDIR/zig-global-cache"
              export ZIG_LOCAL_CACHE_DIR="$TMPDIR/zig-local-cache"
            '';
          };
          # The three builds the device binary takes. With the dependencies
          # alone (crane's dummy sources) each builds its dependencies: the
          # SSH server's for size, the launcher's and kindil's for speed.
          sshdBuild = "cargo build --locked --profile sshd --target ${target} --package sshd";
          launcherBuild = "cargo build --locked --release --target ${target} --package launcher";
          kindilBuild = "cargo build --locked --release --target ${target} --features kindle";
          device = craneLib.buildPackage (
            deviceCommon
            // {
              cargoArtifacts = craneLib.buildDepsOnly (
                deviceCommon
                // {
                  buildPhaseCargoCommand = ''
                    ${sshdBuild}
                    ${launcherBuild}
                    ${kindilBuild}
                  '';
                }
              );
              buildPhaseCargoCommand = ''
                # kindil carries its SSH server (sshd/, src/ssh.rs), built for size,
                ${sshdBuild}
                export KINDIL_SSHD="$PWD/target/${target}/sshd/kindil-sshd"
                # and its launcher (launcher/, src/launcher.rs).
                ${launcherBuild}
                export KINDIL_LAUNCHER="$PWD/target/${target}/release/launcher"
                ${kindilBuild}
              '';
              KINDIL_WPA_SUPPLICANT = "${wpaSupplicant}/bin/wpa_supplicant";
              # Cargo's release profile strips the ARM binary; do not run a
              # host-only strip tool on it during native stdenv fixup.
              dontStrip = true;
              doNotPostBuildInstallCargoBinaries = true;
              installPhaseCommand = ''
                mkdir -p $out/bin
                install -m755 target/${target}/release/kindil $out/bin/kindil
              '';
            }
          );
        in
        {
          packages = {
            default = host;
            kindil = host;
            kindil-device = device;
            armv7-linker = linker;
            wpa-supplicant-device = wpaSupplicant;
            inherit everystate;
          };
          checks = {
            host = host;
          };
          devShells.default = pkgs.mkShell (
            {
              packages = [
                rust
                linker
                pkgs.binutils
                pkgs.pkg-config
                pkgs.shellcheck
                pkgs.cargo-nextest
                everystate
              ]
              # qemu-arm, user-mode emulation, is Linux only: macOS's qemu
              # has system emulators alone, so ARM tests run on Linux.
              ++ pkgs.lib.optional pkgs.stdenv.hostPlatform.isLinux pkgs.qemu-user;
              CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER = "${linker}/bin/armv7l-unknown-linux-gnueabihf-gcc";
            }
            // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
              CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUNNER = "${pkgs.qemu-user}/bin/qemu-arm";
            }
          );
          formatter = pkgs.nixfmt-tree;
        };
    in
    {
      packages = forSystems (s: (perSystem s).packages);
      checks = forSystems (s: (perSystem s).checks);
      devShells = forSystems (s: (perSystem s).devShells);
      formatter = forSystems (s: (perSystem s).formatter);
    };
}
