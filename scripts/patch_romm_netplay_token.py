#!/usr/bin/env python3
"""Patch stock RomM 5.5.x `/backend/endpoints/sockets/netplay.py` so `/netplay/socket.io`
accepts RomM Client Tokens (`rmm_...`) and OAuth Bearer tokens in addition to browser
session cookies.

This allows native clients like RomP Netplay to open and join Netplay rooms using their
existing paired Client Token without asking for the user's RomM username/password.

It also adds (all in English; safe to re-run, idempotent):
  * `GET /api/netplay/rooms` listing every open Netplay room.
  * A "Netplay" button in RomM's top menu with a live lobby of open rooms.
  * A zero-ROM-download browser player: stats HUD, controller mapping, `P1-P4` chat,
    voice chat (mic selector, volume, noise gate, speaking overlay) and a clear
    "Host ended the stream" screen.

Re-run it after upgrading RomM or RomP Netplay to get the latest web lobby.

Usage inside a running RomM Docker container:
    docker exec -i <romm_container> python3 - < scripts/patch_romm_netplay_token.py
    docker restart <romm_container>

To revert:
    docker exec -i <romm_container> python3 - --revert < scripts/patch_romm_netplay_token.py
    docker restart <romm_container>
"""

from __future__ import annotations

import argparse
import gzip
import py_compile
import shutil
import sys
from pathlib import Path

DEFAULT_TARGET = Path("/backend/endpoints/sockets/netplay.py")
MARKER = 'AUTH_SCOPES_SESSION_KEY = "netplay_auth_scopes"'

OLD_IMPORTS = """from handler.auth.constants import Scope
from handler.auth.permissions import resolve_permissions
from handler.database import db_rom_handler, db_user_handler"""

NEW_IMPORTS = """from fastapi import HTTPException
from handler.auth.base_handler import oauth_handler
from handler.auth.constants import CLIENT_TOKEN_PREFIX, Scope
from handler.auth.hybrid_auth import resolve_client_token
from handler.auth.permissions import resolve_permissions
from handler.database import (
    db_client_token_handler,
    db_device_handler,
    db_rom_handler,
    db_user_handler,
)
from handler.database.client_tokens_handler import LAST_USED_DEBOUNCE
from utils.datetime import older_than"""

OLD_SESSION_KEY = 'AUTH_USER_SESSION_KEY = "netplay_auth_user_id"'
NEW_SESSION_KEY = (
    'AUTH_USER_SESSION_KEY = "netplay_auth_user_id"\n'
    'AUTH_SCOPES_SESSION_KEY = "netplay_auth_scopes"'
)

OLD_PLAYABLE_CHECK = """    user = await _authenticated_user(sid)
    if user is None or Scope.ROMS_READ not in user.oauth_scopes:
        return None"""

NEW_PLAYABLE_CHECK = """    user = await _authenticated_user(sid)
    if user is None:
        return None
    session_scopes = (await netplay_socket_handler.get_session(sid)).get(
        AUTH_SCOPES_SESSION_KEY
    )
    effective_scopes = (
        session_scopes if session_scopes is not None else user.oauth_scopes
    )
    if Scope.ROMS_READ not in effective_scopes:
        return None"""

OLD_CONNECT = """@netplay_socket_handler.on("connect")
async def connect(sid: str, environ: dict[str, Any], auth: Any = None) -> None:
    \"\"\"Accept every socket, since guests join by password, storing the session's user.\"\"\"
    try:
        user = await netplay_socket_handler.authenticate(sid, environ)
        if user is not None:
            await _save_session(sid, {AUTH_USER_SESSION_KEY: user.id})
    except Exception:  # noqa: BLE001 - never let auth resolution refuse a socket
        log.exception("Failed to resolve user on netplay connect")"""

NEW_CONNECT = """def _extract_bearer_token(environ: dict[str, Any], auth: Any) -> str | None:
    if isinstance(auth, dict):
        raw = auth.get("token")
        if isinstance(raw, str) and raw.strip():
            token = raw.strip()
            if token.lower().startswith("bearer "):
                token = token[7:].strip()
            if token:
                return token

    header_value: str | None = None
    http_auth = environ.get("HTTP_AUTHORIZATION")
    if isinstance(http_auth, str) and http_auth.strip():
        header_value = http_auth.strip()
    else:
        asgi_scope = environ.get("asgi.scope")
        if isinstance(asgi_scope, dict):
            for key, val in asgi_scope.get("headers") or ():
                if isinstance(key, bytes) and key.lower() == b"authorization":
                    header_value = val.decode("latin-1", errors="ignore").strip()
                    break

    if not header_value:
        return None
    parts = header_value.split(None, 1)
    if len(parts) == 2 and parts[0].lower() == "bearer" and parts[1].strip():
        return parts[1].strip()
    return None


async def _authenticate_netplay_bearer(
    environ: dict[str, Any], auth: Any = None
) -> tuple[User, list[str]] | None:
    token = _extract_bearer_token(environ, auth)
    if not token:
        return None

    if token.startswith(CLIENT_TOKEN_PREFIX):
        identity = resolve_client_token(token)
        if identity is None:
            return None
        client_token, user, effective_scopes = identity
        if older_than(client_token.last_used_at, LAST_USED_DEBOUNCE):
            db_client_token_handler.update_last_used(client_token.id)
            if client_token.device_id:
                db_device_handler.update_last_seen_debounced(client_token.device_id)
        user.set_last_active()
        return user, list(effective_scopes)

    try:
        user, claims = await oauth_handler.get_current_active_user_from_bearer_token(
            token
        )
    except HTTPException:
        return None

    if user is None or claims is None or claims.get("type") != "access":
        return None

    token_scopes = set(str(claims.get("scopes", "")).split())
    overlapping = list(token_scopes & set(user.oauth_scopes))
    user.set_last_active()
    return user, overlapping


@netplay_socket_handler.on("connect")
async def connect(sid: str, environ: dict[str, Any], auth: Any = None) -> None:
    \"\"\"Accept every socket, since guests join by password, storing the session's user.\"\"\"
    try:
        user = await netplay_socket_handler.authenticate(sid, environ)
        if user is not None:
            await _save_session(sid, {AUTH_USER_SESSION_KEY: user.id})
        else:
            bearer = await _authenticate_netplay_bearer(environ, auth)
            if bearer is not None:
                bearer_user, bearer_scopes = bearer
                await _save_session(
                    sid,
                    {
                        AUTH_USER_SESSION_KEY: bearer_user.id,
                        AUTH_SCOPES_SESSION_KEY: bearer_scopes,
                    },
                )
    except Exception:  # noqa: BLE001 - never let auth resolution refuse a socket
        log.exception("Failed to resolve user on netplay connect")"""



DEFAULT_NETPLAY_API = Path("/backend/endpoints/netplay.py")
DEFAULT_WEB_ROOT = Path("/var/www/html")
ROOMS_API_MARKER = "async def get_all_open_rooms("
INDEX_SCRIPT_TAG = '<script src="/assets/romp-netplay-lobby.js?v=7" defer></script>'

ROOMS_ENDPOINT_SNIPPET = """

@protected_route(
    router.get,
    "/rooms",
    [Scope.ROMS_READ],
)
async def get_all_open_rooms(request: Request) -> dict:
    # List all open Netplay rooms across all games for the global Netplay Lobby.
    if not can_access(get_permissions(request), PermEntity.EMULATION, PermAction.READ):
        return {"rooms": []}

    netplay_rooms = await netplay_handler.get_all()
    out = []
    for session_id, room in netplay_rooms.items():
        if len(room["players"]) >= room["max_players"]:
            continue
        try:
            gid = int(room["game_id"])
        except (TypeError, ValueError):
            continue
        rom = db_rom_handler.get_rom(gid)
        rom_name = (
            getattr(rom, "name", None)
            or getattr(rom, "fs_name_no_ext", None)
            or f"Game #{gid}"
        )
        platform_name = (
            getattr(rom, "platform_display_name", None)
            or getattr(rom, "platform_name", None)
            or ""
        )
        out.append(
            {
                "session_id": str(session_id),
                "game_id": gid,
                "rom_name": str(rom_name),
                "platform_name": str(platform_name),
                "room_name": str(room.get("room_name") or "Netplay"),
                "host_name": _get_owner_player_name(room),
                "current": len(room["players"]),
                "max": int(room.get("max_players") or DEFAULT_MAX_PLAYERS),
                "has_password": bool(room.get("password")),
            }
        )
    return {"rooms": out}
"""

