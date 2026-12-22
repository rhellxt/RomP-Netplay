#!/usr/bin/env bash
# Builds RomP Netplay and packages it into dist/, through the Makefile.
set -uo pipefail
# shellcheck source=scripts/lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

usage() {
    cat <<'END'
Usage: scripts/build.sh [option]

  (no option)       Binaries + AppImage + .deb + .rpm + .tar.gz in dist/
  --binaries-only   Only target/release/romp and romp-runner
  --appimage        Binaries + AppImage
  --run             Builds only the binaries and opens RomP
  -h, --help        This help

Exit codes: 0 all done; 1 the build failed; 2 it built, but a package is missing.
END
}

TARGET=dist
RUN=0
case "${1:-}" in
"") ;;
--binaries-only) TARGET=build ;;
--appimage) TARGET=appimage ;;
--run)
    TARGET=build
    RUN=1
    ;;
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

[ "$(uname -s)" = Linux ] || {
    echo "This script is for Linux. For Windows and macOS, see docs/build-and-release.md." >&2
    exit 1
}

start_log build
cd "$ROOT" || die "Can't enter $ROOT"
load_cargo
absent=()
for f in cargo make cmake cc; do has "$f" || absent+=("$f"); done
[ "${#absent[@]}" -eq 0 ] || die "Missing: ${absent[*]}. Run scripts/install-environment.sh"
has nasm || warn "No nasm: the CPU video encoder (OpenH264) will be slower."

VERSION=$(full_version) || die "Can't read the version from Cargo.toml"
COMMIT=$(git rev-parse HEAD 2>/dev/null || echo unknown)
[ -z "$(git status --porcelain 2>/dev/null)" ] || COMMIT="$COMMIT-modified"
info "RomP Netplay $VERSION (commit $COMMIT)"

# The binaries come first: without them there's nothing to package.
info "Building the binaries"
make build || die "The build failed."
info "Binaries: target/release/romp and target/release/romp-runner"

code=0
if [ "$TARGET" != build ]; then
    # Runs appimagetool without FUSE, as CI does.
    export APPIMAGE_EXTRACT_AND_RUN=1
    stamp=$(mktemp)
    if [ "$TARGET" = dist ]; then make_target=dist-linux; else make_target=appimage; fi
    # Until the packages are done, dist/ doesn't match any commit.
    rm -f dist/BUILD-INFO.txt
    # -k: when one package fails, the others are still made.
    make -k "$make_target" VERSION="v$VERSION" || warn "A package failed; see the log."

    arch=$(uname -m)
    expected=("RomP-$VERSION-$arch.AppImage")
    [ "$TARGET" = dist ] && expected+=("RomP-$VERSION-$arch.deb" "RomP-$VERSION-$arch.rpm"
        "RomP-$VERSION-linux-$arch.tar.gz")
    for f in "${expected[@]}"; do
        # -nt: a package from an earlier build doesn't count.
        if [ "dist/$f" -nt "$stamp" ] && [ -f "dist/$f.sha512" ]; then
            info "Ready: dist/$f"
        else
            error "Not made: dist/$f"
            code=2
        fi
    done
    rm -f "$stamp"

    if make glibc-check; then
        glibc=ok
    else
        glibc=newer
        warn "These binaries need a newer glibc than Ubuntu 22.04 has: fine for this computer, not for publishing. For releases use scripts/create-release.sh --ci"
    fi
    # create-release.sh checks these before publishing.
    [ "$code" -eq 0 ] && [ "$TARGET" = dist ] &&
        printf 'version=%s\ncommit=%s\nglibc=%s\n' "$VERSION" "$COMMIT" "$glibc" >dist/BUILD-INFO.txt
fi

warning_summary
if [ "$RUN" -eq 1 ]; then
    info "Opening RomP"
    exec target/release/romp
fi
exit "$code"
