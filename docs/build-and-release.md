# Build and release

## Building

```bash
scripts/build.sh                   # everything, in dist/
scripts/build.sh --binaries-only   # target/release/romp and romp-runner
scripts/build.sh --appimage        # binaries + AppImage
scripts/build.sh --run             # binaries, then opens the app
```

The script uses the `Makefile`, logs to `logs/build-*.log` and exits with `0` (done), `1` (didn't
build) or `2` (built, but a package failed; the others were made). A complete build records its
version, commit and glibc in `dist/BUILD-INFO.txt`, which the release script checks.

Building on a system newer than Ubuntu 22.04 usually makes binaries that don't start on older ones.
The script detects that and warns. They are fine for local use; to publish, prefer CI.

**Windows:** on GitHub, Actions → **Build** → *Run workflow*. The `.zip` is among the artifacts.

## Version

`<Cargo.toml version>-<NETPLAY_VERSION>`; the tag is that version with a leading `v`.

1. Raise `NETPLAY_VERSION` in `crates/romp-netplay/src/lib.rs`. `Cargo.toml` only changes when a new
   upstream version is brought in.
2. In `CHANGELOG.md`, add the section `## [0.25.0-netplay.N] - YYYY-MM-DD`; it becomes the release
   notes.
3. In [release-notes.md](release-notes.md), turn *Unreleased* into the section `## netplay.N`, with the
   date, a one-line summary and the commit links (`git log --oneline <previous tag>..`). Add its row to
   the table and leave a new, empty *Unreleased*.
4. Update the version badge in `README.md`.
5. Commit, push and wait for a green CI on `main`.
6. When the release finishes, set its status in the table of `release-notes.md`: published, with the
   link, or not published, with the reason in its section.

## Publishing

```bash
scripts/create-release.sh --ci --dry-run   # checks, changing nothing
scripts/create-release.sh --ci             # recommended
```

| | `--ci` | no option |
|---|---|---|
| Who builds | GitHub Actions, on Ubuntu 22.04 and Windows | your computer (`dist/`) |
| Each package tested before publishing | yes | no |
| Needs a signed-in `gh` | no | yes (`gh auth login`) |

Before publishing, the script requires no uncommitted files, a commit in `origin/main`, CHANGELOG and
`docs/release-notes.md` sections, and a tag that is free or on the same commit. Locally it also requires packages from that
commit, valid checksums and compatibility with Ubuntu 22.04 (`--allow-newer-glibc` waives the last).
It asks for confirmation; `--yes` skips that.

In local mode, creating the release creates the tag, which also starts the **Release** workflow. It
finds the release already there, replaces the Linux packages with CI's and adds the Windows one. If
the local upload stops halfway, run the script again.

## Automatic updates

Once a day the app asks for the releases of `rhellxt/RomP-Netplay` (`updates.rs`), pre-releases
included, and offers the one with the highest version. For a release to be found:

- the tag has to be `vX.Y.Z-netplay.N`; anything else, such as `nightly` or `v0.26.0`, is ignored;
- the packages have to keep the names the `Makefile` gives them when `VERSION` matches the tag.
  Without a package for the user's system, the app only opens the release page.

The AppImage uses the same repository for AppImageUpdate (`APPIMAGE_UPDATE` in the `Makefile`).

## Workflows

| Workflow | When it runs | What it does |
|---|---|---|
| CI | push to `main`, PR | Formatting, clippy, tests (Linux, Windows, macOS), dependencies, spelling |
| Release | `v*` tag | Builds for Linux and Windows, tests each package and publishes a pre-release |
| Build | by hand | Only builds; artifacts are on the run's page |
| Nightly | by hand | Replaces the `nightly` pre-release |
| Test the AppImage | PR that touches packaging | Builds and tests the AppImage |
| Translations | change to the `.pot` files, daily | Syncs with Crowdin; needs the `CROWDIN_*` secrets |

Action versions are locked in `.github/workflows/actions.lock`. After changing one, update it with
`gh actions-lock`.

## When a release fails

Publishing requires **every** job to pass. macOS isn't part of it: this fork publishes no macOS
package, and GitHub often has no macOS machine free. CI still tests macOS, so a CI run whose only
failure is "The job was not acquired by Runner" on macOS doesn't stop a release. If one failed for a passing
reason, use *Re-run failed jobs* on the run's page (or `gh run rerun <id> --failed`). If the fix
needs a code change, raise `NETPLAY_VERSION`; don't move the tag.
