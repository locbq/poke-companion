# Poke Companion — 30-Second Demo Storylines

Target: ~30 s (28–32 s), 1920×1080 @ 30 fps, music + product SFX (no voiceover). All UI labels, hex palettes, Gen 1 pixel sprites (`assets/gen1_sprites.bin`), and 8-bit chiptune chimes (`src/audio/mod.rs`) come directly from this repository.

---

## Option A — "Shift Partner" *(Recommended: a first-time viewer immediately sees how Poke Companion lives over a real AI workspace without interrupting their flow)*

- **Device & Form:** A character does the work × One continuous camera journey across a real desktop workspace.
- **What the viewer sees and feels:** You spend one real coding turn alongside a pixel-art Charmander floating cleanly above a full-screen Antigravity and terminal session—watching it react in comic speech bubbles, earn XP from a `git commit`, catch a wild Shiny Eevee from the frosted hover card, and evolve into Charmeleon only when you click the glowing `↑ Evolve` pill. It feels warm, alive, and effortless—like a tiny desk buddy that turns solo AI sessions into an RPG without ever stealing focus.
- **First two seconds:** Frame 0 opens on a sunlit macOS desktop with an active Antigravity workspace; in the bottom-right corner, a razor-sharp pixel Charmander bobs with three cyan thinking dots and pops a comic speech bubble: `"Fired up! Working on it!"`
- **Beats:** `Hook (Charmander live over Antigravity) → Tension (solo AI wait turns into +45 XP / +40P task bubble) → Reveal (Poke Companion title + 6 local AI app badges) → Proof (git commit +120 XP → Hover Stats Card → catch wild ★SHINY Eevee with Poké Ball wobble) → Payoff (click glowing ↑ Evolve pill → centered frosted Evolution Ceremony burst into Charmeleon) → Claim (100% native Rust · ~11 MB · zero Electron, zero API keys) → End card (Poké Ball + Poke Companion lockup & curl / .dmg install CTA)`
- **Look:** Bright sunlit macOS desktop ground (`#EBEEF4`) contrasting against the real app's dark frosted glass surfaces (`#10141F`), crisp nearest-neighbor pixel sprites, gold (`#FFD64A`) & cyan (`#38D4EE`) status accents, clean sans display type (non-default geometric face) + monospace CLI text.
- **Sound:** Warm upbeat lo-fi synth groove (~118 BPM) that starts gentle and blooms on the first `+XP` drop, layered with the repo's authentic 8-bit square-wave `Encounter`, `Catch`, `LevelUp`, and `Evolution` chimes from `src/audio/mod.rs` plus crisp cursor clicks.

---

## Option B — "Two Workflows, One Partner"

- **Device & Form:** Life before and after × Split screen collapsing into one.
- **What the viewer sees and feels:** The film opens on the silent drag of waiting on an AI prompt, then splits the screen to show Poke Companion's dual identity—zero-terminal `PokeCompanion.app` (Starter Picker + Connections for non-developers) on the left and a full-width `poke claude` terminal on the right—both feeding the exact same live SQLite Pikachu floating on the seam. The split collapses into one unified frame as Pikachu levels up, catches a wild encounter, and shines across both worlds; it feels crisp, clever, and inclusive for both non-devs and terminal power users.
- **First two seconds:** Frame 0 cuts the screen down the middle: left side shows a mute, lifeless terminal blinking `Waiting for response...`; right side drops a crisp pixel Pikachu onto the exact same task with a comic bubble `"Zapping through this task!"` and `+45 XP (+40P)` popping above it.
- **Beats:** `Hook (silent solo wait vs. Pikachu live bubble) → Tension (two audiences: GUI users vs. CLI devs) → Reveal (split collapses onto Poke Companion shared SQLite heart) → Proof (Left: Starter Picker 74 Gen 1 + Connections toggle; Right: poke claude / codex / agy / gemini full-width PTY → unified Hover Stats Card + PokéMart & Wild Catch) → Payoff (Thunder Stone / level-up Evolution Ceremony reveal) → Claim (Zero terminal required—or full-width CLI wrapper) → End card (Poke Companion mark + macOS & Windows install)`
- **Look:** Crisp light porcelain print ground (`#F4F2EC`, 1.5% fine grain) with jet ink (`#141824`) for the framing typography and split rule, snapping into real dark-slate (`#10141F`) native app panels with electric yellow (`#F7D02C`) and Poké Ball red (`#E13232`) highlights.
- **Sound:** Near-silent mechanical room tone for 1.5 s on the "before" side, then a snappy indie-electronic beat (~126 BPM) kicking in the exact frame Pikachu lands, paired with real 8-bit `Catch` and `LevelUp` chimes and crisp toggle clicks.

---

## Option C — "11 MB of Pure Nostalgia" *(The bold pick)*

- **Device & Form:** The result first + A number lands × Match cuts on the beat.
- **What the viewer sees and feels:** Instead of building slowly from a desktop, frame 0 detonates straight inside the centered frosted Evolution Ceremony mid-flash—then match-cuts backward on a punchy beat through circular motifs (golden burst ring → wobbling Poké Ball catching a Shiny → Menu Bar Poké Ball icon → 6 connected AI apps → `~11 MB` pure Rust binary) before slamming back into the full Charmeleon reveal. It feels electric, tactile, and nostalgic like a handheld cartridge commercial reimagined for modern AI tools.
- **First two seconds:** Frame 0 launches directly inside the frosted Evolution Ceremony—white pixel silhouettes flashing rapidly between Charmander and Charmeleon inside a pulsing Fire aura—then hard-cuts on beat 4 to giant ink type on Pokédex crimson: `"YOUR AI WORKFLOW JUST EVOLVED"`.
- **Beats:** `Hook (mid-flash Evolution Ceremony climax) → Reveal (hard cut to bold title + rewind into how it happened) → Proof (match-cut chain on the beat: golden ring → wobbling Poké Ball catching ★SHINY Eevee → Menu Bar icon → 6 AI apps local & private → 74 Gen 1 starters + Gen 2–9 packs → ~11 MB native Rust / 0 Electron) → Payoff (snap back to ceremony climax: golden burst ring + Charmeleon reveal + +125P) → Claim (Pure native Rust. 100% local.) → End card (Poké Ball lockup + GitHub / one-line installer)`
- **Look:** Tactile Pokédex Field-Manual poster aesthetic—bold crimson (`#D9383A`) and warm card cream (`#F7F3E8`) colour planes with 3 px jet-black rules (`#141824`) and giant condensed display type hard-cutting into razor-sharp `#10141F` native app screens and unblurred nearest-neighbor pixel art.
- **Sound:** High-energy retro-modern breakbeat (~130 BPM) entering at full punch on frame 0, stripping down to bass and tight clicks through the match-cut montage, and rising into the repo's authentic 8-bit `Evolution` fanfare on the Charmeleon reveal.
