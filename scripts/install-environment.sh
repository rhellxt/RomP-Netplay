#!/usr/bin/env bash
# Installs everything needed to build and run RomP Netplay on Linux.
set -uo pipefail
# shellcheck source=scripts/lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

usage() {
    cat <<'END'
Usage: scripts/install-environment.sh [option...]

  (no option)     Installs compilers, libraries, Rust, ffmpeg and gh
  --run-only      Only what a prebuilt binary needs to run (no compiling)
  --dev           Also installs the tools `make check` uses
  --check         Installs nothing: shows what is missing (exits with 1 if anything is)
  -h, --help      This help

Packages are installed on Ubuntu 22.04+ and Debian 12+ (apt). On other distributions the script
prints the list and goes on with Rust.
END
}

MODE=full
DEV=0
CHECK=0
while [ $# -gt 0 ]; do
    case "$1" in
    --run-only) MODE=run ;;
    --dev) DEV=1 ;;
    --check) CHECK=1 ;;
    -h | --help)
        usage
        exit 0
        ;;
    *)
        usage
        echo "Unknown option: $1" >&2
        exit 2
        ;;
    esac
    shift
done

[ "$(uname -s)" = Linux ] || {
    echo "This script is for Linux. For Windows and macOS, see docs/installation.md." >&2
    exit 1
}

# Libraries RomP loads to open its window, play sound and draw.
RUNTIME=(ca-certificates fuse3 libasound2 libegl1 libfontconfig1 libgl1 libpulse0 libudev1
    libvulkan1 libwayland-client0 libwayland-egl1 libx11-6 libx11-xcb1 libxcb-xkb1 libxcursor1
    libxi6 libxkbcommon0 libxkbcommon-x11-0 libxrender1)
# Building (the -dev ones are those in .github/workflows/build.yml) and packaging.
BUILD=(build-essential cmake curl git libasound2-dev libegl-dev libfontconfig1-dev libpulse-dev
    libudev-dev libwayland-dev libxkbcommon-dev nasm pkg-config python3 appstream patchelf zsync)
# Useful, but RomP works without them: GPU encoding and publishing releases.
OPTIONAL=(ffmpeg)

RUSTUP_VERSION=1.28.2
RUSTUP_SHA256_x86_64=20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c
RUSTUP_SHA256_aarch64=e3853c5a252fca15252d07cb23a1bdd9377a8c6f3efa01531109281ae47f841c
ACTIONLINT_VERSION=1.7.12
ACTIONLINT_SHA256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8

REQUIRED=("${RUNTIME[@]}")
if [ "$MODE" = full ]; then
    REQUIRED+=("${BUILD[@]}")
    OPTIONAL+=(gh)
fi

installed() { [[ "$(dpkg-query -W -f='${Status}' "$1" 2>/dev/null)" == *"ok installed"* ]]; }

# LC_ALL=C: apt translates "Candidate:" on localized systems.
in_repository() { [[ "$(LC_ALL=C apt-cache policy "$1" 2>/dev/null)" =~ Candidate:\ [0-9] ]]; }

# Ubuntu 24.04+ gave several libraries a t64 suffix (libasound2 -> libasound2t64).
package_name() {
    local candidate
    for candidate in "$1" "${1}t64"; do
        if installed "$candidate" || in_repository "$candidate"; then
            echo "$candidate"
            return 0
        fi
    done
    echo "$1"
}

missing() {
    local p name
    for p in "$@"; do
        name=$(package_name "$p")
        installed "$name" || echo "$name"
    done
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then "$@"; else sudo "$@"; fi
}

apt_install() {
    as_root env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@"
}

install_packages() {
    if ! has apt-get; then
        warn "No apt here. Install the equivalents of: ${REQUIRED[*]} ${OPTIONAL[*]}"
        return 0
    fi
    [ "$(id -u)" -eq 0 ] || has sudo || die "Installing packages needs root or sudo."
    retry 2 as_root apt-get update ||
        warn "apt-get update failed; using the package lists already here."

    local absent package
    mapfile -t absent < <(missing "${REQUIRED[@]}")
    if [ "${#absent[@]}" -gt 0 ]; then
        info "Installing: ${absent[*]}"
        if ! retry 2 apt_install "${absent[@]}"; then
            # A single unavailable package fails the whole batch, so go one by one.
            for package in "${absent[@]}"; do
                apt_install "$package" || warn "Required package not installed: $package"
            done
        fi
    else
        info "Required packages are already installed."
    fi
    mapfile -t absent < <(missing "${OPTIONAL[@]}")
    for package in "${absent[@]}"; do
        apt_install "$package" || warn "Optional package not installed: $package"
    done
}

