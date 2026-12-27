---
trigger: glob
globs: "**/*.rs, **/scripts/*.sh"
description: Robustness and logging rules for Rust code and scripts
---

# Rust code and scripts

## Robustness: the process must not abort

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

## Logs

- Use `tracing`, never `println!`. `error!`: what was asked for didn't happen. `warn!`: a fallback or
  degradation. `info!`: a change of state (room opened, peer connected). `debug!`: repetitive, per
  packet. No per-frame logging at `info`.
- Put context in fields (`peer_sid`, `room`, `error = %err`).
- Scripts write to `logs/` (ignored by git) through `scripts/lib/common.sh`.
