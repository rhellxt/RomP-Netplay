# RomP Netplay: project guide for AI models

Loaded in full on every turn, so it holds only what every task needs. The rest is in `docs/*.md`:
read a page **only when the task calls for it** ([index](#documentation-index)).

## What it is

A Rust desktop app (Linux and Windows; it also builds on macOS) that plays the library of a RomM
server. It is a fork of RomP that adds **Netplay over WebRTC streaming**: the Host runs the game and streams H.264 video and Opus audio;
the Guests, in another RomP or in a browser, only watch and send their controls. There is no
lockstep or rollback.

- Repository: `rhellxt/RomP-Netplay`, main branch `main`. Upstream: `RompEmu/RomP`.
- Version: `version` in `Cargo.toml` + `NETPLAY_VERSION` in `crates/romp-netplay/src/lib.rs`
  (e.g. `0.25.0-netplay.26`).

## Spending few tokens

Source files here reach 220 KB (about 55,000 tokens): opening one whole costs more than all of `docs/`.
In Antigravity, a hook refuses the worst cases (`docs/documentation.md`).

1. **Search, then read a range.** Get the file and symbol from [docs/code-map.md](docs/code-map.md),
   `grep -n` it and read about 150 lines around it. Read whole files only below 500 lines.
2. **Keep long output out of the context:**
   `mkdir -p logs; <command> >logs/last.log 2>&1 && echo ok || { tail -n 40 logs/last.log; false; }`
3. **Check the crate you changed.** `make check` is for large changes.
4. **In `CHANGELOG.md` and `docs/release-notes.md`, read only the unreleased part:**
   `sed -n '/^## \[\?Unreleased/,/^## \[\?[0-9n]/p' <file>`
5. **Don't open** what `.geminiignore` lists (lock file, translations, vendored code); `grep` it.
6. `git diff --stat` before a full diff; `gh run view <id> --log-failed | tail -n 60` for CI. Don't
   read again what is already in the context.

## Commands

| Goal | Command |
|---|---|
| Install the environment (Ubuntu/Debian) | `scripts/install-environment.sh --dev` (`--check` only checks) |
| Build and open | `scripts/build.sh --run` |
| Build and package into `dist/` | `scripts/build.sh` |
| Publish a release | `scripts/create-release.sh --ci` (`--dry-run` rehearses); read `docs/build-and-release.md` first |
| Netplay tests | `ROMP_NETPLAY_DISABLE_HW=1 cargo test -p romp-netplay --locked` |
| Quick check | `cargo fmt --all --check && cargo clippy -p <crate> --all-targets --locked -- -D warnings` |
| Documentation check | `make docs-check` |
| Everything CI checks | `LC_ALL=C ROMP_NETPLAY_DISABLE_HW=1 make check` |

`ROMP_NETPLAY_DISABLE_HW=1` is needed on computers with a GPU: two H.264 tests expect the first frame
at once, and the GPU encoder delivers it late. `LC_ALL=C` keeps the translation templates in the same
order as CI.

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

1. Run checks in proportion to the change (table above), and **always `make docs-check` before
   pushing**: CI fails if a function or file in the code map was renamed or moved without updating it.
2. In the same batch, update the documentation it affects: `docs/*.md`, this file, `README.md`, the
   [release notes](#release-notes-automatic) and, if users would notice the change, `[Unreleased]` in
   `CHANGELOG.md`.
3. Make **small commits**, one subject each, with an imperative title that says what changes. Add
   files by name; don't use `git add -A`.
4. Run `git pull --rebase` and `git push`.
5. Check the commit's CI (`gh run list`) and fix what the change broke.

Don't add a co-author or any other credit for an AI tool or model to commits (`CONTRIBUTING.md`).

### Improving this documentation (automatic)

Before finishing any task: did something take several searches, was a page wrong, did the developer
correct you, or did a command fail for a reason that isn't obvious? If so, record it in the same
batch, without asking, so the next session doesn't pay for it again; otherwise change nothing.
[docs/documentation.md](docs/documentation.md) says where each fact goes and how to keep it short.
`make docs-check` enforces the size limits, links and code map, and CI runs it.

### After fixing a problem (automatic)

A fix isn't finished until the documentation matches it: follow
[After fixing a problem](docs/documentation.md#after-fixing-a-problem) in the same batch. A problem
found but not fixed goes in [Known problems](docs/troubleshooting.md#known-problems), with its cause
and a workaround. Only call something fixed after checking it; until then, write what is missing.

### Release notes (automatic)

`docs/release-notes.md` records every change, internal ones included; `CHANGELOG.md` has only what
users notice. With each change, add a line under *Unreleased* in the release notes: the area in bold,
then what changed in plain words. Related commits share one line; corrections to unreleased work
don't need their own. Raising the version: [Version](docs/build-and-release.md#version).

### Code (Rust and scripts)

**Read [.agents/rules/rust.md](.agents/rules/rust.md) before writing code**; it isn't loaded by
itself. In short: the process must not abort, every
failure has a fallback, every network wait has a timeout, and logs go through `tracing`.

### Branches

Small changes go straight to `main`. For long or risky work, use a branch and a PR that you open,
review and merge yourself: [Pull requests](docs/development.md#pull-requests).

### When to ask

Ask the developer, through a prompt with options and a recommendation, only for a real decision:
product behavior, a compatibility break, data loss, a conflict whose two sides can't coexist, or
publishing a release nobody asked for. A technical detail with a conventional solution isn't one.

### Limits

- Never `push --force` to `main`, never move published tags, never discard someone else's work.
- Never put tokens (`rmm_...`), passwords, keys or private addresses in commits or logs.

## Language

Everything in the repository is in **English**: documentation, code, comments, log messages, script
output and commit messages. Talk to the developer in the chat in Brazilian Portuguese.

## Documentation index

| Document | Read it to |
|---|---|
| [docs/code-map.md](docs/code-map.md) | find which crate, file and symbol to open |
| [docs/netplay.md](docs/netplay.md) | work on signaling, WebRTC, encoding, voice or controls |
| [docs/architecture.md](docs/architecture.md) | understand processes, IPC, the sandbox, data on disk |
| [docs/development.md](docs/development.md) | run it locally, translate, use environment variables, handle PRs and conflicts, merge upstream |
| [docs/troubleshooting.md](docs/troubleshooting.md) | diagnose a problem; known problems |
| [docs/build-and-release.md](docs/build-and-release.md) | build packages, version, publish, understand CI |
| [docs/documentation.md](docs/documentation.md) | write or shorten documentation, or record a fix |
| [docs/installation.md](docs/installation.md) | install the environment or the app, on any system |
| [docs/romm-server.md](docs/romm-server.md) | set up RomM, the patch, TURN or the web lobby |
| [docs/release-notes.md](docs/release-notes.md) | record a change; see what changed, version by version |
