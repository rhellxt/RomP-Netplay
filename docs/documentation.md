# Maintaining the documentation

How to record what a session learned without making every later session more expensive.

## What each place costs

| Place | Loaded | Limit | Belongs there |
|---|---|---|---|
| `GEMINI.md` | every turn of every session | 9,000 bytes | rules, commands and invariants most tasks need |
| `.agents/rules/*.md` | when the agent follows the link in `GEMINI.md` | 4,000 bytes each | rules for one kind of file |
| `docs/*.md` | when a task calls for the page | 8,000 bytes each | everything else |
| `docs/release-notes.md` | only its *Unreleased* part | none | history |
| `CLAUDE.md` | every turn, in Claude Code | 600 bytes | only the import of `GEMINI.md` |

`make docs-check` (`scripts/check_docs.py`) enforces the limits, and also that links and anchors work,
every page is in the index, `GEMINI.md` imports nothing and links to every rule file, and every file
and symbol in the [code map](code-map.md) exists. CI runs it. Antigravity cuts a rule file at 24,000 bytes without
warning, so the end of a longer `GEMINI.md` would be lost.

## What the hooks enforce

In Antigravity, `.agents/hooks.json` runs `.agents/hooks/guard.py`, which:

- refuses to read more than 500 lines of a file at once, and `cat` of a longer one;
- refuses `cargo` and `make` builds, tests and checks whose output doesn't go to a file or a pipe;
- runs the documentation check when the agent finishes with changes, and once per turn asks it to fix
  what fails.

The refusal says what to run instead. The hook lets through whatever it can't understand, and never
approves a command by itself. If it refuses something reasonable, fix the rule and add the case to
`test_guard.py`, which `make docs-check` runs. To turn it off, set `"enabled": false` in `hooks.json`.
Other tools don't run it; there, the rules in `GEMINI.md` apply.

## Where a new fact goes

| What was learned | Where |
|---|---|
| Where some code lives | a row or symbol in [code-map.md](code-map.md) |
| Why something behaves as it does | the page about that subject |
| A symptom and its remedy | [troubleshooting.md](troubleshooting.md) |
| A mistake that breaks something if repeated | *Invariants* in `GEMINI.md` |
| A rule for one kind of file | `.agents/rules/*.md`, with `trigger: glob` |
| A correction from the developer that applies to every task | *Working rules* in `GEMINI.md` |
| Something the code, `--help` or `git log` already says plainly | nowhere |
| Something that only matters to the current task | nowhere |

## Writing it

1. Check it against the code. Document what the code does, not what is intended.
2. Look for a line that already covers it (`grep -n`) and correct that one instead of adding another.
3. State each fact once; elsewhere, link to it. In `GEMINI.md`, never use an `@file` import: it loads
   the whole file every turn. `GEMINI.md` has to link to each rule file and say when to read it: `agy` 1.6.2 was tested and
   doesn't load them by their `globs`.
4. Write the rule and, if it isn't obvious, its reason in a few words. Name files and symbols, not
   line numbers, which go stale.
5. Say in the index what task a page is for, so the others can skip it.

## When a limit is reached

Shorten; don't raise the limit. In this order: delete what is outdated or duplicated, merge entries
that say the same, move detail from `GEMINI.md` to a
rule file or a page, split a page by task (and add the new one
to the index). Never drop a rule or an invariant to make room: move it and leave a link.

## After fixing a problem

1. In [Known problems](troubleshooting.md#known-problems), remove the entry if nobody is affected any
   more. If older versions still are, keep it and say which version fixes it and what those users
   have to do. Update the "Checked on" date after checking the other entries too.
2. Correct the symptom tables in `troubleshooting.md`, and the short one in `README.md`, if the cause
   or the remedy changed.
3. Update the page that describes the behavior. Change `GEMINI.md` only if a rule, command, path or
   invariant changed; if the problem could come back, add an invariant.
4. Add the fix to `[Unreleased]` in `CHANGELOG.md` if users would notice it.
