# Installation

RomP Netplay is a desktop app, not a background service. Netplay needs a RomM server it can reach;
see [romm-server.md](romm-server.md).

## Use a prebuilt binary

Download it from [Releases](https://github.com/rhellxt/RomP-Netplay/releases).

| System | File | How to open it |
|---|---|---|
| Linux | `.AppImage` | `chmod +x RomP-*.AppImage && ./RomP-*.AppImage` |
| Ubuntu/Debian | `.deb` | `sudo apt install ./RomP-*.deb`, then `romp` |
| Fedora/openSUSE | `.rpm` | `sudo dnf install ./RomP-*.rpm` or `sudo zypper install ./RomP-*.rpm` |
| Linux | `.tar.gz` | extract it and run `./romp`; keep `romp-runner` and `shaders/` in the same folder |
| Windows | `.zip` | extract it and open `romp.exe`; in SmartScreen, *More info → Run anyway* |

The Linux packages are x86_64 and need glibc 2.35 (Ubuntu 22.04) or newer. To install the libraries
the AppImage or `.tar.gz` needs:

```bash
scripts/install-environment.sh --run-only
```

If the AppImage complains about FUSE: `./RomP-*.AppImage --appimage-extract-and-run`.

## Set up the whole environment (Linux)

```bash
git clone https://github.com/rhellxt/RomP-Netplay.git
cd RomP-Netplay
scripts/install-environment.sh      # asks for your sudo password
scripts/build.sh --run              # builds and opens RomP
```

| Option | Effect |
|---|---|
| (none) | Compilers, libraries, Rust, `ffmpeg` and `gh` |
| `--run-only` | Only the libraries a prebuilt binary needs |
| `--dev` | Adds `cargo-deny`, `typos`, `actionlint`, `zizmor`, `xtr` and `slint-tr-extractor` |
| `--check` | Only checks; exits with code 1 if something required is missing |

What the script does:

- Installs the `apt` packages (Ubuntu 22.04+ and Debian 12+). If the batch fails, it tries them one
  by one and lists what is missing.
- Installs Rust through `rustup`, checking its SHA-256. An existing Rust is kept.
- Treats `ffmpeg` and `gh` as optional: without `ffmpeg`, video is encoded on the CPU; without `gh`,
  only publishing releases from your computer is unavailable.
- Logs everything to `logs/install-environment-*.log`. It is safe to run again.

On distributions without `apt`, the script prints the packages to install and goes on with Rust.

## Windows

To build: Rust (`rustup`), Visual Studio Build Tools with C++, CMake, NASM, Make, 7-Zip and Git
Bash. In Git Bash, `make dist` writes the `.zip` to `dist/`. Without a Windows computer, use the
**Build** workflow on GitHub Actions ([build-and-release.md](build-and-release.md)).

GPU encoding: when you open the Host screen without FFmpeg, RomP offers **Download FFmpeg**. You can
also run `winget install Gyan.FFmpeg`.

## macOS

The code builds (`make build` on Apple silicon), but this fork publishes no macOS binaries. See
[CONTRIBUTING.md](../CONTRIBUTING.md).
