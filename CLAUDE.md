# Anything

Instant file-name search for Linux (Rust + GPUI), in the spirit of voidtools Everything.
See README.md for features and how it works.

## Publishing a release

1. Raise `version` in `Cargo.toml` (semver), then run `cargo build --release` so `Cargo.lock` follows.
2. Add a `## [x.y.z] - YYYY-MM-DD` section at the top of `CHANGELOG.md`; it becomes the release notes.
3. Run `cargo test --release`.
4. Commit and push to `main` **without** `[skip ci]` in the commit message.

The push runs `.github/workflows/release.yml`:
- It builds `dist/anything_<version>_amd64.deb` with `scripts/build-deb.sh`.
- It publishes the GitHub release `v<version>`.
- It rebuilds the signed APT repository on the `gh-pages` branch, served at https://kmmuntasir.github.io/anything/.
- It updates the AUR package `anything-bin` from `packaging/aur/PKGBUILD` (setting `pkgver` and `sha256sums`), when the repo secret `AUR_SSH_PRIVATE_KEY` is set. Run the workflow by hand (`gh workflow run release.yml`) to push an already released version to the AUR.

The site is `pages/index.html`: the workflow replaces `__VERSION__` and `__DATE__` and copies `assets/logo.svg`, `assets/social-preview.png` and `assets/screenshots/`. It is only redeployed by a release, so site changes go live with the next version.

It only releases when the tag `v<version>` does not exist yet. Watch it with `gh run watch`. After it finishes, check that `https://kmmuntasir.github.io/anything/dists/stable/main/binary-amd64/Packages` lists the new version.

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
  mistake is found while it is still small.
- Delete `.work/` contents when the task ships if they hold no lasting value; the plan doc is
  worth keeping until the work is merged.

## Rules

- Every push to `main` without `[skip ci]` releases if the version is new. Put `[skip ci]` in commits that must not trigger the workflow.
- This folder's file system ignores Unix permissions (`core.fileMode=false`). Mark new scripts executable in git with `git update-index --chmod=+x <file>`, or CI fails with exit code 126.
- APT signing uses the repo secrets `GPG_PRIVATE_KEY` and `GPG_PASSPHRASE` (Anything Release Key, fingerprint `3D10301AF0786A7DAF41E35D74414976393D531E`). The public key is `anything-archive-keyring.gpg`. Never replace that key: every installed user trusts it.
- `vendor/gpui` carries local patches marked `anything patch`. Keep them when updating GPUI.
- The GitHub social preview is `assets/social-preview.png` (1280×640). GitHub has no API for it: upload it by hand in Settings → General.
- Never send synthetic keyboard or mouse input (xdotool and the like) on the live desktop. Ask the user to test the GUI instead.
