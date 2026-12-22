<p align="center">
  <img src="crates/romp-app/ui/icons/app-icon.png" alt="RomP Netplay" width="140">
</p>

<h1 align="center">RomP Netplay</h1>

<p align="center">
  <strong>WebRTC Streaming Netplay for <a href="https://github.com/RompEmu/RomP">RomP</a>, integrated with <a href="https://romm.app">RomM</a>.</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/base-RomP%20v0.25.0-blue" alt="Based on RomP v0.25.0">
  <img src="https://img.shields.io/badge/netplay-v0.25.0--netplay.23-6f42c1" alt="Netplay build">
  <a href="https://romm.app"><img src="https://img.shields.io/badge/RomM-5.5%2B-8b5cf6" alt="RomM 5.5+"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-green" alt="License: GPL-3.0-or-later"></a>
  <img src="https://img.shields.io/badge/status-active%20prototype-orange" alt="Status: Active Prototype">
</p>

---

> **Fork Notice:** **RomP Netplay** is an independent fork of **[RomP](https://github.com/RompEmu/RomP)**, originally created by **Beshr Kayali Reinholdsson**.
> All credit for the core application, sandboxed emulator runner, UI, and RomM integration goes to the original [RomP](https://github.com/RompEmu/RomP) project.
> This fork focuses specifically on prototyping and developing **native WebRTC Netplay** compatible with RomM's Netplay server and EmulatorJS.

## About the Project

**RomP Netplay** extends RomP with peer-to-peer **WebRTC streaming Netplay** powered by your self-hosted [RomM](https://romm.app) server.

Instead of requiring deterministic lockstep/rollback across identical emulator builds, the **Host** runs the game locally inside RomP's sandboxed emulator and streams video (H.264) and audio (Opus) in real time to **Guests**, while receiving remote controller inputs over a low-latency WebRTC DataChannel.

Guests and the Host can also talk to each other with built-in **voice chat** (Opus over WebRTC, selectable microphone, mic volume and noise gate, Discord-style *"who is speaking"* overlay), and chat messages are tagged with the player slot (`P1 name: message`).

This enables **crossplay between native RomP (Linux & Windows) and RomM's browser player (EmulatorJS)** — you can host a room in RomP and have friends join directly from another RomP instance or from their web browser.

## RomM Server Requirements

> **Important:** Stock **RomM 5.5.x** only authenticates `/netplay/socket.io` using browser session cookies. For **RomP Netplay** to authenticate seamlessly using your paired RomM Client Token (`rmm_...`), you have two options:
>
> 1. **Patch your existing RomM 5.5.x server** using the included script [`scripts/patch_romm_netplay_token.py`](scripts/patch_romm_netplay_token.py) (reversible, creates an automatic `.bak` backup):
>    ```bash
>    docker exec -i romm python3 - < scripts/patch_romm_netplay_token.py
>    docker restart romm
>    ```
> 2. **Use [`romm-arena`](https://github.com/rhellxt/romm-arena) (recommended):** A dedicated RomM fork by **rhellxt** with **100% native compatibility** out of the box (Client Token Netplay auth, global Netplay lobby, zero-ROM browser WebRTC player with voice chat, and TURN support). An initial functional version is already available.
>
> The stock-RomM patch script also adds a **Netplay** button to RomM's top menu with a live lobby of open rooms and a zero-ROM-download browser player (stats HUD, controller mapping, `P1–P4` chat, voice chat, and a clear *"Host ended the stream"* screen). It is idempotent and can be reverted with `--revert`; re-run it after upgrading RomM or when upgrading RomP Netplay to get the latest web lobby.

## Architecture

- **Protocol & Signaling (`crates/romp-netplay`):** Native Rust implementation of RomM's Netplay signaling (`/netplay/socket.io` over Engine.IO v4 / Socket.IO v5) and REST endpoints (`/api/netplay/list`, `/api/netplay/ice-servers`), wire-compatible with EmulatorJS nightly.
- **Media Pipeline:** Captures video frames and lock-free shared-memory PCM audio (`crates/romp-proto/src/audio.rs`) from the running emulator, encoding to **H.264** and **Opus (48 kHz stereo)** over WebRTC.
- **Input Routing:** Receives remote controller events on the ordered `"inputs"` DataChannel and injects them into player ports `P2`–`P4` with automatic local port conflict handling.
- **Sandbox Preserved:** All networking, signaling, WebRTC, and media encoding run in `romp-app`. The emulator process (`romp-runner`) remains strictly sandboxed with zero network access.

## Status & Roadmap

| Phase | Feature | Status |
|---|---|---|
| **Phase 1** | RomM Netplay signaling, room management & protocol crate (`romp-netplay`) | ✅ Done |
| **Phase 2** | **Host Mode (MVP)** — In-game *Netplay (Host)* modal, configurable 2–4 player slots, optional room password, H.264 + Opus streaming, live crossplay with EmulatorJS in browser | ✅ Working |
| **Phase 3** | **Guest Mode & Client Token Auth** — Browse and join open RomM Netplay rooms directly from RomP without downloading the ROM (H.264 + Opus playback, SDL3 audio/gamepad + keyboard input, paired RomM Client Token authentication, cross-platform Linux & Windows verified) | ✅ Working |
| **Phase 4** | **GPU Hardware Encoding & UI Polish** — Hardware H.264 encoding via GPU (`NVENC` / `VA-API` / `AMF` / `QSV` / `MediaFoundation` / `VideoToolbox`) with automatic `OpenH264` CPU fallback, Host & Guest Stats HUD (showing active GPU/CPU), live stream quality switching, Room Chat (with `P1–P4` tags) + floating toasts, Host & Play from game page, CRT Mattias shader, screensaver inhibition, Windows 1-click FFmpeg download | ✅ Working |
| **Phase 5** | **Voice Chat & Polish** — Cross-play voice chat (RomP ↔ RomP via `"voice"` DataChannel, RomP ↔ browser via WebRTC audio track), mic selector / volume / noise gate, speaking overlay, *"Host ended the stream"* screen, menu no longer pauses the game | 🚧 In Progress (prototype) |

## Prebuilt Binaries

> **Prototype Notice:** RomP Netplay is currently an **active prototype in testing and development**. Expect rapid changes and occasional rough edges.

Prebuilt binaries for **Linux** (AppImage, `.deb`, `.rpm`, `.tar.gz`) and **Windows** (`.zip` with `.exe`) are available on the **[GitHub Releases](https://github.com/rhellxt/RomP-Netplay/releases)** page.

- **Windows note:** Binaries are not code-signed yet — on first launch, click **More info → Run anyway** in SmartScreen. For GPU hardware encoding (`NVENC`/`AMF`/`QSV`/`MediaFoundation`), RomP Netplay detects if FFmpeg is missing when opening the Host dialog and offers a 1-click **Download FFmpeg** button (or install manually via `winget install Gyan.FFmpeg`); otherwise it automatically falls back to `CPU · OpenH264`.

## Building from Source (Linux)

Prerequisites: Rust toolchain, `cmake`, `pkg-config`, `nasm`, and the Linux development libraries listed in [CONTRIBUTING.md](CONTRIBUTING.md).

```bash
# Run unit tests for the Netplay crate
cargo test -p romp-netplay

# Build a Linux AppImage (outputs to dist/RomP-<version>-<netplay>-x86_64.AppImage)
make appimage
```

## Credits

- **[RomP](https://github.com/RompEmu/RomP)** by **Beshr Kayali Reinholdsson** — The original application this fork is built upon.
- **[RomM](https://github.com/rommapp/romm)** — The self-hosted ROM manager and Netplay signaling server.
- **[EmulatorJS](https://github.com/EmulatorJS/EmulatorJS)** — WebRTC Netplay protocol reference for browser crossplay.

## License

Like the original RomP project, **RomP Netplay** is free software licensed under the [GNU General Public License](LICENSE), version 3 or (at your option) any later version.
