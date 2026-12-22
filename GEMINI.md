# RomP Netplay: project guide for AI models

The main instruction file. It holds only the essentials; details live in `docs/*.md` and should be
read **only when the task calls for them** (see the [index](#documentation-index)).

## What it is

A desktop app in Rust (Linux and Windows; the code also builds on macOS) that plays the library of a
[RomM](https://romm.app) server. It is a fork of [RomP](https://github.com/RompEmu/RomP) that adds
**Netplay over WebRTC streaming**: the Host runs the game and streams H.264 video and Opus audio;
the Guests, in another RomP or in a browser, only watch and send their controls. There is no
lockstep or rollback.

- Repository: `rhellxt/RomP-Netplay`, main branch `main`. Upstream: `RompEmu/RomP`.
- Version: `version` in `Cargo.toml` + `NETPLAY_VERSION` in `crates/romp-netplay/src/lib.rs`
  (e.g. `0.25.0-netplay.25`).
- Status: active prototype. License: GPL-3.0-or-later.

## Commands

| Goal | Command |
|---|---|
| Install the whole environment (Ubuntu/Debian) | `scripts/install-environment.sh` (`--dev` adds the checking tools) |
| Check the environment without installing | `scripts/install-environment.sh --check` |
| Build and open | `scripts/build.sh --run` |
| Build and package into `dist/` | `scripts/build.sh` |
| Publish a release through CI (recommended) | `scripts/create-release.sh --ci` |
| Publish a release from the local `dist/` | `scripts/create-release.sh` |
| Rehearse a release | `scripts/create-release.sh --dry-run` |
| Netplay tests | `ROMP_NETPLAY_DISABLE_HW=1 cargo test -p romp-netplay --locked` |
| Quick check | `cargo fmt --all --check && cargo clippy -p <crate> --all-targets --locked -- -D warnings` |
| Everything CI checks | `LC_ALL=C ROMP_NETPLAY_DISABLE_HW=1 make check` |

Tests need `ROMP_NETPLAY_DISABLE_HW=1` on computers with a GPU: two H.264 tests expect the first
frame at once, and the GPU encoder delivers it late. `LC_ALL=C` keeps the translation templates in
the same order as CI.

## Code map

| Path | Role |
|---|---|
| `crates/romp-app` | Interface (Slint, in `ui/`), RomM, library, saves, updates, Netplay screens |
| `crates/romp-runner` | Sandboxed child process that loads the emulator (libretro core) |
| `crates/romp-proto` | Messages and shared memory (frames and audio) between app and runner |
| `crates/romp-netplay` | Socket.IO signaling, WebRTC, encoding, remote controls, voice |
| `crates/romp-libretro`, `crates/romp-cheevos` | libretro API; RetroAchievements (bundled rcheevos) |
| `scripts/` | Environment, build, release and the RomM server patch |
| `packaging/`, `Makefile`, `.github/workflows/` | Packages, build targets and CI |

Netplay entry points: `crates/romp-app/src/play.rs` (Host, inside the game),
`crates/romp-app/src/netplay_guest.rs` (Guest), `crates/romp-app/src/app/game.rs` (lobby),
`crates/romp-netplay/src/{host,guest,media,signaling}.rs`.

## Invariants

1. The network messages are those of RomM 5.5.x and EmulatorJS. Changing them breaks play with the
   browser; read `docs/netplay.md` before touching `protocol.rs`, `input.rs` or `socketio.rs`.
2. Networking, WebRTC and encoding stay in `romp-app`; none of it goes into `romp-runner`.
3. Encoding never blocks emulation: only the newest frame is kept.
4. A player's index comes from the key order in `users-updated`; don't sort the roster.
5. The web player lives inside `scripts/patch_romm_netplay_token.py`. A change to the DataChannel,
   voice or chat protocol has to be made there too.
6. Interface text uses `@tr`/`tr!`. After changing any, run `LC_ALL=C make translations` and commit
   the `.pot` files.
7. The updater may only ask `rhellxt/RomP-Netplay`, and only accepts `X.Y.Z-netplay.N` versions.
   When bringing in upstream code, don't let `updates.rs` or `APPIMAGE_UPDATE` (`Makefile`) go back
   to `RompEmu/RomP`: users would lose Netplay.

## Working rules

### Commits, push and documentation (automatic)

On every code change, without asking:

1. Run checks in proportion to the change (table above).
2. In the same batch, update the documentation it affects: `docs/*.md`, this file, `README.md` and,
   if users would notice the change, the `[Unreleased]` section of `CHANGELOG.md`. Every change also
   goes in the [release notes](#release-notes-automatic).
3. Make **small commits**, one subject each, with an imperative title that says what changes. Add
   files by name; don't use `git add -A`.
4. Run `git pull --rebase` and `git push`.
5. Check the commit's CI (`gh run list`) and fix what the change broke.

Don't add a co-author or any other credit for an AI tool or model to commits (`CONTRIBUTING.md`).

### After fixing a problem (automatic)

A fix isn't finished until the documentation matches it. In the same batch as the fix:

1. In [Known problems](docs/troubleshooting.md#known-problems), remove the entry if nobody is affected
   any more. If older versions still are, keep it and say which version fixes it and what those users
   have to do. Update the "Checked on" date after checking the other entries too.
2. Correct the symptom tables in `docs/troubleshooting.md`, and the short one in `README.md`, if the
   cause or the remedy changed.
3. Update the `docs/*.md` page that describes the behavior. Change this file only if a rule, command,
   path or invariant changed; if the problem could come back, add an invariant.
4. Add the fix to `[Unreleased]` in `CHANGELOG.md` if users would notice it.

A problem found but not fixed goes in Known problems too, with its cause and a workaround. Only call
something fixed after checking it; until then, write what is still missing.

### Release notes (automatic)

`docs/release-notes.md` is the project's timeline: every version and every change, internal ones
included. `CHANGELOG.md` has only what users notice in published versions.

1. **With each change**, add a line under *Unreleased*: the area in bold, then what changed in plain
   words. Related commits share one line; corrections to unreleased work don't need their own.
2. **When raising `NETPLAY_VERSION`**, turn *Unreleased* into `## netplay.N` with the date and a one-line
   summary, add the commit links (`git log --oneline <previous tag>..`), add its row to the table and
   leave a new, empty *Unreleased*.
3. **When the release finishes**, set its status in the table: published, with the link, or not
   published, with the reason in its section.

`scripts/create-release.sh` refuses a version that has no section there.

### Branches and pull requests (automatic)

- Small changes go straight to `main`. Use a branch for long or risky work, or when asked to.
- The model opens the PR, reviews its own diff, follows CI, fixes failures and merges with
  `gh pr merge --squash --delete-branch` once CI is green, without consulting the developer. In this
  fork that replaces the rule about agents opening PRs that `CONTRIBUTING.md` inherited from
  upstream. PRs to `RompEmu/RomP` still follow the rule there.
- GitHub doesn't let authors approve their own PRs. If branch protection requires someone else's
  approval, say so; don't work around the protection.

### Conflicts

Resolve them yourself, keeping the intent of both sides, and run the tests afterwards. For
`Cargo.lock` and `.pot` files, generate the file again instead of editing the conflict markers.

### When to ask

Ask the developer, through a prompt with options and a recommendation, only when there is a real
decision to make: product behavior, a compatibility break, data loss, a conflict whose two sides
can't coexist, or publishing a release nobody asked for. A technical detail with a conventional
solution is no reason to ask.

### Limits

- Never `push --force` to `main`, never move published tags, never discard someone else's work.
- Never put tokens (`rmm_...`), passwords, keys or private addresses in commits or logs.

### Robustness: the process must not abort

- New production code doesn't use `unwrap()`, `expect()`, `panic!` or unchecked indexing on external
  data. Return a `Result` and handle it where something can be done about it.
- Anything that can fail (network, GPU, audio, disk, external process) needs a **fallback** or a
  handled error that keeps the app open. Models to follow: GPU → OpenH264 in `media.rs`; RomM's ICE
  servers → public STUN in `host.rs`; no sound output → muted Guest in `netplay_guest.rs`.
- One Guest failing doesn't take down the room; Netplay failing doesn't take down the game.
- Put a timeout on every network wait.
- A fallback doesn't hide the error: log it and, if the user would notice the effect, show it.
- In scripts, an optional step warns and goes on; a required step stops with a clear message. A
  failed build is never published.

### Logs

- Use `tracing` (`error!`, `warn!`, `info!`, `debug!`), never `println!`.
- `error!`: what was asked for didn't happen. `warn!`: a fallback or degradation. `info!`: a change
  of state (room opened, peer connected, encoder chosen). `debug!`: repetitive, per packet.
- Put context in fields (`peer_sid`, `room`, `error = %err`). No per-frame logging at `info`.
- Scripts write to `logs/` (ignored by git) through `scripts/lib/common.sh`.

## Language

Everything in the repository is in **English**: documentation, code, comments, log messages, script
output and commit messages. Talk to the developer in the chat in Brazilian Portuguese.

## Keeping this documentation

- This file **must not exceed 40,000 characters** (`wc -m GEMINI.md`). When it grows, move detail to
  `docs/` and leave one line and the link here.
- Every new document in `docs/` goes in the index below.
- Document what the code does, checked against the code, not what is intended.

## Documentation index

| Document | Read it to |
|---|---|
| [docs/installation.md](docs/installation.md) | install the environment or the app, on any system |
| [docs/architecture.md](docs/architecture.md) | understand processes, IPC, the sandbox, data on disk |
| [docs/netplay.md](docs/netplay.md) | work on signaling, WebRTC, encoding, voice or controls |
| [docs/romm-server.md](docs/romm-server.md) | set up RomM, the patch, TURN or the web lobby |
| [docs/development.md](docs/development.md) | test, translate, use environment variables |
| [docs/build-and-release.md](docs/build-and-release.md) | build packages, version, publish, understand CI |
| [docs/troubleshooting.md](docs/troubleshooting.md) | diagnose a problem; known problems |
| [docs/release-notes.md](docs/release-notes.md) | see or record what changed, version by version |
| [CHANGELOG.md](CHANGELOG.md), [PRIVACY.md](PRIVACY.md), [CONTRIBUTING.md](CONTRIBUTING.md) | see history, privacy, contributing |
