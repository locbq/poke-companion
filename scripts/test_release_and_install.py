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
import io
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
GUARD_SCRIPT = REPO_ROOT / "scripts" / "publish_release_guard.py"
INSTALL_SH = REPO_ROOT / "scripts" / "install.sh"
INSTALL_PS1 = REPO_ROOT / "scripts" / "install.ps1"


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
        make_macos_tarball(art / f"PokeCompanion-{tag}-macos-arm64.tar.gz", tag)
        make_macos_tarball(art / f"PokeCompanion-{tag}-macos-x64.tar.gz", tag)
        make_windows_zip(art / f"PokeCompanion-{tag}-windows-x64.zip", tag)

        ok = self._run_guard("validate-artifacts", "--artifacts-dir", str(art), "--tag", tag)
        self.assertEqual(ok.returncode, 0, ok.stderr)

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

    def _run_installer(self, extra_env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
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
            ["bash", str(INSTALL_SH)],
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

    def test_valid_upgrade_and_no_leftover_stage_dirs(self) -> None:
        self._seed_existing_install("v0.9.8")
        archive = self.serve_dir / self.archive_name
        make_macos_tarball(archive, self.tag)
        (self.serve_dir / "SHA256SUMS.txt").write_text(
            f"{sha256_file(archive)}  {self.archive_name}\n",
            encoding="utf-8",
        )

        res = self._run_installer()
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertEqual(self._installed_poke_output(), f"poke-{self.tag}")
        self.assertEqual(
            os.readlink(self.app_dir / "PokeCompanion.app" / "Contents" / "MacOS" / "poke-gui"),
            "poke",
        )
        leftovers = list(self.app_dir.glob(".poke-install.*"))
        self.assertEqual(leftovers, [])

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


if __name__ == "__main__":
    unittest.main(verbosity=2)
