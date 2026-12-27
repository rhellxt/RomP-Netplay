# Troubleshooting

## Where the logs are

| Source | Place |
|---|---|
| RomP | `logs/romp.log` in the [data folder](architecture.md#data-on-disk), plus `romp.1.log` to `romp.4.log`; in the app, *About RomP → Show log* |
| Last game | *About RomP → Copy the last game's log* |
| Scripts | `logs/` in the repository root |
| RomM | `docker logs romm` |
| CI | GitHub → Actions |

For more detail:

```bash
RUST_LOG=romp_netplay=debug,romp_app=debug,info ./RomP-*.AppImage
```

The log stops growing at 20 MB. It can contain your server's address and game names: look through it
before sharing.

## Netplay

| Symptom | Likely cause | What to do |
|---|---|---|
| Error opening a room, or the room is refused | RomM 5.5.x without the patch, or the patch was lost when the container was recreated | Apply the [patch](romm-server.md) and restart RomM |
| Authorization error right after pairing | Token revoked or without permission | Pair again in Settings |
| Timeout while connecting | Proxy without WebSocket on `/netplay/socket.io/` | Fix the proxy ([example](romm-server.md#network)) |
| Joins the room but no video; `WebRTC peer state changed` ends in `failed` | Restrictive NAT or CGNAT, or TURN offered only over TCP or TLS | Set up [TURN over UDP](romm-server.md#network) in RomM |
| *Connection to RomM lost* during a game | RomM restarted, or the proxy or network cut the connection | Go on playing; the Host opens another room to get the chat and new players back. If it repeats, raise the proxy's WebSocket timeout |
| *Connection to the Host lost. Reconnecting…* | The network between Host and Guest failed | It reconnects by itself; join again if it gives up |
| *Could not open the microphone* | No microphone, or another program is using it | Choose another *Microphone* and turn *Mic* on again |
| Room missing from the global lobby | The lobby starts from games with activity in RomM | Look on the game's page; use *Refresh* |
| HUD shows `CPU · OpenH264` although there is a GPU | `ffmpeg` missing or without the encoder | Install `ffmpeg`; check with `ffmpeg -encoders \| grep h264`; restart RomP |
| VA-API not detected on a computer with two GPUs | RomP only uses `/dev/dri/renderD128` | No setting for this today |
| Stuttering or blurry video | Not enough upload bandwidth on the Host | Lower *Stream quality*; each Guest takes the full bitrate |
| Guest almost silent | Guest volume starts at 20% | Raise *Volume* |
| Nobody hears the microphone | It starts off, or *Noise gate* is too high | Turn *Mic* on, choose the *Microphone*, lower the *Noise gate* |
| Browser offers no microphone | Page without HTTPS | Serve RomM over HTTPS |
| The Host's controller interferes with a Guest's | Both on the same port | Guest ports take priority; change the local port |

Useful log lines: `Netplay Host room opened`, `Creating WebRTC peer for guest`,
`WebRTC peer state changed`, `Detected hardware H.264 encoder`, `falling back to CPU`,
`signaling disconnected`.

To rule out the GPU: `ROMP_NETPLAY_DISABLE_HW=1`. To test the server alone: the `probe` example in
[netplay.md](netplay.md#testing-signaling-alone).

## App

| Symptom | What to do |
|---|---|
| Double-clicking the AppImage does nothing (GNOME, Ubuntu's default) | Downloads aren't executable, and GNOME doesn't offer to run them as KDE does. Run `chmod +x RomP-*.AppImage` once per download, then right-click → *Run as a Program*, or run it in the terminal |
| AppImage doesn't open and mentions FUSE | `--appimage-extract-and-run`, or `sudo apt install fuse3` |
| `GLIBC_2.xx not found` | A system older than Ubuntu 22.04, or a binary built on a newer one. Use the one from Releases |
| No window on X11 | `scripts/install-environment.sh --run-only` |
| `romp-runner` not found | It has to be in the same folder as `romp`. In the repository, run `scripts/build.sh --binaries-only` |
| Game closes on start | *Show details* in the game window shows the emulator's error |
| `landlock unsupported by this kernel` | Only a warning: the emulator runs without a sandbox |
| `Vulkan is unavailable` | Update the driver and install `libvulkan1` |

## Build and scripts

| Symptom | What to do |
|---|---|
| `Missing: cmake ...` | `scripts/install-environment.sh` |
| `Could not find ... .pc`, or `pkg-config` failed | A `-dev` package is missing: `scripts/install-environment.sh --check` |
| `build.sh` exited with code 2 | The binaries are there; look for `Not made` in the log |
| `encodes_snes_rgba_frame...` or `roundtrips_h264...` fail with `None` | A computer with a GPU: run with `ROMP_NETPLAY_DISABLE_HW=1` |
| `translations-check` shows many differences | Run it with `LC_ALL=C` |
| `create-release.sh` lists problems | Each line says what to fix; nothing was published |
| `gh` says the token is invalid right after a successful login | Two `gh` are installed, and the older one (Ubuntu's 2.45) can't read the newer one's token. See `type -a gh`; run the newer one by its full path or put it first on `PATH` |
| The Release workflow failed | [When a release fails](build-and-release.md#when-a-release-fails) |

## Known problems

Checked on 2026-12-22:

- **Builds up to `netplay.23` look for updates in the original RomP.** When it releases a version
  above 0.25.0, those installs will offer an update **without Netplay**. Decline it and install the
  newest version from [Releases](https://github.com/rhellxt/RomP-Netplay/releases) by hand. From
  `netplay.25` on, the app only asks this repository and ignores versions without the `-netplay.N`
  suffix.
- **`netplay.23` and `netplay.24` have tags but no release:** GitHub provided no macOS machine within
  15 minutes, so publishing didn't run. Their changes are part of `netplay.25`, and releases no longer
  build for macOS.
- **Up to `netplay.25`, Netplay sessions are fragile** (found on 2026-12-27): losing RomM or a dropout
  of 5 seconds ends them; when a player leaves, the controls of those after them can stay on the wrong
  port; and a Guest who joins a paused game sees no picture. It is fixed in the code but not in a
  published version yet. Until then, everyone who is affected has to join again. Browser players also
  need the [patch](romm-server.md) applied again after the update.
- **TURN over TCP or TLS doesn't work in RomP**, a limit of the WebRTC library. Use TURN over UDP.
- **CI can fail for lack of a macOS machine** ("The job was not acquired by Runner"). It says nothing
  about the code: check the other jobs, and run the failed one again later.
- **On Linux, another local program can cut RomP off from D-Bus** (RUSTSEC-2026-0724, in `zbus` 5.x),
  which the keychain, the tray icon and accessibility use, until RomP restarts. Only `zbus` 6.9.0 has
  the fix, and Slint (up to 1.19.1) still requires 5.x. `deny.toml` ignores the advisory meanwhile;
  `cargo deny` fails once the exception is no longer needed.
- **Two H.264 tests fail on computers with a GPU encoder** (see the table above).
- **The emulator's network isn't blocked on Linux or Windows**, only on macOS
  ([details](architecture.md#emulator-sandbox)).
