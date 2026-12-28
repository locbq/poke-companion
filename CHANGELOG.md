# Changelog

All notable user-facing changes to **Poke Companion** are documented here. Releases are automatically generated on pushes to `master`.

## [v0.2.0] — 2026-12-25

Welcome to the initial open-source release of **Poke Companion** — a pure native Rust, cross-platform (macOS & Windows) floating Pokémon companion for desktop AI apps and developer CLIs.

### ✨ New Features
- **Zero-Terminal Native GUI (macOS & Windows):** Floating transparent desktop pet, Menu Bar / System Tray icon, frosted hover stats card, right-click quick menu, and 6-tab Trainer Hub built purely in native Rust (no Electron or WebViews).
- **Full-Screen & Multi-Monitor Support:** Floats cleanly above macOS native Full-Screen apps (Antigravity, VS Code, Chrome, Terminal) and tracks popups across arbitrary multi-monitor and portrait screen setups.
- **Direct Desktop AI App Connections:** Privacy-first local integrations for Antigravity, OpenAI Codex, ChatGPT Desktop, Claude Code, Claude Desktop, and Gemini CLI—zero API keys, zero keystroke logging, and zero OS permissions.
- **All First-Stage Starters + Gen 1–9 Packs:** Pick from all 74 Gen 1 first-stage Pokémon bundled offline, plus toggleable Gen 2–9 expansion packs with automatic multi-CDN sprite caching and self-healing repair.
- **Legends-Style Manual Evolutions & Center Ceremony:** Evolutions never interrupt your work automatically—click the glowing **Evolve** pill above your pet to launch a centered frosted Evolution Ceremony with elemental aura, sparkles, 3×–4× pixel flash, mid-flash Cancel, and animated reveal.
- **Wild Encounters, Shinies, PokéMart & Reset Save:** Spawn wild Pokémon (including 1/128 Shiny odds), catch them with Poké/Great/Ultra Balls, spend PokéCoins on Evolution Stones / Link Cable / Everstone, and reset your journey anytime.
- **Clean Sprite-Free Developer CLI:** Full-width PTY wrapper for `claude`, `codex`, `agy`, `gemini`, or any command (`poke run ...`), sharing one live SQLite WAL save with the GUI.

## [v0.2.1] — 2026-12-25

This release brings new improvements and refinements to **Poke Companion v0.2.1**.

### 🔧 Improvements & Bug Fixes
- Enable DWM per-pixel transparency on Windows overlay popups.

## [v0.2.2] — 2026-12-25

This release brings new improvements and refinements to **Poke Companion v0.2.2**.

### 🔧 Improvements & Bug Fixes
- Allow unused_mut on non-macOS NativeOptions.

## [v0.2.3] — 2026-12-25

This release brings new improvements and refinements to **Poke Companion v0.2.3**.

### 🔧 Improvements & Bug Fixes
- Remove POSIX backslash continuation in Windows release step (#2).
- Use single macOS runner and defer release tagging until builds pass (#1).

## [v0.2.4] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.4**.

### 🔧 Improvements & Bug Fixes
- Protect settings files and validate Codex notify payloads (#10) (#15).

## [v0.2.5] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.5**.

### 🔧 Improvements & Bug Fixes
- Clear milestone-dropped link_cable before asserting missing-item rollback (#17).
- Prevent duplicate evolution rewards and stale save updates with transactional actions (#11) (#16).

## [v0.2.6] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.6**.

### 🔧 Improvements & Bug Fixes
- Track Cargo.lock, pin Rust 1.101.0, split Windows steps and capture timings (#5) (#18).

## [v0.2.7] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.7**.

### 🔧 Improvements & Bug Fixes
- Make desktop GUI dependencies optional behind default desktop feature (#4) (#20).

## [v0.2.8] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.8**.

### 🔧 Improvements & Bug Fixes
- Align release tags with built source and verify packages before install (#9) (#21).

## [v0.2.9] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.9**.

### 🔧 Improvements & Bug Fixes
- Remove idle polling and use single-instance lock with control channel (#13) (#22).

## [v0.2.10] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.10**.

### 🔧 Improvements & Bug Fixes
- Share incremental log tailing, cache connector status, fix git clean tracking and dedup turns (#7) (#23).

## [v0.2.11] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.11**.

### 🔧 Improvements & Bug Fixes
- Add bounded parallel recovery, coalesced chains, versioned manifests and reset guards (#12) (#24).

## [v0.2.12] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.12**.

### 🔧 Improvements & Bug Fixes
- Bound animated sprite memory, off-UI decoding & event-driven repaint (#6) (#25).

## [v0.2.13] — 2026-12-26

This release brings new improvements and refinements to **Poke Companion v0.2.13**.

### 🔧 Improvements & Bug Fixes
- Bound output queues, keep input responsive under bursts & coordinate exit (#8) (#26).

## [v0.2.14] — 2026-12-27

This release brings new improvements and refinements to **Poke Companion v0.2.14**.

### 🔧 Improvements & Bug Fixes
- Add Pokemon sprite/item icons and refresh release/CI badges.

## [v0.3.0] — 2026-12-28

This release brings new improvements and refinements to **Poke Companion v0.3.0**.

### ✨ New Features
- Add OS startup, unified AI integrations, /pokecompanion skill, and chime volume slider.
- Add HyperFrames 37s v3 demo project (excluding rendered videos).
- Add 5-state task- and ticket-aware Pokemon dialogs.
- Increase starter kit to 2,000P/10 Poke/5 Great Balls and tighten popup spacing.

### 🔧 Improvements & Bug Fixes
- Prevent multi-tick animated GIF upload requeue livelock.

## [v0.3.1] — 2026-12-28

This release brings new improvements and refinements to **Poke Companion v0.3.1**.

### 🔧 Improvements & Bug Fixes
- Gate desktop-only gif upload test behind desktop feature.

## [v0.4.0] — 2026-12-28

This release brings new improvements and refinements to **Poke Companion v0.4.0**.

### ✨ New Features
- Bundle all 9 Pokemon generations offline, official item sprites, and 4-line speech bubbles.
