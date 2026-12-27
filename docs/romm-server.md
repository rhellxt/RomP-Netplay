# RomM server

Netplay needs RomM 5.5 or newer, reachable by every player. Stock RomM 5.5.x only accepts the
browser's cookie on `/netplay/socket.io`, while RomP uses a Client Token (`rmm_...`). There are two
ways around that.

## Option 1: romm-arena

[`romm-arena`](https://github.com/rhellxt/romm-arena) is a RomM fork with native token support, a
global lobby, a browser player and TURN.

## Option 2: patch RomM 5.5.x

Replace `romm` with your container's name:

```bash
docker exec -i romm python3 - < scripts/patch_romm_netplay_token.py
docker restart romm
```

The patch adds:

- Client Token authentication to Netplay's Socket.IO;
- `GET /api/netplay/rooms`, with every open room;
- a **Netplay** button in RomM's menu, with a lobby and a browser player that needs no ROM download.

| Option | Effect |
|---|---|
| `--token-only` | Authentication only, no web lobby |
| `--revert` | Restores the original files |
| `--target`, `--api-target`, `--web-root` | Paths, if your installation differs |

To revert:

```bash
docker exec -i romm python3 - --revert < scripts/patch_romm_netplay_token.py
docker restart romm
```

The patch can be applied again without side effects. Run it again after updating RomM, recreating
the container or updating RomP Netplay.

## Network

- Reverse proxy: `/netplay/socket.io/` has to accept WebSocket. In nginx:

  ```nginx
  proxy_http_version 1.1;
  proxy_set_header Upgrade $http_upgrade;
  proxy_set_header Connection "upgrade";
  ```

- Use HTTPS. Outside `localhost`, browsers only allow the microphone on a secure page.
- RomP reads STUN/TURN servers from `EJS_NETPLAY_ICE_SERVERS` in `GET /api/config`. Without it, RomP
  uses Google's STUN, which isn't enough when both sides are behind symmetric NAT or CGNAT; in that
  case set up a TURN server in RomM.
- RomP uses TURN over UDP only. `turns:` addresses and `?transport=tcp` work in browsers, but not in
  RomP: list a UDP address too.
