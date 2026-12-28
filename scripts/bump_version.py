#!/usr/bin/env python3
"""
Smart SemVer version bumper for Poke Companion CI.

Inspects commit messages since the latest `v*` git tag:
  - `BREAKING CHANGE` or `<type>!:` (e.g. `feat!:`) -> major bump
  - `feat:` or `feat(...):`                         -> minor bump
  - anything else                                   -> patch bump

Updates the root package version in both `Cargo.toml` and `Cargo.lock` (when present)
and can verify that only the intended root package version lines changed.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = ROOT / "Cargo.toml"
CARGO_LOCK = ROOT / "Cargo.lock"
PACKAGE_NAME = "poke-cli-wrapper"
VERSION_RE = re.compile(r'^(version\s*=\s*")(\d+\.\d+\.\d+)(")\s*$', re.MULTILINE)
LOCK_ROOT_PKG_RE = re.compile(
    rf'(\[\[package\]\]\r?\nname\s*=\s*"{re.escape(PACKAGE_NAME)}"\r?\nversion\s*=\s*")(\d+\.\d+\.\d+)(")',
    re.MULTILINE,
)


def run_git(*args: str, cwd: Path = ROOT, allow_fail: bool = False) -> str:
    res = subprocess.run(
        ["git", *args],
        cwd=cwd,
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        if allow_fail:
            return ""
        detail = (res.stderr or res.stdout).strip()
        raise RuntimeError(f"git {' '.join(args)} failed (exit {res.returncode}): {detail}")
    return res.stdout.strip()


def read_cargo_version(path: Path = CARGO_TOML) -> tuple[int, int, int]:
    text = path.read_text(encoding="utf-8")
    # Match the first `version = "X.Y.Z"` inside `[package]`
    m = VERSION_RE.search(text)
    if not m:
        raise RuntimeError(f"Could not locate package version in {path}")
    return tuple(int(part) for part in m.group(2).split("."))  # type: ignore[return-value]


def _verify_single_version_line_diff(
    before: str,
    after: str,
    expected_new_version: str,
    label: str,
) -> None:
    before_lines = before.splitlines()
    after_lines = after.splitlines()
    if len(before_lines) != len(after_lines):
        raise RuntimeError(f"Unexpected line-count change in {label}")
    diffs = [
        (idx + 1, b, a)
        for idx, (b, a) in enumerate(zip(before_lines, after_lines))
        if b != a
    ]
    if len(diffs) > 1:
        raise RuntimeError(
            f"Expected at most 1 version line to change in {label}, found {len(diffs)} diffs"
        )
    if len(diffs) == 1:
        line_no, old_line, new_line = diffs[0]
        if f'"{expected_new_version}"' not in new_line or not new_line.lstrip().startswith(
            "version"
        ):
            raise RuntimeError(
                f"Unexpected diff in {label}:{line_no}: {old_line!r} -> {new_line!r}"
            )


def write_cargo_version(
    new_ver: str,
    path: Path = CARGO_TOML,
    verify_diff: bool = False,
) -> bool:
    before = path.read_text(encoding="utf-8")
    updated, count = VERSION_RE.subn(rf"\g<1>{new_ver}\g<3>", before, count=1)
    if count != 1:
        raise RuntimeError(f"Failed to update version in {path}")
    if verify_diff:
        _verify_single_version_line_diff(before, updated, new_ver, str(path))
    if updated == before:
        return False
    path.write_text(updated, encoding="utf-8")
    return True


def write_lock_version(
    new_ver: str,
    path: Path = CARGO_LOCK,
    verify_diff: bool = False,
) -> bool:
    if not path.exists():
        return False
    before = path.read_text(encoding="utf-8")
    matches = LOCK_ROOT_PKG_RE.findall(before)
    if len(matches) != 1:
        raise RuntimeError(
            f"Failed to locate unique root package '{PACKAGE_NAME}' version in {path} (matches={len(matches)})"
        )
    updated, count = LOCK_ROOT_PKG_RE.subn(rf"\g<1>{new_ver}\g<3>", before)
    if count != 1:
        raise RuntimeError(
            f"Failed to locate unique root package '{PACKAGE_NAME}' version in {path} (matches={count})"
        )
    if verify_diff:
        _verify_single_version_line_diff(before, updated, new_ver, str(path))
    if updated == before:
        return False
    path.write_text(updated, encoding="utf-8")
    return True


def latest_version_tag() -> str:
    tags = run_git("tag", "--list", "v*", "--sort=-v:refname").splitlines()
    for tag in tags:
        tag = tag.strip()
        if re.fullmatch(r"v\d+\.\d+\.\d+", tag):
            return tag
    return ""


def tag_exists(tag: str) -> bool:
    return bool(run_git("rev-parse", "-q", "--verify", f"refs/tags/{tag}", allow_fail=True))


def commits_since(prev_tag: str) -> list[str]:
    rev_range = f"{prev_tag}..HEAD" if prev_tag else "HEAD"
    raw = run_git("log", rev_range, "--format=%s%n%b%x1e")
    if not raw:
        return []
    return [c.strip() for c in raw.split("\x1e") if c.strip()]


BREAKING_HEADER_RE = re.compile(r"^[a-zA-Z0-9_-]+(\([^)]*\))?!:")
BREAKING_FOOTER_RE = re.compile(r"^BREAKING[ -]CHANGE:\s+", re.MULTILINE)
FEAT_HEADER_RE = re.compile(r"^feat(\([^)]*\))?:", re.IGNORECASE)


def detect_bump_kind(commits: list[str]) -> str:
    bump = "patch"
    for msg in commits:
        first_line = msg.splitlines()[0] if msg else ""
        if BREAKING_HEADER_RE.match(first_line) or BREAKING_FOOTER_RE.search(msg):
            return "major"
        if FEAT_HEADER_RE.match(first_line):
            bump = "minor"
    return bump


def apply_bump(ver: tuple[int, int, int], kind: str) -> tuple[int, int, int]:
    major, minor, patch = ver
    if kind == "major":
        return (major + 1, 0, 0)
    if kind == "minor":
        return (major, minor + 1, 0)
    if kind == "patch":
        return (major, minor, patch + 1)
    return ver


def main() -> int:
    parser = argparse.ArgumentParser(description="Compute and apply smart SemVer bump.")
    parser.add_argument(
        "--override",
        choices=["auto", "patch", "minor", "major"],
        default="auto",
        help="Optional manual bump override (default: auto).",
    )
    parser.add_argument(
        "--set-version",
        default="",
        help="Apply an explicit SemVer version (e.g. 0.2.3 or v0.2.3) directly to Cargo.toml and Cargo.lock.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Compute version without modifying Cargo.toml or Cargo.lock.",
    )
    parser.add_argument(
        "--verify-diff",
        action="store_true",
        help="Verify that only the single root package version line changed in Cargo.toml and Cargo.lock.",
    )
    parser.add_argument(
        "--manifest-path",
        type=Path,
        default=CARGO_TOML,
        help="Path to Cargo.toml (defaults to repository root Cargo.toml).",
    )
    parser.add_argument(
        "--lock-path",
        type=Path,
        default=None,
        help="Path to Cargo.lock (defaults to sibling Cargo.lock next to manifest).",
    )
    parser.add_argument(
        "--github-output",
        default=os.environ.get("GITHUB_OUTPUT", ""),
        help="Optional path to append GitHub Actions key=value outputs.",
    )
    args = parser.parse_args()

    manifest_path: Path = args.manifest_path
    lock_path: Path = args.lock_path if args.lock_path is not None else manifest_path.with_name("Cargo.lock")

    if args.set_version:
        target_str = args.set_version.strip().lstrip("v")
        if not re.fullmatch(r"\d+\.\d+\.\d+", target_str):
            raise RuntimeError(f"Invalid SemVer version for --set-version: {args.set_version!r}")
        if not args.dry_run:
            write_cargo_version(target_str, manifest_path, verify_diff=args.verify_diff)
            write_lock_version(target_str, lock_path, verify_diff=args.verify_diff)
        print(f"version={target_str}")
        return 0

    cur_tuple = read_cargo_version(manifest_path)
    cur_str = f"{cur_tuple[0]}.{cur_tuple[1]}.{cur_tuple[2]}"
    prev_tag = latest_version_tag()

    # Determine base version: max of Cargo.toml and latest v* tag so tags never collide
    base_tuple = cur_tuple
    if prev_tag:
        pm = re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", prev_tag)
        if pm:
            prev_tuple = (int(pm.group(1)), int(pm.group(2)), int(pm.group(3)))
            if prev_tuple > base_tuple:
                base_tuple = prev_tuple

    if not prev_tag and args.override == "auto" and not tag_exists(f"v{cur_str}"):
        bump_kind = "initial"
        next_tuple = cur_tuple
    else:
        if args.override != "auto":
            bump_kind = args.override
        else:
            commits = commits_since(prev_tag)
            bump_kind = detect_bump_kind(commits)
        next_tuple = apply_bump(base_tuple, bump_kind)

    # Guarantee unique tag if it somehow already exists
    while tag_exists(f"v{next_tuple[0]}.{next_tuple[1]}.{next_tuple[2]}"):
        next_tuple = (next_tuple[0], next_tuple[1], next_tuple[2] + 1)

    next_str = f"{next_tuple[0]}.{next_tuple[1]}.{next_tuple[2]}"
    next_tag = f"v{next_str}"
    cargo_changed = next_str != cur_str

    if not args.dry_run:
        if cargo_changed:
            write_cargo_version(next_str, manifest_path, verify_diff=args.verify_diff)
        write_lock_version(next_str, lock_path, verify_diff=args.verify_diff)

    outputs = {
        "prev_tag": prev_tag,
        "prev_version": cur_str,
        "version": next_str,
        "tag": next_tag,
        "bump_kind": bump_kind,
        "cargo_changed": "true" if cargo_changed else "false",
    }

    for k, v in outputs.items():
        print(f"{k}={v}")

    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as fh:
            for k, v in outputs.items():
                fh.write(f"{k}={v}\n")

    return 0


if __name__ == "__main__":
    sys.exit(main())
