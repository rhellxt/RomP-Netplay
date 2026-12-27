#!/usr/bin/env python3
"""Checks the documentation AI models load: size, links, index and code map.

Rules and remedies: docs/documentation.md. Prints one line when all is well.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GUIDE = "GEMINI.md"
CODE_MAP = "docs/code-map.md"
LIMITS = {GUIDE: 9_000, "CLAUDE.md": 600}
PAGE_LIMIT = 8_000
RULE_LIMIT = 4_000
NO_LIMIT = {"docs/release-notes.md"}
LINKS_ONLY = ["README.md", "CONTRIBUTING.md"]

problems: list[str] = []


def read(name: str) -> str:
    try:
        return (ROOT / name).read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as err:
        problems.append(f"{name}: can't be read ({err})")
        return ""


def without_fences(text: str) -> str:
    return re.sub(r"^ *```.*?^ *```", "", text, flags=re.M | re.S)


def without_code(text: str) -> str:
    return re.sub(r"`[^`\n]*`", "", without_fences(text))


def anchors(text: str) -> set[str]:
    """The anchors GitHub gives the headings."""
    found: set[str] = set()
    for heading in re.findall(r"^#+ +(.+?) *$", without_fences(text), flags=re.M):
        heading = re.sub(r"\[([^]]*)\]\([^)]*\)", r"\1", heading)
        base = re.sub(r"[^\w\- ]", "", heading.lower()).replace(" ", "-")
        slug, n = base, 0
        while slug in found:
            n += 1
            slug = f"{base}-{n}"
        found.add(slug)
    return found


def check_size(name: str, text: str) -> None:
    limit = LIMITS.get(name, RULE_LIMIT if name.startswith(".agents/") else PAGE_LIMIT)
    size = len(text.encode())
    if name not in NO_LIMIT and size > limit:
        problems.append(
            f"{name}: {size} bytes, over its limit of {limit}. Shorten it or move detail; "
            "don't raise the limit (docs/documentation.md, When a limit is reached)."
        )


def check_links(name: str, text: str) -> None:
    for target in re.findall(r"\]\(([^)\s]+)\)", without_code(text)):
        if re.match(r"[a-z]+:", target):
            continue
        path, _, anchor = target.partition("#")
        file = (ROOT / name).parent / path if path else ROOT / name
        if not file.exists():
            problems.append(f"{name}: broken link to {target}")
        elif anchor and file.suffix == ".md":
            if anchor not in anchors(file.read_text(encoding="utf-8")):
                problems.append(f"{name}: no heading for the link {target}")


def check_code_map(text: str) -> None:
    for line in text.splitlines():
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if not line.startswith("|") or len(cells) != 3:
            continue
        files = re.findall(r"`([^`]+)`", cells[1])
        sources = []
        for name in files:
            if (ROOT / name).is_file():
                sources.append((ROOT / name).read_text(encoding="utf-8"))
            else:
                problems.append(f"{CODE_MAP}: {name} doesn't exist")
        for symbol in re.findall(r"`([^`]+)`", cells[2]):
            if sources and not any(symbol in source for source in sources):
                problems.append(f"{CODE_MAP}: `{symbol}` isn't in {', '.join(files)}")


def main() -> int:
    pages = sorted(f"docs/{page.name}" for page in (ROOT / "docs").glob("*.md"))
    rules = sorted(f".agents/rules/{rule.name}" for rule in (ROOT / ".agents/rules").glob("*.md"))
    texts = {name: read(name) for name in [*LIMITS, *pages, *rules, *LINKS_ONLY]}

    for name in [*LIMITS, *pages, *rules]:
        check_size(name, texts[name])
    for name, text in texts.items():
        check_links(name, text)
    for page in pages:
        if f"| [{page}]({page}) |" not in texts[GUIDE]:
            problems.append(f"{GUIDE}: {page} is missing from the documentation index")
    for rule in rules:
        if not texts[rule].startswith("---\ntrigger: "):
            problems.append(f"{rule}: has to start with its trigger (docs/documentation.md)")
        if f"]({rule})" not in texts[GUIDE]:
            problems.append(f"{GUIDE}: doesn't link to {rule}, which only Antigravity loads by itself")
    for target in re.findall(r"(?:^|\s)@(\S+\.md)", without_code(texts[GUIDE])):
        problems.append(f"{GUIDE}: importing {target} loads it on every turn; link to it instead")
    check_code_map(texts.get(CODE_MAP, ""))

    for problem in problems:
        print(problem, file=sys.stderr)
    if not problems:
        size = len(texts[GUIDE].encode())
        print(f"Documentation OK ({GUIDE}: {size} of {LIMITS[GUIDE]} bytes)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
