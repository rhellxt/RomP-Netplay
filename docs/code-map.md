# Code map

Where to look, so that large files aren't read whole. `grep -n` the symbol in the file, then read
around it. `make docs-check` fails if a file or symbol here no longer exists: correct the row when
code moves, and add one when finding something took several searches.

## Crates

| Path | Role |
|---|---|
| `crates/romp-app` | Interface (Slint, in `ui/`), RomM, library, saves, updates, Netplay screens |
| `crates/romp-runner` | Sandboxed child process that loads the emulator (libretro core) |
| `crates/romp-proto` | Messages and shared memory (frames and audio) between app and runner |
| `crates/romp-netplay` | Socket.IO signaling, WebRTC, encoding, remote controls, voice |
| `crates/romp-libretro`, `crates/romp-cheevos` | libretro API; RetroAchievements (bundled rcheevos) |

## Netplay

| Task | File | Search for |
|---|---|---|
| Host: room, peers, offer, encoding threads | `crates/romp-netplay/src/host.rs` | `run_host`, `impl Room`, `users_updated`, `create_peer`, `video_encode_loop`, `audio_encode_loop` |
| Guest: joining, receiving video and audio | `crates/romp-netplay/src/guest.rs` | `run_guest_loop`, `impl Session`, `attach_guest_callbacks`, `run_video_track_reader` |
| When the Guest reconnects or gives up | `crates/romp-netplay/src/link.rs` | `LinkWatch` |
| Packet order, waiting for a whole picture | `crates/romp-netplay/src/video_rx.rs` | `VideoReceiver` |
| Voices mixed for browsers | `crates/romp-netplay/src/voice_mix.rs` | `VoiceMixer` |
| STUN and TURN servers | `crates/romp-netplay/src/ice.rs` | `resolve` |
| Tests of whole rooms, with a fake RomM | `crates/romp-netplay/tests/room.rs` | `struct Romm` |
| Quality presets, GPU encoders, OpenH264, Opus | `crates/romp-netplay/src/media.rs` | `StreamQuality`, `probe_hw_backend`, `append_backend_args`, `FfmpegHwPipe` |
| Rooms and signals over Socket.IO | `crates/romp-netplay/src/signaling.rs` | `SignalingClient`, `handle_event` |
| Socket.IO packets | `crates/romp-netplay/src/socketio.rs` | |
| Network types, player order | `crates/romp-netplay/src/protocol.rs` | `PlayerRoster`, `OutgoingSignal`, `ChatMessage` |
| Remote controls | `crates/romp-netplay/src/input.rs` | `RemotePadTracker`, `diff_pad_state`, `DataChannelMessage` |
| REST API and authentication | `crates/romp-netplay/src/rest.rs` | `NetplayAuth` |
| Lobby and room dialogs in the app | `crates/romp-app/src/app/game.rs` | `prepare_netplay_dialog`, `host_netplay_and_play`, `join_netplay_room` |
| Guest window in the app | `crates/romp-app/src/netplay_guest.rs` | `open_guest_session`, `GuestAudioOutput` |
| Microphone and voice | `crates/romp-app/src/voice.rs` | `VoiceEngine` |
| FFmpeg download on Windows | `crates/romp-app/src/ffmpeg_install.rs` | |
| Server patch, web lobby and web player | `scripts/patch_romm_netplay_token.py` | `apply_token_patch`, `ROOMS_ENDPOINT_SNIPPET`, `startWebRtcGuest`, `handleOffer` |

## App

| Task | File | Search for |
|---|---|---|
| Startup, shared state, pairing | `crates/romp-app/src/app.rs` | `struct Controller`, `begin_pairing` |
| Game window: menu, look, save slots, Host | `crates/romp-app/src/play.rs` | `GameOptions`, `NetplayLaunch`, `impl Game {`, `fn toggle_menu`, `fn set_menu` |
| Settings: values, loading, saving | `crates/romp-app/src/prefs.rs`, `crates/romp-app/src/app/settings.rs` | `struct Preferences`, `from_json`, `fn open_settings`, `fn prefs_changed` |
| Starting the runner | `crates/romp-app/src/session.rs` | `runner_args`, `SessionEvent` |
| Library database and preferences | `crates/romp-app/src/store.rs` | `pub struct Store`, `GameFilter` |
| Library sync with RomM | `crates/romp-app/src/sync.rs` | `sync_library` |
| RomM requests and types | `crates/romp-app/src/romm/client.rs`, `crates/romp-app/src/romm/types.rs` | |
| Save files, backups, hashes | `crates/romp-app/src/saves.rs` | `content_hash`, `backup_bytes`, `replace_file` |
| Which save wins, memory cards | `crates/romp-app/src/channels.rs` | `pub fn decide`, `merged_bank`, `pick_channel` |
| Emulators and their consoles | `crates/romp-app/src/cores.rs` | `CoreInfo`, `core_for_platform` |
| Downloads | `crates/romp-app/src/fetch.rs`, `crates/romp-app/src/download.rs` | |
| Controllers and key mapping | `crates/romp-app/src/gamepads.rs`, `crates/romp-app/src/mapping.rs` | |
| Update check; installing the update | `crates/romp-app/src/updates.rs`, `crates/romp-app/src/self_update.rs` | |

`crates/romp-app/src/app/*.rs` are the parts of `Controller`, one per screen (`settings.rs`,
`save_sync.rs`, `collections.rs`...).

## Interface (Slint)

| Task | File | Search for |
|---|---|---|
| Library | `crates/romp-app/ui/app.slint` | `component Library`, `component Card`, `component SidebarItem` |
| Game page | `crates/romp-app/ui/app.slint` | `component GamePage`, `component PlayChoices` |
| Settings; a row with a switch | `crates/romp-app/ui/app.slint` | `component SettingsPage`, `component SettingRow`, `component RemapDialog` |
| Setup, dialogs, main window | `crates/romp-app/ui/app.slint` | `component Welcome`, `component Dialog`, `component AppWindow` |
| Game window and its menu | `crates/romp-app/ui/game.slint` | `component GameMenu`, `component GameWindow` |
| Guest window | `crates/romp-app/ui/netplay_guest.slint` | |
| Colors and sizes | `crates/romp-app/ui/theme.slint` | |

## Runner

| Task | File | Search for |
|---|---|---|
| Startup and main loop | `crates/romp-runner/src/main.rs` | |
| Sandbox | `crates/romp-runner/src/sandbox.rs`, `crates/romp-runner/src/sandbox_linux.rs`, `crates/romp-runner/src/sandbox_windows.rs` | |
| Rendering | `crates/romp-runner/src/hw_gl.rs`, `crates/romp-runner/src/hw_vulkan.rs` | |
| Messages and shared memory | `crates/romp-proto/src/msg.rs`, `crates/romp-proto/src/frame.rs`, `crates/romp-proto/src/audio.rs` | |
| libretro binding and its file access | `crates/romp-libretro/src/lib.rs`, `crates/romp-libretro/src/vfs.rs` | |
