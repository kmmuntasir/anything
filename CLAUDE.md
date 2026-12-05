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

The site is `pages/index.html`: the workflow replaces `__VERSION__` and `__DATE__` and copies `assets/logo.svg`, `assets/social-preview.png` and `assets/screenshots/`. It is only redeployed by a release, so site changes go live with the next version.

It only releases when the tag `v<version>` does not exist yet. Watch it with `gh run watch`. After it finishes, check that `https://kmmuntasir.github.io/anything/dists/stable/main/binary-amd64/Packages` lists the new version.

## Rules

- Every push to `main` without `[skip ci]` releases if the version is new. Put `[skip ci]` in commits that must not trigger the workflow.
- This folder's file system ignores Unix permissions (`core.fileMode=false`). Mark new scripts executable in git with `git update-index --chmod=+x <file>`, or CI fails with exit code 126.
- APT signing uses the repo secrets `GPG_PRIVATE_KEY` and `GPG_PASSPHRASE` (Anything Release Key, fingerprint `3D10301AF0786A7DAF41E35D74414976393D531E`). The public key is `anything-archive-keyring.gpg`. Never replace that key: every installed user trusts it.
- `vendor/gpui` carries local patches marked `anything patch`. Keep them when updating GPUI.
- The GitHub social preview is `assets/social-preview.png` (1280×640). GitHub has no API for it: upload it by hand in Settings → General.
- Never send synthetic keyboard or mouse input (xdotool and the like) on the live desktop. Ask the user to test the GUI instead.