NETPLAY_LOBBY_JS = r"""(() => {
  if (window.__c015NetplayLobbyInit) return;
  window.__c015NetplayLobbyInit = true;

  const ROOMS_API = '/api/netplay/rooms';
  const NAV_BTN_CLS = 'c015-netplay-nav-btn';
  const MODAL_ID = 'c015-netplay-lobby-modal';
  const PLAYER_ID = 'c015-netplay-player-overlay';

  let cachedRooms = [];
  let cachedUser = null;
  let activeSession = null;

  function isLoginPage() {
    return /^\/(login|register|reset-password|forgot-password)(\/|$)/.test(location.pathname);
  }

  function uuidv4() {
    if (crypto && crypto.randomUUID) return crypto.randomUUID();
    return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (c) => {
      const r = (Math.random() * 16) | 0;
      return (c === 'x' ? r : (r & 0x3) | 0x8).toString(16);
    });
  }

  async function getRommUser() {
    if (cachedUser) return cachedUser;
    try {
      const r = await fetch('/api/users/me', { credentials: 'include', cache: 'no-store' });
      if (r.ok) {
        const u = await r.json();
        if (u && u.username) {
          cachedUser = u.username;
          return cachedUser;
        }
      }
    } catch (e) {}
    return 'Player';
  }

  async function fetchIceServers() {
    const fallback = [
      { urls: ['stun:stun.l.google.com:19302', 'stun:stun1.l.google.com:19302'] }
    ];
    try {
      const r = await fetch('/api/config', { credentials: 'include', cache: 'no-store' });
      if (r.ok) {
        const cfg = await r.json();
        if (Array.isArray(cfg.EJS_NETPLAY_ICE_SERVERS) && cfg.EJS_NETPLAY_ICE_SERVERS.length) {
          return cfg.EJS_NETPLAY_ICE_SERVERS;
        }
      }
    } catch (e) {}
    return fallback;
  }

  function ensureStyles() {
    if (document.getElementById('c015-netplay-lobby-css')) return;
    const st = document.createElement('style');
    st.id = 'c015-netplay-lobby-css';
    st.textContent = `
      .${NAV_BTN_CLS} {
        display: inline-flex; align-items: center; gap: 6px;
        padding: 6px 12px; border-radius: 999px; border: 1px solid transparent;
        background: transparent; color: rgba(244,246,255,.88); cursor: pointer;
        font: 500 13px/1 Inter, system-ui, sans-serif; transition: all .18s ease;
      }
      .${NAV_BTN_CLS}:hover { background: rgba(0,255,255,.12); color: #e6ffff; border-color: rgba(0,255,255,.35); }
      .${NAV_BTN_CLS} svg { width: 18px; height: 18px; flex-shrink: 0; display: block; }
      /* Mobile bottom bar: icon-only clean layout so all 7 icons fit comfortably */
      html body .romm-stats-nav-group.c015-mobile-bottom-group .${NAV_BTN_CLS} {
        justify-content: center !important; padding: 0 !important;
      }
      html body .romm-stats-nav-group.c015-mobile-bottom-group .${NAV_BTN_CLS} span { display: none !important; }
      html body .romm-stats-nav-group.c015-mobile-bottom-group .${NAV_BTN_CLS} svg { width: 22px !important; height: 22px !important; }
      html body .romm-stats-nav-group.c015-mobile-bottom-group a,
      html body .romm-stats-nav-group.c015-mobile-bottom-group button,
      html body .romm-stats-nav-group.c015-mobile-bottom-group .v-btn__content {
        font-size: 0 !important;
        line-height: 0 !important;
        letter-spacing: 0 !important;
        gap: 0 !important;
        flex-direction: row !important;
        justify-content: center !important;
        align-items: center !important;
      }
      html body .romm-stats-nav-group.c015-mobile-bottom-group .c015-np-hidden-lbl {
        display: none !important;
      }
      html body .romm-stats-nav-group.c015-mobile-bottom-group .v-icon,
      html body .romm-stats-nav-group.c015-mobile-bottom-group .mdi,
      html body .romm-stats-nav-group.c015-mobile-bottom-group svg {
        font-size: 22px !important; width: 22px !important; height: 22px !important;
        line-height: 22px !important; margin: 0 !important;
      }
      html body .r-bottom-nav__group .r-bottom-nav__label,
      html body .r-bottom-nav__group .${NAV_BTN_CLS} span { display: none !important; }
      html body .r-bottom-nav__group .${NAV_BTN_CLS} { justify-content: center !important; padding: 0 10px !important; }
      html body .r-bottom-nav__group .${NAV_BTN_CLS} svg { width: 24px !important; height: 24px !important; }
      #${MODAL_ID}, #${PLAYER_ID} {
        position: fixed; inset: 0; z-index: 99990; display: none;
        align-items: center; justify-content: center;
        background: rgba(6, 7, 14, 0.78); backdrop-filter: blur(12px);
        font-family: Inter, system-ui, -apple-system, sans-serif; color: #eef2ff;
      }
      #${MODAL_ID}.open, #${PLAYER_ID}.open { display: flex; }
      #${MODAL_ID} .np-card {
        width: min(94vw, 620px); max-height: 84vh; display: flex; flex-direction: column;
        background: #131622; border: 1px solid rgba(0, 255, 255, 0.25);
        border-radius: 16px; box-shadow: 0 24px 64px rgba(0,0,0,.6); overflow: hidden;
      }
      #${MODAL_ID} .np-head {
        display: flex; align-items: center; justify-content: space-between; gap: 10px;
        padding: 16px 20px; border-bottom: 1px solid rgba(255,255,255,.08);
      }
      #${MODAL_ID} .np-head h3 { margin: 0; font-size: 17px; font-weight: 700; display: flex; align-items: center; gap: 8px; }
      #${MODAL_ID} .np-body { padding: 16px 20px; overflow-y: auto; display: flex; flex-direction: column; gap: 10px; }
      #${MODAL_ID} .np-room {
        display: flex; align-items: center; justify-content: space-between; gap: 12px;
        padding: 12px 14px; border-radius: 12px; background: rgba(255,255,255,.04);
        border: 1px solid rgba(255,255,255,.08);
      }
      #${MODAL_ID} .np-room-title { font-weight: 700; font-size: 14px; color: #fff; }
      #${MODAL_ID} .np-room-sub { font-size: 12px; color: #9aa4bf; margin-top: 3px; }
      #${MODAL_ID} .np-actions { display: flex; gap: 8px; flex-shrink: 0; }
      .c015-np-btn {
        padding: 8px 14px; border-radius: 9px; border: 1px solid rgba(255,255,255,.16);
        background: rgba(255,255,255,.07); color: #eef2ff; cursor: pointer;
        font-size: 13px; font-weight: 600; transition: all .15s ease;
      }
      .c015-np-btn:hover { background: rgba(255,255,255,.14); }
      .c015-np-btn.primary {
        background: linear-gradient(135deg, #00d4ff, #6c5ce7); border-color: transparent; color: #fff;
      }
      .c015-np-btn.primary:hover { filter: brightness(1.1); }
      .c015-np-btn.danger { background: rgba(239, 68, 68, 0.22); border-color: rgba(239,68,68,.5); color: #fecaca; }
      #${MODAL_ID} .np-empty { text-align: center; padding: 32px 12px; color: #94a3b8; font-size: 14px; }
      #${MODAL_ID} .np-pw-box {
        display: none; flex-direction: column; gap: 10px; padding: 14px 20px;
        border-top: 1px solid rgba(255,255,255,.1); background: rgba(0,0,0,.32);
      }
      #${MODAL_ID} .np-pw-box.open { display: flex; }
      #${MODAL_ID} .np-pw-row { display: flex; gap: 8px; align-items: center; }
      #${MODAL_ID} .np-pw-row input {
        flex: 1; padding: 8px 11px; border-radius: 8px; border: 1px solid rgba(0,255,255,.35);
        background: #0b0d15; color: #fff; font-size: 13px;
      }
      /* Instant WebRTC Guest Player */
      #${PLAYER_ID} { flex-direction: column; background: #000; z-index: 100000; }
      #${PLAYER_ID} .npp-bar {
        width: 100%; display: flex; align-items: center; justify-content: space-between; gap: 10px;
        padding: 10px 16px; background: #0f121c; border-bottom: 1px solid rgba(255,255,255,.1);
        flex-wrap: wrap;
      }
      #${PLAYER_ID} .npp-title { font-weight: 700; font-size: 14px; }
      #${PLAYER_ID} .npp-status { font-size: 12px; color: #9aa4bf; margin-left: 8px; }
      #${PLAYER_ID} .npp-controls { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
      #${PLAYER_ID} .npp-stage {
        position: relative; flex: 1; width: 100%; display: flex; align-items: center;
        justify-content: center; background: #000; overflow: hidden;
      }
      #${PLAYER_ID} video {
        width: 100%; height: 100%; object-fit: contain; background: #000;
      }
      #${PLAYER_ID} .npp-wait {
        position: absolute; inset: 0; display: flex; flex-direction: column;
        align-items: center; justify-content: center; gap: 8px;
        background: rgba(10,12,20,.92); color: #e2e8f0; text-align: center; padding: 20px;
      }
      #${PLAYER_ID} .npp-hud-stack {
        position: absolute; left: 14px; top: 14px; max-width: min(360px, 72vw);
        display: flex; flex-direction: column; align-items: flex-start; gap: 8px;
        pointer-events: none; z-index: 6;
      }
      #${PLAYER_ID} .npp-stats {
        display: none;
        padding: 8px 12px; border-radius: 10px;
        background: rgba(8, 10, 18, 0.82); border: 1px solid rgba(0, 255, 255, 0.28);
        color: #e2e8f0; font: 600 12px/1.5 ui-monospace, SFMono-Regular, Menlo, monospace;
        backdrop-filter: blur(6px);
      }
      #${PLAYER_ID} .npp-stats.open { display: block; }
      #${PLAYER_ID} .npp-speakers {
        display: flex;
        flex-direction: column;
        align-items: flex-start;
        gap: 5px;
      }
      #${PLAYER_ID} .npp-speaker-pill {
        display: inline-flex;
        align-items: center;
        gap: 6px;
        background: rgba(12, 18, 32, 0.85);
        border: 1px solid rgba(34, 197, 94, 0.55);
        border-radius: 14px;
        padding: 4px 10px;
        font-size: 12px;
        font-weight: 600;
        color: #f1f5f9;
        backdrop-filter: blur(6px);
      }
      #${PLAYER_ID} .npp-speaker-dot {
        width: 8px;
        height: 8px;
        border-radius: 50%;
        background: #22c55e;
        flex-shrink: 0;
      }
      #${PLAYER_ID} .npp-voice-pop {
        position: absolute;
        top: 10px;
        right: 12px;
        z-index: 9;
        width: 270px;
        background: rgba(15, 23, 42, 0.96);
        border: 1px solid rgba(148, 163, 184, 0.25);
        border-radius: 10px;
        padding: 12px;
        display: none;
        flex-direction: column;
        gap: 8px;
        font-size: 12px;
        color: #e2e8f0;
        box-shadow: 0 12px 32px rgba(0, 0, 0, 0.5);
      }
      #${PLAYER_ID} .npp-voice-pop.open { display: flex; }
      #${PLAYER_ID} .npp-voice-pop label {
        display: flex;
        flex-direction: column;
        gap: 4px;
        color: #cbd5e1;
      }
      #${PLAYER_ID} .npp-voice-pop select {
        background: #0f172a;
        color: #f8fafc;
        border: 1px solid rgba(148, 163, 184, 0.3);
        border-radius: 6px;
        padding: 5px 8px;
        font-size: 12px;
      }
      #${PLAYER_ID} .npp-toasts {
        width: 100%; display: flex; flex-direction: column; gap: 6px;
      }
      #${PLAYER_ID} .npp-toast {
        padding: 7px 11px; border-radius: 9px;
        background: rgba(12, 15, 24, 0.84); border: 1px solid rgba(255, 255, 255, 0.14);
        color: #f1f5f9; font-size: 13px; line-height: 1.35;
        box-shadow: 0 6px 20px rgba(0,0,0,.45);
        transition: opacity .35s ease, transform .35s ease;
      }
      #${PLAYER_ID} .npp-toast.fade { opacity: 0; transform: translateY(4px); }
      #${PLAYER_ID} .npp-chat {
        position: absolute; right: 14px; bottom: 14px; width: 300px; max-height: 280px;
        display: none; flex-direction: column; background: rgba(15,18,28,.92);
        border: 1px solid rgba(255,255,255,.15); border-radius: 12px; overflow: hidden;
      }
      #${PLAYER_ID} .npp-chat.open { display: flex; }
      #${PLAYER_ID} .npp-chat-log {
        flex: 1; padding: 10px; overflow-y: auto; font-size: 12px; display: flex; flex-direction: column; gap: 4px;
      }
      #${PLAYER_ID} .npp-chat-form {
        display: flex; gap: 6px; padding: 8px; border-top: 1px solid rgba(255,255,255,.1);
      }
      #${PLAYER_ID} .npp-chat-form input {
        flex: 1; padding: 6px 8px; border-radius: 6px; border: 1px solid rgba(255,255,255,.15);
        background: #0a0c14; color: #fff; font-size: 12px;
      }
      #${PLAYER_ID} .npp-ctrl-modal {
        position: absolute; inset: 0; display: none; align-items: center; justify-content: center;
        background: rgba(6, 8, 16, 0.82); backdrop-filter: blur(8px); z-index: 20;
      }
      #${PLAYER_ID} .npp-ctrl-modal.open { display: flex; }
      #${PLAYER_ID} .npp-ctrl-card {
        width: min(94vw, 560px); max-height: 82vh; display: flex; flex-direction: column;
        background: #131622; border: 1px solid rgba(0, 255, 255, 0.28);
        border-radius: 14px; overflow: hidden; box-shadow: 0 20px 56px rgba(0,0,0,.65);
      }
      #${PLAYER_ID} .npp-ctrl-head {
        display: flex; align-items: center; justify-content: space-between; gap: 8px;
        padding: 14px 18px; border-bottom: 1px solid rgba(255,255,255,.08);
      }
      #${PLAYER_ID} .npp-ctrl-body {
        padding: 12px 18px; overflow-y: auto; display: flex; flex-direction: column; gap: 6px;
      }
      #${PLAYER_ID} .npp-ctrl-row {
        display: grid; grid-template-columns: 110px 1fr 1fr; gap: 8px; align-items: center;
        padding: 6px 8px; border-radius: 8px; background: rgba(255,255,255,.03);
      }
      #${PLAYER_ID} .npp-bind-btn {
        padding: 6px 10px; border-radius: 7px; border: 1px solid rgba(255,255,255,.16);
        background: #0b0e18; color: #e2e8f0; cursor: pointer; font-size: 12px; font-weight: 600;
        text-align: center;
      }
      #${PLAYER_ID} .npp-bind-btn.listening {
        border-color: #00e5ff; background: rgba(0, 229, 255, 0.16); color: #e0faff;
      }
      /* Mobile virtual touch gamepad */
      #${PLAYER_ID} .npp-touch {
        position: absolute; inset: 0; display: none; pointer-events: none; z-index: 8;
        user-select: none; -webkit-user-select: none; touch-action: none;
      }
      #${PLAYER_ID} .npp-touch.open { display: block; }
      #${PLAYER_ID} .npp-tbtn {
        pointer-events: auto; touch-action: none;
        display: flex; align-items: center; justify-content: center;
        background: rgba(15, 20, 34, 0.56); border: 1.5px solid rgba(255, 255, 255, 0.28);
        color: #f1f5f9; font-weight: 700; font-size: 13px; border-radius: 50%;
        backdrop-filter: blur(4px); -webkit-tap-highlight-color: transparent;
      }
      #${PLAYER_ID} .npp-tbtn.active {
        background: rgba(0, 229, 255, 0.45); border-color: #67e8f9; transform: scale(0.94);
      }
      #${PLAYER_ID} .npp-dpad {
        position: absolute; left: 16px; bottom: 26px; width: 144px; height: 144px;
      }
      #${PLAYER_ID} .npp-dpad .npp-tbtn { position: absolute; width: 48px; height: 48px; border-radius: 12px; }
      #${PLAYER_ID} .npp-abxy {
        position: absolute; right: 16px; bottom: 26px; width: 144px; height: 144px;
      }
      #${PLAYER_ID} .npp-abxy .npp-tbtn { position: absolute; width: 48px; height: 48px; }
      #${PLAYER_ID} .npp-shoulders {
        position: absolute; left: 16px; right: 16px; top: 14px;
        display: flex; justify-content: space-between; pointer-events: none;
      }
      #${PLAYER_ID} .npp-shoulders .npp-tbtn { width: 68px; height: 34px; border-radius: 10px; font-size: 12px; }
      #${PLAYER_ID} .npp-mid {
        position: absolute; left: 50%; bottom: 16px; transform: translateX(-50%);
        display: flex; gap: 14px; pointer-events: none;
      }
      #${PLAYER_ID} .npp-mid .npp-tbtn { width: 64px; height: 28px; border-radius: 999px; font-size: 11px; }
      @media (max-width: 640px) {
        #${PLAYER_ID} .npp-bar { padding: 8px 10px; gap: 6px; }
        #${PLAYER_ID} .npp-title { font-size: 13px; }
        #${PLAYER_ID} .c015-np-btn { padding: 6px 10px; font-size: 12px; }
      }
    `;
    document.head.appendChild(st);
  }

  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({
      '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
    }[c]));
  }

  const NETPLAY_ICON_SVG = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <path d="M6.5 11.5h11a3.2 3.2 0 0 1 3.1 2.4l.9 3.6a2.3 2.3 0 0 1-2.2 2.9c-.8 0-1.5-.4-2-1l-1.4-1.7a1.5 1.5 0 0 0-1.2-.6H9.3a1.5 1.5 0 0 0-1.2.6l-1.4 1.7c-.5.6-1.2 1-2 1a2.3 2.3 0 0 1-2.2-2.9l.9-3.6a3.2 3.2 0 0 1 3.1-2.4z"/>
    <path d="M7.5 14v3M6 15.5h3"/>
    <circle cx="15.5" cy="14.7" r="0.6" fill="currentColor"/>
    <circle cx="17.2" cy="16.3" r="0.6" fill="currentColor"/>
    <path d="M9.6 8.3a3.6 3.6 0 0 1 4.8 0" stroke="#84cc16"/>
    <path d="M7.4 6.1a6.6 6.6 0 0 1 9.2 0" stroke="#84cc16"/>
    <path d="M5.2 3.9a9.6 9.6 0 0 1 13.6 0" stroke="#84cc16"/>
  </svg>`;

  function ensureModal() {
    let modal = document.getElementById(MODAL_ID);
    if (modal) return modal;
    modal = document.createElement('div');
    modal.id = MODAL_ID;
    modal.innerHTML = `
      <div class="np-card">
        <div class="np-head">
          <h3><span style="display:inline-flex;width:22px;height:22px;">${NETPLAY_ICON_SVG}</span> Open Netplay Rooms</h3>
          <div style="display:flex;gap:8px;">
            <button class="c015-np-btn" id="c015-np-refresh">Refresh</button>
            <button class="c015-np-btn" id="c015-np-close">Close</button>
          </div>
        </div>
        <div class="np-body" id="c015-np-list">
          <div class="np-empty">Loading open rooms…</div>
        </div>
        <form class="np-pw-box" id="c015-np-pw-box">
          <div style="font-size:13px;color:#e2e8f0;font-weight:600;" id="c015-np-pw-label">🔒 Enter room password</div>
          <div class="np-pw-row">
            <input type="password" id="c015-np-pass" placeholder="Room password" autocomplete="off">
            <button type="button" class="c015-np-btn" id="c015-np-pw-cancel">Cancel</button>
            <button type="submit" class="c015-np-btn primary">Join</button>
          </div>
        </form>
      </div>
    `;
    modal.addEventListener('click', (e) => {
      if (e.target === modal) {
        modal.querySelector('#c015-np-pw-box').classList.remove('open');
        modal.classList.remove('open');
      }
    });
    modal.querySelector('#c015-np-close').onclick = () => {
      modal.querySelector('#c015-np-pw-box').classList.remove('open');
      modal.classList.remove('open');
    };
    modal.querySelector('#c015-np-refresh').onclick = () => refreshRooms(true);
    modal.querySelector('#c015-np-pw-cancel').onclick = () => {
      modal.querySelector('#c015-np-pw-box').classList.remove('open');
      modal.__pendingRoom = null;
    };
    modal.querySelector('#c015-np-pw-box').onsubmit = (e) => {
      e.preventDefault();
      const room = modal.__pendingRoom;
      if (!room) return;
      const passEl = modal.querySelector('#c015-np-pass');
      const password = passEl ? passEl.value : '';
      if (!password) { passEl?.focus(); return; }
      modal.querySelector('#c015-np-pw-box').classList.remove('open');
      modal.classList.remove('open');
      modal.__pendingRoom = null;
      if (passEl) passEl.value = '';
      startWebRtcGuest(room, password);
    };
    document.body.appendChild(modal);
    return modal;
  }

  function renderRooms() {
    const list = document.getElementById('c015-np-list');
    if (!list) return;
    if (!cachedRooms.length) {
      list.innerHTML = `<div class="np-empty">No open Netplay rooms right now.<br><span style="font-size:12px;opacity:.75;">Abra uma sala pelo RomP Netplay ou EmulatorJS e clique em Refresh.</span></div>`;
      return;
    }
    list.innerHTML = cachedRooms.map((r, idx) => `
      <div class="np-room">
        <div style="min-width:0;">
          <div class="np-room-title">${r.has_password ? '🔒 ' : ''}${esc(r.rom_name)} · ${esc(r.room_name)}</div>
          <div class="np-room-sub">Host: ${esc(r.host_name)} · ${r.current}/${r.max} players${r.platform_name ? ' · ' + esc(r.platform_name) : ''}</div>
        </div>
        <div class="np-actions">
          <button class="c015-np-btn primary" data-np-join="${idx}">${r.has_password ? '🔒 Join' : 'Join'}</button>
        </div>
      </div>
    `).join('');
    list.querySelectorAll('[data-np-join]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const room = cachedRooms[Number(btn.getAttribute('data-np-join'))];
        if (!room) return;
        const modal = document.getElementById(MODAL_ID);
        if (room.has_password) {
          modal.__pendingRoom = room;
          const pwBox = modal.querySelector('#c015-np-pw-box');
          const pwLabel = modal.querySelector('#c015-np-pw-label');
          const passEl = modal.querySelector('#c015-np-pass');
          if (pwLabel) pwLabel.textContent = `🔒 Room password "${room.room_name}"`;
          if (passEl) passEl.value = '';
          pwBox.classList.add('open');
          setTimeout(() => passEl?.focus(), 30);
          return;
        }
        modal.classList.remove('open');
        startWebRtcGuest(room, '');
      });
    });
  }

  function updateNavBadge() {}

  async function refreshRooms(renderNow) {
    try {
      const r = await fetch(ROOMS_API, { credentials: 'include', cache: 'no-store' });
      if (r.ok) {
        const d = await r.json();
        cachedRooms = Array.isArray(d.rooms) ? d.rooms : [];
        updateNavBadge();
        if (renderNow || (document.getElementById(MODAL_ID)?.classList.contains('open'))) {
          renderRooms();
        }
      }
    } catch (e) {}
  }

  function stripMobileNavLabels(group) {
    if (!group.classList.contains('c015-mobile-bottom-group')) return;
    group.querySelectorAll('a, button').forEach((item) => {
      const content = item.querySelector('.v-btn__content') || item;
      Array.from(content.childNodes).forEach((node) => {
        if (node.nodeType === 3 && node.textContent && node.textContent.trim()) {
          node.textContent = '';
        } else if (node.nodeType === 1) {
          const el = node;
          if (el.tagName === 'SVG' || el.tagName === 'svg' || el.tagName === 'I') return;
          if (el.classList.contains('v-icon') || el.classList.contains('mdi')) return;
          if (el.querySelector && el.querySelector('svg, .v-icon, .mdi, i')) return;
          el.classList.add('c015-np-hidden-lbl');
        }
      });
    });
  }

  function findNavContainers() {
    const out = new Set();
    document.querySelectorAll('.romm-stats-nav-group').forEach((el) => out.add(el));
    if (!out.size) {
      // Stock RomM 5.5.x desktop top pill bar (.r-nav__center) & mobile bottom bar (.r-bottom-nav__group)
      document.querySelectorAll('.r-nav__center').forEach((center) => {
        const inner = center.querySelector('[role="tablist"], [role="group"], .r-segmented, .r-pill') || center.firstElementChild || center;
        if (inner) out.add(inner);
      });
      document.querySelectorAll('.r-bottom-nav__group').forEach((el) => out.add(el));
    }
    return Array.from(out);
  }

  function injectNavButton() {
    if (isLoginPage()) return;
    const groups = findNavContainers();
    groups.forEach((group) => {
      const isMobileBar = group.classList.contains('c015-mobile-bottom-group')
        || group.classList.contains('r-bottom-nav__group')
        || !!group.closest('.r-bottom-nav');
      if (isMobileBar && !group.classList.contains('c015-mobile-bottom-group')) {
        group.classList.add('c015-mobile-bottom-group');
      }
      if (!group.querySelector('.' + NAV_BTN_CLS)) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = NAV_BTN_CLS;
        btn.title = 'Open Netplay Rooms (join directly via streaming)';
        btn.setAttribute('aria-label', 'Netplay');
        btn.innerHTML = NETPLAY_ICON_SVG + '<span>Netplay</span>';
        btn.addEventListener('click', (e) => {
          e.preventDefault();
          e.stopPropagation();
          ensureModal().classList.add('open');
          renderRooms();
          refreshRooms(true);
        });
        group.appendChild(btn);
      }
      if (isMobileBar) stripMobileNavLabels(group);
    });
  }

  // ===== Instant Zero-ROM-Download WebRTC Guest Player (Socket.IO v5 + WebRTC + Gamepad/Keyboard) =====
  async function startWebRtcGuest(room, password) {
    stopWebRtcGuest();
    ensureStyles();

    let overlay = document.getElementById(PLAYER_ID);
    if (!overlay) {
      overlay = document.createElement('div');
      overlay.id = PLAYER_ID;
      overlay.innerHTML = `
        <div class="npp-bar">
          <div>
            <span class="npp-title" id="npp-title"></span>
            <span class="npp-status" id="npp-status">Connecting…</span>
          </div>
          <div class="npp-controls">
            <label style="display:inline-flex;align-items:center;gap:6px;font-size:12px;color:#cbd5e1;">
              🔊 <input type="range" id="npp-vol" min="0" max="100" value="20" style="width:90px;">
            </label>
            <button class="c015-np-btn" id="npp-mic-btn">🎤 Mic: Off</button>
            <button class="c015-np-btn" id="npp-mic-cfg-btn" title="Microphone settings">⚙️</button>
            <button class="c015-np-btn" id="npp-touch-btn">📱 Touch</button>
            <button class="c015-np-btn" id="npp-ctrl-btn">🎮 Controls</button>
            <button class="c015-np-btn" id="npp-stats-btn">Stats</button>
            <button class="c015-np-btn" id="npp-chat-btn">Chat</button>
            <button class="c015-np-btn" id="npp-fs-btn">Fullscreen</button>
            <button class="c015-np-btn danger" id="npp-leave-btn">Leave Room</button>
          </div>
        </div>
        <div class="npp-stage" id="npp-stage">
          <video id="npp-video" autoplay playsinline></video>
          <audio id="npp-voice-audio" autoplay playsinline style="display:none;"></audio>
          <div class="npp-hud-stack">
            <div class="npp-stats" id="npp-stats"></div>
            <div class="npp-speakers" id="npp-speakers"></div>
            <div class="npp-toasts" id="npp-toasts"></div>
          </div>
          <div class="npp-voice-pop" id="npp-voice-pop">
            <div style="display:flex;justify-content:space-between;align-items:center;">
              <strong style="font-size:13px;">🎤 Voice Chat</strong>
              <button type="button" class="c015-np-btn" id="npp-voice-close" style="padding:2px 8px;font-size:11px;">Close</button>
            </div>
            <label>
              Microphone
              <select id="npp-mic-dev"><option value="">System default</option></select>
            </label>
            <label>
              <span>Mic volume: <strong id="npp-mic-vol-val">100%</strong></span>
              <input type="range" id="npp-mic-vol" min="20" max="150" step="10" value="100">
            </label>
            <label>
              Noise gate
              <select id="npp-mic-gate">
                <option value="0">Low (more sensitive)</option>
                <option value="1" selected>Medium (recommended)</option>
                <option value="2">High (blocks noise)</option>
              </select>
            </label>
            <div id="npp-mic-err" style="color:#f87171;font-size:11px;display:none;"></div>
          </div>
          <div class="npp-touch" id="npp-touch">
            <div class="npp-shoulders">
              <div class="npp-tbtn" data-tidx="10">L</div>
              <div class="npp-tbtn" data-tidx="11">R</div>
            </div>
            <div class="npp-dpad">
              <div class="npp-tbtn" data-tidx="4" style="left:48px;top:0;">▲</div>
              <div class="npp-tbtn" data-tidx="5" style="left:48px;bottom:0;">▼</div>
              <div class="npp-tbtn" data-tidx="6" style="left:0;top:48px;">◀</div>
              <div class="npp-tbtn" data-tidx="7" style="right:0;top:48px;">▶</div>
            </div>
            <div class="npp-abxy">
              <div class="npp-tbtn" data-tidx="9" style="left:48px;top:0;">X</div>
              <div class="npp-tbtn" data-tidx="0" style="left:48px;bottom:0;">B</div>
              <div class="npp-tbtn" data-tidx="1" style="left:0;top:48px;">Y</div>
              <div class="npp-tbtn" data-tidx="8" style="right:0;top:48px;">A</div>
            </div>
            <div class="npp-mid">
              <div class="npp-tbtn" data-tidx="2">SELECT</div>
              <div class="npp-tbtn" data-tidx="3">START</div>
            </div>
          </div>
          <div class="npp-ctrl-modal" id="npp-ctrl-modal">
            <div class="npp-ctrl-card">
              <div class="npp-ctrl-head">
                <strong style="font-size:15px;">🎮 Configure Controls (Keyboard & Gamepad)</strong>
                <div style="display:flex;gap:8px;">
                  <button class="c015-np-btn" id="npp-ctrl-reset" style="padding:5px 10px;font-size:12px;">Reset defaults</button>
                  <button class="c015-np-btn primary" id="npp-ctrl-close" style="padding:5px 10px;font-size:12px;">Close</button>
                </div>
              </div>
              <div class="npp-ctrl-body" id="npp-ctrl-body"></div>
            </div>
          </div>
          <div class="npp-wait" id="npp-wait">
            <div style="font-size:18px;font-weight:700;" id="npp-wait-title"></div>
            <div style="font-size:13px;color:#94a3b8;" id="npp-wait-sub">Connecting to Netplay room (no ROM download)…</div>
          </div>
          <div class="npp-chat" id="npp-chat">
            <div class="npp-chat-log" id="npp-chat-log"></div>
            <form class="npp-chat-form" id="npp-chat-form">
              <input type="text" id="npp-chat-in" placeholder="Type a message…" autocomplete="off">
              <button type="submit" class="c015-np-btn primary" style="padding:5px 10px;font-size:12px;">Send</button>
            </form>
          </div>
        </div>
      `;
      document.body.appendChild(overlay);
    }

    const videoEl = overlay.querySelector('#npp-video');
    const voiceAudioEl = overlay.querySelector('#npp-voice-audio');
    const micBtn = overlay.querySelector('#npp-mic-btn');
    const micCfgBtn = overlay.querySelector('#npp-mic-cfg-btn');
    const voicePop = overlay.querySelector('#npp-voice-pop');
    const voiceCloseBtn = overlay.querySelector('#npp-voice-close');
    const micDevSel = overlay.querySelector('#npp-mic-dev');
    const micVolEl = overlay.querySelector('#npp-mic-vol');
    const micVolVal = overlay.querySelector('#npp-mic-vol-val');
    const micGateSel = overlay.querySelector('#npp-mic-gate');
    const micErrEl = overlay.querySelector('#npp-mic-err');
    const speakersEl = overlay.querySelector('#npp-speakers');
    const waitEl = overlay.querySelector('#npp-wait');
    const waitTitle = overlay.querySelector('#npp-wait-title');
    const waitSub = overlay.querySelector('#npp-wait-sub');
    const titleEl = overlay.querySelector('#npp-title');
    const statusEl = overlay.querySelector('#npp-status');
    const volEl = overlay.querySelector('#npp-vol');
    const touchBtn = overlay.querySelector('#npp-touch-btn');
    const touchEl = overlay.querySelector('#npp-touch');
    const ctrlBtn = overlay.querySelector('#npp-ctrl-btn');
    const ctrlModal = overlay.querySelector('#npp-ctrl-modal');
    const ctrlBody = overlay.querySelector('#npp-ctrl-body');
    const ctrlResetBtn = overlay.querySelector('#npp-ctrl-reset');
    const ctrlCloseBtn = overlay.querySelector('#npp-ctrl-close');
    const statsBtn = overlay.querySelector('#npp-stats-btn');
    const statsEl = overlay.querySelector('#npp-stats');
    const toastsEl = overlay.querySelector('#npp-toasts');
    const chatBox = overlay.querySelector('#npp-chat');
    const chatLog = overlay.querySelector('#npp-chat-log');
    const chatForm = overlay.querySelector('#npp-chat-form');
    const chatIn = overlay.querySelector('#npp-chat-in');

    titleEl.textContent = `${room.rom_name} — ${room.room_name}`;
    waitTitle.textContent = `${room.rom_name} · ${room.room_name}`;
    waitSub.textContent = 'Connecting to Netplay room (direct stream, no ROM download)…';
    statusEl.textContent = 'Connecting…';
    waitEl.style.display = 'flex';
    chatLog.innerHTML = '';
    toastsEl.innerHTML = '';
    speakersEl.innerHTML = '';
    voicePop.classList.remove('open');
    micBtn.textContent = '🎤 Mic: Off';
    micBtn.classList.remove('primary');
    micErrEl.style.display = 'none';
    voiceAudioEl.srcObject = null;
    statsEl.textContent = '';
    statsEl.classList.remove('open');
    statsBtn.textContent = 'Stats';
    videoEl.srcObject = null;
    videoEl.volume = Number(volEl.value) / 100;
    overlay.classList.add('open');

    const playerName = await getRommUser();
    const iceServers = await fetchIceServers();
    const userid = uuidv4();
    let playerIndex = 1;
    let hostSid = null;
    let ackSeq = 1;
    const pendingAcks = new Map();
    let pc = null;
    let inputDc = null;
    let hostEncoder = '';
    let remoteDescSet = false;
    const pendingCands = [];
    // RomP numbers its offers and their candidates. Those of a connection already replaced can
    // break the new one.
    let offerId;
    function isStale(candidate) {
      return offerId !== undefined && candidate.rompOffer !== undefined && candidate.rompOffer !== offerId;
    }
    let closed = false;

    const wsProto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const wsUrl = `${wsProto}//${location.host}/netplay/socket.io/?EIO=4&transport=websocket`;
    const ws = new WebSocket(wsUrl);

    function emitAck(event, payload) {
      return new Promise((resolve, reject) => {
        const id = ackSeq++;
        const timer = setTimeout(() => {
          pendingAcks.delete(id);
          reject(new Error('Timed out waiting for server response'));
        }, 12000);
        pendingAcks.set(id, (args) => { clearTimeout(timer); resolve(args); });
        ws.send('42' + id + JSON.stringify([event, payload]));
      });
    }

    function emitEvent(event, payload) {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send('42' + JSON.stringify(payload === undefined ? [event] : [event, payload]));
      }
    }

    function showFloatingToast(who, msg) {
      const toast = document.createElement('div');
      toast.className = 'npp-toast';
      toast.innerHTML = `<strong style="color:#67e8f9;">${esc(who)}:</strong> ${esc(msg)}`;
      toastsEl.appendChild(toast);
      while (toastsEl.children.length > 4) {
        toastsEl.firstElementChild.remove();
      }
      setTimeout(() => toast.classList.add('fade'), 5500);
      setTimeout(() => toast.remove(), 6000);
    }

    function appendChat(who, msg) {
      const div = document.createElement('div');
      div.innerHTML = `<strong>${esc(who)}:</strong> ${esc(msg)}`;
      chatLog.appendChild(div);
      chatLog.scrollTop = chatLog.scrollHeight;
      showFloatingToast(who, msg);
    }

    // What is held now, to send again when the connection is back: the Host releases everything.
    const heldInputs = {};
    function sendWholePad() {
      for (let i = 0; i < 24; i++) sendInput(i, heldInputs[i] || 0);
    }

    function sendInput(index, value) {
      heldInputs[index] = value;
      if (inputDc && inputDc.readyState === 'open') {
        try {
          inputDc.send(JSON.stringify({ player: playerIndex, index, value }));
        } catch (e) {}
      }
    }

    // Customizable Keyboard & Gamepad mappings (persisted in localStorage)
    const CTRL_BUTTONS = [
      { idx: 4, label: 'D-Pad Cima' },
      { idx: 5, label: 'D-Pad Baixo' },
      { idx: 6, label: 'D-Pad Esquerda' },
      { idx: 7, label: 'D-Pad Direita' },
      { idx: 0, label: 'B (Sul)' },
      { idx: 8, label: 'A (Leste)' },
      { idx: 1, label: 'Y (Oeste)' },
      { idx: 9, label: 'X (Norte)' },
      { idx: 10, label: 'L1 / L' },
      { idx: 11, label: 'R1 / R' },
      { idx: 12, label: 'L2' },
      { idx: 13, label: 'R2' },
      { idx: 14, label: 'L3' },
      { idx: 15, label: 'R3' },
      { idx: 2, label: 'Select' },
      { idx: 3, label: 'Start' }
    ];
    const DEFAULT_KEY_BINDS = {
      0: 'KeyZ', 1: 'KeyA', 2: 'Backspace', 3: 'Enter',
      4: 'ArrowUp', 5: 'ArrowDown', 6: 'ArrowLeft', 7: 'ArrowRight',
      8: 'KeyX', 9: 'KeyS', 10: 'KeyQ', 11: 'KeyW',
      12: 'KeyD', 13: 'KeyF', 14: '', 15: ''
    };
    const DEFAULT_GP_BINDS = {
      0: 0, 8: 1, 1: 2, 9: 3,
      10: 4, 11: 5, 12: 6, 13: 7,
      2: 8, 3: 9, 14: 10, 15: 11,
      4: 12, 5: 13, 6: 14, 7: 15
    };
    const KEY_STORAGE = 'c015_netplay_keymap_v1';
    const GP_STORAGE = 'c015_netplay_gpmap_v1';

    let keyBinds = { ...DEFAULT_KEY_BINDS };
    let gpBinds = { ...DEFAULT_GP_BINDS };
    try {
      const sk = JSON.parse(localStorage.getItem(KEY_STORAGE) || 'null');
      if (sk && typeof sk === 'object') keyBinds = { ...DEFAULT_KEY_BINDS, ...sk };
      const sg = JSON.parse(localStorage.getItem(GP_STORAGE) || 'null');
      if (sg && typeof sg === 'object') gpBinds = { ...DEFAULT_GP_BINDS, ...sg };
    } catch (e) {}

    let codeToEjs = {};
    function rebuildKeyLookup() {
      codeToEjs = {};
      for (const [ejsIdx, code] of Object.entries(keyBinds)) {
        if (code) codeToEjs[code] = Number(ejsIdx);
      }
    }
    rebuildKeyLookup();

    function saveMappings() {
      try {
        localStorage.setItem(KEY_STORAGE, JSON.stringify(keyBinds));
        localStorage.setItem(GP_STORAGE, JSON.stringify(gpBinds));
      } catch (e) {}
      rebuildKeyLookup();
    }

    let listening = null; // { mode: 'key'|'gp', idx: number }
    function formatKey(code) {
      if (!code) return '—';
      return code.replace(/^Key/, '').replace(/^Digit/, '').replace(/^Arrow/, 'Seta ');
    }
    function formatGp(btn) {
      return typeof btn === 'number' && btn >= 0 ? 'Button ' + btn : '—';
    }
    function renderControlsModal() {
      ctrlBody.innerHTML = `
        <div class="npp-ctrl-row" style="background:transparent;font-size:11px;color:#94a3b8;font-weight:700;">
          <span>BOTÃO</span><span style="text-align:center;">TECLADO</span><span style="text-align:center;">GAMEPAD</span>
        </div>
      ` + CTRL_BUTTONS.map((b) => {
        const lk = listening && listening.mode === 'key' && listening.idx === b.idx;
        const lg = listening && listening.mode === 'gp' && listening.idx === b.idx;
        return `
          <div class="npp-ctrl-row">
            <span style="font-size:12px;font-weight:600;color:#e2e8f0;">${esc(b.label)}</span>
            <button type="button" class="npp-bind-btn${lk ? ' listening' : ''}" data-bind-key="${b.idx}">
              ${lk ? 'Press a key…' : esc(formatKey(keyBinds[b.idx]))}
            </button>
            <button type="button" class="npp-bind-btn${lg ? ' listening' : ''}" data-bind-gp="${b.idx}">
              ${lg ? 'Press a button…' : esc(formatGp(gpBinds[b.idx]))}
            </button>
          </div>
        `;
      }).join('');
      ctrlBody.querySelectorAll('[data-bind-key]').forEach((btn) => {
        btn.onclick = () => {
          listening = { mode: 'key', idx: Number(btn.getAttribute('data-bind-key')) };
          renderControlsModal();
        };
      });
      ctrlBody.querySelectorAll('[data-bind-gp]').forEach((btn) => {
        btn.onclick = () => {
          listening = { mode: 'gp', idx: Number(btn.getAttribute('data-bind-gp')) };
          renderControlsModal();
        };
      });
    }

    ctrlBtn.onclick = () => {
      listening = null;
      renderControlsModal();
      ctrlModal.classList.add('open');
    };
    ctrlCloseBtn.onclick = () => {
      listening = null;
      ctrlModal.classList.remove('open');
    };
    ctrlResetBtn.onclick = () => {
      listening = null;
      keyBinds = { ...DEFAULT_KEY_BINDS };
      gpBinds = { ...DEFAULT_GP_BINDS };
      saveMappings();
      renderControlsModal();
    };
    ctrlModal.classList.remove('open');

    const pressedKeys = new Set();
    const onKeyDown = (e) => {
      if (listening && listening.mode === 'key') {
        e.preventDefault();
        e.stopImmediatePropagation();
        if (e.code !== 'Escape') {
          for (const k of Object.keys(keyBinds)) {
            if (keyBinds[k] === e.code) keyBinds[k] = '';
          }
          keyBinds[listening.idx] = e.code;
          saveMappings();
        }
        listening = null;
        renderControlsModal();
        return;
      }
      if (ctrlModal.classList.contains('open') || document.activeElement === chatIn) return;
      const idx = codeToEjs[e.code];
      if (idx !== undefined) {
        e.preventDefault();
        e.stopImmediatePropagation();
        if (!pressedKeys.has(e.code)) {
          pressedKeys.add(e.code);
          sendInput(idx, 1);
        }
      }
    };
    const onKeyUp = (e) => {
      const idx = codeToEjs[e.code];
      if (idx !== undefined && pressedKeys.has(e.code)) {
        e.preventDefault();
        e.stopImmediatePropagation();
        pressedKeys.delete(e.code);
        sendInput(idx, 0);
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('keyup', onKeyUp, true);

    // Isolate Gamepad API while streaming so RomM's background UI never reacts to controller input.
    const origGetGamepads = navigator.getGamepads ? navigator.getGamepads.bind(navigator) : null;
    if (origGetGamepads) {
      try {
        Object.defineProperty(navigator, 'getGamepads', {
          configurable: true,
          writable: true,
          value: () => []
        });
      } catch (e) {}
    }

    // Gamepad polling (customizable mapping -> EmulatorJS indices 0..23)
    const prevGp = {};
    const gpTimer = setInterval(() => {
      const pads = origGetGamepads ? origGetGamepads() : [];
      const pad = Array.from(pads).find((p) => p && p.connected);
      if (!pad) return;
      if (listening && listening.mode === 'gp') {
        for (let i = 0; i < pad.buttons.length; i++) {
          if (pad.buttons[i] && pad.buttons[i].pressed) {
            for (const k of Object.keys(gpBinds)) {
              if (gpBinds[k] === i) gpBinds[k] = -1;
            }
            gpBinds[listening.idx] = i;
            saveMappings();
            listening = null;
            renderControlsModal();
            break;
          }
        }
        return;
      }
      if (ctrlModal.classList.contains('open')) return;
      for (const b of CTRL_BUTTONS) {
        const gpIdx = gpBinds[b.idx];
        const val = (typeof gpIdx === 'number' && gpIdx >= 0 && pad.buttons[gpIdx] && pad.buttons[gpIdx].pressed) ? 1 : 0;
        if (prevGp[b.idx] !== val) {
          prevGp[b.idx] = val;
          sendInput(b.idx, val);
        }
      }
      const axes = [
        [0, 16, 17], [1, 18, 19], [2, 20, 21], [3, 22, 23]
      ];
      for (const [ax, posIdx, negIdx] of axes) {
        const raw = pad.axes[ax] || 0;
        const dead = Math.abs(raw) < 0.15 ? 0 : raw;
        const pos = dead > 0 ? Math.round(dead * 32767) : 0;
        const neg = dead < 0 ? Math.round(-dead * 32767) : 0;
        if (prevGp[posIdx] !== pos) { prevGp[posIdx] = pos; sendInput(posIdx, pos); }
        if (prevGp[negIdx] !== neg) { prevGp[negIdx] = neg; sendInput(negIdx, neg); }
      }
    }, 16);

    // Touch gamepad toggle & multi-touch pointer events
    let showTouch = !!(window.matchMedia && window.matchMedia('(pointer: coarse)').matches);
    touchEl.classList.toggle('open', showTouch);
    touchBtn.onclick = () => {
      showTouch = !showTouch;
      touchEl.classList.toggle('open', showTouch);
    };
    touchEl.querySelectorAll('[data-tidx]').forEach((el) => {
      const idx = Number(el.getAttribute('data-tidx'));
      el.onpointerdown = (e) => {
        e.preventDefault();
        el.setPointerCapture?.(e.pointerId);
        el.classList.add('active');
        sendInput(idx, 1);
      };
      const release = (e) => {
        e.preventDefault();
        if (el.classList.contains('active')) {
          el.classList.remove('active');
          sendInput(idx, 0);
        }
      };
      el.onpointerup = release;
      el.onpointercancel = release;
      el.onlostpointercapture = release;
    });

    volEl.oninput = () => { videoEl.volume = Number(volEl.value) / 100; };
    let showStats = false;
    statsBtn.onclick = () => {
      showStats = !showStats;
      statsEl.classList.toggle('open', showStats);
      statsBtn.textContent = showStats ? 'Ocultar Stats' : 'Stats';
    };

    let lastBytes = 0;
    let lastStatsTs = 0;
    const statsTimer = setInterval(async () => {
      if (!showStats || !pc) return;
      try {
        const report = await pc.getStats();
        let fps = 0, w = videoEl.videoWidth || 0, h = videoEl.videoHeight || 0;
        let bytes = 0, lost = 0, vCodec = '', aCodec = '', rttMs = null;
        let proto = '', candType = '';
        const codecs = new Map();
        const localCands = new Map();
        const remoteCands = new Map();
        report.forEach((s) => {
          if (s.type === 'codec') codecs.set(s.id, s.mimeType || '');
          else if (s.type === 'local-candidate') localCands.set(s.id, s);
          else if (s.type === 'remote-candidate') remoteCands.set(s.id, s);
        });
        report.forEach((s) => {
          if (s.type === 'inbound-rtp' && s.kind === 'video') {
            fps = Math.round(s.framesPerSecond || 0);
            if (s.frameWidth) w = s.frameWidth;
            if (s.frameHeight) h = s.frameHeight;
            bytes = s.bytesReceived || 0;
            lost = s.packetsLost || 0;
            vCodec = (codecs.get(s.codecId) || '').replace(/^video\//i, '');
          } else if (s.type === 'inbound-rtp' && s.kind === 'audio') {
            aCodec = (codecs.get(s.codecId) || '').replace(/^audio\//i, '');
          } else if (s.type === 'candidate-pair' && (s.state === 'succeeded' || s.nominated)) {
            if (typeof s.currentRoundTripTime === 'number') {
              rttMs = Math.round(s.currentRoundTripTime * 1000);
            }
            const lc = localCands.get(s.localCandidateId);
            const rc = remoteCands.get(s.remoteCandidateId);
            if (lc) {
              proto = (lc.protocol || '').toUpperCase();
              candType = lc.candidateType || '';
              if (rc && rc.candidateType === 'relay') candType = 'relay (TURN)';
            }
          }
        });
        const now = performance.now();
        let kbps = 0;
        if (lastStatsTs > 0 && bytes >= lastBytes) {
          const dt = (now - lastStatsTs) / 1000;
          if (dt > 0) kbps = Math.round(((bytes - lastBytes) * 8) / dt / 1000);
        }
        lastBytes = bytes;
        lastStatsTs = now;
        const lines = [
          `P${playerIndex + 1} · ${w}×${h} · ${fps} fps`,
          `Ping: ${rttMs !== null ? rttMs + ' ms' : '—'} · Bitrate: ${kbps} kbps`,
          `Codec: ${vCodec || 'H264'}${aCodec ? ' + ' + aCodec : ''} · Loss: ${lost} pkt`,
          `WebRTC: ${pc.connectionState}${proto ? ' · ' + proto : ''}${candType ? ' (' + candType + ')' : ''}`
        ];
        if (hostEncoder) lines.push(`Host: ${hostEncoder}`);
        statsEl.innerHTML = lines.map(esc).join('<br>');
      } catch (e) {}
    }, 1000);

    overlay.querySelector('#npp-chat-btn').onclick = () => chatBox.classList.toggle('open');
    overlay.querySelector('#npp-fs-btn').onclick = () => {
      const stage = overlay.querySelector('#npp-stage');
      if (document.fullscreenElement) document.exitFullscreen();
      else stage.requestFullscreen?.();
    };
    overlay.querySelector('#npp-leave-btn').onclick = () => stopWebRtcGuest();
    chatForm.onsubmit = (e) => {
      e.preventDefault();
      const text = chatIn.value.trim();
      if (!text) return;
      chatIn.value = '';
      emitEvent('data-message', {
        'chat-message': { from: userid, to: 'all', player_name: playerName, message: text }
      });
      appendChat(`P${playerIndex + 1} ${playerName}`, text);
    };

    let currentRoster = {};
    let hostEnded = false;

    // When to ask the Host for a new WebRTC connection, and when to give up. These are the rules
    // of RomP's own Guest, in crates/romp-netplay/src/link.rs.
    const FIRST_OFFER_MS = 2500;
    const ATTEMPT_MS = 12000;
    const MAX_ATTEMPTS = 4;
    const RECOVERY_MS = 6000;
    const LAST_CHANCE_MS = 10000;
    let hostListed = true; // Whether RomM still lists the Host.
    let linkState = 'down'; // 'down', 'up', or 'shaky': lost, but it may recover by itself.
    let linkAttempts = 0;
    let linkWaitedMore = false;
    let linkTimer = null;
    let offerCount = 0;

    function canReachHost() {
      return ws.readyState === WebSocket.OPEN && hostListed && !!hostSid;
    }

    function setLinkTimer(ms) {
      clearTimeout(linkTimer);
      linkTimer = ms === null || closed || hostEnded ? null : setTimeout(linkExpired, ms);
    }

    function linkExpired() {
      if (closed || hostEnded) return;
      if (canReachHost() && linkAttempts < MAX_ATTEMPTS) {
        linkAttempts++;
        setLinkTimer(ATTEMPT_MS);
        if (pc) showFloatingToast('RomP', 'Connection to the Host lost. Reconnecting…');
        emitEvent('webrtc-signal', { target: hostSid, requestRenegotiate: true });
      } else if (!canReachHost() && linkState === 'shaky' && !linkWaitedMore) {
        linkWaitedMore = true;
        setLinkTimer(LAST_CHANCE_MS);
      } else {
        markHostEnded(hostListed ? 'Could not connect to the Host.' : 'The Host ended the stream.');
      }
    }

    function linkFailed() {
      linkState = 'down';
      setLinkTimer(0);
    }

    function goOnWithoutRomm() {
      showFloatingToast('RomP', 'Connection to RomM lost. The game goes on, without chat or new players.');
    }

    function resolveSlotPrefix(fromUid, fromName) {
      const keys = Object.keys(currentRoster || {});
      if (fromUid) {
        const idx = keys.indexOf(String(fromUid));
        if (idx >= 0) return `P${idx + 1} `;
      }
      if (fromName) {
        for (let i = 0; i < keys.length; i++) {
          const u = currentRoster[keys[i]];
          if (u && u.player_name === fromName) return `P${i + 1} `;
        }
      }
      return '';
    }

    function markHostEnded(message) {
      if (hostEnded || closed) return;
      hostEnded = true;
      setLinkTimer(null);
      try {
        videoEl.pause();
        videoEl.srcObject = null;
      } catch (e) {}
      statusEl.textContent = 'Stream ended';
      waitSub.textContent = message || 'The Host ended the stream.';
      if (!waitEl.querySelector('#npp-wait-leave')) {
        const btn = document.createElement('button');
        btn.id = 'npp-wait-leave';
        btn.className = 'npp-btn danger';
        btn.style.marginTop = '12px';
        btn.textContent = 'Leave Room';
        btn.onclick = () => stopWebRtcGuest();
        waitEl.appendChild(btn);
      }
      waitEl.style.display = 'flex';
    }

    const mediaStream = new MediaStream();
    const voiceStream = new MediaStream();
    videoEl.srcObject = mediaStream;
    voiceAudioEl.srcObject = voiceStream;

    // ===== WebRTC Voice Chat (getUserMedia + GainNode + Noise Gate + Speaking Overlay) =====
    let voiceTransceiver = null;
    let micEnabled = false;
    let micRawStream = null;
    let micAudioCtx = null;
    let micGainNode = null;
    let micAnalyser = null;
    let micProcessedTrack = null;
    let micGateTimer = null;
    let lastMicAboveGate = 0;
    const activeSpeakers = new Map();

    function renderSpeakers() {
      const now = Date.now();
      for (const [k, v] of activeSpeakers.entries()) {
        if (now - v.ts > 450) activeSpeakers.delete(k);
      }
      const sorted = Array.from(activeSpeakers.entries()).sort((a, b) => a[0] - b[0]);
      speakersEl.innerHTML = sorted
        .map(([, v]) => `<div class="npp-speaker-pill"><span class="npp-speaker-dot"></span><span>${esc(v.label)}</span></div>`)
        .join('');
    }
    function markSpeaker(slot, name) {
      const idx = Number.isFinite(Number(slot)) ? Number(slot) : 0;
      const label = `P${idx + 1} ${name || 'Player'}`;
      activeSpeakers.set(idx, { label, ts: Date.now() });
      renderSpeakers();
    }
    const speakerPruneTimer = setInterval(() => {
      if (activeSpeakers.size > 0) renderSpeakers();
    }, 150);

    async function refreshMicDevices() {
      if (!navigator.mediaDevices || !navigator.mediaDevices.enumerateDevices) return;
      try {
        const devs = await navigator.mediaDevices.enumerateDevices();
        const cur = micDevSel.value;
        const inputs = devs.filter((d) => d.kind === 'audioinput');
        micDevSel.innerHTML = '<option value="">System default</option>' + inputs
          .map((d, i) => `<option value="${esc(d.deviceId)}">${esc(d.label || ('Microphone #' + (i + 1)))}</option>`)
          .join('');
        if (cur && inputs.some((d) => d.deviceId === cur)) micDevSel.value = cur;
      } catch (e) {}
    }

    function stopMicCapture() {
      if (micGateTimer) { clearInterval(micGateTimer); micGateTimer = null; }
      if (voiceTransceiver && voiceTransceiver.sender) {
        try { voiceTransceiver.sender.replaceTrack(null); } catch (e) {}
      }
      if (micProcessedTrack) { try { micProcessedTrack.stop(); } catch (e) {} micProcessedTrack = null; }
      if (micRawStream) {
        try { micRawStream.getTracks().forEach((t) => t.stop()); } catch (e) {}
        micRawStream = null;
      }
      if (micAudioCtx) { try { micAudioCtx.close(); } catch (e) {} micAudioCtx = null; }
      micGainNode = null;
      micAnalyser = null;
      micEnabled = false;
      micBtn.textContent = '🎤 Mic: Off';
      micBtn.classList.remove('primary');
    }

    async function startMicCapture() {
      micErrEl.style.display = 'none';
      if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
        micErrEl.textContent = 'Microphone requires HTTPS and browser getUserMedia support.';
        micErrEl.style.display = 'block';
        voicePop.classList.add('open');
        return;
      }
      stopMicCapture();
      try {
        const devId = micDevSel.value;
        const audioConstraints = {
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true
        };
        if (devId) audioConstraints.deviceId = { exact: devId };
        micRawStream = await navigator.mediaDevices.getUserMedia({ audio: audioConstraints });
        await refreshMicDevices();
        const AudioCtx = window.AudioContext || window.webkitAudioContext;
        micAudioCtx = new AudioCtx({ sampleRate: 48000 });
        if (micAudioCtx.state === 'suspended') await micAudioCtx.resume();
        const src = micAudioCtx.createMediaStreamSource(micRawStream);
        micGainNode = micAudioCtx.createGain();
        micGainNode.gain.value = Number(micVolEl.value) / 100;
        micAnalyser = micAudioCtx.createAnalyser();
        micAnalyser.fftSize = 1024;
        const dest = micAudioCtx.createMediaStreamDestination();
        src.connect(micGainNode);
        micGainNode.connect(micAnalyser);
        micAnalyser.connect(dest);
        micProcessedTrack = dest.stream.getAudioTracks()[0];
        micProcessedTrack.enabled = false;
        micEnabled = true;
        micBtn.textContent = '🎤 Mic: On';
        micBtn.classList.add('primary');
        if (voiceTransceiver && voiceTransceiver.sender) {
          await voiceTransceiver.sender.replaceTrack(micProcessedTrack);
        }
        const timeBuf = new Float32Array(micAnalyser.fftSize);
        micGateTimer = setInterval(() => {
          if (!micEnabled || !micAnalyser || !micProcessedTrack) return;
          micAnalyser.getFloatTimeDomainData(timeBuf);
          let sum = 0;
          for (let i = 0; i < timeBuf.length; i++) sum += timeBuf[i] * timeBuf[i];
          const rms = Math.sqrt(sum / timeBuf.length);
          const gateLvl = Number(micGateSel.value);
          const thresh = gateLvl === 0 ? 0.008 : gateLvl === 2 ? 0.045 : 0.02;
          const now = Date.now();
          let open = false;
          if (rms >= thresh) {
            lastMicAboveGate = now;
            open = true;
          } else if (now - lastMicAboveGate < 350) {
            open = true;
          }
          micProcessedTrack.enabled = open;
          if (open) markSpeaker(playerIndex, playerName);
        }, 30);
      } catch (err) {
        stopMicCapture();
        micErrEl.textContent = 'Failed to open microphone: ' + (err && err.message ? err.message : err);
        micErrEl.style.display = 'block';
        voicePop.classList.add('open');
      }
    }

    micBtn.onclick = () => {
      if (micEnabled) stopMicCapture();
      else startMicCapture();
    };
    micCfgBtn.onclick = () => {
      voicePop.classList.toggle('open');
      if (voicePop.classList.contains('open')) refreshMicDevices();
    };
    voiceCloseBtn.onclick = () => voicePop.classList.remove('open');
    micVolEl.oninput = () => {
      micVolVal.textContent = micVolEl.value + '%';
      if (micGainNode) micGainNode.gain.value = Number(micVolEl.value) / 100;
    };
    micDevSel.onchange = () => {
      if (micEnabled) startMicCapture();
    };

    async function handleOffer(sender, offer) {
      if (closed || hostEnded) return;
      hostSid = sender;
      linkState = 'down';
      setLinkTimer(ATTEMPT_MS);
      const old = pc;
      pc = null;
      if (old) { try { old.close(); } catch (e) {} }
      // The previous connection's tracks would hide the new ones.
      for (const stream of [mediaStream, voiceStream]) {
        stream.getTracks().forEach((t) => stream.removeTrack(t));
      }
      remoteDescSet = false;
      voiceTransceiver = null;
      inputDc = null;
      offerId = offer.rompOffer;
      const conn = new RTCPeerConnection({ iceServers });
      pc = conn;

      pc.onicecandidate = (ev) => {
        if (ev.candidate) {
          const candidate = ev.candidate.toJSON();
          if (offer.rompOffer !== undefined) candidate.rompOffer = offer.rompOffer;
          emitEvent('webrtc-signal', { target: sender, candidate });
        }
      };
      pc.onconnectionstatechange = () => {
        if (conn !== pc || closed || hostEnded) return;
        const state = conn.connectionState;
        statusEl.textContent = `P${playerIndex + 1} · WebRTC: ${state}`;
        if (state === 'connected') {
          linkState = 'up';
          linkAttempts = 0;
          linkWaitedMore = false;
          setLinkTimer(null);
          sendWholePad();
        } else if (state === 'disconnected' && linkState === 'up') {
          linkState = 'shaky';
          setLinkTimer(RECOVERY_MS);
        } else if (state === 'failed' || state === 'closed') {
          linkFailed();
        }
      };
      pc.ontrack = (ev) => {
        if (conn !== pc || hostEnded) return;
        const streamId = (ev.streams && ev.streams[0] && ev.streams[0].id) || '';
        const isVoice = ev.track.kind === 'audio' && (streamId === 'romp-voice' || ev.track.id === 'voice' || mediaStream.getAudioTracks().length > 0);
        if (isVoice) {
          voiceStream.addTrack(ev.track);
          voiceAudioEl.srcObject = voiceStream;
          voiceAudioEl.play().catch(() => {});
          return;
        }
        mediaStream.addTrack(ev.track);
        videoEl.srcObject = mediaStream;
        videoEl.play().catch(() => {});
        waitEl.style.display = 'none';
      };
      pc.ondatachannel = (ev) => {
        if (conn !== pc || ev.channel.label !== 'inputs') return;
        inputDc = ev.channel;
        inputDc.onopen = () => { if (conn === pc) sendWholePad(); };
        inputDc.onclose = () => {
          if (conn !== pc || closed || hostEnded) return;
          if (canReachHost()) linkFailed();
          else markHostEnded('The Host ended the stream.');
        };
        inputDc.onmessage = (m) => {
          if (conn !== pc) return;
          try {
            const parsed = JSON.parse(m.data);
            if (parsed && parsed.type === 'host-left') {
              markHostEnded('The Host ended the stream.');
            } else if (parsed && parsed.type === 'host-info' && parsed.encoder) {
              hostEncoder = String(parsed.encoder);
            } else if (parsed && parsed.type === 'player-slot' && Number.isInteger(parsed.slot)) {
              playerIndex = parsed.slot;
              statusEl.textContent = `P${playerIndex + 1}`;
            } else if (parsed && parsed.type === 'voice-speaking') {
              markSpeaker(parsed.slot, parsed.player_name);
            }
          } catch (e) {}
        };
      };

      // Another offer may arrive during any of these waits and replace this connection.
      await conn.setRemoteDescription(new RTCSessionDescription(offer));
      if (conn !== pc) return;
      remoteDescSet = true;
      const audioTransceivers = conn.getTransceivers().filter((t) => t.receiver && t.receiver.track && t.receiver.track.kind === 'audio');
      if (audioTransceivers.length >= 2) {
        voiceTransceiver = audioTransceivers[audioTransceivers.length - 1];
        voiceTransceiver.direction = 'sendrecv';
        if (micEnabled && micProcessedTrack && voiceTransceiver.sender) {
          try { await voiceTransceiver.sender.replaceTrack(micProcessedTrack); } catch (e) {}
        }
      }
      while (pendingCands.length) {
        const c = pendingCands.shift();
        if (isStale(c)) continue;
        try { await conn.addIceCandidate(new RTCIceCandidate(c)); } catch (e) {}
      }
      const answer = await conn.createAnswer();
      await conn.setLocalDescription(answer);
      if (conn !== pc) return;
      const reply = { type: 'answer', sdp: answer.sdp };
      if (offer.rompOffer !== undefined) reply.rompOffer = offer.rompOffer;
      emitEvent('webrtc-signal', { target: sender, answer: reply });
    }

    ws.onmessage = async (ev) => {
      const msg = String(ev.data || '');
      if (msg === '2') { ws.send('3'); return; }
      if (msg.startsWith('0')) { ws.send('40'); return; }
      if (msg.startsWith('40')) {
        try {
          const ack = await emitAck('join-room', {
            extra: {
              domain: location.host,
              game_id: room.game_id,
              room_name: room.room_name,
              player_name: playerName,
              userid,
              sessionid: room.session_id
            },
            password: password || ''
          });
          if (ack && ack[0]) {
            waitSub.textContent = 'Failed to join: ' + ack[0];
            statusEl.textContent = 'Rejected';
            return;
          }
          const roster = (ack && ack[1]) || {};
          currentRoster = roster;
          const keys = Object.keys(roster);
          const myIdx = keys.indexOf(userid);
          if (myIdx >= 0) playerIndex = myIdx;
          if (keys.length && roster[keys[0]]) hostSid = roster[keys[0]].socketId;
          statusEl.textContent = `P${playerIndex + 1} · Waiting for Host video…`;
          waitSub.textContent = `Connected as P${playerIndex + 1} (${playerName}). Waiting for video stream…`;
          if (!pc) setLinkTimer(FIRST_OFFER_MS);
        } catch (err) {
          waitSub.textContent = 'Failed to join room: ' + err.message;
        }
        return;
      }
      if (msg.startsWith('43')) {
        const m = msg.match(/^43(\d+)([\s\S]*)$/);
        if (m) {
          const cb = pendingAcks.get(Number(m[1]));
          if (cb) {
            pendingAcks.delete(Number(m[1]));
            try { cb(JSON.parse(m[2])); } catch (e) { cb([]); }
          }
        }
        return;
      }
      if (msg.startsWith('42')) {
        let arr;
        try { arr = JSON.parse(msg.slice(2)); } catch (e) { return; }
        const [evName, data] = arr;
        if (evName === 'users-updated' && data && typeof data === 'object') {
          if (!hostListed) return; // Its numbering no longer matches the Host's.
          const keys = Object.keys(data);
          if (hostSid && !keys.some((k) => data[k] && data[k].socketId === hostSid)) {
            if (linkState === 'down') {
              markHostEnded('The Host ended the stream.');
            } else {
              // When it means to leave, the Host says so on the DataChannel first.
              hostListed = false;
              goOnWithoutRomm();
            }
            return;
          }
          currentRoster = data;
          const idx = keys.indexOf(userid);
          if (idx >= 0) playerIndex = idx;
          if (!hostSid && keys.length && data[keys[0]]) {
            hostSid = data[keys[0]].socketId;
          }
        } else if (evName === 'webrtc-signal' && data) {
          if (hostSid && data.sender !== hostSid) return;
          if (data.offer) {
            const offers = ++offerCount;
            handleOffer(data.sender, data.offer).catch((e) => {
              if (offers !== offerCount) return; // A newer offer replaced this one.
              waitSub.textContent = 'WebRTC error: ' + e.message;
              if (!closed && !hostEnded) linkFailed();
            });
          } else if (data.candidate) {
            if (isStale(data.candidate)) return;
            if (remoteDescSet && pc) {
              pc.addIceCandidate(new RTCIceCandidate(data.candidate)).catch(() => {});
            } else {
              pendingCands.push(data.candidate);
            }
          }
        } else if (evName === 'data-message' && data && data['chat-message']) {
          const c = data['chat-message'];
          if (c.message) {
            const name = c.player_name || 'Player';
            appendChat(resolveSlotPrefix(c.from, name) + name, c.message);
          }
        }
      }
    };

    ws.onerror = () => { waitSub.textContent = 'WebSocket connection error.'; };
    ws.onclose = () => {
      if (closed || hostEnded) return;
      if (linkState !== 'down') {
        if (hostListed) goOnWithoutRomm();
      } else {
        setLinkTimer(null);
        statusEl.textContent = 'Disconnected';
        waitSub.textContent = 'Connection closed.';
        waitEl.style.display = 'flex';
      }
    };

    activeSession = {
      close() {
        closed = true;
        clearTimeout(linkTimer);
        stopMicCapture();
        clearInterval(speakerPruneTimer);
        activeSpeakers.clear();
        speakersEl.innerHTML = '';
        voiceAudioEl.srcObject = null;
        clearInterval(gpTimer);
        clearInterval(statsTimer);
        if (origGetGamepads) {
          try {
            Object.defineProperty(navigator, 'getGamepads', {
              configurable: true,
              writable: true,
              value: origGetGamepads
            });
          } catch (e) {}
        }
        window.removeEventListener('keydown', onKeyDown, true);
        window.removeEventListener('keyup', onKeyUp, true);
        // Only a RomP Host, which says which encoder it uses, understands this. Without it, the Host
        // can't tell leaving from losing RomM.
        let goodbye = 0;
        if (hostEncoder && inputDc && inputDc.readyState === 'open') {
          try {
            inputDc.send(JSON.stringify({ type: 'guest-left' }));
            goodbye = 100;
          } catch (e) {}
        }
        setTimeout(() => {
          try { emitEvent('leave-room'); } catch (e) {}
          try { ws.close(); } catch (e) {}
          try { if (pc) pc.close(); } catch (e) {}
        }, goodbye);
        videoEl.srcObject = null;
        overlay.classList.remove('open');
      }
    };
  }

  function stopWebRtcGuest() {
    if (activeSession) {
      activeSession.close();
      activeSession = null;
    }
  }

  ensureStyles();
  const obs = new MutationObserver(() => injectNavButton());
  obs.observe(document.documentElement, { childList: true, subtree: true });
  injectNavButton();
  refreshRooms(false);
  setInterval(() => {
    if (document.visibilityState === 'visible') refreshRooms(false);
  }, 15000);
})();"""


