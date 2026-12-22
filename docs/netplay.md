# Netplay

Implemented in `crates/romp-netplay`, compatible with RomM 5.5.x and EmulatorJS's `netplay.js`.

## Modules

| File | Role |
|---|---|
| `rest.rs` | REST API and authentication (`NetplayAuth`) |
| `socketio.rs`, `signaling.rs` | Socket.IO 5 over WebSocket; rooms and signal exchange |
| `protocol.rs` | Types exactly as they travel on the network |
| `host.rs`, `guest.rs` | Each side's engine |
| `media.rs` | H.264 (GPU through `ffmpeg`, or OpenH264) and Opus |
| `input.rs` | Translation of controls |

In the app: `play.rs` (Host), `netplay_guest.rs` (Guest), `app/game.rs` (lobby), `voice.rs`
(microphone and voice), `ffmpeg_install.rs` (FFmpeg on Windows).

## Connecting

```mermaid
sequenceDiagram
  participant H as Host
  participant R as RomM
  participant G as Guest
  H->>R: open-room
  G->>R: GET /api/netplay/list
  G->>R: join-room
  R-->>H: users-updated
  H->>R: webrtc-signal (offer)
  R-->>G: offer
  G->>R: webrtc-signal (answer)
  R-->>H: answer
  Note over H,G: ICE candidates both ways
  H->>G: video, audio, voice
  G->>H: controls, voice
```

- Endpoint: `/netplay/socket.io/?EIO=4&transport=websocket`, on the root namespace.
- The RomM token goes in `Authorization: Bearer` and in Socket.IO's `auth.token`. Stock RomM ignores
  that token, hence the patch ([romm-server.md](romm-server.md)).
- The Host always makes the offer. The Guest asks to renegotiate if none arrives within 2.5 s.
- RomP's global lobby finds rooms through the games listed in `GET /api/activity`; a game's page
  asks only for that game's rooms.
- Rooms hold 2 to 4 players. The Host is P1; the others follow the key order in `users-updated`.
- Timeouts: 15 s to connect and for each acknowledgement from RomM.

## Media

| Quality | Bitrate | Max FPS | Max resolution |
|---|---|---|---|
| Low | 1 Mbps | 30 | 960×540 |
| Balanced (default) | 2 Mbps | 60 | 1280×720 |
| High | 4 Mbps | 60 | 1280×720 |

- GPU encoders are tried in this order: NVENC, VA-API, QSV on Linux; NVENC, AMF, QSV,
  MediaFoundation on Windows; VideoToolbox on macOS. Each is tested with a real frame; if none
  works, OpenH264 is used.
- `ffmpeg` is looked for in this order: the one RomP downloaded, beside the executable, on `PATH`.
- VA-API always uses `/dev/dri/renderD128`.
- Images close to 4:3 are adjusted to exactly 4:3, because EmulatorJS crops narrower ones.
- Only the newest frame is encoded; nothing waits for the network. A new Guest or a PLI/FIR request
  marks the next frame as a keyframe. That works with OpenH264; the `ffmpeg` pipe doesn't get the
  request and makes a keyframe every 30 frames.
- Game audio: Opus, 48 kHz stereo, 20 ms packets.

## DataChannels

**`inputs`** (ordered, JSON):

| Message | Direction | Use |
|---|---|---|
| `{"player":1,"index":8,"value":1}` | Guest → Host | Button or analog stick |
| `{"type":"host-info","encoder":"…","hw":true}` | Host → Guest | Encoder in use |
| `{"type":"voice-speaking","slot":1,"player_name":"…"}` | Host → Guest | Who is speaking |
| `{"type":"host-left"}` | Host → Guest | The Host ended the room |

Indices 0–15 are the libretro buttons (B, Y, Select, Start, ↑, ↓, ←, →, A, X, L, R, L2, R2, L3, R3);
16–23 are the analog stick directions, with values from 0 to 32767; 24–29 are EmulatorJS hotkeys and
are ignored. The Host replaces `player` with the port assigned to the Guest.

**`voice`** (unordered, no retransmission): the first byte is the player's slot and the rest is a
20 ms mono Opus packet. Browsers use a WebRTC audio track instead of this channel. The Host relays
each Guest's voice to the others.

Chat goes through RomM (`data-message`), not WebRTC.

## Failures and fallbacks

| Failure | What happens |
|---|---|
| The GPU encoder doesn't start or dies | `warn!`, switches to OpenH264 and updates the HUD |
| RomM has no ICE servers | Uses Google's public STUN |
| A Guest doesn't connect | Logged; the room goes on. Held buttons are released |
| No sound output on the Guest | It goes on muted |
| No microphone | Logged; everything else goes on |
| The connection to RomM drops | The Netplay session ends; on the Host the game goes on |
| The Host leaves | The Guest sees the end screen and **Leave Room** |

There is no automatic reconnection to the room after the connection to RomM drops.

## Testing signaling alone

```bash
export ROMM_URL=https://romm.example ROMM_TOKEN=rmm_...
cargo run -p romp-netplay --example probe -- list <game_id>
cargo run -p romp-netplay --example probe -- host <game_id> <room> <player> [password]
cargo run -p romp-netplay --example probe -- join <game_id> <session_id> <player> [password]
```
