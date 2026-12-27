# Release notes: project timeline

What changed in RomP Netplay, newest first, since the fork began on 2026-12-20. It covers every
version, including those never published, and work users don't see (scripts, CI, documentation).

- [CHANGELOG.md](../CHANGELOG.md) describes published versions for users, and becomes the text of each
  GitHub release. It also has the history of the original RomP.
- This page is kept up to date with every change; the rules are in
  [GEMINI.md](../GEMINI.md#release-notes-automatic).

| Version | Date | Status |
|---|---|---|
| [Unreleased](#unreleased) | | In progress |
| [netplay.26](#netplay26) | 2026-12-27 | [Published](https://github.com/rhellxt/RomP-Netplay/releases/tag/v0.25.0-netplay.26) |
| [netplay.25](#netplay25) | 2026-12-22 | [Published](https://github.com/rhellxt/RomP-Netplay/releases/tag/v0.25.0-netplay.25) |
| [netplay.24](#netplay24) | 2026-12-22 | Tagged, not published |
| [netplay.23](#netplay23) | 2026-12-22 | Tagged, never published |
| [netplay.20 and 21](#netplay20-and-21) | 2026-12-21 | Not published |
| [netplay.19](#netplay19) | 2026-12-21 | [Published](https://github.com/rhellxt/RomP-Netplay/releases/tag/v0.25.0-netplay.19) |
| [netplay.5 to 14](#netplay5-to-14) | 2026-12-20 | Not published |
| [netplay.2 to 4](#netplay2-to-4) | 2026-12-20 | Not published |

All are based on RomP 0.25.0. Numbers missing here (3, 15 to 18 and 22) have no commit of their own.

## Unreleased

## netplay.26

2026-12-27. Netplay sessions go on through dropouts, with fixes to controls, video, sound and voice.

- **Netplay:** losing RomM no longer ends the game, on the Host, in RomP or in the browser; Guests
  reconnect after a dropout, and a failed first connection is tried again.
- **Netplay:** controls and voice follow RomM's new numbering when a player leaves, and a slow Guest no
  longer holds up the Host.
- **Netplay:** a room that is closing can't end the one opened after it, and leaving waits for RomM to
  confirm.
- **Video:** packets are put in order, and after a loss the Guest waits for a complete picture. Joining
  a paused game shows its last picture. The Guest's decoder no longer keeps a CPU core busy after a
  new connection.
- **Encoding:** a GPU encoder that hangs is replaced by OpenH264, and testing the encoders no longer
  blocks the interface.
- **Audio:** voices are played together, mixed by the Host for browsers, and late sound is dropped. The
  microphone shows as on only if it opened.
- **Connection:** unusable ICE servers are skipped one by one, with a warning for TURN over TCP or TLS;
  missing system certificates are an error instead of a crash.
- **RomM:** missing system certificates no longer end the connection that hears about games sent to
  this device; it logs a warning and tries again.
- **Tests:** whole rooms, with real Hosts and Guests over WebRTC and a stand-in for RomM.
- **Docs:** instructions for AI models take fewer tokens: a shorter `GEMINI.md`, a code map, code
  rules in a file of their own, and a guide that has every session improve the documentation.
- **CI:** `make docs-check` checks the documentation's size, links and index, and the code map.
- **AI models:** in Antigravity, hooks refuse whole reads of long files and unfiltered build output, and
  check the documentation before the agent finishes.
- **CI:** `cargo deny` ignores RUSTSEC-2026-0724 (`zbus`) until Slint accepts a fixed version.

Commits: [`7ebbdb7`](https://github.com/rhellxt/RomP-Netplay/commit/7ebbdb7), [`a730a2c`](https://github.com/rhellxt/RomP-Netplay/commit/a730a2c),
[`30643f3`](https://github.com/rhellxt/RomP-Netplay/commit/30643f3), [`eda3608`](https://github.com/rhellxt/RomP-Netplay/commit/eda3608),
[`7c3105d`](https://github.com/rhellxt/RomP-Netplay/commit/7c3105d), [`11ad849`](https://github.com/rhellxt/RomP-Netplay/commit/11ad849),
[`6174481`](https://github.com/rhellxt/RomP-Netplay/commit/6174481), [`b3eab44`](https://github.com/rhellxt/RomP-Netplay/commit/b3eab44),
[`0a5d42b`](https://github.com/rhellxt/RomP-Netplay/commit/0a5d42b), [`b5d3297`](https://github.com/rhellxt/RomP-Netplay/commit/b5d3297),
[`4a1ecbc`](https://github.com/rhellxt/RomP-Netplay/commit/4a1ecbc), [`e6e6236`](https://github.com/rhellxt/RomP-Netplay/commit/e6e6236),
[`7092476`](https://github.com/rhellxt/RomP-Netplay/commit/7092476), [`86e39b8`](https://github.com/rhellxt/RomP-Netplay/commit/86e39b8).

## netplay.25

2026-12-22. The first version published since netplay.19: it brings everything in netplay.20 to 24.

- **Release:** macOS is no longer part of releases. It isn't published, and the lack of a macOS machine
  had stopped netplay.23 and 24 ([`2ba3d12`](https://github.com/rhellxt/RomP-Netplay/commit/2ba3d12)).
- **Docs:** rule to update the documentation, known problems included, whenever a problem is fixed
  ([`ce732e5`](https://github.com/rhellxt/RomP-Netplay/commit/ce732e5)).
- **Docs:** the shortage of macOS machines in CI, and AppImages that don't open with a double click on
  GNOME ([`554066f`](https://github.com/rhellxt/RomP-Netplay/commit/554066f)).
- **Docs:** this timeline ([`4bbe6c8`](https://github.com/rhellxt/RomP-Netplay/commit/4bbe6c8), [`4a9b89c`](https://github.com/rhellxt/RomP-Netplay/commit/4a9b89c)) and the rule that keeps it up to date
  ([`a6ff2c0`](https://github.com/rhellxt/RomP-Netplay/commit/a6ff2c0)).
- **Release script:** refuses to publish a version that isn't in this timeline
  ([`7fbec18`](https://github.com/rhellxt/RomP-Netplay/commit/7fbec18)).

## netplay.24

2026-12-22. Safe updates, scripts and documentation. The tag exists, but the first release run failed
because GitHub had no macOS machine, so nothing was published.

- **Fixed:** the update check follows this repository and ignores versions without `-netplay.N`. It
  used to follow the original RomP, whose next version would have removed Netplay ([`93b8272`](https://github.com/rhellxt/RomP-Netplay/commit/93b8272)).
- **Fixed:** the interface's translation template, which was failing CI ([`d1ca1eb`](https://github.com/rhellxt/RomP-Netplay/commit/d1ca1eb)).
- **Scripts:** install the environment ([`1fc7854`](https://github.com/rhellxt/RomP-Netplay/commit/1fc7854)), build and package ([`1d6f39c`](https://github.com/rhellxt/RomP-Netplay/commit/1d6f39c)), and create
  releases ([`0eed238`](https://github.com/rhellxt/RomP-Netplay/commit/0eed238), [`ee1d739`](https://github.com/rhellxt/RomP-Netplay/commit/ee1d739)).
- **Docs:** guides in `docs/` ([`4457b87`](https://github.com/rhellxt/RomP-Netplay/commit/4457b87)), instructions for AI models ([`6839e85`](https://github.com/rhellxt/RomP-Netplay/commit/6839e85)) and a new
  README ([`70f40e3`](https://github.com/rhellxt/RomP-Netplay/commit/70f40e3)).
- **Docs:** scripts and documentation moved from Portuguese to English ([`b1801ce`](https://github.com/rhellxt/RomP-Netplay/commit/b1801ce), [`b66af39`](https://github.com/rhellxt/RomP-Netplay/commit/b66af39), [`5144f7b`](https://github.com/rhellxt/RomP-Netplay/commit/5144f7b)).
- **Version:** prepared in [`b642a27`](https://github.com/rhellxt/RomP-Netplay/commit/b642a27).

## netplay.23

2026-12-22. Voice chat. The tag exists, but GitHub had no macOS machine for the build, so nothing was
published; its changes reach users in the next published version.

- **Added:** voice chat between RomP and browsers, showing who is speaking; P1 to P4 tags in the chat;
  a screen for when the Host ends the stream ([`fe5394b`](https://github.com/rhellxt/RomP-Netplay/commit/fe5394b)).
- **Changed:** opening the menu no longer pauses the game ([`fe5394b`](https://github.com/rhellxt/RomP-Netplay/commit/fe5394b)).

## netplay.20 and 21

2026-12-21.

- **netplay.21:** the screen stays awake during play on Linux and Windows; Guests start at 20% volume;
  the Host's game goes on while the menu is open ([`575fa03`](https://github.com/rhellxt/RomP-Netplay/commit/575fa03)).
- **netplay.20:** one-click FFmpeg download on Windows, for GPU encoding ([`023c2fb`](https://github.com/rhellxt/RomP-Netplay/commit/023c2fb)).

## netplay.19

2026-12-21. The first public prototype.

- **Added:** H.264 encoding on the GPU, with the CPU as fallback; the encoder in use appears for Host
  and Guests ([`25a8267`](https://github.com/rhellxt/RomP-Netplay/commit/25a8267)).
- **Added:** a lobby and a player for browsers, plus `/api/netplay/rooms`, in the RomM patch
  ([`0232012`](https://github.com/rhellxt/RomP-Netplay/commit/0232012)), adjusted for stock RomM 5.5.x ([`fa89285`](https://github.com/rhellxt/RomP-Netplay/commit/fa89285)) and with text in English ([`45ec949`](https://github.com/rhellxt/RomP-Netplay/commit/45ec949)).
- **Release:** preparation of the first public version ([`97ad04b`](https://github.com/rhellxt/RomP-Netplay/commit/97ad04b)).

## netplay.5 to 14

2026-12-20. Lobby, chat and quality.

- **netplay.14:** Netplay highlighted in the pause menu, with the chat beside it; **Host & Play**
  ([`49811d8`](https://github.com/rhellxt/RomP-Netplay/commit/49811d8)).
- **netplay.13:** chat messages over the game move to the top left ([`9606787`](https://github.com/rhellxt/RomP-Netplay/commit/9606787)); translation templates
  updated ([`6c46dac`](https://github.com/rhellxt/RomP-Netplay/commit/6c46dac)).
- **netplay.12:** chat messages appear over the game and fade by themselves ([`e744a26`](https://github.com/rhellxt/RomP-Netplay/commit/e744a26)).
- **netplay.11:** separate volume for Guests ([`b7f9cc3`](https://github.com/rhellxt/RomP-Netplay/commit/b7f9cc3)).
- **netplay.10:** the Host's name comes from the RomM user; Nightly builds only run by hand
  ([`4d8954b`](https://github.com/rhellxt/RomP-Netplay/commit/4d8954b)).
- **netplay.9:** the Guest's name comes from the RomM user; quality can change during play
  ([`696fb63`](https://github.com/rhellxt/RomP-Netplay/commit/696fb63)).
- **netplay.8:** Netplay lobby, quality presets, room chat and Guest statistics ([`17e5536`](https://github.com/rhellxt/RomP-Netplay/commit/17e5536)).
- **netplay.7:** Netplay uses the token paired with RomM, with a patch for the server; rooms need a name;
  Guests show up in RomM's activity ([`22845c0`](https://github.com/rhellxt/RomP-Netplay/commit/22845c0)).
- **netplay.6:** the gamepad no longer moves the menus of an unfocused window ([`9f2bbfe`](https://github.com/rhellxt/RomP-Netplay/commit/9f2bbfe)).
- **netplay.5:** the CRT Mattias look ([`ae780d9`](https://github.com/rhellxt/RomP-Netplay/commit/ae780d9)).

## netplay.2 to 4

2026-12-20. The fork begins, from RomP 0.25.0.

- **netplay.4:** Guest mode and the Windows build ([`cb4e0d4`](https://github.com/rhellxt/RomP-Netplay/commit/cb4e0d4)); Guest sound through SDL3, which fixed
  the build on Windows ([`db12903`](https://github.com/rhellxt/RomP-Netplay/commit/db12903)).
- **netplay.2:** first WebRTC Host prototype, new name and icons ([`38c47d6`](https://github.com/rhellxt/RomP-Netplay/commit/38c47d6)); the fork's README
  ([`c54db27`](https://github.com/rhellxt/RomP-Netplay/commit/c54db27)).