def apply_token_patch(target: Path) -> int:
    if not target.is_file():
        print(f"ERROR: Target file not found: {target}", file=sys.stderr)
        return 1

    original = target.read_text(encoding="utf-8")
    if MARKER in original:
        print(f"OK: {target} is already patched for Netplay client-token auth.")
        return 0

    replacements = [
        ("imports", OLD_IMPORTS, NEW_IMPORTS),
        ("session key", OLD_SESSION_KEY, NEW_SESSION_KEY),
        ("_playable_rom_id scopes check", OLD_PLAYABLE_CHECK, NEW_PLAYABLE_CHECK),
        ("connect handler", OLD_CONNECT, NEW_CONNECT),
    ]

    patched = original
    for label, old, new in replacements:
        if old not in patched:
            print(
                f"ERROR: Could not find expected `{label}` block in {target}. "
                "Your RomM version may differ from 5.5.x.",
                file=sys.stderr,
            )
            return 1
        patched = patched.replace(old, new, 1)

    backup = target.with_suffix(target.suffix + ".bak")
    if not backup.exists():
        shutil.copy2(target, backup)
        print(f"Backup saved to {backup}")

    target.write_text(patched, encoding="utf-8")
    try:
        py_compile.compile(str(target), doraise=True)
    except py_compile.PyCompileError as exc:
        print(f"ERROR: Syntax check failed after patch: {exc}", file=sys.stderr)
        shutil.copy2(backup, target)
        print("Reverted to backup.", file=sys.stderr)
        return 1

    print(f"SUCCESS: Patched {target} for RomM Client Token Netplay auth.")
    return 0


