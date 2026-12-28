#!/usr/bin/env python3
"""
Generates human-readable, user-facing release notes for Poke Companion using GitHub Models
(via the built-in GITHUB_TOKEN with `models: read`), with a clean deterministic fallback
if the AI endpoint is unavailable or rate-limited.

Also optionally prepends the generated release section to CHANGELOG.md.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_REPO = "locbq/poke-companion"
GITHUB_MODELS_URL = "https://models.github.ai/inference/chat/completions"
GITHUB_MODELS_MODEL = "openai/gpt-4o-mini"


def run_git(*args: str) -> str:
    res = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True)
    return res.stdout.strip() if res.returncode == 0 else ""


def collect_change_context(prev_tag: str) -> tuple[list[tuple[str, str]], str, str]:
    rev_range = f"{prev_tag}..HEAD" if prev_tag else "HEAD"
    raw = run_git("log", rev_range, "--no-merges", "--format=%s%x1f%b%x1e")
    commits: list[tuple[str, str]] = []
    for rec in raw.split("\x1e"):
        rec = rec.strip()
        if not rec:
            continue
        parts = rec.split("\x1f", 1)
        subj = parts[0].strip()
        body = parts[1].strip() if len(parts) > 1 else ""
        if "[skip ci]" in subj or subj.lower().startswith("chore(release):"):
            continue
        commits.append((subj, body))

    if prev_tag:
        diff_stat = run_git("diff", "--stat", f"{prev_tag}..HEAD")
        diff_snippet = run_git(
            "diff",
            f"{prev_tag}..HEAD",
            "--",
            "src/",
            "scripts/",
            "Cargo.toml",
            "README.md",
        )[:12000]
    else:
        diff_stat = "Initial open-source release of Poke Companion."
        diff_snippet = ""

    return commits, diff_stat, diff_snippet


def call_github_models(
    token: str,
    version: str,
    prev_tag: str,
    commits: list[tuple[str, str]],
    diff_stat: str,
    diff_snippet: str,
) -> str | None:
    if not token:
        return None

    commit_lines = "\n".join(
        f"- {subj}" + (f" ({body.splitlines()[0]})" if body else "")
        for subj, body in commits[:60]
    )

    if not prev_tag:
        user_prompt = (
            f"Write concise, exciting, human-readable release notes for the initial open-source "
            f"release v{version} of **Poke Companion** — a pure native Rust cross-platform (macOS & Windows) "
            f"floating desktop Pokemon companion and clean developer CLI for Antigravity, OpenAI Codex, "
            f"ChatGPT Desktop, Claude Code, Claude Desktop, and Gemini CLI.\n\n"
            f"Recent commits:\n{commit_lines or '- Initial release'}\n\n"
            f"Key capabilities in this release:\n"
            f"- Native Rust floating desktop pet + Menu Bar / System Tray + 6-tab Trainer Hub (zero Electron/WebView)\n"
            f"- Floats above macOS native Full-Screen apps & supports multi-monitor setups\n"
            f"- Direct privacy-first connections to Antigravity, Codex, ChatGPT Desktop, Claude Code/Desktop, and Gemini CLI\n"
            f"- All 9 Pokémon generations (#0001–#1025) bundled offline with instant per-generation toggles, full cross-generation evolutions, and 1/32 Shiny starter chance\n"
            f"- Legends-style manual Evolutions with glowing Evolve pill & centered frosted Evolution Ceremony\n"
            f"- Wild encounters, Shiny odds (1/128), PokéMart, PC Box, Pokédex, Save Reset, and clean sprite-free CLI wrapper\n"
        )
    else:
        user_prompt = (
            f"Write crisp, human-readable, user-facing release notes for **Poke Companion v{version}** "
            f"(changes since {prev_tag}).\n\n"
            f"Commit context:\n{commit_lines or '- General improvements and polish'}\n\n"
            f"Changed files summary:\n{diff_stat}\n\n"
            f"Code diff excerpt:\n{diff_snippet}\n"
        )

    system_prompt = (
        "You are a technical product writer drafting GitHub Release notes for an open-source desktop app.\n"
        "Strict rules:\n"
        "1. Write for human end-users (both non-developers and developers) — describe FEATURES and USER-VISIBLE IMPROVEMENTS, NOT raw git commits.\n"
        "2. NEVER include commit hashes, conventional-commit prefixes (`feat:`, `fix:`, `chore:`), PR numbers, or internal Rust filenames/function names.\n"
        "3. Start with a 1-2 sentence summary paragraph, then use ONLY applicable sections from:\n"
        "   - `### ✨ New Features`\n"
        "   - `### 🔧 Improvements & Bug Fixes`\n"
        "4. Combine related small changes into single clear bullet points (3 to 8 bullets total).\n"
        "5. Do NOT include a Downloads or Installation section (that is appended automatically).\n"
        "6. Do NOT include a top-level `#` heading with the version number."
    )

    payload = json.dumps(
        {
            "model": GITHUB_MODELS_MODEL,
            "temperature": 0.35,
            "max_tokens": 700,
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": user_prompt},
            ],
        }
    ).encode("utf-8")

    req = urllib.request.Request(
        GITHUB_MODELS_URL,
        data=payload,
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json",
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
        },
        method="POST",
    )

    try:
        with urllib.request.urlopen(req, timeout=25) as resp:
            data = json.loads(resp.read().decode("utf-8"))
        message = data["choices"][0]["message"]
        if not isinstance(message, dict):
            return None
        raw_content = message.get("content")
        if not isinstance(raw_content, str):
            return None
        content = raw_content.strip()
        if content and len(content) > 25:
            return content
    except (
        urllib.error.URLError,
        TimeoutError,
        KeyError,
        IndexError,
        ValueError,
        TypeError,
        AttributeError,
    ) as exc:
        print(f"Note: GitHub Models unavailable ({exc}); using structured fallback.", file=sys.stderr)
    return None


def humanize_subject(subj: str) -> tuple[str, str]:
    """Classifies a commit subject into ('feature' | 'fix') and strips conventional prefixes."""
    m = re.match(r"^([a-zA-Z0-9_-]+)(?:\([^)]*\))?(!)?:\s*(.+)$", subj)
    if m:
        ctype = m.group(1).lower()
        text = m.group(3).strip()
    else:
        ctype = "other"
        text = subj.strip()

    if text:
        text = text[0].upper() + text[1:]
    if text and not text.endswith((".", "!", "?")):
        text += "."

    if ctype == "feat":
        return "feature", text
    return "fix", text


def build_fallback_notes(version: str, prev_tag: str, commits: list[tuple[str, str]]) -> str:
    if not prev_tag:
        return (
            f"Welcome to the initial open-source release of **Poke Companion v{version}** — "
            "a lightweight, pure native Rust Pokémon companion for macOS & Windows that connects "
            "directly to your favorite AI desktop apps and CLIs.\n\n"
            "### ✨ New Features\n"
            "- **Floating Desktop Pet & System Tray:** Crisp nearest-neighbor pixel art and official Gen 5 animated sprites floating cleanly over both standard desktops and macOS full-screen apps.\n"
            "- **Direct Desktop AI Connections:** Privacy-first local integrations for Antigravity, OpenAI Codex, ChatGPT Desktop, Claude Code, Claude Desktop, and Gemini CLI—zero API keys or OS permissions required.\n"
            "- **6-Tab Trainer Hub:** Browse 420+ first-stage starters across all 9 bundled generations (with 1/32 secret Shiny starter odds), manage your PC Box, track your National Pokédex (#0001–#1025), shop at the PokéMart, toggle offline generations, and reset anytime.\n"
            "- **Legends-Style Manual Evolutions:** Click the glowing **Evolve** pill above your pet to trigger a centered frosted Evolution Ceremony with elemental aura, sparkles, and mid-flash cancel.\n"
            "- **Clean Developer CLI Wrapper:** Wrap `claude`, `codex`, `agy`, `gemini`, or any terminal command with 100% full-width native output and shared live SQLite progress."
        )

    features: list[str] = []
    fixes: list[str] = []
    seen: set[str] = set()
    for subj, _ in commits:
        bucket, clean = humanize_subject(subj)
        key = clean.lower()
        if key in seen or not clean:
            continue
        seen.add(key)
        if bucket == "feature":
            features.append(clean)
        else:
            fixes.append(clean)

    lines = [
        f"This release brings new improvements and refinements to **Poke Companion v{version}**."
    ]
    if features:
        lines.append("\n### ✨ New Features")
        lines.extend(f"- {item}" for item in features[:12])
    if fixes:
        lines.append("\n### 🔧 Improvements & Bug Fixes")
        lines.extend(f"- {item}" for item in fixes[:12])
    if not features and not fixes:
        lines.append("\n### 🔧 Improvements & Bug Fixes")
        lines.append("- General stability, packaging, and performance improvements.")
    return "\n".join(lines)


def build_downloads_section(tag: str, repo: str) -> str:
    base = f"https://github.com/{repo}/releases/download/{tag}"
    raw_base = f"https://raw.githubusercontent.com/{repo}/master/scripts"
    return (
        "\n\n### 📦 Downloads & Quick Install\n\n"
        "| Platform | Package | Notes |\n"
        "| --- | --- | --- |\n"
        f"| **macOS (Apple Silicon)** | [`PokeCompanion-{tag}-macos-arm64.dmg`]({base}/PokeCompanion-{tag}-macos-arm64.dmg) | Drag `PokeCompanion.app` into Applications (includes `poke` CLI) |\n"
        f"| **macOS (Intel)** | [`PokeCompanion-{tag}-macos-x64.dmg`]({base}/PokeCompanion-{tag}-macos-x64.dmg) | Drag `PokeCompanion.app` into Applications (includes `poke` CLI) |\n"
        f"| **Windows (x64)** | [`PokeCompanion-{tag}-windows-x64.zip`]({base}/PokeCompanion-{tag}-windows-x64.zip) | Extract and run `poke-gui.exe` (or `poke.exe` in terminal) |\n"
        f"| **Checksums** | [`SHA256SUMS.txt`]({base}/SHA256SUMS.txt) | Verify download integrity |\n\n"
        "**One-Line Installers:**\n"
        "- **macOS:** `curl -fsSL "
        f"{raw_base}/install.sh | sh`\n"
        "- **Windows (PowerShell):** `irm "
        f"{raw_base}/install.ps1 | iex`\n"
    )


def update_changelog(changelog_path: Path, tag: str, feature_notes: str) -> None:
    today = dt.date.today().isoformat()
    entry = f"## [{tag}] — {today}\n\n{feature_notes.strip()}\n"

    if changelog_path.exists():
        existing = changelog_path.read_text(encoding="utf-8")
        if f"## [{tag}]" in existing:
            return
        header_match = re.match(r"^(# .+\n+(?:.*?\n+)?)(?=## \[|\Z)", existing, flags=re.DOTALL)
        if header_match:
            prefix = header_match.group(1).rstrip() + "\n\n"
            rest = existing[header_match.end() :].lstrip()
            updated = prefix + entry + ("\n" + rest if rest else "")
        else:
            updated = "# Changelog\n\n" + entry + "\n" + existing.lstrip()
    else:
        updated = (
            "# Changelog\n\n"
            "All notable user-facing changes to **Poke Companion** are documented here.\n\n"
            + entry
        )

    changelog_path.write_text(updated, encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate human-readable release notes.")
    parser.add_argument("--version", required=True, help="Release version without leading v (e.g. 0.2.1)")
    parser.add_argument("--prev-tag", default="", help="Previous release git tag (e.g. v0.2.0)")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", DEFAULT_REPO))
    parser.add_argument("--output", required=True, help="Path to write full release_notes.md")
    parser.add_argument("--changelog", default="", help="Optional path to CHANGELOG.md to prepend")
    parser.add_argument("--no-ai", action="store_true", help="Skip GitHub Models API and use fallback")
    args = parser.parse_args()

    version = args.version.lstrip("v")
    tag = f"v{version}"
    commits, diff_stat, diff_snippet = collect_change_context(args.prev_tag)

    token = "" if args.no_ai else os.environ.get("GITHUB_TOKEN", "")
    feature_notes = call_github_models(
        token=token,
        version=version,
        prev_tag=args.prev_tag,
        commits=commits,
        diff_stat=diff_stat,
        diff_snippet=diff_snippet,
    )
    if not feature_notes:
        feature_notes = build_fallback_notes(version, args.prev_tag, commits)

    full_notes = feature_notes.strip() + build_downloads_section(tag, args.repo)
    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(full_notes, encoding="utf-8")

    if args.changelog:
        update_changelog(Path(args.changelog), tag, feature_notes)

    print(f"Wrote release notes for {tag} to {out_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
