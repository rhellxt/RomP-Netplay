#!/usr/bin/env python3
"""Antigravity hook: refuses what floods the context, and checks the documentation at the end.

Explained in docs/documentation.md. In doubt it lets the call through: `{}` leaves the tool's normal
permission prompts in place, while an explicit "allow" could skip them.
"""

import json
import re
import shlex
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MAX_LINES = 500
SEPARATORS = {";", "&&", "||", "&", "\n", "(", ")", "{", "}", "do", "then"}
NOISY_CARGO = {"build", "b", "test", "t", "clippy", "check", "c"}
NOISY_MAKE = {"check", "clippy", "test", "build", "dist"}
QUIET_FORM = (
    "mkdir -p logs; <command> >logs/last.log 2>&1 && echo ok || "
    "{ tail -n 40 logs/last.log; false; }"
)


def line_count(path: str, cwd: str) -> int:
    """Lines of a text file in this repository; 0 for anything else."""
    try:
        file = (Path(cwd or ROOT) / path).resolve()
        if not file.is_relative_to(ROOT) or not file.is_file():
            return 0
        data = file.read_bytes()
    except (OSError, ValueError):
        return 0
    return 0 if b"\0" in data[:8192] else data.count(b"\n")


def too_long(path: str, lines: int) -> str:
    return (
        f"{path} has {lines} lines. Find the symbol in docs/code-map.md, `grep -n` it, and read a "
        f"range of about 150 lines around it (at most {MAX_LINES})."
    )


def check_read(args: dict, cwd: str) -> str | None:
    path = str(args.get("Path") or "")
    lines = line_count(path, cwd)
    if lines <= MAX_LINES:
        return None
    start = int(args.get("StartLine") or 1)
    end = min(int(args.get("EndLine") or lines), lines)
    return too_long(path, lines) if end - start >= MAX_LINES else None


def segments(command: str) -> list[list[str]]:
    """The simple commands in a command line, with quotes respected."""
    lexer = shlex.shlex(command, posix=True, punctuation_chars=";&|()<>\n")
    lexer.whitespace = " \t\r"
    lexer.whitespace_split = True
    lexer.commenters = ""
    found: list[list[str]] = [[]]
    for token in lexer:
        if token in SEPARATORS or not token.strip("\n;"):
            found.append([])
        else:
            found[-1].append(token)
    return [words for words in found if words]


def check_command(command: str, cwd: str) -> str | None:
    command = re.sub(r"\d>&\d", " ", command)
    # Text in a heredoc isn't a command, and output that goes to a file or a pipe is already short.
    if "<<" in command:
        return None
    try:
        parts = segments(command)
    except ValueError:  # Unclosed quotes: let the shell complain.
        return None
    if any(token[0] in "|<>" for words in parts for token in words if token):
        return None
    for words in parts:
        while words and re.fullmatch(r"(\w+=.*|env|time|command)", words[0], re.S):
            words = words[1:]
        if not words:
            continue
        name = Path(words[0]).name
        options = [word for word in words[1:] if not word.startswith(("+", "-"))]
        if name == "cat":
            for path in options:
                if (lines := line_count(path, cwd)) > MAX_LINES:
                    return too_long(path, lines)
        noisy = (
            (name == "cargo" and options[:1] and options[0] in NOISY_CARGO)
            or (name == "make" and NOISY_MAKE.intersection(options))
            or name == "build.sh"
        )
        if noisy and not {"--help", "-h", "--version"}.intersection(words):
            return f"The output of this command is long. Run it as: {QUIET_FORM}"
    return None


def git(*args: str) -> str:
    done = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, timeout=10)
    return done.stdout.strip() if done.returncode == 0 else ""


def check_stop(event: dict) -> str | None:
    # Asks once per turn, and only when the agent finished by itself and there is work to check.
    if event.get("continuationActive") or event.get("terminationReason") != "NO_TOOL_CALL":
        return None
    if not git("status", "--porcelain") and not git("rev-list", "-n", "1", "@{upstream}..HEAD"):
        return None
    script = ROOT / "scripts/check_docs.py"
    if not script.is_file():
        return None
    done = subprocess.run([sys.executable, script], capture_output=True, text=True, timeout=15)
    if done.returncode == 0:
        return None
    return (
        "`make docs-check` fails, and CI would too. Fix what your changes caused; if something isn't "
        f"yours, leave it and tell the developer.\n{done.stderr[-1500:]}"
    )


def answer(event: dict) -> dict:
    if event.get("hookEventName") == "Stop":
        reason = check_stop(event)
        return {"decision": "continue", "reason": reason} if reason else {}
    call = event.get("toolCall") or {}
    args = call.get("args") or {}
    cwd = str(event.get("cwd") or "")
    reason = None
    if call.get("name") == "read_file":
        reason = check_read(args, cwd)
    elif call.get("name") == "run_command":
        reason = check_command(str(args.get("CommandLine") or ""), cwd)
    return {"decision": "deny", "reason": reason} if reason else {}


def main() -> None:
    try:
        result = answer(json.load(sys.stdin))
    except Exception as err:  # A broken hook must never stop the work.
        print(f"guard.py: {err}", file=sys.stderr)
        result = {}
    print(json.dumps(result))


if __name__ == "__main__":
    main()
