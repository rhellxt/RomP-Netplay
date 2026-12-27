#!/usr/bin/env python3
"""Tests for guard.py. Run by `make docs-check`."""

import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).parent))

import guard  # noqa: E402

BIG = "crates/romp-app/ui/app.slint"


def refused(name: str, **args: object) -> bool:
    event = {"hookEventName": "PreToolUse", "cwd": str(guard.ROOT)}
    result = guard.answer({**event, "toolCall": {"name": name, "args": args}})
    assert result == {} or result["decision"] == "deny"
    return bool(result)


class Guard(unittest.TestCase):
    def test_commands_refused(self) -> None:
        for command in [
            f"cat {BIG}",
            f"cd . && cat -n {BIG}",
            "cargo test -p romp-netplay --locked",
            "ROMP_NETPLAY_DISABLE_HW=1 cargo test 2>&1",
            "cargo +nightly clippy --workspace",
            "git status\ncargo build",
            "LC_ALL=C make check",
            "scripts/build.sh --run",
        ]:
            self.assertTrue(refused("run_command", CommandLine=command), command)

    def test_commands_let_through(self) -> None:
        for command in [
            "cat GEMINI.md",
            f"cat {BIG} | head -n 20",
            f"grep -n 'component Card' {BIG}",
            "cat /etc/passwd",
            "cargo fmt --all --check",
            "cargo test 2>&1 | tail -n 20",
            "mkdir -p logs; cargo test >logs/last.log 2>&1 && echo ok || { tail logs/last.log; false; }",
            "make docs-check",
            'git commit -m "Fix it; cargo test passes"',
            "cat > note <<'END'\ncargo test\nEND",
            "cargo test --help",
            "echo 'unclosed",
            "",
        ]:
            self.assertFalse(refused("run_command", CommandLine=command), command)

    def test_reads(self) -> None:
        big = str(guard.ROOT / BIG)
        self.assertTrue(refused("read_file", Path=big))
        self.assertTrue(refused("read_file", Path=big, StartLine=1, EndLine=2000))
        self.assertFalse(refused("read_file", Path=big, StartLine=900, EndLine=1050))
        self.assertFalse(refused("read_file", Path=str(guard.ROOT / "GEMINI.md")))
        self.assertFalse(refused("read_file", Path="/nowhere"))

    def test_stop_asks_only_once(self) -> None:
        event = {"hookEventName": "Stop", "terminationReason": "NO_TOOL_CALL"}
        self.assertEqual(guard.answer({**event, "continuationActive": True}), {})
        self.assertEqual(guard.answer({**event, "terminationReason": "USER_CANCELED"}), {})


if __name__ == "__main__":
    unittest.main()
