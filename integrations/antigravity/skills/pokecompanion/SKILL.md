---
name: pokecompanion
description: >-
  Open, reveal, hide, or control the Poke Companion floating desktop Pokemon pet
  from chat. Use when the user invokes /pokecompanion or asks to launch/open/stop
  Poke Companion, open the Trainer Hub, check companion status, or pin a task.
---

# Poke Companion (`/pokecompanion`)

Control the user's native **Poke Companion** desktop pet (`poke`) cleanly from chat without blocking the terminal.

## Important Guardrails

- **Never run bare `poke` with no subcommand.** In desktop builds, bare `poke` launches the GUI in the foreground and blocks the shell until exited. Always pass a subcommand (`poke pet`, `poke status`, `poke task`, etc.).
- **Resolve `poke` if it is not on the default shell `PATH`** (common on macOS GUI apps):
  check `~/.cargo/bin/poke`, `/usr/local/bin/poke`, `~/.local/bin/poke`, `/opt/homebrew/bin/poke`, and `/Applications/PokeCompanion.app/Contents/MacOS/poke`.

## Supported Actions

Inspect what the user passed after `/pokecompanion` (if anything) and run the single matching command:

| User intent / args | Command to run | Result |
| --- | --- | --- |
| *(no arguments)*, `open`, `show`, `start` | `poke pet` | Launches the floating desktop pet in the background, or reveals it if hidden (does not pop open Trainer Hub). |
| `hub`, `menu`, `settings`, `box`, `dex`, `mart` | `poke pet --hub` | Ensures the GUI is running and opens the Trainer Hub window. |
| `stop`, `close`, `quit`, `exit` | `poke pet --stop` | Gracefully closes the running floating desktop pet. |
| `status`, `stats`, `info` | `poke status` | Prints active partner, level, EXP, streak, and PokéCoins. |
| `task clear` | `poke task --clear` | Clears the currently pinned task/ticket. |
| `task <text>` | `poke task <text>` | Pins a ticket or task description for task-aware partner speech bubbles. |

## Response Style

- Run the command directly and reply concisely (1–2 sentences) confirming the action or summarizing `poke status`.
- If `poke` is not installed on the machine, let the user know they can install it from `https://github.com/locbq/poke-companion`.
