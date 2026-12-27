<p align="center">
  <img src="crates/romp-app/ui/icons/app-icon.png" alt="RomP Netplay" width="140">
</p>

<h1 align="center">RomP Netplay</h1>

<p align="center">
  <strong>WebRTC streaming Netplay for <a href="https://github.com/RompEmu/RomP">RomP</a>, integrated with <a href="https://romm.app">RomM</a>.</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/base-RomP%20v0.25.0-blue" alt="Based on RomP v0.25.0">
  <img src="https://img.shields.io/badge/netplay-v0.25.0--netplay.26-6f42c1" alt="Netplay version">
  <a href="https://romm.app"><img src="https://img.shields.io/badge/RomM-5.5%2B-8b5cf6" alt="RomM 5.5+"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-green" alt="License: GPL-3.0-or-later"></a>
  <img src="https://img.shields.io/badge/status-active%20prototype-orange" alt="Status: active prototype">
</p>

---

> **About the fork:** RomP Netplay is an independent fork of
> **[RomP](https://github.com/RompEmu/RomP)**, created by **Beshr Kayali Reinholdsson**, who
> deserves all credit for the app, the sandboxed emulator, the interface and the RomM integration.
> This fork adds Netplay.

## What it is

RomP Netplay plays the library of your [RomM](https://romm.app) server and lets you play with
friends over the internet. The **Host** runs the game and streams video and audio; up to three
**Guests** watch and play with their own controllers. Only the Host needs the ROM and the emulator.

- Plays with another RomP (Linux and Windows) or with a browser, through RomM.
- H.264 video encoded on the GPU, switching to the CPU by itself if that fails.
- Text and voice chat, showing who is speaking.
- A lobby of open rooms, optional passwords and quality you can change while playing.

> The project is an **active prototype**: expect rapid changes and rough edges.

![RomP's library](docs/screenshots/library.png)

## Installation

### I just want to play

1. Download your system's package from
   **[Releases](https://github.com/rhellxt/RomP-Netplay/releases)**.
2. Linux: `chmod +x RomP-*.AppImage && ./RomP-*.AppImage` (there are also `.deb`, `.rpm` and
   `.tar.gz`). Windows: extract the `.zip` and open `romp.exe`; in SmartScreen, *More info → Run
   anyway*.
3. Set up the [RomM server](#romm-server).

### I want the whole environment, to build it myself

One script installs compilers, libraries, Rust, FFmpeg and the GitHub CLI (Ubuntu 22.04+ and
Debian 12+):

```bash
git clone https://github.com/rhellxt/RomP-Netplay.git
cd RomP-Netplay
scripts/install-environment.sh      # installs everything; asks for your sudo password
scripts/build.sh --run              # builds and opens RomP
```

`scripts/install-environment.sh --check` shows what is missing without installing anything. Other
distributions, Windows and more options: **[docs/installation.md](docs/installation.md)**.

### RomM server

You need RomM 5.5 or newer. Stock RomM doesn't accept RomP's token for Netplay, so choose one:

- use [`romm-arena`](https://github.com/rhellxt/romm-arena), a RomM fork with native support; or
- apply the reversible patch to your RomM 5.5.x:

  ```bash
  docker exec -i romm python3 - < scripts/patch_romm_netplay_token.py
  docker restart romm
  ```

The patch also puts a **Netplay** button in RomM, to join rooms from a browser. Proxy, TURN and how
to revert: **[docs/romm-server.md](docs/romm-server.md)**.

## How to use it

**Connect to RomM:** open RomP, enter your server's address and approve the pairing in RomM.

**Be the Host:**

1. On the game's page, choose **Host & Play**. With the game already open: menu → **Netplay (Host)**.
2. Fill in **Room name** and, if you like, **Room password**. Choose the number of players and the
   **Stream quality**.
3. Start the room. You are P1. The menu shows the players and the chat.

**Join as a Guest:**

- In RomP: **Netplay Lobby** in the sidebar, or **Netplay…** on the game's page. Choose the room.
- In a browser: the **Netplay** button in RomM's menu.

**Voice:** the microphone starts off. In the **Voice chat** panel, turn **Mic** on, choose the
**Microphone** and adjust **Mic volume** and **Noise gate**.

**Guest sound:** starts at 20%; change it with **Volume**.

## Architecture

```mermaid
flowchart LR
  Runner["romp-runner<br/>sandboxed emulator"] -- "frames and audio" --> App["romp-app (Host)<br/>interface and WebRTC"]
  App -- "controls" --> Runner
  App -- "room, signaling, chat" --- RomM["RomM server"]
  Guest["Guest<br/>RomP or browser"] -- "room, signaling, chat" --- RomM
  App -- "video, audio, voice" --> Guest
  Guest -- "controls, voice" --> App
```

RomM introduces the players; video, audio and controls go straight between them. The emulator runs
in a separate process with restricted file access, and all of Netplay's networking stays in the app.

| Crate | Role |
|---|---|
| `romp-app` | Interface, RomM, saves and Netplay screens |
| `romp-runner` | The emulator's sandboxed process |
| `romp-netplay` | Signaling, WebRTC, encoding, controls and voice |
| `romp-proto` | Communication between app and runner |
| `romp-libretro`, `romp-cheevos` | libretro emulators; RetroAchievements |

Details: **[docs/architecture.md](docs/architecture.md)** and **[docs/netplay.md](docs/netplay.md)**.

## Build and releases

| Script | What it does |
|---|---|
| `scripts/install-environment.sh` | Installs the environment |
| `scripts/build.sh` | Builds and makes the AppImage, `.deb`, `.rpm` and `.tar.gz` in `dist/` |
| `scripts/create-release.sh --ci` | Pushes the tag; GitHub Actions builds Linux and Windows and publishes |
| `scripts/create-release.sh` | Publishes the packages built on your computer |

`--dry-run` checks a release without publishing. Step by step:
**[docs/build-and-release.md](docs/build-and-release.md)**.

## Troubleshooting

| Problem | Quick fix |
|---|---|
| Can't open or join a room | Apply the RomM patch again and check WebSocket in your proxy |
| Joins, but no video | Restrictive network: set up TURN (over UDP) in RomM |
| Shows `CPU · OpenH264` although there is a GPU | Install `ffmpeg` and restart RomP |
| Stuttering video | Lower **Stream quality** |
| AppImage complains about FUSE | `./RomP-*.AppImage --appimage-extract-and-run` |
| Update offer in `netplay.23` or older | Decline it: it leads to the original RomP, without Netplay. Download from [Releases](https://github.com/rhellxt/RomP-Netplay/releases) |

Logs are in `~/.local/share/Romp/logs/romp.log` (Linux) or `%LOCALAPPDATA%\Romp\logs\romp.log`
(Windows). Full list and known problems: **[docs/troubleshooting.md](docs/troubleshooting.md)**.

## Status

| Phase | Delivers | Status |
|---|---|---|
| 1 | RomM signaling and rooms (`romp-netplay`) | ✅ Done |
| 2 | Host: 2 to 4 players, password, streaming to browsers | ✅ Working |
| 3 | Native Guest and Client Token authentication | ✅ Working |
| 4 | GPU encoding, HUD, chat, live quality switching | ✅ Working |
| 5 | Voice between RomP and browsers, end screen, menu without pausing | 🚧 In progress |

## Documentation

[Installation](docs/installation.md) · [RomM server](docs/romm-server.md) ·
[Architecture](docs/architecture.md) · [Netplay](docs/netplay.md) ·
[Development](docs/development.md) · [Build and release](docs/build-and-release.md) ·
[Troubleshooting](docs/troubleshooting.md) · [Release notes](docs/release-notes.md) ·
[Changelog](CHANGELOG.md) · [Privacy](PRIVACY.md) ·
[Contributing](CONTRIBUTING.md)

AI models: start with [GEMINI.md](GEMINI.md).

## Credits

- **[RomP](https://github.com/RompEmu/RomP)** by Beshr Kayali Reinholdsson: the original app.
- **[RomM](https://github.com/rommapp/romm)**: ROM manager and signaling server.
- **[EmulatorJS](https://github.com/EmulatorJS/EmulatorJS)**: reference for the Netplay protocol.

## License

Free software under the [GNU General Public License](LICENSE), version 3 or, at your option, any
later version.
