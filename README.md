<div align="center">

# ★ Poke Companion (`poke`)

**A lightweight, pure native Rust Pokémon desktop companion & AI CLI wrapper for macOS and Windows.**

Hatch and raise a floating pixel-art Pokémon partner that earns EXP, levels up, evolves through a frosted Evolution Ceremony, and encounters wild & Shiny Pokémon as you chat or code with **Antigravity**, **OpenAI Codex**, **ChatGPT Desktop**, **Claude Code**, **Claude Desktop**, and **Gemini CLI**.

[![Latest Release](https://img.shields.io/github/v/release/locbq/poke-companion?style=flat-square&color=f5c542)](https://github.com/locbq/poke-companion/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/locbq/poke-companion/ci.yml?branch=master&label=CI&style=flat-square)](https://github.com/locbq/poke-companion/actions/workflows/ci.yml)
[![Release Pipeline](https://img.shields.io/github/actions/workflow/status/locbq/poke-companion/release.yml?branch=master&label=Release&style=flat-square)](https://github.com/locbq/poke-companion/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg?style=flat-square)](LICENSE)
[![Platforms](https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows-informational?style=flat-square)](#installation)

</div>

---

## Why Poke Companion?

- **Built for both non-developers & developers:** Non-developers can double-click `PokeCompanion.app` (macOS) or `Poke Companion` (Windows Start Menu) and never touch a terminal. Developers get a fast, sprite-free CLI wrapper (`poke claude`, `poke codex`, `poke agy`, `poke gemini`) sharing the exact same SQLite save live.
- **100% Pure Native Rust — Zero Electron, Zero WebViews:** Crisp Retina/HiDPI nearest-neighbor pixel sprites and official Gen 5 animated GIFs in a ~11 MB native binary with tiny idle memory and CPU usage.
- **Privacy-First by Design:** 100% local. Zero API keys, zero cloud telemetry, zero keystroke logging, and zero macOS Accessibility / Screen Recording permission prompts.

---

## Features

### Floating Desktop Pet & Hover Card
- **Always-On-Top & Full-Screen Ready:** Borderless, transparent, draggable companion that floats above normal desktops **and** native macOS Full-Screen apps (Antigravity, VS Code, Chrome, Terminal), with full multi-monitor and portrait-display support.
- **Razor-Sharp Pixel Art:** Bundled offline full-native cropped sprites for all 151 Gen 1 Pokémon (normal + shiny), automatically upgrading to official **Gen 5 animated pixel-art GIFs** when cached.
- **Clean by Default, Rich on Hover:** Hover over your partner for a frosted stats card showing Level, Type badges, Mood, Friendship hearts, EXP bar, Next Evolution hint, Daily Streak, PokéCoins, Pokédex progress, clickable **Wild Encounter catching**, and one-click **Evolution** buttons.
- **Interactive:** Click to pet (`♥ ♥ ♥`), drag anywhere across screens (position is saved), right-click for quick actions (Switch Partner, Quick-Buy Balls, Pet Size `Small`/`Medium`/`Large`, EXP Pacing, Gentle Roam, 8-bit Chimes), or control from the Menu Bar / System Tray Poké Ball icon.

### Direct Desktop AI App Connections
Connect to desktop AI apps and terminal CLIs without changing your workflow—toggle each app anytime in **Trainer Hub → Connections**:

| App | Platforms | How Poke Companion Connects |
| --- | --- | --- |
| **Antigravity** (App, IDE & `agy` CLI) | macOS, Windows | Local transcript watcher + active app presence |
| **OpenAI Codex** (Desktop App & CLI) | macOS, Windows | Local session JSONL watcher + optional 1-click hook |
| **ChatGPT Desktop** | macOS, Windows | Local app activity + safe foreground presence |
| **Claude Code** (CLI & IDE) | macOS, Windows | Local project JSONL watcher + optional 1-click hook |
| **Claude Desktop** | macOS, Windows | Local log activity + safe foreground presence |
| **Gemini CLI** | macOS, Windows | Local chat JSON watcher + optional 1-click hook |

*(Optional Global Hooks always save a `.poke.bak` backup of your existing config and can be installed or removed with one click.)*

### Legends-Style Manual Evolutions & Center Ceremony
- **Never interrupts your work:** Level-up evolutions never auto-trigger. When a level threshold is met—or when a matching Evolution Stone or Link Cable is in your Bag—a glowing clickable **Evolve** pill with an upward arrow appears above your floating pet (cleanly suppressed if holding an **Everstone**).
- **Centered Frosted Ceremony:** Clicking **Evolve** (or choosing a branch for Eevee) opens a centered frosted Evolution Ceremony with pulsing elemental aura, orbiting 4-point sparkles, 3×–4× pixel silhouette flash with a mid-flash **Cancel** button, golden burst ring, and animated reveal.

### 6-Tab Trainer Hub & Progression
- **Starter Picker:** Search and choose from **all 74 Gen 1 first-stage Pokémon** (classic starters pinned at the top, plus Gastly, Dratini, Abra, Eevee, Magikarp, etc.) with optional nickname.
- **PC Box:** Single active partner at a time—swap partners in one click, edit nicknames, hold/remove Everstone, or trigger ready evolutions.
- **Pokédex:** Filter by name, `#id`, type, or generation—shows crisp sprites (and Shiny variants!) for discovered Pokémon and dark silhouettes for unseen species.
- **PokéMart:** Spend earned PokéCoins on **Poké / Great / Ultra Balls**, **Evolution Stones** (Fire, Water, Thunder, Leaf, Moon, Sun, Prism), **Link Cable**, and **Everstone**.
- **Gen 2–9 Expansion Packs:** Gen 1 is bundled 100% offline; enable any of Gen 2–9 in **Settings & Reset** (or `poke packs enable <2..9>`) with automatic multi-CDN caching and self-healing sprite repair.
- **Reset Anytime:** Start a fresh journey and choose a new starter from **Settings & Reset** (or `poke reset`), preserving settings, connections, and cached packs by default—or choose **Full factory reset** (`poke reset --all`).

---

## Installation

### macOS (Apple Silicon & Intel)

**Option 1 — One-Line Installer (Recommended):**
Installs `PokeCompanion.app` to `/Applications`, links the `poke` CLI to your `PATH`, and clears unsigned Gatekeeper quarantine automatically:
```bash
curl -fsSL https://raw.githubusercontent.com/locbq/poke-companion/master/scripts/install.sh | sh
```

**Option 2 — Direct `.dmg` Download (No Terminal Required):**
1. Download the latest `.dmg` from [**GitHub Releases**](https://github.com/locbq/poke-companion/releases/latest):
   - Apple Silicon (M1/M2/M3/M4): `PokeCompanion-vX.Y.Z-macos-arm64.dmg`
   - Intel Mac: `PokeCompanion-vX.Y.Z-macos-x64.dmg`
2. Open the `.dmg` and drag **PokeCompanion.app** into **Applications**.
3. *First-run macOS Gatekeeper note:* Because this open-source app is ad-hoc signed rather than notarized with a paid Apple Developer ID, macOS may ask for confirmation on first launch—either **Right-click → Open** in Applications, or run:
   ```bash
   xattr -dr com.apple.quarantine /Applications/PokeCompanion.app
   ```

### Windows (x64)

**Option 1 — One-Line PowerShell Installer (Recommended):**
Installs `poke-gui.exe` + `poke.exe` to `%LOCALAPPDATA%\Programs\PokeCompanion`, adds it to your User `PATH`, and creates a **Start Menu** shortcut (`Poke Companion`):
```powershell
irm https://raw.githubusercontent.com/locbq/poke-companion/master/scripts/install.ps1 | iex
```

**Option 2 — Direct `.zip` Download:**
1. Download `PokeCompanion-vX.Y.Z-windows-x64.zip` from [**GitHub Releases**](https://github.com/locbq/poke-companion/releases/latest).
2. Extract anywhere and double-click **`poke-gui.exe`** (runs cleanly with no console window) or use **`poke.exe`** in PowerShell/Windows Terminal.

### Build from Source (Rust / Cargo)

Requires [Rust stable](https://rustup.rs/) (edition 2024):
```bash
cargo install --git https://github.com/locbq/poke-companion
```
Or clone and build locally:
```bash
git clone https://github.com/locbq/poke-companion.git
cd poke-companion
cargo install --path .

# Optional (macOS): assemble double-clickable dist/PokeCompanion.app
./scripts/build_macos_app.sh
open dist/PokeCompanion.app
```

---

## Quick Start Guides

### For Non-Developers (Zero Terminal)
1. **Launch:** Open **Poke Companion** from Applications / Spotlight (macOS) or Start Menu (Windows).
2. **Pick Your Starter:** On first launch, the **Trainer Hub** opens to the **Starter Picker**—search any first-stage Pokémon, enter an optional nickname, and click **Choose as Partner!**
3. **Connect Your AI Apps:** Open the **Connections** tab to see which desktop AI apps (Antigravity, ChatGPT Desktop, Claude Desktop, Codex, etc.) were detected and toggle any you want tracked.
4. **Use Your AI Apps Normally:** Close the Trainer Hub window (`X`)—your Pokémon stays floating on screen and in the Menu Bar / System Tray. Hover for stats, click to pet, drag across monitors, catch wild encounters when they appear, and click the glowing **Evolve** pill when ready!

### For Developers (CLI Wrapper & Live Sync)
All CLI sessions run at **100% full native terminal width & scrollback** (transparent pass-through PTY) while syncing EXP, Git commits, wild encounters, and live mood (`Coding...` / `Happy!`) to your floating desktop pet via SQLite WAL:

```bash
# Launch the native GUI directly
poke

# Wrap your favorite AI CLI (or any shell/tool) at full native terminal width
poke claude --resume
poke codex
poke agy
poke gemini
poke run zsh

# Optional: clean text-only terminal dashboard (zero terminal block sprites)
poke --cli

# Optional: force an in-terminal text-only split-pane HUD
poke --tui claude

# Optional: add recursive-safe shell aliases (`claude`, `codex`, `agy`, `gemini`)
eval "$(poke init zsh)"    # supports zsh, bash, fish
```

---

## CLI Command Reference

| Command | Description |
| --- | --- |
| `poke` | Launch the native GUI (Floating Pet + Menu Bar/Tray + Trainer Hub) |
| `poke --cli` | Open the clean text-only terminal dashboard |
| `poke claude \| codex \| agy \| gemini [args...]` | Wrap the AI CLI with PTY + Git + native log EXP tracking |
| `poke run <cmd> [args...]` | Wrap any arbitrary terminal command or shell |
| `poke pet` / `poke pet --stop` | Launch or cleanly stop the floating desktop pet |
| `poke status` | Print active partner, level, streak, PokéCoins, Pokédex & wild status |
| `poke card` | Print a clean text Trainer Card |
| `poke log [-l 15]` | Print recent EXP, commit, catch, and evolution timeline |
| `poke box` / `poke dex` / `poke mart` | Manage PC Box, Pokédex, or PokéMart from terminal |
| `poke reset [--all] [--yes]` | Reset save & choose a new starter (`--all` resets config & packs too) |
| `poke hooks status \| install \| uninstall` | Manage opt-in global hooks for Claude, Codex, and Gemini |
| `poke packs list \| enable <2..9> \| disable <2..9> \| repair` | Manage and verify cached Gen 2–9 expansion packs |
| `poke init <zsh\|bash\|fish>` | Print optional `POKE_WRAPPED`-guarded shell wrappers |

---

## Gameplay & Progression

- **How EXP & PokéCoins Work:** Completing AI conversation turns, tool execution bursts, Git commits, and meaningful diffs awards EXP and PokéCoins—multiplied by your **Daily Coding Streak** (`1.00×` up to `1.50×`).
- **EXP Pacing Presets:** Switch anytime between **Fast (`3.0×`)**, **Normal (`1.0×`)**, and **Slow (`0.45×`)** in Settings or the pet's right-click menu.
- **Wild Encounters & Shinies:** Milestones spawn wild Pokémon from your enabled generations (with a default **1/128 Shiny** chance). Catch them directly from the Hover Card using Poké, Great, or Ultra Balls—newly caught Pokémon join your PC Box and Pokédex.
- **Manual Evolutions:** Crossing an evolution level—or owning a required Stone / Link Cable—lights up the **Evolve** button without interrupting your session. Equip an **Everstone** in PC Box to suppress the indicator.

---

## Configuration & Save Data

All data is stored locally in standard OS directories (overrideable with `POKE_CONFIG_DIR` and `POKE_DATA_DIR`):

- **macOS / Linux:**
  - Config: `~/.config/poke-cli/config.toml`
  - Save DB, Packs & Animated Sprites: `~/.local/share/poke-cli/`
- **Windows:**
  - Config: `%APPDATA%\poke-cli\config.toml`
  - Save DB, Packs & Animated Sprites: `%LOCALAPPDATA%\poke-cli\`

---

## Troubleshooting & FAQ

- **How do I quit / stop the floating pet?**
  Click the **Poké Ball** icon in your Menu Bar / System Tray → **Quit Poke Companion**, right-click the pet → **Quit**, or run `poke pet --stop`.
- **A Gen 2–9 Pokémon shows a Poké Ball instead of its sprite?**
  Click **Verify & Repair Sprites** in **Trainer Hub → Settings & Reset**, or run `poke packs repair` (Poke Companion also auto-repairs missing pack sprites on launch).
- **macOS says "PokeCompanion cannot be opened because the developer cannot be verified"?**
  Run `xattr -dr com.apple.quarantine /Applications/PokeCompanion.app` (or install via the one-line `install.sh` script, which handles this automatically).
- **Does it work over macOS Full-Screen apps and multiple monitors?**
  Yes! Poke Companion runs as a macOS Menu Bar accessory app with `FullScreenAuxiliary` + `CanJoinAllSpaces` and tracks per-monitor bounds across secondary and portrait displays.

---

## Contributing & Releases

See [CONTRIBUTING.md](CONTRIBUTING.md) for local development instructions and our Conventional Commit rules (`feat:`, `fix:`, `feat!:`) that power automated SemVer bumps and human-readable release notes on every push to `master`. See [CHANGELOG.md](CHANGELOG.md) for version history.

## License & Disclaimer

Released under the [MIT License](LICENSE).

> **Fan Project Disclaimer:** Poke Companion is an unofficial, non-commercial open-source fan project. Pokémon and Pokémon character names/sprites are trademarks of Nintendo, Creatures Inc., and GAME FREAK Inc. Sprite data is sourced from the community [PokéAPI](https://pokeapi.co/) project. This project is not affiliated with, endorsed by, or sponsored by Nintendo, The Pokémon Company, Anthropic, OpenAI, or Google.
