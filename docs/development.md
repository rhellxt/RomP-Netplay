# Development

Set up the environment with `scripts/install-environment.sh --dev`
([installation.md](installation.md)).

## Workflow

```bash
cargo run -p romp-app                                   # needs romp-runner built: cargo build
ROMP_NETPLAY_DISABLE_HW=1 cargo test -p romp-netplay --locked
LC_ALL=C ROMP_NETPLAY_DISABLE_HW=1 make check           # the same as CI
```

`make check` covers `file-sizes` (5 MiB per file at most), `fmt-check`, `clippy`, `test`, `deny`,
`typos`, `workflows` and `translations-check`. Run single parts while working and all of it before
pushing a large change.

Without RomM: `target/release/romp --core <core> --rom <file>` opens a game directly. With
`--smoke <folder>` it plays briefly, saves a frame and exits with an error if that fails.

To see all of Netplay on one computer, open two instances with separate data folders:

```bash
ROMP_DATA_DIR=/tmp/romp-host  target/release/romp &
ROMP_DATA_DIR=/tmp/romp-guest target/release/romp &
```

## Environment variables

| Variable | Effect |
|---|---|
| `RUST_LOG` | Log level (`info` by default), e.g. `romp_netplay=debug,info` |
| `ROMP_DATA_DIR` | Data folder |
| `ROMP_LANGUAGE` | Interface language |
| `ROMP_PLATFORM` | Console look with `--core`/`--rom` (e.g. `snes`) |
| `ROMP_NETPLAY_DISABLE_HW` | Forces CPU encoding |
| `ROMP_SYNC_READBACK` | Synchronous readback of Vulkan frames |
| `ROMP_VULKAN_LIBRARY` | Path of the Vulkan library |
| `ROMP_NO_SANDBOX` | Turns the sandbox off. For diagnosis only |
| `ROMP_SANDBOX_PERMISSIVE_READ` | Allows reading any folder. For diagnosis only |
| `ROMP_SANDBOX_PERMISSIVE_MACH` | macOS: allows Mach services. For diagnosis only |
| `ROMP_PRETEND_VERSION`, `ROMP_RTL` | Debug builds only: pretend to be another version (e.g. `0.25.0-netplay.1`); right-to-left interface |

On/off variables such as `ROMP_NO_SANDBOX` count as on with any value, even `0`.

## Translations

Text is in `@tr(...)` (Slint) and `tr!(...)` (Rust). After changing any, run
`LC_ALL=C make translations` and commit `crates/romp-app/translations/*.pot`. The `.po` files come
from the upstream Crowdin project; don't edit them here.

## Error handling and logs

The rules are in [GEMINI.md](../GEMINI.md#robustness-the-process-must-not-abort). Inherited code
still has `expect()` on locks (`Mutex::lock`); don't copy that into new code.

## Bringing in upstream changes

```bash
git remote add upstream https://github.com/RompEmu/RomP.git   # once
git fetch upstream
git switch -c update-upstream && git merge upstream/main
```

Look closely at `updates.rs`, `play.rs`, `game.slint`, `session.rs`, `Makefile` and `release.yml`,
which this fork changes, and keep `NETPLAY_VERSION`.
