<div align="center">

<p>
  <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/versions/generation-v/black-white/animated/1.gif" height="54" alt="Bulbasaur" />
  &nbsp;&nbsp;
  <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/versions/generation-v/black-white/animated/4.gif" height="54" alt="Charmander" />
  &nbsp;&nbsp;
  <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/versions/generation-v/black-white/animated/7.gif" height="54" alt="Squirtle" />
  &nbsp;&nbsp;
  <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/versions/generation-v/black-white/animated/25.gif" height="54" alt="Pikachu" />
  &nbsp;&nbsp;
  <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/versions/generation-v/black-white/animated/133.gif" height="54" alt="Eevee" />
  &nbsp;&nbsp;
  <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/versions/generation-v/black-white/animated/shiny/133.gif" height="54" alt="Shiny Eevee" />
</p>

<h1>
  <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/poke-ball.png" width="30" align="absmiddle" alt="Poké Ball" />
  Poke Companion (<code>poke</code>)
  <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/poke-ball.png" width="30" align="absmiddle" alt="Poké Ball" />
</h1>

**A lightweight, pure native Rust Pokémon desktop companion & AI CLI wrapper for macOS and Windows.**

Raise a floating Pokémon partner that chats along as you work, earns EXP & PokéCoins, evolves through a frosted Evolution Ceremony, and encounters wild & Shiny Pokémon while you use **Antigravity**, **OpenAI Codex**, **ChatGPT Desktop**, **Claude Code**, **Claude Desktop**, and **Gemini CLI**.

