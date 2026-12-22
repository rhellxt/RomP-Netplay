#!/usr/bin/env bash
# Creates the GitHub release: from dist/ (default) or through GitHub Actions (--ci).
set -uo pipefail
# shellcheck source=scripts/lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

usage() {
    cat <<'END'
Usage: scripts/create-release.sh [option...]

  (no option)              Publishes the packages scripts/build.sh left in dist/
  --ci                     Only pushes the tag; GitHub Actions builds (Linux and Windows),
                           tests and publishes. Recommended.
  --dry-run                Runs the checks and shows what it would do, changing nothing
  --yes                    Doesn't ask for confirmation
  --allow-newer-glibc      Publishes even if the binaries don't run on Ubuntu 22.04
  -h, --help               This help

The version comes from Cargo.toml + NETPLAY_VERSION (crates/romp-netplay/src/lib.rs) and needs
a section in CHANGELOG.md and in docs/release-notes.md.
END
}

CI=0
DRY_RUN=0
YES=0
NEWER_GLIBC=0
while [ $# -gt 0 ]; do
    case "$1" in
    --ci) CI=1 ;;
    --dry-run) DRY_RUN=1 ;;
    --yes) YES=1 ;;
    --allow-newer-glibc) NEWER_GLIBC=1 ;;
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

start_log create-release
cd "$ROOT" || die "Can't enter $ROOT"
NOTES=$(mktemp) || die "Can't create a temporary file"
trap 'rm -f "$NOTES"' EXIT

# Collects every problem before stopping, so they can be fixed in one go.
PROBLEMS=0
problem() {
    error "$*"
    PROBLEMS=$((PROBLEMS + 1))
}

VERSION=$(full_version) || die "Can't read the version from Cargo.toml"
TAG="v$VERSION"
COMMIT=$(git rev-parse HEAD) || die "This isn't a git repository"
info "Release $TAG from $COMMIT"

[ -z "$(git status --porcelain)" ] || problem "There are uncommitted changes."
retry 3 git fetch --quiet origin main || problem "Couldn't reach GitHub (git fetch)."
git merge-base --is-ancestor HEAD origin/main 2>/dev/null ||
    problem "This commit isn't in origin/main yet; push it first."
make -s release-notes VERSION="$VERSION" >"$NOTES" ||
    problem "CHANGELOG.md has no [$VERSION] section."
grep -qxF "## ${VERSION#*-}" docs/release-notes.md ||
    problem "docs/release-notes.md has no \"## ${VERSION#*-}\" section."

# ^{} shows the commit of an annotated tag; a plain tag has only the first line.
REMOTE_TAG=""
if refs=$(retry 3 git ls-remote origin "refs/tags/$TAG" "refs/tags/$TAG^{}"); then
    REMOTE_TAG=$(awk 'END { print $1 }' <<<"$refs")
else
    problem "Couldn't read the tags on GitHub."
fi
if [ -n "$REMOTE_TAG" ] && [ "$REMOTE_TAG" != "$COMMIT" ]; then
    problem "Tag $TAG already exists on another commit ($REMOTE_TAG). Raise NETPLAY_VERSION."
fi

FILES=()
if [ "$CI" -eq 1 ]; then
    [ "$REMOTE_TAG" != "$COMMIT" ] ||
        problem "Tag $TAG was already pushed. If the Release workflow failed, run it again in Actions."
else
    if ! has gh; then
        problem "The GitHub CLI (gh) is missing: scripts/install-environment.sh"
    elif ! gh auth status >/dev/null 2>&1; then
        problem "The GitHub CLI isn't signed in: gh auth login"
    fi
    if [ -f dist/BUILD-INFO.txt ]; then
        if ! grep -qx "version=$VERSION" dist/BUILD-INFO.txt ||
            ! grep -qx "commit=$COMMIT" dist/BUILD-INFO.txt; then
            problem "dist/ is from another version or commit; run scripts/build.sh again."
        fi
        if ! grep -qx "glibc=ok" dist/BUILD-INFO.txt && [ "$NEWER_GLIBC" -eq 0 ]; then
            problem "The binaries don't run on Ubuntu 22.04. Use --ci or --allow-newer-glibc."
        fi
    else
        problem "dist/ has no complete build; run scripts/build.sh"
    fi
    shopt -s nullglob
    for f in dist/RomP-"$VERSION"-*; do [ -f "$f" ] && FILES+=("$f"); done
    if [ "${#FILES[@]}" -eq 0 ]; then
        problem "No packages of version $VERSION in dist/"
    else
        for f in dist/RomP-"$VERSION"-*.sha512; do
            (cd dist && sha512sum --quiet -c "$(basename "$f")") || problem "Wrong checksum: $f"
        done
    fi
fi

if [ "$PROBLEMS" -gt 0 ]; then
    [ "$DRY_RUN" -eq 1 ] && die "Dry run: $PROBLEMS problem(s) would stop the release."
    die "$PROBLEMS problem(s); nothing was published."
fi

if [ "$CI" -eq 1 ]; then
    info "Tag $TAG will be pushed; the Release workflow builds and publishes."
else
    info "Pre-release $TAG will be created with:"
    printf '  %s\n' "${FILES[@]}"
fi
echo "--- Notes ---"
cat "$NOTES"
echo "-------------"
if [ "$DRY_RUN" -eq 1 ]; then
    info "Dry run finished; nothing was changed."
    exit 0
fi
if [ "$YES" -eq 0 ]; then
    [ -t 0 ] || die "No terminal to confirm on; use --yes."
    read -r -p "Publish $TAG on GitHub? [y/N] " answer
    [[ "$answer" =~ ^[yY]$ ]] || die "Cancelled; nothing was published."
fi

REPO=$(git remote get-url origin | sed -E 's#^(git@|ssh://git@|https://)github\.com[:/]##; s#\.git$##')
if [ "$CI" -eq 1 ]; then
    if ! git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then
        git tag "$TAG" "$COMMIT" || die "Couldn't create the tag."
    fi
    [ "$(git rev-parse "$TAG^{commit}")" = "$COMMIT" ] ||
        die "The local tag $TAG points to another commit."
    retry 3 git push origin "refs/tags/$TAG" || die "The tag wasn't pushed."
    info "Follow it: https://github.com/$REPO/actions/workflows/release.yml"
    exit 0
fi

# Creating the release also creates the tag, which starts the Release workflow. It finds the
# release already there and adds the packages CI built, the Windows one included.
if gh release view "$TAG" --repo "$REPO" >/dev/null 2>&1; then
    info "The release already exists; updating its files."
else
    gh release create "$TAG" --repo "$REPO" --target "$COMMIT" --prerelease \
        --title "RomP Netplay $VERSION (Prototype)" --notes-file "$NOTES" ||
        die "The release wasn't created."
fi
retry 3 gh release upload "$TAG" "${FILES[@]}" --repo "$REPO" --clobber ||
    die "The upload is incomplete. Run the script again to continue."
info "Published: https://github.com/$REPO/releases/tag/$TAG"