def apply_rooms_api_patch(api_target: Path) -> int:
    if not api_target.is_file():
        print(f"WARNING: Netplay API file not found ({api_target}); skipping /api/netplay/rooms.")
        return 0

    original = api_target.read_text(encoding="utf-8")
    if ROOMS_API_MARKER in original:
        print(f"OK: {api_target} already has /api/netplay/rooms.")
        return 0

    backup = api_target.with_suffix(api_target.suffix + ".bak")
    if not backup.exists():
        shutil.copy2(api_target, backup)
        print(f"Backup saved to {backup}")

    patched = original.rstrip() + "\n" + ROOMS_ENDPOINT_SNIPPET
    api_target.write_text(patched, encoding="utf-8")
    try:
        py_compile.compile(str(api_target), doraise=True)
    except py_compile.PyCompileError as exc:
        print(f"ERROR: Syntax check failed on {api_target}: {exc}", file=sys.stderr)
        shutil.copy2(backup, api_target)
        return 1

    print(f"SUCCESS: Added GET /api/netplay/rooms to {api_target}.")
    return 0


def apply_web_lobby_patch(web_root: Path) -> int:
    index_html = web_root / "index.html"
    if not index_html.is_file():
        print(f"WARNING: Web root index.html not found ({index_html}); skipping Web Netplay Lobby.")
        return 0

    assets_dir = web_root / "assets"
    assets_dir.mkdir(parents=True, exist_ok=True)
    lobby_path = assets_dir / "romp-netplay-lobby.js"
    lobby_path.write_text(NETPLAY_LOBBY_JS, encoding="utf-8")

    # Clean up legacy path if present
    legacy = web_root / "netplay_lobby.js"
    if legacy.is_file():
        legacy.unlink()

    html = index_html.read_text(encoding="utf-8")
    if INDEX_SCRIPT_TAG not in html:
        backup = index_html.with_suffix(".html.netplay.bak")
        if not backup.exists():
            shutil.copy2(index_html, backup)
            print(f"Backup saved to {backup}")
        import re as _re
        html = _re.sub(
            r'<script src="/(?:assets/romp-netplay-lobby|netplay_lobby)\.js\?v=\d+" defer></script>',
            INDEX_SCRIPT_TAG,
            html,
        )
        if INDEX_SCRIPT_TAG not in html:
            if "</body>" in html:
                html = html.replace("</body>", f"  {INDEX_SCRIPT_TAG}\n</body>", 1)
            else:
                html = html.rstrip() + f"\n{INDEX_SCRIPT_TAG}\n"
        index_html.write_text(html, encoding="utf-8")
        print(f"SUCCESS: Injected Netplay Lobby button & WebRTC player into {index_html}.")
    else:
        print(f"OK: Updated {lobby_path} (script tag already present in {index_html}).")

    # RomM's internal nginx uses `gzip_static on;`, so browsers sending Accept-Encoding: gzip
    # receive `index.html.gz` instead of `index.html`. Keep `index.html.gz` in sync!
    index_gz = web_root / "index.html.gz"
    if index_gz.is_file():
        gz_bak = web_root / "index.html.gz.netplay.bak"
        if not gz_bak.exists():
            shutil.copy2(index_gz, gz_bak)
        index_gz.write_bytes(gzip.compress(html.encode("utf-8"), compresslevel=9))
        print(f"SUCCESS: Updated {index_gz} for nginx gzip_static.")
    return 0


