# Anything

Instant file-name search for Linux (Rust + GPUI), in the spirit of voidtools Everything.
See README.md for features and how it works.

## Publishing a release

1. Raise `version` in `Cargo.toml` (semver), then run `cargo build --release` so `Cargo.lock` follows.
2. Add a `## [x.y.z] - YYYY-MM-DD` section at the top of `CHANGELOG.md`; it becomes the release notes.
3. Run `cargo test --release`.
4. Confirm with the user that the version is final (Pi: `ask_user_question`) — the push below is the point of no return.
5. Commit and push to `main` **without** `[skip ci]` in the commit message.
6. Hand the wait to a background `subagent` (Pi): `gh run watch`, then verify that
   `https://kmmuntasir.github.io/anything/dists/stable/main/binary-amd64/Packages` lists the new
   version and report back. Do not block the session on `gh run watch`.

The push runs `.github/workflows/release.yml`:
- It builds `dist/anything_<version>_amd64.deb` with `scripts/build-deb.sh`.
- It publishes the GitHub release `v<version>`.
- It rebuilds the signed APT repository on the `gh-pages` branch, served at https://kmmuntasir.github.io/anything/.
- It updates the AUR package `anything-bin` from `packaging/aur/PKGBUILD` (setting `pkgver` and `sha256sums`), when the repo secret `AUR_SSH_PRIVATE_KEY` is set. Run the workflow by hand (`gh workflow run release.yml`) to push an already released version to the AUR.

The site is `pages/index.html`: the workflow replaces `__VERSION__` and `__DATE__` and copies `assets/logo.svg`, `assets/social-preview.png` and `assets/screenshots/`. It is only redeployed by a release, so site changes go live with the next version.

It only releases when the tag `v<version>` does not exist yet.

## Long tasks: keep state in files

The conversation context is limited, so for any multi-step task keep the working state on disk instead:

- Write the plan — design, decisions with their reasons, and a checkbox todo list — to
  `.work/<topic>-plan.md` (the folder is gitignored) before implementing, and tick items off
  in the file as you go.
- After an interruption, a detour, or when context feels tight, re-read that file to recover
  state instead of reconstructing it from the conversation.
- Keep bulky output out of the conversation: redirect run/build/test logs and debug dumps to
  files under `.work/` and read back only the parts you need (`tail`, `rg`). Prefer targeted
  `rg -n`/`sed -n` over dumping whole files.
- Verify at each milestone (build/test after each coherent piece), not only at the end, so a
  mistake is found while it's still small.
- Delete `.work/` contents when the task ships if they hold no lasting value; the plan doc is
  worth keeping until the work is merged.

These files are the cross-session record. Within a session, Pi's `pi-context-logbook` extension
keeps the conversation itself intact (see Tools) — it complements the files, it does not replace them.

## Tools (Pi extensions on this machine)

Lean variants are installed; never install the upstream versions alongside them — the tools would
register twice.

- `pi-context-logbook` — compacts long sessions in the background (~200K) and keeps every original
  message; `recall` searches them or fetches them by message number. Check state with `/ctx-status`.
  Never add a second compaction extension (billion-context-pi, pi-blackhole) on top of it.
- `subagent` (`pi-subagents-lean`) — run long or parallel work in the background: watching the
  release run and verifying the APT repo/AUR afterwards, `makepkg`/namcap tests in the arch docker,
  diffing `vendor/gpui` against upstream. Constraints: subagents share the worktree and the cargo
  target lock — never run parallel `cargo build`/`cargo test` through them, and never let two of
  them edit the same file. They cannot test the GUI either (see Rules).
- `todo` (`rpiv-todo-lean`) — track multi-step work live (release steps, multi-feature tasks). The
  `.work/` plan file stays the durable record; the todo list is the execution view.
- `ask_user_question` (`rpiv-ask-user-question-lean`) — structured multiple-choice questions at
  decision points: confirm before an irreversible release push; collect GUI-test feedback.
- `web_access` (`pi-web-access-lean`) — web search and fetches for research: distro package changes
  (the polkit-1 → polkitd class of bug), upstream GPUI releases, AUR package state. For a single
  known URL, plain `curl` is fine.
- `/context` (`pi-context-view`) — token breakdown of the prompt. `/pi` (`pi-docs-slim`) — Pi's
  built-in docs guidance loads on demand instead of with every request.
- RTK was removed on 2026-12-18 (measured: ~10% real savings vs ~49% claimed, silent wrong
  rewrites — see `docs/agents-md-migration.md`). Do not reinstall it or its hooks.

## Rules

- This file is the single agent-instruction file: Pi and Claude Code both read `AGENTS.md`. Never
  add `CLAUDE.md` back — Claude Code stops reading `AGENTS.md` when one exists.
- Every push to `main` without `[skip ci]` releases if the version is new. Put `[skip ci]` in commits that must not trigger the workflow.
- This folder's file system ignores Unix permissions (`core.fileMode=false`). Mark new scripts executable in git with `git update-index --chmod=+x <file>`, or CI fails with exit code 126.
- APT signing uses the repo secrets `GPG_PRIVATE_KEY` and `GPG_PASSPHRASE` (Anything Release Key, fingerprint `3D10301AF0786A7DAF41E35D74414976393D531E`). The public key is `anything-archive-keyring.gpg`. Never replace that key: every installed user trusts it.
- `vendor/gpui` carries local patches marked `anything patch`. Keep them when updating GPUI.
- The GitHub social preview is `assets/social-preview.png` (1280×640). GitHub has no API for it: upload it by hand in Settings → General.
- Never send synthetic keyboard or mouse input (xdotool and the like) on the live desktop. Ask the user to test the GUI instead.