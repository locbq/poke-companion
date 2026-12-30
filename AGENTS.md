# Agent Guidelines for `poke-companion`

## Mandatory Local Verification Before Commit or Push

1. **Always run `./scripts/check_ci.sh` before claiming local checks passed or pushing.**
   - Do **not** rely on `cargo test` or `cargo check` alone: GitHub CI enforces `-D warnings` across `--all-targets`, `--locked`, and **both** `--no-default-features` (CLI-only) and default (`desktop`) feature sets, plus `python3 scripts/test_release_and_install.py`.
   - Keep the repo pre-push hook enabled (`git config core.hooksPath .githooks`).
2. **Never add `[skip ci]` to commits that modify Rust code, `Cargo.toml`, `Cargo.lock`, or `scripts/`.**
   - `[skip ci]` is reserved exclusively for automated release-metadata commits (e.g. `CHANGELOG.md` / tag bump commits created by the Release workflow).
3. **Cross-platform `#[cfg(...)]` discipline (macOS vs. Windows):**
   - Local macOS runs do **not** compile `#[cfg(target_os = "windows")]` or `#[cfg(not(unix))]` branches.
   - Whenever you add or edit code guarded by `#[cfg(unix)]`, `#[cfg(windows)]`, `#[cfg(target_os = "...")]`, or `#[cfg(feature = "...")]`, explicitly check the opposite branch for:
     - `dead_code` (enums, variants, structs, fields, helper functions only constructed on one OS),
     - `unused_variables` (test/setup bindings declared outside a `#[cfg(unix)]` block),
     - `unused_imports`.
   - Prefer moving OS-only setup inside the `#[cfg(...)]` block, or gating suppression tightly with `#[cfg_attr(not(unix), allow(dead_code))]` rather than a blanket `#[allow(dead_code)]`.
4. **Verify GitHub Actions after pushing:**
   - Check `gh run list --workflow CI --limit 3` after pushing to confirm both `macos-latest` and `windows-latest` pass.
