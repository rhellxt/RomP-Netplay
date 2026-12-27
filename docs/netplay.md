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
| `ice.rs` | STUN and TURN servers: the configured ones, RomM's or the public STUN |
| `link.rs` | When the Guest asks for a new connection and when it gives up |
| `video_rx.rs` | Puts the received packets in order and hands over only complete pictures |
| `voice_mix.rs` | Mixes the voices sent to browsers, which get a single audio track |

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
- RomP numbers its offers (`rompOffer`, inside `offer`), and RomP's Guest and web player repeat the
  number in the answer. The Host ignores an answer to an offer it has already replaced. EmulatorJS
  sends no number, and its answers are always accepted.
- RomP's global lobby finds rooms through the games listed in `GET /api/activity`; a game's page
  asks only for that game's rooms.
- Rooms hold 2 to 4 players. The Host is P1; the others follow the key order in `users-updated`. When
  someone leaves, RomM renumbers those after them: with P2 gone, P3 becomes P2, and their controls and
  voice move to that port.
- Timeouts: 15 s to connect and for each acknowledgement from RomM, 8 s to fetch the ICE servers, 2 s
  for RomM to confirm leaving the room.
- An ICE server with an invalid address or without credentials is skipped, with a `warn!` that gives
  its position in the list. TURN works over UDP only: webrtc-rs doesn't support TCP or TLS.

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
- A keyframe is made at most every 300 ms, however many are asked for. A Guest who joins a paused game
  gets its last picture.
- The Guest waits up to 130 ms for a late packet. If one is lost, it keeps the last good picture and
  asks for a keyframe instead of showing a broken one.
- The Guest drops sound that falls more than 160 ms behind (200 ms for voices), so that a hiccup
  doesn't leave a permanent delay.
- Game audio: Opus, 48 kHz stereo, 20 ms packets.

## DataChannels

**`inputs`** (ordered, JSON):

| Message | Direction | Use |
|---|---|---|
| `{"player":1,"index":8,"value":1}` | Guest → Host | Button or analog stick |
| `{"type":"host-info","encoder":"…","hw":true}` | Host → Guest | Encoder in use |
| `{"type":"voice-speaking","slot":1,"player_name":"…"}` | Host → Guest | Who is speaking |
| `{"type":"player-slot","slot":2}` | Host → Guest | Its number, when RomM can't say it any more |
| `{"type":"host-left"}` | Host → Guest | The Host ended the room |
| `{"type":"guest-left"}` | Guest → Host | The Guest left, rather than lost RomM. Sent only to a RomP Host |

Indices 0–15 are the libretro buttons (B, Y, Select, Start, ↑, ↓, ←, →, A, X, L, R, L2, R2, L3, R3);
16–23 are the analog stick directions, with values from 0 to 32767; 24–29 are EmulatorJS hotkeys and
are ignored. The Host replaces `player` with the port assigned to the Guest. When the channel opens or
the connection comes back, the Guest sends its whole controller, so a button already held counts.

**`voice`** (unordered, no retransmission): the first byte is the player's slot and the rest is a
20 ms mono Opus packet. Browsers use a WebRTC audio track instead of this channel. The Host relays
each Guest's voice to the others: RomP gets each one separately, and browsers get them mixed.

Chat goes through RomM (`data-message`), not WebRTC.

## Failures and fallbacks

| Failure | What happens |
|---|---|
| The GPU encoder doesn't start, dies or hangs | `warn!`, switches to OpenH264 and updates the HUD. It counts as hung after 3 s and 30 frames without output, or 5 s in the first test |
| RomM has no usable ICE servers | Uses Google's public STUN |
| A Guest doesn't connect | Logged; the room goes on. Held buttons are released |
| A Guest is too slow to receive | Each has its own queue; after 2 s without progress its messages are dropped, without holding up the others |
| The connection between Host and Guest drops | See [Reconnecting](#reconnecting) |
| No sound output on the Guest | It goes on muted |
| No microphone | Logged; everything else goes on |
| The connection to RomM drops | Video, sound, controls and voice go on, with a notice. There is no chat and nobody new can join until the Host opens another room. The room ends when the last Guest leaves |
| The Host leaves | The Guest sees the end screen and **Leave Room** |

### Reconnecting

The Guest, in RomP or in a browser, follows the rules in `link.rs`:

- A connection that drops has 6 s to recover by itself. After that, or as soon as it fails, the Guest
  asks the Host for a new one: up to 4 attempts, 12 s each.
- Asking needs RomM on both sides. Without it, the Guest waits 10 s more and then ends.
- A Host that leaves says so on the DataChannel. If RomM merely stops listing it, the Guest plays on.
  The Host does the same with Guests who disappear from RomM without `guest-left`, and gives them the
  first free port.

There is no automatic reconnection to RomM: once it drops, the room keeps only those already in it.
Browsers follow these rules only with the current [patch](romm-server.md) applied.

## Testing whole rooms

`crates/romp-netplay/tests/room.rs` runs a real Host and real Guests over WebRTC, with a stand-in for
RomM's `netplay.py` whose connections can be cut. Add a case there when changing what happens as
players leave or connections drop. It doesn't cover the web player.

## Testing signaling alone

```bash
export ROMM_URL=https://romm.example ROMM_TOKEN=rmm_...
cargo run -p romp-netplay --example probe -- list <game_id>
cargo run -p romp-netplay --example probe -- host <game_id> <room> <player> [password]
cargo run -p romp-netplay --example probe -- join <game_id> <session_id> <player> [password]
```
