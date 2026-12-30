#!/usr/bin/env python3
"""
Cross-platform tests for release alignment (scripts/publish_release_guard.py)
and verified installers with rollback (scripts/install.sh & scripts/install.ps1).

Runs with Python standard library only so it executes identically on Linux,
macOS, and Windows CI runners.
"""

from __future__ import annotations

import functools
import hashlib
import http.server
import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import types
import unittest
from unittest import mock
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
GUARD_SCRIPT = REPO_ROOT / "scripts" / "publish_release_guard.py"
BUMP_SCRIPT = REPO_ROOT / "scripts" / "bump_version.py"
RELEASE_NOTES_SCRIPT = REPO_ROOT / "scripts" / "generate_release_notes.py"
INSTALL_SH = REPO_ROOT / "scripts" / "install.sh"
INSTALL_PS1 = REPO_ROOT / "scripts" / "install.ps1"


def load_script_module(name: str, path: Path) -> types.ModuleType:
    prev = sys.dont_write_bytecode
    sys.dont_write_bytecode = True
    try:
        spec = importlib.util.spec_from_file_location(name, path)
        assert spec is not None and spec.loader is not None
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod
    finally:
        sys.dont_write_bytecode = prev


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def git(cwd: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args],
        cwd=cwd,
        capture_output=True,
        text=True,
        check=check,
    )


def make_macos_tarball(
    dest: Path,
    version_marker: str = "v0.9.9",
    include_poke: bool = True,
    poke_gui_as_symlink: bool = True,
    include_plist: bool = True,
) -> None:
    with tarfile.open(dest, "w:gz") as tf:
        if include_poke:
            script = f"#!/bin/sh\necho poke-{version_marker}\n".encode("utf-8")
            info = tarfile.TarInfo("PokeCompanion.app/Contents/MacOS/poke")
            info.size = len(script)
            info.mode = 0o755
            tf.addfile(info, io.BytesIO(script))
        if poke_gui_as_symlink:
            sym = tarfile.TarInfo("PokeCompanion.app/Contents/MacOS/poke-gui")
            sym.type = tarfile.SYMTYPE
            sym.linkname = "poke"
            tf.addfile(sym)
        else:
            dup = b"duplicate-binary"
            info = tarfile.TarInfo("PokeCompanion.app/Contents/MacOS/poke-gui")
            info.size = len(dup)
            info.mode = 0o755
            tf.addfile(info, io.BytesIO(dup))
        if include_plist:
            plist = b"<plist><dict><key>CFBundleExecutable</key><string>poke</string></dict></plist>\n"
            info = tarfile.TarInfo("PokeCompanion.app/Contents/Info.plist")
            info.size = len(plist)
            info.mode = 0o644
            tf.addfile(info, io.BytesIO(plist))


def make_windows_zip(
    dest: Path,
    version_marker: str = "v0.9.9",
    include_poke: bool = True,
    include_gui: bool = True,
) -> None:
    with zipfile.ZipFile(dest, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        if include_poke:
            zf.writestr("poke.exe", f"poke-{version_marker}\n")
        if include_gui:
            zf.writestr("poke-gui.exe", f"poke-gui-{version_marker}\n")
        zf.writestr("README.md", "Poke Companion\n")


class LocalFixtureServer:
    def __init__(self, directory: Path) -> None:
        self.directory = directory
        handler = functools.partial(_QuietHandler, directory=str(directory))
        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.port = self.httpd.server_address[1]
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def __enter__(self) -> "LocalFixtureServer":
        self.thread.start()
        return self

    def __exit__(self, *args: object) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=5)


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args: object) -> None:  # noqa: A003
        pass


class ReleaseGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="poke-release-test-"))
        self.bare = self.tmp / "origin.git"
        self.work = self.tmp / "work"
        self.bare.mkdir()
        git(self.bare, "init", "--bare")
        git(self.tmp, "clone", str(self.bare), str(self.work))
        git(self.work, "checkout", "-b", "master")
        git(self.work, "config", "user.name", "Test Bot")
        git(self.work, "config", "user.email", "test@example.com")

        self._write_crate_version(self.work, "0.2.7")
        (self.work / "CHANGELOG.md").write_text("# Changelog\n", encoding="utf-8")
        git(self.work, "add", "Cargo.toml", "Cargo.lock", "CHANGELOG.md")
        git(self.work, "commit", "-m", "initial commit")
        git(self.work, "push", "-u", "origin", "master")
        self.source_sha = git(self.work, "rev-parse", "HEAD").stdout.strip()

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp, ignore_errors=True)

    @staticmethod
    def _write_crate_version(repo: Path, version: str) -> None:
        (repo / "Cargo.toml").write_text(
            f'[package]\nname = "poke-cli-wrapper"\nversion = "{version}"\n',
            encoding="utf-8",
        )
        (repo / "Cargo.lock").write_text(
            f'version = 4\n\n[[package]]\nname = "poke-cli-wrapper"\nversion = "{version}"\n',
            encoding="utf-8",
        )

    def _run_guard(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(GUARD_SCRIPT), *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def _prepare_release_manifest(
        self,
        version: str = "0.2.8",
        branch: str = "master",
    ) -> Path:
        self._write_crate_version(self.work, version)
        manifest = self.tmp / "release-manifest.json"
        res = self._run_guard(
            "write-manifest",
            "--repo",
            str(self.work),
            "--source-sha",
            self.source_sha,
            "--branch",
            branch,
            "--version",
            version,
            "--tag",
            f"v{version}",
            "--prev-tag",
            "v0.2.7",
            "--output",
            str(manifest),
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        return manifest

    def test_release_skip_ci_only_for_changelog(self) -> None:
        guard = load_script_module("guard", GUARD_SCRIPT)
        self.assertIn("[skip ci]", guard.release_commit_message("v1.0.0", {"CHANGELOG.md"}))
        for name in ["Cargo.toml", "Cargo.lock", "scripts/install.sh", "src/main.rs"]:
            self.assertNotIn("[skip ci]", guard.release_commit_message("v1.0.0", {"CHANGELOG.md", name}))

    def test_clean_publish_and_exact_match_retry(self) -> None:
        manifest = self._prepare_release_manifest("0.2.8")
        verify = self._run_guard("verify-inputs", "--repo", str(self.work), "--manifest", str(manifest))
        self.assertEqual(verify.returncode, 0, verify.stderr)

        (self.work / "CHANGELOG.md").write_text("# Changelog\n\n## v0.2.8\n", encoding="utf-8")
        gh_out = self.tmp / "github_output.txt"
        push = self._run_guard(
            "commit-and-push",
            "--repo",
            str(self.work),
            "--remote",
            "origin",
            "--target-branch",
            "master",
            "--manifest",
            str(manifest),
            "--github-output",
            str(gh_out),
        )
        self.assertEqual(push.returncode, 0, push.stdout + push.stderr)
        out_text = gh_out.read_text(encoding="utf-8")
        self.assertIn("publish_action=publish\n", out_text)

        self.assertNotIn("[skip ci]", git(self.work, "log", "-1", "--format=%s").stdout)
        release_commit = git(self.work, "rev-parse", "HEAD").stdout.strip()
        self.assertEqual(git(self.work, "rev-parse", "HEAD^1").stdout.strip(), self.source_sha)
        remote_master = git(self.bare, "rev-parse", "refs/heads/master").stdout.strip()
        remote_tag = git(self.bare, "rev-parse", "refs/tags/v0.2.8^{}").stdout.strip()
        self.assertEqual(remote_master, release_commit)
        self.assertEqual(remote_tag, release_commit)

        # Simulate an interrupted asset upload retry from a fresh checkout of source_sha
        retry_work = self.tmp / "retry-work"
        git(self.tmp, "clone", str(self.bare), str(retry_work))
        git(retry_work, "checkout", self.source_sha)
        self._write_crate_version(retry_work, "0.2.8")

        retry_out = self.tmp / "retry_output.txt"
        retry = self._run_guard(
            "commit-and-push",
            "--repo",
            str(retry_work),
            "--remote",
            "origin",
            "--target-branch",
            "master",
            "--manifest",
            str(manifest),
            "--github-output",
            str(retry_out),
        )
        self.assertEqual(retry.returncode, 0, retry.stdout + retry.stderr)
        retry_text = retry_out.read_text(encoding="utf-8")
        self.assertIn("publish_action=resume_retry\n", retry_text)
        self.assertIn(f"release_commit={release_commit}\n", retry_text)

    def test_branch_advance_skips_stale_without_rebasing(self) -> None:
        manifest = self._prepare_release_manifest("0.2.8")

        # Another commit lands on origin/master while build is running
        other = self.tmp / "other"
        git(self.tmp, "clone", str(self.bare), str(other))
        git(other, "config", "user.name", "Dev")
        git(other, "config", "user.email", "dev@example.com")
        (other / "new_feature.txt").write_text("newer commit\n", encoding="utf-8")
        git(other, "add", "new_feature.txt")
        git(other, "commit", "-m", "feat: concurrent commit on master")
        git(other, "push", "origin", "master")
        newer_tip = git(other, "rev-parse", "HEAD").stdout.strip()

        gh_out = self.tmp / "stale_output.txt"
        res = self._run_guard(
            "commit-and-push",
            "--repo",
            str(self.work),
            "--remote",
            "origin",
            "--target-branch",
            "master",
            "--manifest",
            str(manifest),
            "--github-output",
            str(gh_out),
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn("publish_action=skip_stale\n", gh_out.read_text(encoding="utf-8"))
        # Remote master must remain at newer_tip and tag v0.2.8 must NOT exist!
        self.assertEqual(git(self.bare, "rev-parse", "refs/heads/master").stdout.strip(), newer_tip)
        tag_check = git(self.bare, "rev-parse", "--verify", "refs/tags/v0.2.8", check=False)
        self.assertNotEqual(tag_check.returncode, 0)

    def test_existing_mismatched_tag_refuses_to_publish(self) -> None:
        manifest = self._prepare_release_manifest("0.2.8")

        # Pre-create tag v0.2.8 on a different commit with mismatched contents
        other = self.tmp / "other-tag"
        git(self.tmp, "clone", str(self.bare), str(other))
        git(other, "config", "user.name", "Dev")
        git(other, "config", "user.email", "dev@example.com")
        (other / "tamper.txt").write_text("different source\n", encoding="utf-8")
        git(other, "add", "tamper.txt")
        git(other, "commit", "-m", "unrelated commit")
        git(other, "tag", "-a", "v0.2.8", "-m", "existing mismatched tag")
        git(other, "push", "origin", "refs/tags/v0.2.8")

        res = self._run_guard(
            "commit-and-push",
            "--repo",
            str(self.work),
            "--remote",
            "origin",
            "--target-branch",
            "master",
            "--manifest",
            str(manifest),
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("does NOT match built source", res.stderr)

    def test_refuses_non_master_branch(self) -> None:
        manifest = self._prepare_release_manifest("0.2.8", branch="feature/test")
        res = self._run_guard(
            "commit-and-push",
            "--repo",
            str(self.work),
            "--remote",
            "origin",
            "--target-branch",
            "master",
            "--manifest",
            str(manifest),
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("Refusing to publish from branch", res.stderr)

    def test_verify_inputs_rejects_lockfile_mismatch(self) -> None:
        manifest = self._prepare_release_manifest("0.2.8")
        # Tamper with Cargo.lock after manifest creation
        (self.work / "Cargo.lock").write_text(
            'version = 4\n\n[[package]]\nname = "poke-cli-wrapper"\nversion = "0.2.7"\n',
            encoding="utf-8",
        )
        res = self._run_guard("verify-inputs", "--repo", str(self.work), "--manifest", str(manifest))
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("Cargo.lock digest does not match", res.stderr)

    def test_validate_artifacts_enforces_issue_3_layout_and_no_leaks(self) -> None:
        art = self.tmp / "artifacts"
        art.mkdir()
        tag = "v0.2.8"
        arm_dmg = art / f"PokeCompanion-{tag}-macos-arm64.dmg"
        x64_dmg = art / f"PokeCompanion-{tag}-macos-x64.dmg"
        arm_dmg.write_bytes(b"fake-arm64-dmg-payload")
        x64_dmg.write_bytes(b"fake-x64-dmg-payload")
        make_macos_tarball(art / f"PokeCompanion-{tag}-macos-arm64.tar.gz", tag)
        make_macos_tarball(art / f"PokeCompanion-{tag}-macos-x64.tar.gz", tag)
        make_windows_zip(art / f"PokeCompanion-{tag}-windows-x64.zip", tag)

        ok = self._run_guard("validate-artifacts", "--artifacts-dir", str(art), "--tag", tag)
        self.assertEqual(ok.returncode, 0, ok.stderr)

        # H42: Reject missing macOS DMG
        arm_dmg.unlink()
        missing_dmg = self._run_guard("validate-artifacts", "--artifacts-dir", str(art), "--tag", tag)
        self.assertNotEqual(missing_dmg.returncode, 0)
        self.assertIn("Missing or empty expected macOS DMG", missing_dmg.stderr)

        # H42: Reject 0-byte macOS DMG
        arm_dmg.write_bytes(b"")
        empty_dmg = self._run_guard("validate-artifacts", "--artifacts-dir", str(art), "--tag", tag)
        self.assertNotEqual(empty_dmg.returncode, 0)
        self.assertIn("Missing or empty expected macOS DMG", empty_dmg.stderr)
        arm_dmg.write_bytes(b"fake-arm64-dmg-payload")

        # Reject leaked cargo timing report
        (art / "cargo-timing.html").write_text("<html></html>", encoding="utf-8")
        leaked = self._run_guard("validate-artifacts", "--artifacts-dir", str(art), "--tag", tag)
        self.assertNotEqual(leaked.returncode, 0)
        self.assertIn("Forbidden timing or debug file", leaked.stderr)
        (art / "cargo-timing.html").unlink()

        # Reject duplicate regular poke-gui instead of #3 relative symlink
        make_macos_tarball(
            art / f"PokeCompanion-{tag}-macos-arm64.tar.gz",
            tag,
            poke_gui_as_symlink=False,
        )
        dup = self._run_guard("validate-artifacts", "--artifacts-dir", str(art), "--tag", tag)
        self.assertNotEqual(dup.returncode, 0)
        self.assertIn("expected relative symlink poke-gui -> poke", dup.stderr)
        make_macos_tarball(art / f"PokeCompanion-{tag}-macos-arm64.tar.gz", tag)

        # Reject Windows ZIP missing poke-gui.exe
        make_windows_zip(art / f"PokeCompanion-{tag}-windows-x64.zip", tag, include_gui=False)
        win_bad = self._run_guard("validate-artifacts", "--artifacts-dir", str(art), "--tag", tag)
        self.assertNotEqual(win_bad.returncode, 0)
        self.assertIn("missing required executable poke-gui.exe", win_bad.stderr)

    def test_tag_resume_rejects_unexpected_src_diff(self) -> None:
        manifest = self._prepare_release_manifest("0.2.8")

        # Create a commit whose first parent is source_sha and whose Cargo.toml/Cargo.lock match
        # the manifest, but which ALSO sneaks in a change under src/!
        rogue = self.tmp / "rogue-tag"
        git(self.tmp, "clone", str(self.bare), str(rogue))
        git(rogue, "checkout", self.source_sha)
        git(rogue, "config", "user.name", "Dev")
        git(rogue, "config", "user.email", "dev@example.com")
        self._write_crate_version(rogue, "0.2.8")
        (rogue / "src").mkdir(exist_ok=True)
        (rogue / "src" / "sneaky.rs").write_text("// unexpected code diff\n", encoding="utf-8")
        git(rogue, "add", "Cargo.toml", "Cargo.lock", "src/sneaky.rs")
        git(rogue, "commit", "-m", "chore(release): tampered v0.2.8")
        git(rogue, "tag", "-a", "v0.2.8", "-m", "tampered tag")
        git(rogue, "push", "origin", "refs/tags/v0.2.8")

        res = self._run_guard(
            "commit-and-push",
            "--repo",
            str(self.work),
            "--remote",
            "origin",
            "--target-branch",
            "master",
            "--manifest",
            str(manifest),
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("does NOT match built source", res.stderr)

    def test_commit_and_push_rejects_head_mismatch(self) -> None:
        manifest = self._prepare_release_manifest("0.2.8")
        # Advance local HEAD without pushing so remote master still matches source_sha
        # while local checked-out HEAD != source_sha.
        (self.work / "local_only.txt").write_text("unpushed\n", encoding="utf-8")
        git(self.work, "add", "local_only.txt")
        git(self.work, "commit", "-m", "local unpushed commit")

        res = self._run_guard(
            "commit-and-push",
            "--repo",
            str(self.work),
            "--remote",
            "origin",
            "--target-branch",
            "master",
            "--manifest",
            str(manifest),
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("does not match manifest source_sha", res.stderr)

    def test_push_race_classifies_tag_collision_and_push_failure_as_error(self) -> None:
        guard_mod = load_script_module("publish_release_guard", GUARD_SCRIPT)
        manifest = self._prepare_release_manifest("0.2.8")
        gh_out = self.tmp / "race_out.txt"
        ns = guard_mod.argparse.Namespace(
            repo=str(self.work),
            remote="origin",
            target_branch="master",
            manifest=str(manifest),
            github_output=str(gh_out),
        )

        real_run_git = guard_mod.run_git

        # Case 1: Push fails (e.g. auth/network error) while branch did NOT move and tag does NOT exist -> RuntimeError
        def fail_push_only(repo: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
            if args and args[0] == "push":
                return subprocess.CompletedProcess(
                    ["git", *args], 1, stdout="", stderr="fatal: authentication failed\n"
                )
            return real_run_git(repo, *args, check=check)

        with mock.patch.object(guard_mod, "run_git", side_effect=fail_push_only):
            with self.assertRaises(RuntimeError) as ctx1:
                guard_mod.cmd_commit_and_push(ns)
        self.assertIn("Atomic push failed", str(ctx1.exception))
        self.assertFalse(gh_out.exists())

        # Reset local worktree back to source_sha for Case 2
        git(self.work, "reset", "--hard", self.source_sha)
        git(self.work, "tag", "-d", "v0.2.8", check=False)
        self._write_crate_version(self.work, "0.2.8")

        # Case 2: Tag appears mid-flight during push rejection -> RuntimeError (NEVER skip_stale)
        tag_calls = {"n": 0}
        real_tag_sha = guard_mod._remote_tag_commit_sha

        def raced_tag_sha(repo: Path, remote: str, tag: str) -> str:
            tag_calls["n"] += 1
            if tag_calls["n"] == 1:
                return ""
            return "deadbeef" * 5

        with (
            mock.patch.object(guard_mod, "run_git", side_effect=fail_push_only),
            mock.patch.object(guard_mod, "_remote_tag_commit_sha", side_effect=raced_tag_sha),
        ):
            with self.assertRaises(RuntimeError) as ctx2:
                guard_mod.cmd_commit_and_push(ns)
        self.assertIn("already exists", str(ctx2.exception))
        self.assertFalse(gh_out.exists())
        _ = real_tag_sha


@unittest.skipIf(sys.platform == "win32", "install.sh tests run on POSIX (macOS/Linux)")
class MacOSInstallerFixtureTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="poke-install-sh-test-"))
        self.serve_dir = self.tmp / "serve"
        self.app_dir = self.tmp / "Applications"
        self.bin_dir = self.tmp / "bin"
        self.serve_dir.mkdir()
        self.app_dir.mkdir()
        self.bin_dir.mkdir()
        self.tag = "v0.9.9"
        self.archive_name = f"PokeCompanion-{self.tag}-macos-arm64.tar.gz"
        self.server = LocalFixtureServer(self.serve_dir)
        self.server.__enter__()

    def tearDown(self) -> None:
        self.server.__exit__(None, None, None)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _seed_existing_install(self, marker: str = "v0.9.8") -> None:
        app = self.app_dir / "PokeCompanion.app"
        macos = app / "Contents" / "MacOS"
        macos.mkdir(parents=True, exist_ok=True)
        poke = macos / "poke"
        poke.write_text(f"#!/bin/sh\necho poke-{marker}\n", encoding="utf-8")
        poke.chmod(poke.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        gui = macos / "poke-gui"
        if gui.exists() or gui.is_symlink():
            gui.unlink()
        gui.symlink_to("poke")
        (app / "Contents" / "Info.plist").write_text("<plist/>\n", encoding="utf-8")
        for name in ("poke", "poke-gui"):
            link = self.bin_dir / name
            if link.exists() or link.is_symlink():
                link.unlink()
            link.symlink_to(macos / name)

    def _run_installer(
        self,
        extra_env: dict[str, str] | None = None,
        shell: str = "sh",
    ) -> subprocess.CompletedProcess[str]:
        env = os.environ.copy()
        env.update(
            {
                "POKE_SKIP_OS_CHECK": "1",
                "POKE_ARCH": "arm64",
                "POKE_TAG": self.tag,
                "POKE_APP_DIR": str(self.app_dir),
                "POKE_BIN_DIR": str(self.bin_dir),
                "POKE_DOWNLOAD_BASE_URL": self.server.base_url,
            }
        )
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            [shell, str(INSTALL_SH)],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def _installed_poke_output(self) -> str:
        res = subprocess.run(
            [str(self.bin_dir / "poke")],
            capture_output=True,
            text=True,
            check=True,
        )
        return res.stdout.strip()

    def test_no_quarantine_stripping_in_install_sh(self) -> None:
        script = INSTALL_SH.read_text(encoding="utf-8")
        self.assertNotIn("com.apple.quarantine", script)
        self.assertNotIn("xattr", script)

    def test_posix_sh_syntax_and_tag_traversal_rejected_across_shells(self) -> None:
        shells = ["sh", "bash"]
        if shutil.which("dash"):
            shells.append("dash")

        for sh_bin in shells:
            syn = subprocess.run(
                [sh_bin, "-n", str(INSTALL_SH)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(syn.returncode, 0, f"{sh_bin} -n failed: {syn.stderr}")

            for bad_tag in ("../evil", "v1.2.3/../../pwn", "v1.2", "v1.2.3\nevil"):
                res = self._run_installer({"POKE_TAG": bad_tag}, shell=sh_bin)
                self.assertNotEqual(res.returncode, 0, f"{sh_bin} accepted bad tag {bad_tag!r}")
                self.assertIn("Invalid release tag", res.stderr)

    def test_valid_upgrade_and_no_leftover_stage_dirs(self) -> None:
        shells = ["sh", "bash"]
        if shutil.which("dash"):
            shells.append("dash")

        for sh_bin in shells:
            self._seed_existing_install("v0.9.8")
            archive = self.serve_dir / self.archive_name
            make_macos_tarball(archive, self.tag)
            (self.serve_dir / "SHA256SUMS.txt").write_text(
                f"{sha256_file(archive)}  {self.archive_name}\n",
                encoding="utf-8",
            )

            res = self._run_installer(shell=sh_bin)
            self.assertEqual(res.returncode, 0, f"{sh_bin}: {res.stdout}{res.stderr}")
            self.assertEqual(self._installed_poke_output(), f"poke-{self.tag}")
            self.assertEqual(
                os.readlink(self.app_dir / "PokeCompanion.app" / "Contents" / "MacOS" / "poke-gui"),
                "poke",
            )
            leftovers = list(self.app_dir.glob(".poke-install.*"))
            self.assertEqual(leftovers, [])

    def test_command_conflicts_and_second_link_rollback(self) -> None:
        self._seed_existing_install()
        archive = self.serve_dir / self.archive_name
        make_macos_tarball(archive, self.tag)
        (self.serve_dir / "SHA256SUMS.txt").write_text(f"{sha256_file(archive)}  {self.archive_name}\n")
        cmd = self.bin_dir / "poke-gui"
        cmd.unlink()
        cmd.write_text("custom")
        cmd.chmod(0o755)
        self.assertIn("POKE_BIN_DIR", self._run_installer().stderr)
        self.assertEqual(cmd.read_text(), "custom")
        cmd.unlink()
        cmd.symlink_to(self.tmp / "foreign")
        self.assertNotEqual(self._run_installer().returncode, 0)
        self.assertEqual(os.readlink(cmd), str(self.tmp / "foreign"))
        cmd.unlink()
        cmd.mkdir()
        self.assertNotEqual(self._run_installer().returncode, 0)
        cmd.rmdir()
        self.assertEqual(self._installed_poke_output(), "poke-v0.9.8")
        (self.bin_dir / "poke").unlink()
        result = self._run_installer({"POKE_TEST_FAIL_SECOND_LINK": "1"})
        self.assertIn("second link failure", result.stderr)
        self.assertEqual(list(self.bin_dir.iterdir()), [])
        app = self.app_dir / "PokeCompanion.app/Contents/MacOS/poke"
        self.assertIn("v0.9.8", app.read_text())
        self.assertEqual(self._run_installer().returncode, 0)
        self.assertEqual(self._installed_poke_output(), "poke-v0.9.9")

    def test_dangling_dest_app_symlink_replaced_cleanly_under_sh(self) -> None:
        dest_app = self.app_dir / "PokeCompanion.app"
        if dest_app.exists() or dest_app.is_symlink():
            if dest_app.is_dir() and not dest_app.is_symlink():
                shutil.rmtree(dest_app)
            else:
                dest_app.unlink()
        dest_app.symlink_to(self.tmp / "nonexistent-previous-bundle.app")
        self.assertTrue(dest_app.is_symlink())
        self.assertFalse(dest_app.exists())

        archive = self.serve_dir / self.archive_name
        make_macos_tarball(archive, self.tag)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{sha256_file(archive)}  {self.archive_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer(shell="sh")
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertFalse(dest_app.is_symlink())
        self.assertTrue(dest_app.is_dir())
        self.assertEqual(self._installed_poke_output(), f"poke-{self.tag}")
        self.assertEqual(list(self.app_dir.glob(".poke-install.*")), [])

    def test_missing_checksum_entry_preserves_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        archive = self.serve_dir / self.archive_name
        make_macos_tarball(archive, self.tag)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{sha256_file(archive)}  SomeOtherFile.tar.gz\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("expected exactly 1 entry", res.stderr)
        self.assertEqual(self._installed_poke_output(), "poke-v0.9.8")

    def test_duplicate_checksum_entry_preserves_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        archive = self.serve_dir / self.archive_name
        make_macos_tarball(archive, self.tag)
        digest = sha256_file(archive)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{digest}  {self.archive_name}\n{digest}  {self.archive_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("found 2", res.stderr)
        self.assertEqual(self._installed_poke_output(), "poke-v0.9.8")

    def test_corrupted_archive_preserves_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        archive = self.serve_dir / self.archive_name
        make_macos_tarball(archive, self.tag)
        valid_digest = sha256_file(archive)
        # Corrupt archive bytes after recording valid digest
        archive.write_bytes(archive.read_bytes() + b"corrupted")
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{valid_digest}  {self.archive_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("SHA-256 mismatch", res.stderr)
        self.assertEqual(self._installed_poke_output(), "poke-v0.9.8")

    def test_missing_executable_preserves_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        archive = self.serve_dir / self.archive_name
        make_macos_tarball(archive, self.tag, include_poke=False)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{sha256_file(archive)}  {self.archive_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("missing a valid executable", res.stderr)
        self.assertEqual(self._installed_poke_output(), "poke-v0.9.8")

    def test_interrupted_replacement_rolls_back_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        archive = self.serve_dir / self.archive_name
        make_macos_tarball(archive, self.tag)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{sha256_file(archive)}  {self.archive_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer({"POKE_TEST_FAIL_AFTER_BACKUP": "1"})
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("Simulated interruption", res.stderr)
        self.assertEqual(self._installed_poke_output(), "poke-v0.9.8")
        leftovers = list(self.app_dir.glob(".poke-install.*"))
        self.assertEqual(leftovers, [])


@unittest.skipUnless(sys.platform == "win32", "install.ps1 tests run on Windows")
class WindowsInstallerFixtureTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="poke-install-ps1-test-"))
        self.serve_dir = self.tmp / "serve"
        self.install_dir = self.tmp / "Programs" / "PokeCompanion"
        self.serve_dir.mkdir()
        self.tag = "v0.9.9"
        self.asset_name = f"PokeCompanion-{self.tag}-windows-x64.zip"
        self.server = LocalFixtureServer(self.serve_dir)
        self.server.__enter__()
        self.pwsh = shutil.which("pwsh") or shutil.which("powershell")
        self.assertIsNotNone(self.pwsh, "PowerShell is required to test install.ps1")

    def tearDown(self) -> None:
        self.server.__exit__(None, None, None)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _seed_existing_install(self, marker: str = "v0.9.8") -> None:
        self.install_dir.mkdir(parents=True, exist_ok=True)
        (self.install_dir / "poke.exe").write_text(f"poke-{marker}\n", encoding="utf-8")
        (self.install_dir / "poke-gui.exe").write_text(f"poke-gui-{marker}\n", encoding="utf-8")
        (self.install_dir / "stale-old-file.txt").write_text("stale\n", encoding="utf-8")

    def _run_installer(self, extra_env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        env = os.environ.copy()
        env.update(
            {
                "POKE_TAG": self.tag,
                "POKE_INSTALL_DIR": str(self.install_dir),
                "POKE_DOWNLOAD_BASE_URL": self.server.base_url,
                "POKE_SKIP_SHELL_INTEGRATION": "1",
            }
        )
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            [self.pwsh, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(INSTALL_PS1)],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_valid_upgrade_replaces_stale_files_cleanly(self) -> None:
        self._seed_existing_install("v0.9.8")
        zip_path = self.serve_dir / self.asset_name
        make_windows_zip(zip_path, self.tag)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{sha256_file(zip_path)}  {self.asset_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertEqual((self.install_dir / "poke.exe").read_text(encoding="utf-8").strip(), f"poke-{self.tag}")
        self.assertFalse((self.install_dir / "stale-old-file.txt").exists())
        leftovers = list(self.install_dir.parent.glob(".poke-install-*"))
        self.assertEqual(leftovers, [])

    def test_missing_checksum_entry_preserves_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        zip_path = self.serve_dir / self.asset_name
        make_windows_zip(zip_path, self.tag)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{sha256_file(zip_path)}  Other.zip\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertNotEqual(res.returncode, 0)
        self.assertEqual((self.install_dir / "poke.exe").read_text(encoding="utf-8").strip(), "poke-v0.9.8")

    def test_duplicate_checksum_entry_preserves_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        zip_path = self.serve_dir / self.asset_name
        make_windows_zip(zip_path, self.tag)
        digest = sha256_file(zip_path)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{digest}  {self.asset_name}\n{digest}  {self.asset_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertNotEqual(res.returncode, 0)
        self.assertEqual((self.install_dir / "poke.exe").read_text(encoding="utf-8").strip(), "poke-v0.9.8")

    def test_corrupted_zip_preserves_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        zip_path = self.serve_dir / self.asset_name
        make_windows_zip(zip_path, self.tag)
        valid_digest = sha256_file(zip_path)
        zip_path.write_bytes(zip_path.read_bytes() + b"corrupt")
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{valid_digest}  {self.asset_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertNotEqual(res.returncode, 0)
        self.assertEqual((self.install_dir / "poke.exe").read_text(encoding="utf-8").strip(), "poke-v0.9.8")

    def test_missing_executable_preserves_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        zip_path = self.serve_dir / self.asset_name
        make_windows_zip(zip_path, self.tag, include_gui=False)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{sha256_file(zip_path)}  {self.asset_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertNotEqual(res.returncode, 0)
        self.assertEqual((self.install_dir / "poke.exe").read_text(encoding="utf-8").strip(), "poke-v0.9.8")

    def test_interrupted_replacement_rolls_back_previous_install(self) -> None:
        self._seed_existing_install("v0.9.8")
        zip_path = self.serve_dir / self.asset_name
        make_windows_zip(zip_path, self.tag)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{sha256_file(zip_path)}  {self.asset_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer({"POKE_TEST_FAIL_AFTER_BACKUP": "1"})
        self.assertNotEqual(res.returncode, 0)
        self.assertEqual((self.install_dir / "poke.exe").read_text(encoding="utf-8").strip(), "poke-v0.9.8")
        self.assertTrue((self.install_dir / "stale-old-file.txt").exists())
        leftovers = list(self.install_dir.parent.glob(".poke-install-*"))
        self.assertEqual(leftovers, [])


class BumpVersionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="poke-bump-test-"))
        self.mod = load_script_module("bump_version", BUMP_SCRIPT)

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_detect_bump_kind_ignores_prose_breaking_change_and_honors_footer_and_bang(self) -> None:
        # H43: Prose mentioning "BREAKING CHANGE" must NOT trigger a 1.0.0 major bump
        self.assertEqual(
            self.mod.detect_bump_kind(
                ["fix: clarify docs that mention BREAKING CHANGE in prose"]
            ),
            "patch",
        )
        self.assertEqual(
            self.mod.detect_bump_kind(
                ["docs: explain why we avoid BREAKING CHANGE regressions\n\nNo BREAKING CHANGE here."]
            ),
            "patch",
        )
        # Conventional Commit footer & bang header DO trigger major
        self.assertEqual(
            self.mod.detect_bump_kind(
                ["feat: overhaul IPC\n\nBREAKING CHANGE: drop v0 control schema"]
            ),
            "major",
        )
        self.assertEqual(
            self.mod.detect_bump_kind(["fix(cli)!: remove deprecated flag"]),
            "major",
        )
        self.assertEqual(
            self.mod.detect_bump_kind(["feat(ui): add generation filter"]),
            "minor",
        )

    def test_write_lock_version_rejects_duplicate_root_entries(self) -> None:
        # H43: Duplicate root package entries in Cargo.lock must raise RuntimeError
        lock_file = self.tmp / "Cargo.lock"
        lock_file.write_text(
            'version = 4\n\n'
            '[[package]]\nname = "poke-cli-wrapper"\nversion = "0.3.1"\n\n'
            '[[package]]\nname = "poke-cli-wrapper"\nversion = "0.3.1"\n',
            encoding="utf-8",
        )
        with self.assertRaises(RuntimeError) as ctx:
            self.mod.write_lock_version("0.3.2", path=lock_file)
        self.assertIn("matches=2", str(ctx.exception))

    def test_commits_since_uses_rs_separator_and_run_git_raises_on_error(self) -> None:
        # M38: Commits containing literal `---COMMIT-END---` stay intact under \x1e separation
        repo = self.tmp / "repo"
        repo.mkdir()
        git(repo, "init")
        git(repo, "config", "user.name", "Test Bot")
        git(repo, "config", "user.email", "test@example.com")
        (repo / "a.txt").write_text("1\n", encoding="utf-8")
        git(repo, "add", "a.txt")
        git(repo, "commit", "-m", "chore: base")
        git(repo, "tag", "v0.1.0")

        (repo / "a.txt").write_text("2\n", encoding="utf-8")
        git(repo, "add", "a.txt")
        git(
            repo,
            "commit",
            "-m",
            "fix: handle sentinel\n\nLiteral ---COMMIT-END--- in commit body stays intact.",
        )
        (repo / "a.txt").write_text("3\n", encoding="utf-8")
        git(repo, "add", "a.txt")
        git(repo, "commit", "-m", "feat: second commit")

        orig_run_git = self.mod.run_git
        with mock.patch.object(
            self.mod,
            "run_git",
            side_effect=lambda *a, **kw: orig_run_git(*a, cwd=repo, **kw),
        ):
            commits = self.mod.commits_since("v0.1.0")
        self.assertEqual(len(commits), 2)
        self.assertTrue(any("---COMMIT-END---" in c for c in commits))
        self.assertEqual(self.mod.detect_bump_kind(commits), "minor")

        # M38: run_git raises RuntimeError on git failures unless allow_fail=True
        with self.assertRaises(RuntimeError):
            orig_run_git("rev-parse", "--verify", "refs/tags/does-not-exist", cwd=repo)
        self.assertEqual(
            orig_run_git("rev-parse", "--verify", "refs/tags/does-not-exist", cwd=repo, allow_fail=True),
            "",
        )


class ReleaseNotesTests(unittest.TestCase):
    def test_call_github_models_returns_none_on_null_content(self) -> None:
        # H44: GitHub Models returning `"content": null` must fall back cleanly instead of crashing
        mod = load_script_module("generate_release_notes", RELEASE_NOTES_SCRIPT)

        for payload in (
            {"choices": [{"message": {"role": "assistant", "content": None}}]},
            {"choices": [{"message": None}]},
            {"choices": []},
        ):
            raw = json.dumps(payload).encode("utf-8")

            class _FakeResp:
                def __enter__(self) -> "_FakeResp":
                    return self

                def __exit__(self, *args: object) -> None:
                    return None

                def read(self) -> bytes:
                    return raw

            with mock.patch.object(mod.urllib.request, "urlopen", return_value=_FakeResp()):
                result = mod.call_github_models(
                    "fake-token",
                    "0.3.2",
                    "v0.3.1",
                    [("fix: prevent null crash", "")],
                    "1 file changed",
                    "",
                )
            self.assertIsNone(result)

        fallback = mod.build_fallback_notes("0.3.2", "v0.3.1", [("fix: prevent null crash", "")])
        self.assertIn("Prevent null crash.", fallback)


if __name__ == "__main__":
    unittest.main(verbosity=2)