def apply_patch(target: Path, api_target: Path, web_root: Path, skip_web: bool) -> int:
    rc = apply_token_patch(target)
    if rc != 0:
        return rc
    if not skip_web:
        rc = apply_rooms_api_patch(api_target)
        if rc != 0:
            return rc
        rc = apply_web_lobby_patch(web_root)
        if rc != 0:
            return rc
    print("Restart your RomM container/process to activate the changes.")
    return 0


def revert_patch(target: Path, api_target: Path, web_root: Path) -> int:
    reverted_any = False
    for fpath in (target, api_target):
        backup = fpath.with_suffix(fpath.suffix + ".bak")
        if backup.is_file():
            shutil.copy2(backup, fpath)
            backup.unlink()
            print(f"SUCCESS: Reverted {fpath} from backup.")
            reverted_any = True

    for lobby_path in (web_root / "assets" / "romp-netplay-lobby.js", web_root / "netplay_lobby.js"):
        if lobby_path.is_file():
            lobby_path.unlink()
            print(f"Removed {lobby_path}.")
            reverted_any = True

    index_html = web_root / "index.html"
    index_bak = index_html.with_suffix(".html.netplay.bak")
    if index_bak.is_file():
        shutil.copy2(index_bak, index_html)
        index_bak.unlink()
        print(f"SUCCESS: Reverted {index_html} from backup.")
        reverted_any = True

    index_gz = web_root / "index.html.gz"
    gz_bak = web_root / "index.html.gz.netplay.bak"
    if gz_bak.is_file():
        shutil.copy2(gz_bak, index_gz)
        gz_bak.unlink()
        print(f"SUCCESS: Reverted {index_gz} from backup.")
        reverted_any = True

    if not reverted_any:
        print("Nothing to revert (no backups found).", file=sys.stderr)
        return 1
    print("Restart your RomM container/process to restore original behavior.")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Patch stock RomM 5.5.x for RomP Netplay: Client Token Socket.IO auth, "
            "global /api/netplay/rooms endpoint, and browser Netplay Lobby + WebRTC Guest Player."
        )
    )
    parser.add_argument(
        "--target",
        type=Path,
        default=DEFAULT_TARGET,
        help=f"Path to sockets/netplay.py (default: {DEFAULT_TARGET})",
    )
    parser.add_argument(
        "--api-target",
        type=Path,
        default=DEFAULT_NETPLAY_API,
        help=f"Path to endpoints/netplay.py (default: {DEFAULT_NETPLAY_API})",
    )
    parser.add_argument(
        "--web-root",
        type=Path,
        default=DEFAULT_WEB_ROOT,
        help=f"Path to RomM web root (default: {DEFAULT_WEB_ROOT})",
    )
    parser.add_argument(
        "--token-only",
        action="store_true",
        help="Only patch Client Token Socket.IO auth (skip web Netplay Lobby button & player)",
    )
    parser.add_argument(
        "--revert",
        action="store_true",
        help="Restore all patched files from their .bak backups",
    )
    args = parser.parse_args()
    if args.revert:
        return revert_patch(args.target, args.api_target, args.web_root)
    return apply_patch(args.target, args.api_target, args.web_root, args.token_only)


if __name__ == "__main__":
    raise SystemExit(main())