install_rust() {
    load_cargo
    if has cargo && has rustup; then
        info "Rust is already installed: $(cargo --version)"
        # rust-toolchain.toml asks for the stable channel, which rustup follows in the repository.
        (cd "$ROOT" && retry 2 rustup toolchain install stable --profile minimal \
            -c rustfmt -c clippy) || warn "Couldn't update Rust; using the current one."
        return 0
    fi
    if has cargo; then
        warn "Rust is installed without rustup and has to be a recent stable: $(cargo --version)"
        return 0
    fi
    local arch sha tmp
    arch=$(uname -m)
    case "$arch" in
    x86_64) sha=$RUSTUP_SHA256_x86_64 ;;
    aarch64) sha=$RUSTUP_SHA256_aarch64 ;;
    *)
        warn "No pinned Rust installer for $arch; install it from https://rustup.rs"
        return 0
        ;;
    esac
    tmp=$(mktemp -d) || return 1
    if retry 3 curl -fsSL -o "$tmp/rustup-init" \
        "https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSION/$arch-unknown-linux-gnu/rustup-init" &&
        echo "$sha  $tmp/rustup-init" | sha256sum -c - && chmod +x "$tmp/rustup-init" &&
        "$tmp/rustup-init" -y --profile minimal -c rustfmt -c clippy; then
        load_cargo
        info "Rust installed. Open a new terminal or run: . \"\$HOME/.cargo/env\""
    else
        warn "Rust was not installed; see the error above or use https://rustup.rs"
    fi
    rm -rf "$tmp"
}

install_dev_tools() {
    local item name tmp
    # The versions .github/workflows/ci.yml and the Makefile use, where they pin one.
    for item in cargo-deny typos-cli zizmor@1.32.0 slint-tr-extractor@1.18.1 xtr@0.1.11; do
        name=${item%@*}
        [ "$name" = typos-cli ] && name=typos
        has "$name" && continue
        info "Installing $item (built from source, which can take a while)"
        cargo install --locked "$item" || warn "Development tool not installed: $item"
    done
    if ! has actionlint; then
        if [ "$(uname -m)" != x86_64 ]; then
            warn "actionlint: install it by hand (https://github.com/rhysd/actionlint)"
            return 0
        fi
        tmp=$(mktemp -d) || return 1
        if retry 3 curl -fsSL -o "$tmp/a.tar.gz" \
            "https://github.com/rhysd/actionlint/releases/download/v$ACTIONLINT_VERSION/actionlint_${ACTIONLINT_VERSION}_linux_amd64.tar.gz" &&
            echo "$ACTIONLINT_SHA256  $tmp/a.tar.gz" | sha256sum -c - &&
            tar -xzf "$tmp/a.tar.gz" -C "$tmp" actionlint; then
            mkdir -p "$HOME/.cargo/bin" && mv "$tmp/actionlint" "$HOME/.cargo/bin/"
        else
            warn "Development tool not installed: actionlint"
        fi
        rm -rf "$tmp"
    fi
}

check() {
    local absent=() optional=() f
    if has apt-get; then
        mapfile -t absent < <(missing "${REQUIRED[@]}")
        mapfile -t optional < <(missing "${OPTIONAL[@]}")
    else
        warn "No apt here: only commands can be checked, not libraries."
        if [ "$MODE" = full ]; then
            for f in cc cmake nasm pkg-config patchelf appstreamcli zsyncmake; do
                has "$f" || absent+=("$f")
            done
        fi
    fi
    if [ "$MODE" = full ]; then
        load_cargo
        if has cargo; then info "Rust: $(cargo --version)"; else absent+=("rust (rustup)"); fi
    fi
    if [ "$DEV" -eq 1 ]; then
        for f in cargo-deny typos zizmor slint-tr-extractor xtr actionlint; do
            has "$f" || absent+=("$f")
        done
    fi
    [ "${#optional[@]}" -eq 0 ] || warn "Optional, missing: ${optional[*]}"
    if [ "${#absent[@]}" -gt 0 ]; then
        error "Required, missing: ${absent[*]}"
        return 1
    fi
    info "The environment is complete."
}

start_log install-environment
if [ "$CHECK" -eq 0 ]; then
    install_packages
    [ "$MODE" = full ] && install_rust
    if [ "$DEV" -eq 1 ]; then
        if has cargo; then install_dev_tools; else warn "--dev needs Rust; skipped."; fi
    fi
    info "Checking the result"
fi
check
code=$?
warning_summary
if [ "$code" -eq 0 ] && [ "$MODE" = full ]; then
    info "Next step: scripts/build.sh"
    has gh && ! gh auth status >/dev/null 2>&1 &&
        info "To publish releases, sign in once: gh auth login"
fi
exit "$code"
