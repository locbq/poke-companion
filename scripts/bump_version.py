#!/usr/bin/env python3
"""
Smart SemVer version bumper for Poke Companion CI.

Inspects commit messages since the latest `v*` git tag:
  - `BREAKING CHANGE` or `<type>!:` (e.g. `feat!:`) -> major bump
  - `feat:` or `feat(...):`                         -> minor bump
  - anything else                                   -> patch bump

If no `v*` tag exists yet (initial repository release), keeps the current version
in Cargo.toml as the initial release tag (e.g. v0.2.0) unless an explicit override
(`patch` / `minor` / `major`) is passed.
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
VERSION_RE = re.compile(r'^(version\s*=\s*")(\d+)\.(\d+)\.(\d+)(")\s*$', re.MULTILINE)


def run_git(*args: str) -> str:
    res = subprocess.run(
        ["git", *args],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        return ""
    return res.stdout.strip()


def read_cargo_version(path: Path = CARGO_TOML) -> tuple[int, int, int]:
    text = path.read_text(encoding="utf-8")
    # Match the first `version = "X.Y.Z"` inside `[package]`
    m = VERSION_RE.search(text)
    if not m:
        raise RuntimeError(f"Could not locate package version in {path}")
    return int(m.group(2)), int(m.group(3)), int(m.group(4))


def write_cargo_version(new_ver: str, path: Path = CARGO_TOML) -> None:
    text = path.read_text(encoding="utf-8")
    updated, count = VERSION_RE.subn(rf"\g<1>{new_ver}\g<5>", text, count=1)
    if count != 1:
        raise RuntimeError(f"Failed to update version in {path}")
    path.write_text(updated, encoding="utf-8")


def latest_version_tag() -> str:
    tags = run_git("tag", "--list", "v*", "--sort=-v:refname").splitlines()
    for tag in tags:
        tag = tag.strip()
        if re.fullmatch(r"v\d+\.\d+\.\d+", tag):
            return tag
    return ""


def tag_exists(tag: str) -> bool:
    return bool(run_git("rev-parse", "-q", "--verify", f"refs/tags/{tag}"))


def commits_since(prev_tag: str) -> list[str]:
    rev_range = f"{prev_tag}..HEAD" if prev_tag else "HEAD"
    raw = run_git("log", rev_range, "--format=%s%n%b---COMMIT-END---")
    if not raw:
        return []
    return [c.strip() for c in raw.split("---COMMIT-END---") if c.strip()]


def detect_bump_kind(commits: list[str]) -> str:
    bump = "patch"
    for msg in commits:
        first_line = msg.splitlines()[0] if msg else ""
        if "BREAKING CHANGE" in msg or re.match(r"^[a-zA-Z0-9_-]+(\([^)]*\))?!:", first_line):
            return "major"
        if re.match(r"^feat(\([^)]*\))?:", first_line, re.IGNORECASE):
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
        help="Apply an explicit SemVer version (e.g. 0.2.3 or v0.2.3) directly to Cargo.toml.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Compute version without modifying Cargo.toml.",
    )
    parser.add_argument(
        "--github-output",
        default=os.environ.get("GITHUB_OUTPUT", ""),
        help="Optional path to append GitHub Actions key=value outputs.",
    )
    args = parser.parse_args()

    if args.set_version:
        target_str = args.set_version.strip().lstrip("v")
        if not re.fullmatch(r"\d+\.\d+\.\d+", target_str):
            raise RuntimeError(f"Invalid SemVer version for --set-version: {args.set_version!r}")
        cur_tuple = read_cargo_version()
        cur_str = f"{cur_tuple[0]}.{cur_tuple[1]}.{cur_tuple[2]}"
        if not args.dry_run and target_str != cur_str:
            write_cargo_version(target_str)
        print(f"version={target_str}")
        return 0

    cur_tuple = read_cargo_version()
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

    if not args.dry_run and cargo_changed:
        write_cargo_version(next_str)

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
