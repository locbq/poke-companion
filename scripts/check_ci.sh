#!/usr/bin/env bash
# Runs the exact checks executed by .github/workflows/ci.yml locally.
# Usage:
#   ./scripts/check_ci.sh               # Full CI parity (clippy + tests + release/install tests)
#   ./scripts/check_ci.sh --clippy-only # Fast strict clippy pass only (CLI-only + desktop)

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

CLIPPY_ONLY=0
for arg in "$@"; do
  case "$arg" in
    --clippy-only)
      CLIPPY_ONLY=1
      ;;
    -h|--help)
      sed -n '2,5p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 2
      ;;
  esac
done

step() {
  printf '\n==> %s\n' "$1"
}

step "Verify pinned Rust toolchain parity"
PINNED_VER="$(sed -n 's/^channel *= *"\([^"]*\)"/\1/p' rust-toolchain.toml | head -n 1)"
ACTIVE_VER="$(rustc --version | awk '{print $2}')"
echo "rust-toolchain.toml: ${PINNED_VER} | active rustc: ${ACTIVE_VER}"
if [[ -z "$PINNED_VER" ]]; then
  echo "ERROR: Could not parse channel from rust-toolchain.toml" >&2
  exit 1
fi
if [[ "$ACTIVE_VER" != "$PINNED_VER" ]]; then
  echo "ERROR: Active rustc ($ACTIVE_VER) does not match rust-toolchain.toml ($PINNED_VER)." >&2
  echo "Install/activate the pinned toolchain with: rustup show" >&2
  exit 1
fi
for wf in .github/workflows/ci.yml .github/workflows/release.yml; do
  if ! grep -q "dtolnay/rust-toolchain@${PINNED_VER}" "$wf"; then
    echo "ERROR: $wf does not match pinned toolchain ${PINNED_VER} in rust-toolchain.toml" >&2
    exit 1
  fi
done

step "1/5 Clippy (CLI-only, no desktop deps, locked, -D warnings)"
cargo clippy --locked --no-default-features --all-targets -- -D warnings

if [[ "$CLIPPY_ONLY" -eq 0 ]]; then
  step "2/5 Test suite (CLI-only, no desktop deps, locked)"
  cargo test --locked --no-default-features --all-targets
fi

step "3/5 Clippy (strict, default desktop, locked, -D warnings)"
cargo clippy --locked --all-targets -- -D warnings

if [[ "$CLIPPY_ONLY" -eq 0 ]]; then
  step "4/5 Test suite (default desktop, locked)"
  cargo test --locked --all-targets

  step "5/5 Release alignment & installer verification tests"
  python3 scripts/test_release_and_install.py
fi

# Remind developer/agent if platform-gated code changed since origin/master (macOS cannot compile Windows cfg branches).
if git rev-parse --verify origin/master >/dev/null 2>&1; then
  CFG_DIFF="$(git diff origin/master -- src/ tests/ | grep -E '^[+-].*#\[cfg(_attr)?\(' | grep -E 'unix|windows|macos|target_os' || true)"
  if [[ -n "$CFG_DIFF" ]]; then
    printf '\n[NOTE] Platform-gated #[cfg(...)] changes detected relative to origin/master.\n'
    printf '       Audit opposite-OS branches (Windows/Unix) for dead_code, unused_variables, and unused_imports.\n'
  fi
fi

printf '\nAll local CI checks passed!\n'