[![Latest Release](https://img.shields.io/github/v/release/locbq/poke-companion?sort=semver&label=release&style=flat-square&color=f5c542)](https://github.com/locbq/poke-companion/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/locbq/poke-companion/ci.yml?branch=master&label=CI&style=flat-square)](https://github.com/locbq/poke-companion/actions/workflows/ci.yml)
[![Vibe Coded with Antigravity Neon](https://img.shields.io/badge/Vibe%20Coded-Antigravity%20Neon-8b5cf6?style=flat-square)](https://antigravity.google)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg?style=flat-square)](LICENSE)
[![Platforms](https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows-informational?style=flat-square)](#installation)

*Vibe coded using **Antigravity Neon** — 100% pure native Rust (zero Electron/WebViews), 100% local & privacy-first (zero API keys, zero telemetry, zero OS Accessibility/Screen Recording prompts).*

</div>

---

## Features

- **Floating Desktop Pet & Hover Card:** Borderless, transparent, draggable partner that stays on top across normal desktops, multi-monitor/portrait setups, and native macOS Full-Screen apps—with native-scale sizing (**Small / Medium / Large / XL**), soft elliptical ground shadow, right-click quick actions, gentle roaming, and 8-bit chimes. Hover for a frosted card with **official Gen IX Scarlet & Violet type badges**, mood, EXP bar, active task, wild encounter catching, and ready evolutions.
- **All 1,025 Pokémon (Gen 1–9) Bundled Offline + 3D Animated Sprites:** Crisp Retina/HiDPI 2D pixel sprites (normal + shiny) bundled offline for instant toggles across all 9 generations, automatically upgrading online to **all-3D animated sprites** by default (with a Settings toggle for Gen 5 2D pixel GIFs and adaptive GIF decimation).
- **Battle-Narrator & Task-Aware Speech Bubbles:** Click-through 4-line comic bubbles with randomized **ALL CAPS Pokémon moves**, 18 type personalities, and live task context (tickets, tool steps, Git commits)—toggleable anytime.
- **Multi-Session AI Connections & `/pokecompanion`:** Isolated per-session tracking across concurrent chats prioritizes actively running tasks (with a `+N active` badge) and avoids phantom desktop EXP. Connect directly with **Antigravity** (App/IDE/`agy`), **OpenAI Codex** (App/CLI), **ChatGPT Desktop**, **Claude Code**, **Claude Desktop**, and **Gemini CLI**—plus 1-click integrations for `SessionStart`/`notify` auto-launch, opt-in OS startup, and `/pokecompanion` chat controls (`hub`, `stop`, `status`, `task`).
- **Legends-Style Manual Evolutions & 6-Tab Trainer Hub:** Evolutions never interrupt your work—click the glowing **Evolve** pill (or equip an **Everstone** to suppress it) for a centered frosted Evolution Ceremony supporting full cross-gen & branched evolutions. Manage your journey across **Starter Picker** (420+ first-stage Pokémon, `1/32` secret Shiny starter odds), **PC Box** (showing each Pokémon's caught Poké Ball icon), **National Pokédex**, **Classic PokéMart** (filterable across all **26 mainline Poké Balls**, Evolution/Prism Stones, Everstone, Link Cable & **14 held-trade evolution items**), **Connections**, and **Settings**.

### Gameplay & Progression
- **EXP & PokéCoins:** AI turns (`80P`), tool bursts (`30P`), Git diffs (`80P`), and commits (`300P`) scale with your **Daily Coding Streak** (`1.00×`–`1.50×`), plus `150P` per catch and `250P` per evolution. Switch EXP pacing anytime (**Fast `3.0×`**, **Normal `1.0×`**, **Slow `0.45×`**).
- **Wild Encounters & Shinies:** Milestones spawn wild Pokémon across 5 rarity tiers (**Common 45%**, **Uncommon 30%**, **Rare 17%**, **Very Rare 5%**, **Legendary 3%** including Legendaries, Mythicals, Paradox Pokémon, and Ultra Beasts) with **1/128 wild Shiny** odds. Missed throws never cause a flee; unattended encounters wander off after **8m** (**16m** for Shinies & Legendaries).

---

## Installation

### macOS (Apple Silicon & Intel)
```bash
# One-line verified installer (installs /Applications/PokeCompanion.app + links `poke` on PATH)
curl -fsSL https://raw.githubusercontent.com/locbq/poke-companion/master/scripts/install.sh | sh
```
Or download `PokeCompanion-vX.Y.Z-macos-arm64.dmg` / `macos-x64.dmg` from [**GitHub Releases**](https://github.com/locbq/poke-companion/releases/latest) and drag **PokeCompanion.app** to **Applications**. *(First run: because the app is ad-hoc signed, use **Right-click → Open** or `xattr -dr com.apple.quarantine /Applications/PokeCompanion.app`.)*

### Windows (x64)
```powershell
# One-line PowerShell installer (installs to %LOCALAPPDATA%\Programs\PokeCompanion + Start Menu shortcut)
irm https://raw.githubusercontent.com/locbq/poke-companion/master/scripts/install.ps1 | iex
```
Or download `PokeCompanion-vX.Y.Z-windows-x64.zip` from [**GitHub Releases**](https://github.com/locbq/poke-companion/releases/latest) and run `poke-gui.exe` (no console window) or `poke.exe`.

### From Source (Rust stable, edition 2024)
```bash
cargo install --git https://github.com/locbq/poke-companion
```

---

## Quick Start

**Desktop (Zero Terminal):** Open **Poke Companion** from Applications/Spotlight or the Start Menu, pick your starter, enable your AI apps in **Connections** (1-click integrations auto-backup existing configs to `.poke.bak`), optionally enable **Launch at Computer Startup** in **Settings**, and close the Hub—your partner stays floating on screen and in the Menu Bar / System Tray.

**CLI Wrapper (Live Sync via SQLite WAL):** All wrapped CLI sessions run at full native terminal width & scrollback:
```bash
poke pet                     # Launch/reveal floating pet in background (returns prompt immediately)
poke pet --hub               # Open Trainer Hub
poke claude --resume         # Wrap Claude Code (also: `poke codex`, `poke agy`, `poke gemini`, `poke run <cmd>`)
poke --cli                   # Clean text-only terminal dashboard
poke --tui claude            # In-terminal text-only split-pane HUD
poke startup enable          # Opt-in Launch at Computer Startup
poke integrations install    # Install auto-launch hooks + `/pokecompanion` chat skill/plugin
eval "$(poke init zsh)"      # Optional recursive-safe shell aliases (zsh, bash, fish)
```

---

<details>
<summary><strong>CLI Command Reference & Data Paths</strong></summary>

| Command | Description |
| --- | --- |
| `poke` | Launch the native GUI in the foreground |
| `poke --cli` | Open the text-only terminal dashboard |
| `poke claude \| codex \| agy \| gemini [args...]` | Wrap the AI CLI with PTY + Git + log EXP tracking |
| `poke run <cmd> [args...]` | Wrap any arbitrary command or shell |
| `poke pet [--hub \| --stop]` | Launch/reveal floating pet, open Trainer Hub, or stop the GUI |
| `poke startup status \| enable \| disable` | Manage OS login auto-start (LaunchAgent / HKCU Run / XDG autostart) |
| `poke integrations status \| install \| uninstall [provider]` | Manage 1-click hooks + `/pokecompanion` (`agy`, `claude`, `codex`, `gemini`; alias: `poke hooks`) |
| `poke task [text...] \| --clear` | Pin, inspect, or clear your active ticket/task for speech bubbles |
| `poke status` / `poke card` / `poke log [-l 15]` | Print partner status, Trainer Card, or recent timeline |
| `poke box` / `poke dex` / `poke mart` | Manage PC Box, Pokédex, or PokéMart from terminal |
| `poke packs list \| enable <1..9> \| disable <1..9> \| enable-all` | Toggle bundled offline generations (Gen 1–9) |
| `poke reset [--all] [--yes]` | Reset save & choose a new starter (`--all` resets config too) |
| `poke init <zsh\|bash\|fish>` | Print optional `POKE_WRAPPED`-guarded shell wrappers |

**Local Storage** (overrideable with `POKE_CONFIG_DIR` and `POKE_DATA_DIR`):
- **macOS / Linux:** `~/.config/poke-cli/config.toml` · `~/.local/share/poke-cli/`
- **Windows:** `%APPDATA%\poke-cli\config.toml` · `%LOCALAPPDATA%\poke-cli\`

</details>

<details>
<summary><strong>Troubleshooting & FAQ</strong></summary>

- **Bare `poke` waits on the cursor with no output:** In desktop builds, bare `poke` runs the GUI in the foreground until exited. Use `poke pet` (background), `poke pet --hub`, or `poke --cli`.
- **How do I quit the floating pet?** Menu Bar / System Tray Poké Ball → **Quit**, right-click pet → **Quit**, `poke pet --stop`, or `/pokecompanion stop` in chat.
- **macOS Gatekeeper "developer cannot be verified":** Right-click **PokeCompanion.app** → **Open**, or run `xattr -dr com.apple.quarantine /Applications/PokeCompanion.app`.
- **macOS Full-Screen & multi-monitor support:** Runs as a Menu Bar accessory app (`FullScreenAuxiliary` + `CanJoinAllSpaces`) and tracks per-monitor bounds across secondary and portrait displays.

</details>

---

## Contributing & License

See [CONTRIBUTING.md](CONTRIBUTING.md) for local setup (`./scripts/check_ci.sh` matches GitHub CI) and Conventional Commit guidelines (`feat:`, `fix:`, `feat!:`) used for SemVer bumps and release notes when triggering the manual **Release** workflow on `master`. See [CHANGELOG.md](CHANGELOG.md) for version history.

Released under the [MIT License](LICENSE).

> **Fan Project Disclaimer:** Poke Companion is an unofficial, non-commercial open-source fan project. Pokémon and Pokémon character names/sprites are trademarks of Nintendo, Creatures Inc., and GAME FREAK Inc. Sprite data is sourced from [PokéAPI](https://pokeapi.co/) and [Pokémon Showdown / Smogon Sprites](https://play.pokemonshowdown.com/sprites/). Not affiliated with or endorsed by Nintendo, The Pokémon Company, Anthropic, OpenAI, or Google.
