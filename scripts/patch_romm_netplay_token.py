#!/usr/bin/env python3
"""Patch stock RomM 5.5.x `/backend/endpoints/sockets/netplay.py` so `/netplay/socket.io`
accepts RomM Client Tokens (`rmm_...`) and OAuth Bearer tokens in addition to browser
session cookies.

This allows native clients like RomP Netplay to open and join Netplay rooms using their
existing paired Client Token without asking for the user's RomM username/password.

Usage inside a running RomM Docker container:
    docker exec -i <romm_container> python3 - < scripts/patch_romm_netplay_token.py
    docker restart <romm_container>

To revert:
    docker exec -i <romm_container> python3 - --revert < scripts/patch_romm_netplay_token.py
    docker restart <romm_container>
"""

from __future__ import annotations

import argparse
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


def apply_patch(target: Path) -> int:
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
    print("Restart your RomM container/process to activate the change.")
    return 0


def revert_patch(target: Path) -> int:
    backup = target.with_suffix(target.suffix + ".bak")
    if not backup.is_file():
        print(f"ERROR: Backup file not found: {backup}", file=sys.stderr)
        return 1
    shutil.copy2(backup, target)
    backup.unlink()
    print(f"SUCCESS: Reverted {target} from backup.")
    print("Restart your RomM container/process to restore original behavior.")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Patch RomM 5.5.x netplay.py to accept Client Tokens on /netplay/socket.io."
    )
    parser.add_argument(
        "--target",
        type=Path,
        default=DEFAULT_TARGET,
        help=f"Path to netplay.py (default: {DEFAULT_TARGET})",
    )
    parser.add_argument(
        "--revert",
        action="store_true",
        help="Restore netplay.py from its .bak backup",
    )
    args = parser.parse_args()
    return revert_patch(args.target) if args.revert else apply_patch(args.target)


if __name__ == "__main__":
    raise SystemExit(main())
