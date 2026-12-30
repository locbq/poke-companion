#!/usr/bin/env python3
"""
Release alignment, artifact validation, and non-rebasing atomic publish guard for Poke Companion.

Prevents mismatched release tags by:
  1. Verifying release publication only runs for the intended branch (`master`).
  2. Validating Cargo.toml / Cargo.lock parity against the prepared release manifest,
     and validating macOS (#3 single binary + relative poke-gui symlink) and Windows ZIP layouts.
  3. Checking whether the remote branch tip moved since `prepare` started: if it moved,
     exits cleanly with `publish_action=skip_stale` instead of rebasing a built release.
  4. Checking existing remote tags: refuses to publish if an existing tag mismatches the
     recorded build source/manifest; permits idempotent resume only on an exact match.
  5. Pushing branch + annotated tag together via `git push --atomic` (non-force).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path


def sha256_text_bytes(data: bytes) -> str:
    return hashlib.sha256(data.replace(b"\r\n", b"\n")).hexdigest()


def sha256_text_file(path: Path) -> str:
    return sha256_text_bytes(path.read_bytes())


def run_git(repo: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args],
        cwd=repo,
        capture_output=True,
        text=True,
        check=check,
    )


def write_outputs(path_str: str, data: dict[str, str]) -> None:
    for k, v in data.items():
        print(f"{k}={v}")
    if path_str:
        with open(path_str, "a", encoding="utf-8") as fh:
            for k, v in data.items():
                fh.write(f"{k}={v}\n")


def cmd_write_manifest(args: argparse.Namespace) -> int:
    repo = Path(args.repo).resolve()
    manifest = {
        "source_sha": args.source_sha,
        "branch": args.branch,
        "version": args.version,
        "tag": args.tag,
        "prev_tag": args.prev_tag,
        "cargo_toml_sha256": sha256_text_file(repo / "Cargo.toml"),
        "cargo_lock_sha256": sha256_text_file(repo / "Cargo.lock"),
    }
    out = Path(args.output)
    out.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"Wrote release manifest to {out}")
    return 0


def cmd_verify_inputs(args: argparse.Namespace) -> int:
    repo = Path(args.repo).resolve()
    manifest = json.loads(Path(args.manifest).read_text(encoding="utf-8"))

    head_sha = run_git(repo, "rev-parse", "HEAD").stdout.strip()
    if head_sha != manifest["source_sha"]:
        raise RuntimeError(
            f"Checked-out HEAD {head_sha} does not match manifest source_sha {manifest['source_sha']}"
        )

    actual_toml = sha256_text_file(repo / "Cargo.toml")
    actual_lock = sha256_text_file(repo / "Cargo.lock")
    if actual_toml != manifest["cargo_toml_sha256"]:
        raise RuntimeError("Cargo.toml digest does not match prepared release manifest")
    if actual_lock != manifest["cargo_lock_sha256"]:
        raise RuntimeError("Cargo.lock digest does not match prepared release manifest")

    ver = manifest["version"]
    toml_text = (repo / "Cargo.toml").read_text(encoding="utf-8")
    lock_text = (repo / "Cargo.lock").read_text(encoding="utf-8")
    if not re.search(rf'^version\s*=\s*"{re.escape(ver)}"\s*$', toml_text, re.MULTILINE):
        raise RuntimeError(f"Cargo.toml does not contain root version {ver}")
    if not re.search(
        rf'\[\[package\]\]\r?\nname\s*=\s*"poke-cli-wrapper"\r?\nversion\s*=\s*"{re.escape(ver)}"',
        lock_text,
        re.MULTILINE,
    ):
        raise RuntimeError(f"Cargo.lock root package poke-cli-wrapper does not match version {ver}")
    print(f"Verified release inputs for {manifest['tag']} @ {head_sha}")
    return 0


def cmd_validate_artifacts(args: argparse.Namespace) -> int:
    artifacts_dir = Path(args.artifacts_dir).resolve()
    tag = args.tag

    # Forbid timing reports or debug symbols inside release payload
    for f in artifacts_dir.rglob("*"):
        if f.is_file() and (
            f.suffix.lower() in {".html", ".pdb"} or ".dSYM" in f.parts
        ):
            raise RuntimeError(f"Forbidden timing or debug file in release artifacts: {f}")

    # Validate macOS DMG installers and tarballs (#3 layout: regular poke + relative symlink poke-gui -> poke)
    for arch in ("arm64", "x64"):
        dmg_path = artifacts_dir / f"PokeCompanion-{tag}-macos-{arch}.dmg"
        if not dmg_path.is_file() or dmg_path.stat().st_size == 0:
            raise RuntimeError(f"Missing or empty expected macOS DMG: {dmg_path.name}")

        tar_path = artifacts_dir / f"PokeCompanion-{tag}-macos-{arch}.tar.gz"
        if not tar_path.is_file():
            raise RuntimeError(f"Missing expected macOS tarball: {tar_path.name}")
        with tarfile.open(tar_path, "r:gz") as tf:
            members = {m.name.lstrip("./"): m for m in tf.getmembers()}
        poke = members.get("PokeCompanion.app/Contents/MacOS/poke")
        gui = members.get("PokeCompanion.app/Contents/MacOS/poke-gui")
        plist = members.get("PokeCompanion.app/Contents/Info.plist")
        if poke is None or not poke.isfile():
            raise RuntimeError(f"{tar_path.name}: missing regular Contents/MacOS/poke executable")
        if gui is None or not gui.issym() or gui.linkname != "poke":
            raise RuntimeError(
                f"{tar_path.name}: expected relative symlink poke-gui -> poke, got {gui}"
            )
        if plist is None or not plist.isfile():
            raise RuntimeError(f"{tar_path.name}: missing Contents/Info.plist")

    # Validate Windows ZIP layout (poke.exe + poke-gui.exe)
    win_zip = artifacts_dir / f"PokeCompanion-{tag}-windows-x64.zip"
    if not win_zip.is_file():
        raise RuntimeError(f"Missing expected Windows ZIP: {win_zip.name}")
    with zipfile.ZipFile(win_zip, "r") as zf:
        names = set(zf.namelist())
    for required in ("poke.exe", "poke-gui.exe"):
        if required not in names:
            raise RuntimeError(f"{win_zip.name}: missing required executable {required}")

    print(f"Validated macOS (#3) and Windows artifact layouts for {tag}")
    return 0


def _remote_ref_sha(repo: Path, remote: str, ref: str) -> str:
    res = run_git(repo, "ls-remote", remote, ref)
    for line in res.stdout.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1] == ref:
            return parts[0]
    return ""


def _remote_tag_commit_sha(repo: Path, remote: str, tag: str) -> str:
    res = run_git(repo, "ls-remote", "--tags", remote, f"refs/tags/{tag}", f"refs/tags/{tag}^{{}}")
    peeled = ""
    direct = ""
    for line in res.stdout.splitlines():
        parts = line.split()
        if len(parts) < 2:
            continue
        if parts[1] == f"refs/tags/{tag}^{{}}":
            peeled = parts[0]
        elif parts[1] == f"refs/tags/{tag}":
            direct = parts[0]
    return peeled or direct


ALLOWED_RELEASE_METADATA_FILES = frozenset({"Cargo.toml", "Cargo.lock", "CHANGELOG.md"})


def _tag_matches_manifest(repo: Path, tag_commit: str, manifest: dict[str, str]) -> bool:
    # A valid release commit is either source_sha itself or a release metadata commit whose
    # first parent is source_sha, touching ONLY allowed release metadata files, and whose
    # Cargo.toml + Cargo.lock match the prepared manifest.
    source_sha = manifest["source_sha"]
    if tag_commit != source_sha:
        parent_res = run_git(repo, "rev-parse", f"{tag_commit}^1", check=False)
        if parent_res.returncode != 0 or parent_res.stdout.strip() != source_sha:
            return False
        diff_res = run_git(repo, "diff", "--name-only", "-z", source_sha, tag_commit, check=False)
        if diff_res.returncode != 0:
            return False
        changed_files = {p for p in diff_res.stdout.split("\0") if p}
        if not changed_files.issubset(ALLOWED_RELEASE_METADATA_FILES):
            return False

    toml_res = subprocess.run(
        ["git", "show", f"{tag_commit}:Cargo.toml"],
        cwd=repo,
        capture_output=True,
        check=False,
    )
    lock_res = subprocess.run(
        ["git", "show", f"{tag_commit}:Cargo.lock"],
        cwd=repo,
        capture_output=True,
        check=False,
    )
    if toml_res.returncode != 0 or lock_res.returncode != 0:
        return False
    toml_hash = sha256_text_bytes(toml_res.stdout)
    lock_hash = sha256_text_bytes(lock_res.stdout)
    return (
        toml_hash == manifest["cargo_toml_sha256"]
        and lock_hash == manifest["cargo_lock_sha256"]
    )


def release_commit_message(tag: str, staged: set[str]) -> str:
    suffix = " [skip ci]" if staged == {"CHANGELOG.md"} else ""
    return f"chore(release): {tag}{suffix}"


def cmd_commit_and_push(args: argparse.Namespace) -> int:
    repo = Path(args.repo).resolve()
    remote = args.remote
    target_branch = args.target_branch
    manifest = json.loads(Path(args.manifest).read_text(encoding="utf-8"))
    tag = manifest["tag"]
    source_sha = manifest["source_sha"]

    if manifest.get("branch") != target_branch:
        raise RuntimeError(
            f"Refusing to publish from branch {manifest.get('branch')!r}; only {target_branch!r} is allowed"
        )

    # 1. Check existing remote tag first (supports exact-match retry; blocks mismatched tags!)
    existing_tag_sha = _remote_tag_commit_sha(repo, remote, tag)
    if existing_tag_sha:
        run_git(repo, "fetch", "--no-tags", remote, f"refs/tags/{tag}:refs/tags/{tag}")
        if _tag_matches_manifest(repo, existing_tag_sha, manifest):
            print(
                f"Tag {tag} already exists on {remote} and matches source {source_sha} and manifest; resuming release publication."
            )
            write_outputs(
                args.github_output,
                {
                    "publish_action": "resume_retry",
                    "release_commit": existing_tag_sha,
                },
            )
            return 0
        raise RuntimeError(
            f"Tag {tag} already exists on {remote} at {existing_tag_sha} and does NOT match built source {source_sha} / manifest; refusing to publish."
        )

    # 2. Compare remote branch tip against expected source_sha — NEVER rebase a built release!
    remote_tip = _remote_ref_sha(repo, remote, f"refs/heads/{target_branch}")
    if remote_tip != source_sha:
        print(
            f"Branch {target_branch} moved from {source_sha} to {remote_tip}; skipping stale release run without rebasing."
        )
        write_outputs(
            args.github_output,
            {
                "publish_action": "skip_stale",
                "release_commit": "",
            },
        )
        return 0

    # 3. Verify checked-out HEAD matches source_sha before staging/committing release metadata
    head_sha = run_git(repo, "rev-parse", "HEAD").stdout.strip()
    if head_sha != source_sha:
        raise RuntimeError(
            f"Checked-out HEAD {head_sha} does not match manifest source_sha {source_sha}; refusing to commit release."
        )

    # Stage prepared Cargo.toml, Cargo.lock, and CHANGELOG.md on top of source_sha
    run_git(repo, "add", "Cargo.toml", "Cargo.lock", "CHANGELOG.md")
    staged = set(run_git(repo, "diff", "--cached", "--name-only", "-z").stdout.rstrip("\0").split("\0"))
    staged.discard("")
    if staged - {"Cargo.toml", "Cargo.lock", "CHANGELOG.md"}:
        raise RuntimeError("Unexpected staged paths in release commit")
    if staged:
        run_git(repo, "commit", "-m", release_commit_message(tag, staged))
    release_commit = run_git(repo, "rev-parse", "HEAD").stdout.strip()

    # Create local annotated tag on the exact release commit
    run_git(repo, "tag", "-f", "-a", tag, "-m", f"Poke Companion {tag}", release_commit)

    # 4. Non-force atomic push of branch + tag together (if branch moved mid-flight, both reject cleanly)
    push = run_git(
        repo,
        "push",
        "--atomic",
        remote,
        f"HEAD:refs/heads/{target_branch}",
        f"refs/tags/{tag}",
        check=False,
    )
    if push.returncode != 0:
        # Classify push rejection: only treat as skip_stale when the branch advanced
        # concurrently AND the tag still does not exist on the remote. Tag collisions,
        # auth errors, and network errors MUST raise RuntimeError.
        try:
            new_tip = _remote_ref_sha(repo, remote, f"refs/heads/{target_branch}")
            raced_tag_sha = _remote_tag_commit_sha(repo, remote, tag)
        except subprocess.CalledProcessError as exc:
            raise RuntimeError(
                f"Atomic push failed and remote inspection failed:\n{push.stdout}\n{push.stderr}\n{exc.stderr}"
            ) from exc

        if new_tip and new_tip != source_sha and not raced_tag_sha:
            print(
                f"Atomic push rejected because {target_branch} advanced to {new_tip} (and tag {tag} does not exist); skipping stale release run."
            )
            write_outputs(
                args.github_output,
                {
                    "publish_action": "skip_stale",
                    "release_commit": "",
                },
            )
            return 0
        if raced_tag_sha:
            raise RuntimeError(
                f"Atomic push failed because tag {tag} already exists on {remote} at {raced_tag_sha}:\n{push.stdout}\n{push.stderr}"
            )
        raise RuntimeError(f"Atomic push failed:\n{push.stdout}\n{push.stderr}")

    # 5. Explicitly verify remote tag now points to release_commit
    verified_tag_sha = _remote_tag_commit_sha(repo, remote, tag)
    if verified_tag_sha != release_commit:
        raise RuntimeError(
            f"Post-push tag verification failed for {tag}: expected {release_commit}, got {verified_tag_sha}"
        )

    write_outputs(
        args.github_output,
        {
            "publish_action": "publish",
            "release_commit": release_commit,
        },
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Release alignment & publish guard.")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_write = sub.add_parser("write-manifest")
    p_write.add_argument("--repo", default=".")
    p_write.add_argument("--source-sha", required=True)
    p_write.add_argument("--branch", required=True)
    p_write.add_argument("--version", required=True)
    p_write.add_argument("--tag", required=True)
    p_write.add_argument("--prev-tag", default="")
    p_write.add_argument("--output", required=True)

    p_verify = sub.add_parser("verify-inputs")
    p_verify.add_argument("--repo", default=".")
    p_verify.add_argument("--manifest", required=True)

    p_art = sub.add_parser("validate-artifacts")
    p_art.add_argument("--artifacts-dir", required=True)
    p_art.add_argument("--tag", required=True)

    p_push = sub.add_parser("commit-and-push")
    p_push.add_argument("--repo", default=".")
    p_push.add_argument("--remote", default="origin")
    p_push.add_argument("--target-branch", default="master")
    p_push.add_argument("--manifest", required=True)
    p_push.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT", ""))

    args = parser.parse_args()
    if args.cmd == "write-manifest":
        return cmd_write_manifest(args)
    if args.cmd == "verify-inputs":
        return cmd_verify_inputs(args)
    if args.cmd == "validate-artifacts":
        return cmd_validate_artifacts(args)
    if args.cmd == "commit-and-push":
        return cmd_commit_and_push(args)
    return 1


if __name__ == "__main__":
    sys.exit(main())
