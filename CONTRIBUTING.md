# Contributing to Poke Companion

Thanks for your interest in contributing to **Poke Companion**! Contributions from both developers and Pokémon fans—bug fixes, new AI app connectors, UI polish, documentation, and cross-platform testing—are welcome.

## Development Setup

### Prerequisites
- **Rust (stable, edition 2024):** Install via [rustup.rs](https://rustup.rs/)
- **macOS 12+** or **Windows 10/11** (Linux also builds for CLI & desktop testing)
- **Python 3** (optional, used by `scripts/build_macos_app.sh` to generate the `.icns` icon)

### Building & Running Locally
```bash
git clone https://github.com/locbq/poke-companion.git
cd poke-companion

# Enable the pre-push hook so local pushes always match GitHub CI
git config core.hooksPath .githooks

# Run the exact CI suite locally (CLI-only + desktop strict clippy, tests, and release/install tests)
./scripts/check_ci.sh

# Or run individual checks during iteration:
cargo clippy --locked --no-default-features --all-targets -- -D warnings
cargo test --locked --no-default-features --all-targets
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets

# Launch the native GUI
cargo run --bin poke-gui

# Or run the clean CLI dashboard
cargo run --bin poke -- --cli
```

### Building the macOS `.app` / `.dmg` Bundle Locally
```bash
./scripts/build_macos_app.sh
open dist/PokeCompanion.app
```

## Commit Conventions & Releases

Releases are published manually via the **Release** GitHub Actions workflow (`workflow_dispatch` on `master`), which **bumps the semantic version** based on commit messages since the previous tag (or publishes the `Cargo.toml` version on the initial release) and generates human-readable release notes:

| Commit Prefix | SemVer Bump | Example |
| --- | --- | --- |
| `feat!:` or `BREAKING CHANGE` | **Major** (`1.0.0` → `2.0.0`) | `feat!: redesign save database schema` |
| `feat:` or `feat(scope):` | **Minor** (`1.0.0` → `1.1.0`) | `feat(gui): add dark/light theme selector` |
| `fix:`, `perf:`, `docs:`, `refactor:`, `chore:`, etc. | **Patch** (`1.0.0` → `1.0.1`) | `fix(macos): keep hover card inside portrait monitor` |

Writing clear, descriptive commit subjects (and optional bodies describing the *user-visible* change) helps the automated release notes generator produce great summaries for end users.

## Pull Request Checklist

- [ ] `cargo clippy --all-targets -- -D warnings` passes with zero warnings.
- [ ] `cargo test --all-targets` passes cleanly.
- [ ] New GUI text avoids glyphs missing from `egui`'s default font (verified automatically by `egui_default_fonts_support_all_gui_unicode_symbols`).
- [ ] Platform-specific code is cleanly gated with `#[cfg(target_os = "...")]` so both macOS and Windows CI jobs stay green.
- [ ] Privacy guarantee preserved: no API keys, no keystroke logging, and no OS Accessibility/Screen Recording permission prompts.
