# shellcheck shell=bash
# Shared by the RomP Netplay scripts: logging to screen and file, retries and the version.
# Use: source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export ROOT
WARNINGS=()

# start_log <name>: copies all output to logs/<name>-<date>.log. When that can't be written, it
# warns and carries on with the screen only.
start_log() {
    LOG_FILE=""
    local target
    target="$ROOT/logs/$1-$(date +%Y%m%d-%H%M%S).log"
    if mkdir -p "$ROOT/logs" 2>/dev/null && : >"$target" 2>/dev/null; then
        LOG_FILE="$target"
        exec > >(tee -a "$LOG_FILE") 2>&1
        info "Log: $LOG_FILE"
    else
        warn "Can't write to $ROOT/logs; output goes to the screen only."
    fi
}

_line() { printf '%s [%s] %s\n' "$(date +%H:%M:%S)" "$1" "$2"; }
info() { _line INFO "$*"; }
warn() {
    WARNINGS+=("$*")
    _line WARN "$*"
}
error() { _line ERROR "$*"; }
die() {
    error "$*"
    [ -n "${LOG_FILE:-}" ] && error "Details in $LOG_FILE"
    exit 1
}

has() { command -v "$1" >/dev/null 2>&1; }

# retry <times> <command...>: tries again with a growing wait, for network failures.
retry() {
    local times=$1 n=1
    shift
    until "$@"; do
        if [ "$n" -ge "$times" ]; then
            error "Failed after $times attempt(s): $*"
            return 1
        fi
        _line WARN "Attempt $n/$times failed: $*. Trying again in $((n * 3))s."
        sleep $((n * 3))
        n=$((n + 1))
    done
}

cargo_version() { sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1; }
netplay_version() {
    sed -n 's/^pub const NETPLAY_VERSION: &str = "\(.*\)";/\1/p' \
        "$ROOT/crates/romp-netplay/src/lib.rs" | head -n 1
}
# Put together the way release.yml does: <Cargo.toml>-<NETPLAY_VERSION>.
full_version() {
    local cargo netplay
    cargo=$(cargo_version)
    netplay=$(netplay_version)
    [ -n "$cargo" ] || return 1
    printf '%s%s\n' "$cargo" "${netplay:+-$netplay}"
}

# A cargo that was just installed isn't on this shell's PATH yet.
load_cargo() {
    if ! has cargo && [ -d "$HOME/.cargo/bin" ]; then
        export PATH="$HOME/.cargo/bin:$PATH"
    fi
}

warning_summary() {
    [ "${#WARNINGS[@]}" -eq 0 ] && return 0
    echo
    info "Warnings from this run:"
    printf '  - %s\n' "${WARNINGS[@]}"
}
