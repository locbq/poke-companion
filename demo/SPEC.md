# SPEC — Poke Companion v3 Demo ("Shift Partner — Intro + Task-Aware Edition")

```text
GOAL:    Open with a clean, unhurried 2.82 s title card where Charmander pops out of a pixel
         Poké Ball, then bloom directly on the 128 BPM music drop into a crisp 37.0 s product
         walkthrough showing that Poke Companion is a lightweight (~11 MB), 100% local native Rust
         floating Pokémon partner that reacts to live tickets, file edits, test failures, and
         commits across AI apps—while turning work into a nostalgic RPG with wild Shinies, a
         2,000P starter kit, and manual Evolution Ceremonies.

OUTPUT:  HyperFrames, 1920 x 1080, 30 fps, SDR H.264 MP4 (demo/renders/poke-companion-demo-v3.mp4)

TIME:    37.0 s x 30 fps = 1110 frames
         BGM: assets/audio/bgm-indie-game.wav (128 BPM, beat interval = 0.46875 s, 1 bar = 1.875 s).
         Mounted at data-start="0.94" (data-duration="36.06") so Beat 0 drop (0.94 + 1.885 = 2.825 s)
         lands on the EXACT frame Antigravity opens (2.82 s), while the track's natural 35.88 s
         ring-out finishes cleanly at 36.82 s on the End Card (33.30–37.00 s).
         Every scene cut snaps directly to a measured 128 BPM beat downbeat.

LOOK:    Daylight macOS Studio aesthetic + authentic 5-state speech accent palette:
           - Daylight Intro Card (Scene 0): radial #FFFFFF -> #F4F6FA -> #E8ECF4
           - Sunlit Desktop Ground (Scenes 1, 2, 4): radial #F6F2E9 -> #E8ECF2 -> #DDE3EE
           - Studio Hub Stage (Scene 3): #F2F4F8 + 28 px dot grid rgba(16, 20, 31, 0.11)
           - Macro Frosted Stage (Scene 5): radial #ECF0F6 -> #DCE2EC -> #CFD7E5
           - Centered Ceremony Spotlight (Scene 6, sole dark world): radial #262133 -> #161B2A -> #0F1420
           - Daylight End Card (Scene 7): #F6F7FA solid bright studio paper
         Native Rust UI Surfaces (src/gui/hub.rs, pet_viewport.rs, ceremony.rs):
           - Hub / Card: #10141F | Surface: #181E2E | Top bar: #161C2C | Border: #32405E
           - Tighter popup spacing matching commit 3794d79 (snug bubble tail directly over sprite)
         Meaningful Product Accents (src/pet/speech.rs & pet_viewport.rs):
           - Normal Fire Flair: #EE8130 | Snag Coral: #FF865C border + #FFDCC8 text
           - Milestone Gold: #FFD64A / #FACC3E | Cyan Active/EXP: #38D4EE / #56E0F2
           - Done/Committed Green: #68E092 | Hearts Pink: #FF729C | Poké Ball Crimson: #E13232
         Typography (bundled HyperFrames faces):
           - Display: Outfit 800 (58–94 px, -0.025em) | UI: Nunito 700/800 (>= 28 px) | CLI: IBM Plex Mono 600 (>= 28 px)

OBJECTS: - Bundled Gen 1 pixel sprites (assets/sprites/charmander.png, charmeleon.png, white/gold
           silhouettes, eevee-shiny.png, starter parade, pokeball.png, greatball.png — image-rendering: pixelated)
         - Oversized macOS pointer cursor (96–100 px white/dark-stroke SVG arrow)
         - Authentic UI panels: Daylight Poké Ball Intro Card, 5-state Comic Speech Bubble
           (Normal/Snag/Done/Milestone tones + [Agy]/[Claude] multi-session prefixes), Antigravity
           + cargo test runner, Trainer Hub Connections + Current Task & Ticket Pin card,
           full-width `poke claude` terminal, 1.85x Hover Stats Card with live Active Task pill &
           2,000P / 10 Poké / 5 Great starter kit, 2.15x Centered Frosted Evolution Ceremony.

MOTION:  - Intro pop: Poké Ball 3-beat wobble (0.08–0.64 s) -> golden burst ring & back.out(1.65)
           Charmander spring (0.68 s) -> happy bounce -> golden-rimmed radial sunlight bloom (2.48–2.81 s).
         - Enter: power4.out (0.30–0.42 s) | Character pop/hop: back.out(1.45–1.65)
         - Snag flinch: crisp 3-beat horizontal recoil (-14px / +12px / -7px / 0) + sweat drop on frame +0
         - Camera push / slide: power2.inOut (0.44–0.55 s) | Transitions: golden radial bloom, push,
           daylight flood, upward clip-path terminal shutter (zero text stretch), radial iris from clicked pill.
         - Landed titles stay DEAD STILL; zero breathing UI loops; zero blank seam frames.

SHOTS (all 8 scenes locked to 0.94 s + 128 BPM beat grid):
  0. s00-intro (0.00–2.82s, f0–f85):
     Frame 0 opens thumbnail-ready on bright studio paper with pixel Poké Ball, black/gold badge
     "PURE NATIVE RUST · ~11 MB · 100% LOCAL", bold "Poke Companion", and "A Pokémon partner for
     your AI apps & CLI". Poké Ball wobbles (0.08–0.64 s) and pops at 0.68 s [sfx-pop-0] with a
     golden burst ring + sparkles as Charmander springs out. Music pickup enters at 0.94 s;
     2.48–2.81 s forward push + golden shockwave ring + warm radial iris opens directly onto
     Antigravity on Beat 0 (2.825 s).

  1. s01-hook (2.82–7.51s, f85–f225):
     Sunlit Antigravity workspace (`feat/PROJ-123-oauth-refresh`) opens right on Beat 0 groove drop.
     `src/auth.rs` shows complete code (`if tok.expired(now) { renew() }`) with zero blank gap;
     Charmander bobs with cyan dots & State 1 Starting bubble: "[Agy] Fired up on PROJ-123!".
     At 4.70 s (Beat 4!), line swaps cleanly in-place to green `+ if tok.expired(now + skew) { renew() }`
     and bubble swaps to State 2 Doing [sfx-pop-1]: "[Agy] Blazing along — editing auth.rs...".
     Headline lands left (4.84 s): "Your partner knows what you're building". Handoff: forward push.

  2. s02-snag-finish (7.51–12.67s, f225–f380):
     Antigravity cargo test runner on sunlit desktop. At 7.73 s `cargo test auth::refresh` prints
     red FAILED (`token_expiry_edge_case`). At 7.75 s [sfx-snag-1], Charmander flinches sideways with
     a sweat drop and bubble snaps to coral #FF865C State 3 Snag: "[Agy] Sparks flew: PROJ-123 test
     failed!". At 9.91 s (Beat 15!), fix lands -> green `✓ 14 passed`, Charmander jumps with sparkles
     & bubble swaps to State 4 Finished [sfx-pop-2]: "[Agy] Blazed through PROJ-123! +45 XP (+40P)".
     Handoff: crisp daylight flood into Trainer Hub.

  3. s03-hub-pin (12.67–17.82s, f380–f535):
     Clean dot-grid studio framing Trainer Hub `Connections` (1.35x). Headline: "Meet Poke Companion"
     / "Pure native Rust · ~11 MB · 100% local". Shows all 6 AI apps + `Current Task & Ticket Pin`
     card (`poke task PROJ-123`, `Active: PROJ-123 fix OAuth`, secrets redacted locally).
     At 14.55 s (Beat 25), cursor clicks Claude Code toggle ON [sfx-click-1] -> cyan Active Now.
     At 15.17 s `$ poke claude` ribbon rises; 17.47–17.81 s upward dark clip-path shutter wipe into Scene 4.

  4. s04-commit-wild (17.82–22.98s, f535–f689):
     Full-width macOS Terminal running `poke claude` on sunlit desktop. At 18.28 s (Beat 33),
     `git commit -m "fix(PROJ-123): refresh oauth"` succeeds -> Charmander hops & pops
     State 5 Committed with [Claude] multi-session tag [sfx-pop-3]: "[Claude] Committed PROJ-123!
     +120 XP". At 20.16 s (Beat 37), "★ LEVEL UP! Lv.16!" [sfx-levelup-1] + golden `↑ Evolve` pill
     springs above pet. At 21.58 s (Beat 40), wild pill `★ Wild Shiny Eevee` snaps beneath pet
     [sfx-encounter-1] + "★ Shiny Eevee spotted!". Cursor clicks pet at 22.50 s [sfx-click-2] -> zoom.

  5. s05-hover-catch (22.98–28.14s, f689–f844):
     1.85x isolated Frosted Hover Stats Card + large Charmander & `↑ Evolve` pill on right.
     Shows Charmander Lv.16, FIRE, Happy! (Claude Code), green Active Task pill
     `• Committed: PROJ-123: fix OAuth refresh`, 5 hearts, full EXP bar, upgraded starter kit
     `Streak 7d (1.35x) • 2,000P • Dex 14/151`, and Wild ★SHINY Eevee Lv.11 with `Poke (10)` /
     `Great (5)` / `Ultra (1)`. At 23.92 s (Beat 45), cursor clicks `Great (5)` [sfx-click-3] ->
     Great Ball arcs & wobbles -> 25.40 s golden sparkles + "★ Gotcha! Eevee joined PC Box!"
     [sfx-catch-1] + Dex 15/151. At 27.20 s (Beat 52), cursor clicks `↑ Evolve` [sfx-click-4] ->
     radial iris opens from pill into Scene 6.

  6. s06-ceremony (28.14–33.30s, f844–f999):
     2.15x Centered Frosted Evolution Ceremony. 28.14–30.24 s: pulsing Fire aura, 8 orbiting
     sparkles, rapid silhouette flash, `Cancel` button. At 30.24 s (Beat 59!), golden burst ring +
     ivory flash + authentic 8-bit [sfx-evolution-1] -> pixel Charmeleon springs in
     (`★ CONGRATULATIONS! ★`, `FIRE +125P`, `Awesome!`). At 30.76 s card glides left revealing Claim:
     "Zero Electron. Zero API keys. 100% local." + "~11 MB Rust · 151 sprites offline".
     32.98–33.28 s daylight colour flood into End Card.

  7. s07-endcard (33.30–37.00s, f999–f1110):
     Daylight studio end card riding the track's natural 33.3–36.82 s musical ring-out. Poké Ball
     live on seam; cursor clicks it at 33.76 s (Beat 66, [sfx-click-5]) -> ring burst +
     "Poke Companion" wordmark wipe + Gen 1 starter parade. CTA lands at 34.14 s and holds 2.86 s:
     `macOS & Windows • Pure Native Rust (~11 MB) • 2,000P Starter Kit`
     `PokeCompanion.app  |  $ poke claude  |  $ poke task`
     `github.com/locbq/poke-companion`

BANNED:  Zero blank code lines, zero stretched text on wipes, zero blank seam frames,
         zero immediateRender occlusion leaks, zero unread lines under craft floor.

QA:      `hyperframes check --json` (0 errors, 0 warnings) + `hyperframes snapshot --review`
         (inspect beats, all 7 seams, 360px phone sheet) + targeted polish snapshots +
         `ffprobe` + decoded MP4 frame grid + `hyperframes audio renders/poke-companion-demo-v3.mp4 --json`.
```
