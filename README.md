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

Hatch and raise a floating pixel-art Pokémon partner that chats along as you work, earns EXP & PokéCoins, evolves through a frosted Evolution Ceremony, and encounters wild & Shiny Pokémon as you chat or code with **Antigravity**, **OpenAI Codex**, **ChatGPT Desktop**, **Claude Code**, **Claude Desktop**, and **Gemini CLI**.

[![Latest Release](https://img.shields.io/github/v/release/locbq/poke-companion?sort=semver&label=release&style=flat-square&color=f5c542)](https://github.com/locbq/poke-companion/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/locbq/poke-companion/ci.yml?branch=master&label=CI&style=flat-square)](https://github.com/locbq/poke-companion/actions/workflows/ci.yml)
[![Release Pipeline](https://img.shields.io/github/actions/workflow/status/locbq/poke-companion/release.yml?branch=master&label=Release&style=flat-square)](https://github.com/locbq/poke-companion/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg?style=flat-square)](LICENSE)
[![Platforms](https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows-informational?style=flat-square)](#installation)

</div>

---

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/poke-ball.png" width="24" align="absmiddle" alt="Poké Ball" /> Why Poke Companion?

- **Built for both non-developers & developers:** Non-developers can double-click `PokeCompanion.app` (macOS) or `Poke Companion` (Windows Start Menu) and never touch a terminal. Developers get a fast, sprite-free CLI wrapper (`poke claude`, `poke codex`, `poke agy`, `poke gemini`) sharing the exact same SQLite save live.
- **100% Pure Native Rust — Zero Electron, Zero WebViews:** Crisp Retina/HiDPI nearest-neighbor pixel sprites for **all 1,025 Pokémon across Generations 1–9 bundled offline** plus on-demand animated GIFs in a ~15 MB native binary with tiny idle memory and CPU usage.
- **Privacy-First by Design:** 100% local. Zero API keys, zero cloud telemetry, zero keystroke logging, and zero macOS Accessibility / Screen Recording permission prompts.

---

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/master-ball.png" width="24" align="absmiddle" alt="Master Ball" /> Features

### <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/soothe-bell.png" width="22" align="absmiddle" alt="Soothe Bell" /> Floating Desktop Pet, Speech Bubbles & Hover Card
- **Always-On-Top & Full-Screen Ready:** Borderless, transparent, draggable companion that floats above normal desktops **and** native macOS Full-Screen apps (Antigravity, VS Code, Chrome, Terminal), with full multi-monitor and portrait-display support.
- **Razor-Sharp Pixel Art (All 9 Generations Offline):** Bundled 100% offline full-native cropped 2D pixel sprites for **all 1,025 Pokémon across Generations 1–9** (normal + shiny, 2,050 sprites total), automatically upgrading to on-demand **official Gen 5 2D animated GIFs** (`#0001`–`#0649`) and **Showdown 2D pixel → 3D animated GIFs** (`#0650`–`#1025`) when online.
- **Floating Comic Speech Bubbles:** Event-driven, click-through speech bubbles above your partner supporting **up to 4 wrapped lines** of playful dev-buddy & task-aware context (tickets, topics, tool steps, Git commits) across **all 18 Pokémon type personalities**—toggleable anytime via **Pet Speech** and **Task-Aware Speech**.
- **Clean by Default, Rich on Hover:** Hover over your partner for a frosted stats card showing Level, Type badges, Mood, Friendship hearts, EXP bar, Next Evolution hint, Daily Streak, PokéCoins, Pokédex progress, clickable **Wild Encounter catching** with live flee countdown, and one-click **Evolution** buttons.
- **Interactive:** Click to pet (`♥ ♥ ♥`), drag anywhere across screens (position is saved), right-click for quick actions (Switch Partner, Quick-Buy Balls, Pet Size `Small`/`Medium`/`Large`, EXP Pacing, Pet Speech, Gentle Roam, 8-bit Chimes), or control from the Menu Bar / System Tray Poké Ball icon.

### <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/vs-seeker.png" width="22" align="absmiddle" alt="VS Seeker" /> Direct Desktop AI App Connections
Connect to desktop AI apps and terminal CLIs without changing your workflow—toggle each app anytime in **Trainer Hub → Connections**:

| App | Platforms | How Poke Companion Connects |
| --- | --- | --- |
| **Antigravity** (App, IDE & `agy` CLI) | macOS, Windows | Local transcript watcher + 1-click plugin (`SessionStart` auto-launch + `/pokecompanion`) |
| **OpenAI Codex** (Desktop App & CLI) | macOS, Windows | Local session JSONL watcher + 1-click integration (`notify` auto-launch + `/pokecompanion`) |
| **ChatGPT Desktop** | macOS, Windows | Local app activity + safe foreground presence |
| **Claude Code** (CLI & IDE) | macOS, Windows | Local project JSONL watcher + 1-click integration (`SessionStart` auto-launch + `/pokecompanion`) |
| **Claude Desktop** | macOS, Windows | Local log activity + safe foreground presence |
| **Gemini CLI** | macOS, Windows | Local chat JSON watcher + 1-click integration (`SessionStart` auto-launch + `/pokecompanion`) |

*(Optional Integrations always save a `.poke.bak` backup of your existing config and can be installed or removed with one click via **Trainer Hub → Connections** or `poke integrations install`.)*

### <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/poke-flute.png" width="22" align="absmiddle" alt="Poké Flute" /> Auto-Launch & `/pokecompanion` Chat Skill / Plugin
- **Launch at Computer Startup (Opt-In):** Toggle **Launch at Computer Startup** in **Trainer Hub → Settings** or run `poke startup enable` (`poke startup disable` / `poke startup status`). Uses zero-privilege, user-level login items (**macOS** `~/Library/LaunchAgents/com.pokecli.companion.plist`, **Windows** `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, **Linux** `~/.config/autostart/poke-companion.desktop`) and starts quietly as the floating pet + Menu Bar/Tray icon without popping open the Trainer Hub. Quitting manually keeps the pet closed until next login or relaunch.
- **AI Session Auto-Launch Fallback:** Installing an integration registers lightweight `SessionStart` hooks for **Antigravity**, **Claude Code**, and **Gemini CLI** (plus a per-session-deduplicated `notify` hook for **Codex**). If the pet was closed earlier, starting a new AI session quietly relaunches it in the background without stealing focus or blocking your agent loop—toggleable anytime via **Auto-launch Floating Pet when a hooked AI session starts** in **Trainer Hub → Connections** (`connections.auto_launch_on_ai_session` in `config.toml`).
- **Control Your Partner From Chat (`/pokecompanion`):** Installing an integration also installs the native **Antigravity plugin** (`~/.gemini/config/plugins/poke-companion/`) and the **`/pokecompanion` skill/command** for **Claude Code**, **Codex**, and **Gemini CLI** (source bundle also available in [`integrations/`](integrations/)):
  - `/pokecompanion` — launch or reveal the floating pet without opening the Trainer Hub
  - `/pokecompanion hub` — open and focus the Trainer Hub window
  - `/pokecompanion stop` — gracefully close the floating pet
  - `/pokecompanion status` — print active partner, level, streak, and PokéCoins
  - `/pokecompanion task <text>` / `/pokecompanion task clear` — pin or clear a ticket/task for task-aware speech bubbles

### <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/fire-stone.png" width="22" align="absmiddle" alt="Fire Stone" /> Legends-Style Manual Evolutions & Center Ceremony
- **Never interrupts your work:** Level-up evolutions never auto-trigger. When a level threshold is met—or when a matching Evolution Stone or Trade Item (Link Cable, Metal Coat, Magmarizer, etc.) is in your Bag—a glowing clickable **Evolve** pill with an upward arrow appears above your floating pet (cleanly suppressed if holding an <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/everstone.png" width="18" align="absmiddle" alt="Everstone" /> **Everstone**).
- **Centered Frosted Ceremony & Cross-Gen Evolutions:** Supports **full cross-generation & branched evolutions** across all 9 generations (all 8 Eeveelutions, Golbat → Crobat, Scyther → Scizor/Kleavor, Primeape → Annihilape, Tyrogue, Applin, Charcadet, and more) via PokéMart stones & Trade Items. Clicking **Evolve** opens a centered frosted Evolution Ceremony with pulsing elemental aura, orbiting 4-point sparkles, 3×–4× pixel silhouette flash with a mid-flash **Cancel** button, golden burst ring, and animated reveal.

### <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/town-map.png" width="22" align="absmiddle" alt="Town Map" /> 6-Tab Trainer Hub & Progression
- **Starter Picker:** Search and filter by generation across **420+ first-stage Pokémon from Generations 1–9** (all 27 mainline regional starters + Pikachu & Eevee featured at the top; Legendaries, Mythicals, Paradox Pokémon, and Ultra Beasts excluded) with optional nickname and a **secret 1/32 (~3.1%) Shiny starter chance** revealed only after you choose!
- **PC Box:** Single active partner at a time—swap partners in one click, edit nicknames, hold/remove Everstone, or trigger ready evolutions.
- **National Pokédex (`#0001`–`#1025`):** Filter by name, `#id`, type, or generation with smooth virtualized scrolling—shows crisp sprites (and Shiny variants!) for discovered Pokémon and dark silhouettes for unseen species.
- **Classic PokéMart:** Filterable by category (`All`, `Poké Balls`, `Stones`, `Trade Items`, `Held Items`) with authentic classic-priced items:
  - <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/poke-ball.png" width="18" align="absmiddle" alt="Poké Ball" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/great-ball.png" width="18" align="absmiddle" alt="Great Ball" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/ultra-ball.png" width="18" align="absmiddle" alt="Ultra Ball" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/master-ball.png" width="18" align="absmiddle" alt="Master Ball" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/quick-ball.png" width="18" align="absmiddle" alt="Quick Ball" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/moon-ball.png" width="18" align="absmiddle" alt="Moon Ball" /> **All 26 Classic Mainline Poké Balls** — **Poké Ball** (`200P`, +1 free **Premier Ball** per 10 bought), **Great Ball** (`600P`), **Ultra Ball** (`1,200P`), **Master Ball** (`100,000P`, 100% guaranteed catch & rare 30-day streak / 100-commit drop), plus **12 Specialty Balls** (Premier, Heal, Net, Dive, Nest, Repeat, Timer, Luxury, Quick, Dusk, Dream, Beast), **7 Apricorn Balls** (Fast, Level, Lure, Heavy, Love, Friend, Moon), and **Safari / Sport / Cherish Balls** with authentic situational catch bonuses & friendship perks.
  - <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/fire-stone.png" width="18" align="absmiddle" alt="Fire Stone" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/water-stone.png" width="18" align="absmiddle" alt="Water Stone" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/thunder-stone.png" width="18" align="absmiddle" alt="Thunder Stone" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/leaf-stone.png" width="18" align="absmiddle" alt="Leaf Stone" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/moon-stone.png" width="18" align="absmiddle" alt="Moon Stone" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/sun-stone.png" width="18" align="absmiddle" alt="Sun Stone" /> **Evolution Stones** (`2,100P`) &nbsp;•&nbsp; <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/shiny-stone.png" width="18" align="absmiddle" alt="Prism Stone" /> **Prism Stone** (`2,400P`) &nbsp;•&nbsp; <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/everstone.png" width="18" align="absmiddle" alt="Everstone" /> **Everstone** (`500P`)
  - <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/linking-cord.png" width="18" align="absmiddle" alt="Link Cable" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/metal-coat.png" width="18" align="absmiddle" alt="Metal Coat" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/dragon-scale.png" width="18" align="absmiddle" alt="Dragon Scale" /> <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/magmarizer.png" width="18" align="absmiddle" alt="Magmarizer" /> **Trade Items** (`2,500P`) — Link Cable + all 14 canonical held-trade evolution items (King's Rock, Metal Coat, Dragon Scale, Upgrade, Deep Sea Tooth & Scale, Protector, Electirizer, Magmarizer, Dubious Disc, Reaper Cloth, Prism Scale, Sachet, Whipped Dream)
- **All 9 Generations Bundled Offline (Instant Toggles):** Every generation (`Gen 1`–`Gen 9`, `#0001`–`#1025`) is bundled directly inside the binary and enabled by default on fresh installs—toggle any subset of generations on or off instantly in **Settings & Reset** (or `poke packs`), with an **Enable All 9 Gens** button for players upgrading from earlier versions.
- **Reset Anytime:** Start a fresh journey and choose a new starter from **Settings & Reset** (or `poke reset`), preserving settings and connections by default—or choose **Full factory reset** (`poke reset --all`).

---

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/great-ball.png" width="24" align="absmiddle" alt="Great Ball" /> Installation

### macOS (Apple Silicon & Intel)

**Option 1 — One-Line Installer (Recommended):**
Downloads the latest release, verifies its `SHA256SUMS.txt` checksum, atomically installs `PokeCompanion.app` to `/Applications`, and links the `poke` CLI to your `PATH`:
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

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/rare-candy.png" width="24" align="absmiddle" alt="Rare Candy" /> Quick Start Guides

### For Non-Developers (Zero Terminal)
1. **Launch:** Open **Poke Companion** from Applications / Spotlight (macOS) or Start Menu (Windows).
2. **Pick Your Starter:** On first launch, the **Trainer Hub** opens to the **Starter Picker**—search any first-stage Pokémon, enter an optional nickname, and click **Choose as Partner!**
3. **Connect Your AI Apps & Startup:** Open **Connections** to toggle detected AI apps and click **1-Click Install Integration** for auto-launch + `/pokecompanion` chat commands. Optionally enable **Launch at Computer Startup** in **Settings**.
4. **Use Your AI Apps Normally:** Close the Trainer Hub window (`X`)—your Pokémon stays floating on screen and in the Menu Bar / System Tray. Hover for stats, click to pet, drag across monitors, catch wild encounters when they appear, and click the glowing **Evolve** pill when ready!

### For Developers (CLI Wrapper & Live Sync)
All CLI sessions run at **100% full native terminal width & scrollback** (transparent pass-through PTY) while syncing EXP, Git commits, wild encounters, and live mood (`Coding...` / `Happy!`) to your floating desktop pet via SQLite WAL:

```bash
# Launch or reveal the floating desktop pet in the background (returns prompt immediately)
poke pet

# Open the Trainer Hub directly, or launch the GUI in the foreground
poke pet --hub
poke

# Optional: auto-launch at computer login & install AI integrations (hooks + /pokecompanion)
poke startup enable
poke integrations install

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

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/up-grade.png" width="24" align="absmiddle" alt="Up-Grade" /> CLI Command Reference

| Command | Description |
| --- | --- |
| `poke` | Launch the native GUI in the foreground (Floating Pet + Menu Bar/Tray + Trainer Hub) |
| `poke --cli` | Open the clean text-only terminal dashboard |
| `poke claude \| codex \| agy \| gemini [args...]` | Wrap the AI CLI with PTY + Git + native log EXP tracking |
| `poke run <cmd> [args...]` | Wrap any arbitrary terminal command or shell |
| `poke pet` / `poke pet --hub` / `poke pet --stop` | Launch/reveal the floating pet in the background, open Trainer Hub, or cleanly stop the GUI |
| `poke startup status \| enable \| disable` | Manage Launch at Computer Startup (macOS LaunchAgent / Windows Run / Linux autostart) |
| `poke integrations status \| install \| uninstall [provider]` | Manage 1-click AI integrations (auto-launch hooks + `/pokecompanion` skill/plugin) for `agy`, `claude`, `codex`, `gemini` |
| `poke task [text...] \| --clear` | Pin, inspect, or clear your active ticket/task for task-aware partner speech |
| `poke status` | Print active partner, level, streak, PokéCoins, Pokédex & wild status |
| `poke card` | Print a clean text Trainer Card |
| `poke log [-l 15]` | Print recent EXP, commit, catch, and evolution timeline |
| `poke box` / `poke dex` / `poke mart` | Manage PC Box, Pokédex, or PokéMart from terminal |
| `poke reset [--all] [--yes]` | Reset save & choose a new starter (`--all` resets config too) |
| `poke hooks status \| install \| uninstall` | Alias for `poke integrations` |
| `poke packs list \| enable <1..9> \| disable <1..9> \| enable-all` | Toggle bundled offline generations (Gen 1–9) |
| `poke init <zsh\|bash\|fish>` | Print optional `POKE_WRAPPED`-guarded shell wrappers |

---

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/exp-share.png" width="24" align="absmiddle" alt="Exp. Share" /> Gameplay & Progression

- <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/amulet-coin.png" width="18" align="absmiddle" alt="Amulet Coin" /> **How EXP & PokéCoins Work:** Completing AI conversation turns (`80P`), tool bursts (`30P`), Git diffs (`80P`), and Git commits (`300P`) awards EXP and PokéCoins—both multiplied by your **Daily Coding Streak** (`1.00×` up to `1.50×`, targeting ~10,000P/day of active coding), plus `150P` per catch and `250P` per evolution.
- <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/rare-candy.png" width="18" align="absmiddle" alt="Rare Candy" /> **EXP Pacing Presets:** Switch anytime between **Fast (`3.0×`)**, **Normal (`1.0×`)**, and **Slow (`0.45×`)** in Settings or the pet's right-click menu.
- <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/ultra-ball.png" width="18" align="absmiddle" alt="Ultra Ball" /> **Wild Encounters, Rarity Tiers & Shinies:** Milestones spawn wild Pokémon across explicit rarity tiers (**Common 45%**, **Uncommon 30%**, **Rare 17%**, **Very Rare 5%**, and **Legendary 3%** once unlocked — including **Legendaries, Mythicals, Paradox Pokémon, and Ultra Beasts** — with **1/128 wild Shiny** odds and **1/32 secret Shiny starter** odds). Mainline-style catching never flees on missed throws, while unattended wild Pokémon wander off after **8 minutes** (**16 minutes** for Shinies & Legendaries).
- <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/everstone.png" width="18" align="absmiddle" alt="Everstone" /> **Manual Evolutions:** Crossing an evolution level—or owning a required Evolution Stone or Trade Item—lights up the **Evolve** button without interrupting your session. Equip an **Everstone** in PC Box to suppress the indicator.

---

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/ultra-ball.png" width="24" align="absmiddle" alt="Ultra Ball" /> Configuration & Save Data

All data is stored locally in standard OS directories (overrideable with `POKE_CONFIG_DIR` and `POKE_DATA_DIR`):

- **macOS / Linux:**
  - Config: `~/.config/poke-cli/config.toml`
  - Save DB & Cached Animated GIFs: `~/.local/share/poke-cli/`
- **Windows:**
  - Config: `%APPDATA%\poke-cli\config.toml`
  - Save DB & Cached Animated GIFs: `%LOCALAPPDATA%\poke-cli\`

---

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/shiny-stone.png" width="24" align="absmiddle" alt="Shiny Stone" /> Troubleshooting & FAQ

- **Why does running bare `poke` in a terminal show no output and wait on the cursor?**
  In desktop builds, bare `poke` runs the native GUI directly in the foreground until exited. Use `poke pet` to launch or reveal the floating pet in the background and return your shell prompt immediately, `poke pet --hub` to open the Trainer Hub, or `poke --cli` for the terminal dashboard.
- **How do I quit / stop the floating pet?**
  Click the **Poké Ball** icon in your Menu Bar / System Tray → **Quit Poke Companion**, right-click the pet → **Quit**, run `poke pet --stop`, or invoke `/pokecompanion stop` in chat.
- **I upgraded from v0.3.0 and only see Gen 1 — how do I unlock all 9 generations?**
  Existing configs are preserved on upgrade so nothing changes unexpectedly. Open **Trainer Hub → Settings & Reset** and click **Enable All 9 Gens** (or run `poke packs enable-all`)—no downloads required, all 9 generations are bundled offline! You can also toggle any subset of generations on or off anytime (as long as at least 1 remains active).
- **macOS says "PokeCompanion cannot be opened because the developer cannot be verified"?**
  Right-click **PokeCompanion.app** in Applications → **Open**, or run `xattr -dr com.apple.quarantine /Applications/PokeCompanion.app` after verifying the release checksum.
- **Does it work over macOS Full-Screen apps and multiple monitors?**
  Yes! Poke Companion runs as a macOS Menu Bar accessory app with `FullScreenAuxiliary` + `CanJoinAllSpaces` and tracks per-monitor bounds across secondary and portrait displays.

---

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/linking-cord.png" width="24" align="absmiddle" alt="Link Cable" /> Contributing & Releases

See [CONTRIBUTING.md](CONTRIBUTING.md) for local development instructions and our Conventional Commit rules (`feat:`, `fix:`, `feat!:`) that power automated SemVer bumps and human-readable release notes on every push to `master`. See [CHANGELOG.md](CHANGELOG.md) for version history.

## <img src="https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/everstone.png" width="24" align="absmiddle" alt="Everstone" /> License & Disclaimer

Released under the [MIT License](LICENSE).

> **Fan Project Disclaimer:** Poke Companion is an unofficial, non-commercial open-source fan project. Pokémon and Pokémon character names/sprites are trademarks of Nintendo, Creatures Inc., and GAME FREAK Inc. Sprite data is sourced from the community [PokéAPI](https://pokeapi.co/) and [Pokémon Showdown / Smogon Sprites](https://play.pokemonshowdown.com/sprites/) projects. This project is not affiliated with, endorsed by, or sponsored by Nintendo, The Pokémon Company, Anthropic, OpenAI, or Google.
