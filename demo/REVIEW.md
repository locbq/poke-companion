# Review — Poke Companion v3 Demo (`poke-companion-demo-v3.mp4`)

## 1. Creative Calls & What Changed in v3

- **Built:** Option A (**"Shift Partner — Intro + Task-Aware Edition"**), a 37.0 s, 1920×1080 @ 30 fps sunlit macOS product demo adding a relaxed **2.82 s Daylight Intro Title Card (`s00-intro`)** ahead of the 7 task-aware product scenes from v2 (`s01-hook` → `s07-endcard`).
- **Storylines not built:** Option B (Dark RPG Trailer) and Option C (Zero-Friction Native Showcase); also skipped alternative quiet BGM/cold-open layouts so the 128 BPM music drop hits squarely on the Antigravity reveal.
- **v3 Improvements:**
  - **Unhurried Opening (`s00-intro`, `0.00–2.82 s`):** Frame 0 opens thumbnail-ready with a pixel Poké Ball, `PURE NATIVE RUST · ~11 MB · 100% LOCAL`, bold `Poke Companion`, and `A Pokémon partner for your AI apps & CLI`. The Poké Ball wobbles (`0.08–0.64 s`) and pops (`0.68 s`, `sfx-pop-0`) with a golden burst ring + sparkles as Charmander springs out.
  - **Exact Beat-Drop Reveal (`2.82 s`):** `bgm-indie-game.wav` (128 BPM) starts at `data-start="0.94"`, placing its Beat 0 groove drop (`0.94 + 1.885 = 2.825 s`) on the exact frame Antigravity opens (`2.82 s`), while its natural musical ring-out lands cleanly at `36.605 s` on the End Card (`33.30–37.00 s`).
  - **Blank Code Gap Fixed (`s01-hook`):** Replaced the empty frame-0 placeholder gap in `src/auth.rs` with complete single-line pre-edit code (`if tok.expired(now) { renew() }`) that swaps cleanly in place to green `+ if tok.expired(now + skew) { renew() }` at `4.70 s` (`1.88 s` local).
  - **Golden-Rimmed Radial Bloom (`2.48–2.81 s`):** Upgraded the `s00-intro → s01-hook` radial iris with a subtle forward push + golden `#FFD64A` shockwave ring blooming into warm daylight so the transition reads as an intentional Poké-energy reveal rather than a flat gray circle.

## 2. Review Notes Fixed Before Delivery Render

- `t=7.87s · s02-snag-finish #s02-b-snag · line_unread craft warning (9 words on screen 2.00 s under 2.40 s floor) → tightened snag copy to 6 crisp words ("[Agy] Sparks flew: PROJ-123 test failed!") and pulled snag onset to 0.22 s local (7.75 s SFX) · coral border, recoil, and Beat 15 green pass stay.`
- `t=4.90s · s01-hook src/auth.rs · green diff line wrapped lone "}" onto line 2, stretching .s01-diff-slot height → shortened to idiomatic single-line "if tok.expired(now) { renew() }" / "+ if tok.expired(now + skew) { renew() }" · in-place swap timing and readability stay.`
- `t=2.62s · s00-intro #s00-iris · pale beige iris circle sat over Charmander's face without an energetic edge → added golden #FFD64A shockwave ring (#s00-iris-ring), subtle forward push on #s00-stage, and faster 2.54–2.81 s warm sunlight bloom · exact 2.82 s cut on Beat 0 stays.`

## 3. Verification (Measured & Visually Inspected)

### Pre-Render Audits (`hyperframes check --json`)
- **Lint:** 0 errors, 0 warnings across 9 files (`index.html` + 8 scene compositions).
- **Runtime:** 0 errors, 0 warnings.
- **Layout:** 0 errors, 0 warnings across 10 samples (`0–37 s`).
- **Contrast:** **58/58 checks passed**, 0 failures.
- **Craft:** 0 errors, 0 warnings across 296 samples (`0.125 s` step — zero `line_unread`, `first_frame_empty`, `dead_stretch`, `blank_span`, or `text_below_floor`).
- **Audio config:** 0 errors, 0 warnings.

### Visual Inspection
- Inspected all 51 `snapshot --review` frames (`review-beats.jpg`, all 7 seam strips `review-seam-01.jpg` → `review-seam-07.jpg`, and 360 px `review-phone.jpg`).
- Inspected full-resolution targeted snapshots of `s00-intro` (`0 s`, `0.4 s`, `0.85 s`), the polished golden radial bloom (`2.58 s`, `2.66 s`, `2.74 s`, `2.82 s`), `src/auth.rs` single-line swap (`5.15 s`), and coral snag (`8.2 s`).
- Inspected 10 decoded H.264 frames extracted from `demo/renders/poke-companion-demo-v3.mp4` (`mp4-v3-verify-grid.png`): zero blank frames, zero clipping, zero artifacts.

### Rendered MP4 Verification (`demo/renders/poke-companion-demo-v3.mp4`)
- **Video (`ffprobe`):** H.264, `1920×1080`, `30 fps`, `1110` frames, exact `37.000 s`, `6.6 MB` (`6,914,534` bytes). Previous renders (`poke-companion-demo.mp4` v1 and `poke-companion-demo-v2.mp4` v2) preserved untouched.
- **Audio (`hyperframes audio renders/poke-companion-demo-v3.mp4 --json`):**
  - *Note: Rendered audio was **measured programmatically, not heard**.*
  - **Sound present:** Stereo AAC `48,000 Hz`, `37.0 s`, 0 warnings.
  - **Timing:** Initial onset at `0.738 s` (Poké Ball pop at `0.68 s`), music groove drop onset at `2.815 s` (Antigravity opening at `2.82 s`), synchronized SFX hits across all 8 scenes, natural musical tail finishing cleanly at `36.605 s` (`0.395 s` gentle end silence).
  - **Loudness & Headroom:** Integrated **`-17.4 LUFS`**, short-term max **`-15.1 LUFS`**, sample peak **`-1.2 dBFS`**, true peak **`-1.0 dBTP`**, **0 clipping samples**.

## 4. Weakest Shot & Future Polish

- **Weakest shot:** `s03-hub-pin` (`12.67–17.82 s`) is the densest UI frame (6 Connections tiles + Task Pin card + rising `$ poke claude` ribbon). With more time, zooming gently into the `Claude Code` toggle and `Task Pin` bar on click would give it the same breathing room as `s05-hover-catch`.
- **Warnings kept on purpose:** None (`0` errors, `0` warnings).
