# Architecture

## Overview

```mermaid
flowchart LR
  subgraph Host["Host's computer"]
    App["romp-app<br/>interface, network, WebRTC"]
    Runner["romp-runner<br/>sandboxed emulator"]
    App -- "commands and controls (Unix socket)" --> Runner
    Runner -- "events (Unix socket)" --> App
    Runner -- "frames and audio (shared memory)" --> App
  end
  RomM["RomM server<br/>REST API and /netplay/socket.io"]
  Guest["Guest<br/>RomP or browser"]
  App -- "room, SDP, ICE, chat" --- RomM
  Guest -- "room, SDP, ICE, chat" --- RomM
  App -- "WebRTC: video, audio, voice" --> Guest
  Guest -- "WebRTC: controls, voice" --> App
```

RomM only introduces the players and relays chat. Video, audio, voice and controls go straight
between Host and Guest, or through a TURN server when the network doesn't allow a direct connection.

## Crates

| Crate | Responsibility | Main files |
|---|---|---|
| `romp-app` | Window, library, RomM, saves, downloads, updates, Netplay screens | `app.rs`, `play.rs`, `session.rs`, `romm/client.rs`, `store.rs`, `ui/*.slint` |
| `romp-runner` | Loads the libretro core, renders (OpenGL/Vulkan), sends frames and sound | `main.rs`, `sandbox*.rs`, `hw_gl.rs`, `hw_vulkan.rs` |
| `romp-proto` | `AppMsg`, `RunnerMsg`, `PadState`, shared memory | `msg.rs`, `frame.rs`, `audio.rs` |
| `romp-netplay` | All of Netplay that doesn't depend on the interface | see [netplay.md](netplay.md) |
| `romp-libretro` | Binding to the libretro API and its VFS | `lib.rs`, `vfs.rs` |
| `romp-cheevos` | RetroAchievements through the bundled rcheevos | `lib.rs` |

## A game from start to finish

1. `session.rs` starts `romp-runner` with the core, ROM, folders, socket and shared memory names.
2. The runner connects to the socket, opens the shared memory, applies the sandbox and loads the
   core.
3. The app sends `AppMsg` (controls, pause, volume, save states) and receives `RunnerMsg` (started,
   progress, achievements, exited).
4. Audio for Netplay goes through a lock-free ring (`romp-proto/src/audio.rs`, 65,536 samples, about
   0.7 s). Without active Netplay, writing returns at the first check.
5. If the emulator crashes, only the runner dies. The app shows the error and the last log lines.

## Emulator sandbox

`romp-runner` restricts itself before it loads the core. How far that goes depends on the system:

| System | Mechanism | Files | Network |
|---|---|---|---|
| macOS | `sandbox_init` with `deny default` | restricted | blocked (only the app's socket) |
| Linux | Landlock ABI 2 | restricted | **not** blocked |
| Windows | Low integrity + Job Object | writing restricted | **not** blocked |

On Linux, if the kernel has no Landlock, the runner goes on without a sandbox and logs a warning. On
every system Netplay's network code stays in `romp-app`; RetroAchievements requests made in the
runner are carried out by the app.

## Data on disk

Base folder: `~/.local/share/Romp` (Linux), `%LOCALAPPDATA%\Romp` (Windows),
`~/Library/Application Support/Romp` (macOS). `ROMP_DATA_DIR` replaces it.

| Path | Contents |
|---|---|
| `romp.db` | Library and preferences (SQLite) |
| `logs/` | `romp.log` and the four launches before it |
| `cores/`, `system/` | Downloaded emulators; BIOS and system files |
| `roms/`, `saves/`, `covers/`, `unpacked/` | Games, saves, covers, unpacked discs |
| `tools/` | FFmpeg downloaded by RomP (Windows) |

The RomM and RetroAchievements tokens are kept in the system keychain, with a file as the
alternative when no keychain is available (`credentials.rs`).
