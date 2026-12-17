# Migration: CLAUDE.md → AGENTS.md, and the lean Pi toolset

Date: 2026-12-18
Status: done

This doc records the migration of this repo's agent instructions from `CLAUDE.md` to
`AGENTS.md`, the Pi extension setup it now describes, and the removal of RTK. It is a
historical record; the live conventions are in `AGENTS.md`.

## 1. CLAUDE.md → AGENTS.md

`CLAUDE.md` was rewritten as `AGENTS.md` and then deleted.

Why `AGENTS.md`:

- **Pi** reads `AGENTS.md` natively (context-file discovery covers the working directory and
  its parents; see the Pi docs on configuration/context files).
- **Claude Code** reads `AGENTS.md` directly since v2.1.277 (v2.1.281+ for all session types,
  including Bedrock and telemetry-disabled sessions) — *but only when no `CLAUDE.md` exists* in
  the working directory or any parent. So the old file had to be **removed**, not kept as a
  shim: as long as `CLAUDE.md` exists, Claude Code reads that instead and ignores
  `AGENTS.md`. Keeping both also risked the two copies drifting apart.

One file now serves every coding agent (Pi, Claude Code, and anything else that follows the
AGENTS.md convention).

### What changed in the document content

Everything from the old `CLAUDE.md` was kept (release steps, the `.work/` plan-file
convention, all rules), plus:

- **New "Tools" section** codifying the Pi extension workflow (below).
- **Release steps updated**: step 4 is now an explicit user confirmation before the push
  (`ask_user_question` — the push is the point of no return); step 6 hands `gh run watch`
  and the post-release verification (Packages URL, AUR state) to a background `subagent`
  instead of blocking the session.
- **Long-tasks section**: notes the division of labour — `.work/` plan files remain the
  cross-session record; `pi-context-logbook` keeps the *current session* intact.
- **New rule**: never add `CLAUDE.md` back (it would shadow `AGENTS.md` for Claude Code).
- **RTK note**: removed 2026-12-18, do not reinstall.

## 2. Lean Pi toolset installed

Installed 2026-12-18 via `pi install npm:<pkg>`, following the recommendations of
<https://github.com/kunkun9527/my-lean-pi-setup>:

| Package | Version | Purpose |
| --- | --- | --- |
| `pi-context-view` | 0.10.0 | `/context` token breakdown; baseline measurement |
| `@ssk_dev/pi-docs-slim` | 0.4.2 | Pi's docs guidance on demand (`/pi`); ~350 tokens saved per request |
| `pi-context-logbook` | 0.4.4 | long-context management: background compaction (~200K), `recall`, `/ctx-status` |
| `@ssk_dev/pi-web-access-lean` | 0.48.0 | one `web_access` tool (search/fetch/verify) |
| `@ssk_dev/rpiv-todo-lean` | 2.16.0 | `todo` task tracking |
| `@ssk_dev/pi-subagents-lean` | 0.26.4 | one `subagent` tool (background, redirectable) |
| `@ssk_dev/rpiv-ask-user-question-lean` | 2.16.0 | `ask_user_question` multiple-choice prompts |

Pre-existing and kept: `@billjr99/pi-openai-compat` 1.1.59.

Deliberately skipped:

- `billion-context-pi-lean` — superseded by logbook; only one compaction extension may be
  active (logbook, pi-blackhole, billion-context fight over compaction).
- `pi-blackhole` — same reason.
- Upstream (non-lean) versions of any installed extension — tools would register twice.

Why: this repo's `.work/<topic>-plan.md` convention (commit `6760931`) is a manual response to
context pressure. The lean set splits that job — logbook absorbs within-session pressure while
plan files stay the cross-session record — and the four lean extensions add ~1,002 tokens of
always-on tool prompts where their pinned upstream versions would add 12,682 (measured on
Pi 1.4.0, `ceil(chars/4)`, in the my-lean-pi-setup repo). `pi-docs-slim` removes ~350 tokens
of docs guidance from every request.

## 3. RTK removed completely

RTK was removed from the machine on 2026-12-18:

- `~/.pi/agent/extensions/rtk.ts` — the Pi extension rewriting bash commands via `rtk rewrite`.
- The `PreToolUse` hook in `~/.claude/settings.json` running `rtk hook claude` (the
  `rtk init -g` side effect).
- `~/.local/bin/rtk` (binary, 13.8M) and `~/.local/share/rtk/` (history/recall databases, 9.2M).

Why: measurements published with my-lean-pi-setup (10 days, ~5,800 bash calls, ~2,600 rewritten):

- Real output savings were **9.7%**, vs the 48.6% `rtk gain` reported.
- 16 cases where plain `grep` found matches but rtk returned nothing or an error — the model
  reasons on truncated/empty results as if they were real.
- Common flags fail unsupported (`git stash -q`, `diff -u/-r/-q`, `find -not/-exec`, `du`).
- Hook-noise lines ("No hook installed — run `rtk init -g`") distracted the model.

The maintainer had observed the same class of problems locally. Caveat: the published numbers
came from a Windows + Git Bash environment, so the path-conversion failures may not apply on
Linux; the output-size findings are platform-independent.

## 4. Workflow mapping (summary)

| Repo workflow step | Before | After |
| --- | --- | --- |
| Release confirmation | implicit (push = release) | `ask_user_question` gate before the push |
| `gh run watch` + verify Packages/AUR | blocked the session | background `subagent` watches, verifies, reports |
| Multi-step tasks | plan-file checkboxes only | `todo` for live tracking; plan file stays the record |
| In-session recovery after compaction | re-read plan files | `recall` fetches original messages; plan files for cross-session |
| Bug triage (distro package changes) | ask user / guess | `web_access` research |
| GPUI vendor updates | hand-diff | `subagent` diffs upstream vs `vendor/gpui` |

Constraints recorded in `AGENTS.md`: no parallel cargo builds through subagents (target lock),
no concurrent edits to the same file, GUI testing stays user-only, `curl` is fine for single
known URLs.

## 5. Follow-ups

- After `/reload` (or restart): `/ctx-status` should start with `compaction: on` (logbook loaded).
- `/context` for a token baseline.
- Claude Code: `/memory` should list `AGENTS.md` (needs v2.1.277+, v2.1.281+ for all session
  types).