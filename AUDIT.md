# Poke Companion audit

Reviewed `master` at `01ffd98` on 2026-12-30. This report covers the Rust application, bundled data, provider integrations, installers and release automation. The original observations and source line references below describe that revision. The follow-up section records the fixes in this working tree.

## Implementation follow-up

| Findings | Changes and regression coverage |
| --- | --- |
| H1–H3, L1 | Cleanup accepts owned filenames and rejects redirects. Integration changes check bundled content, preserve edits and report actual backups. The macOS installer preflights both commands and retains rollback state through link verification. |
| H4, M6–M9 | Background producers wait for capacity. Terminal requests have reserved slots and explicit rejection. Both hook transports check input before side effects. Paused providers skip hooks. The reward engine matches stable IDs across sources and distinguishes known sessions. Task transitions retain their order during cooldown. |
| M1–M5, L2 | A config lock serializes edits. Reset and trainer-name changes use a recovery journal and a SQLite commit token. The trainer profile drives the Hub name. Cleanup errors identify already completed resets. Rename and dismissal use the original IDs. |
| M10 | Git diff rewards share a worktree and status key across wrappers for the 90-second cooldown. The watcher examines up to 64 local HEAD reflog entries on the same ref and ignores ambiguous history, checkouts, resets and fast-forwards. |
| M11–M12, L3 | Lifetime completion uses all 1,025 species. Generation views show their own counts. Only known baby relationships and Pikachu receive starter exceptions. Seven identical source pairs use offline palette fallbacks until their source art differs. These colors are approximations. The pack builder flags duplicates and tests compare all 1,025 rendered pairs. |
| L4 | The release guard checks staged paths. Only a changelog-only commit can skip CI. Both release jobs run both locked Rust configurations and the installer fixtures. |
| P1–P5 | Transcript discovery batches fresh files, status avoids unnecessary writes, and the Hub receives ordered results and snapshots from a separate SQLite connection. GIF reads and uploads have byte limits. PTY writes run independently of output draining. |

### Verification of the fixes

`./scripts/check_ci.sh` passed on macOS with Rust 1.101.0. Both locked, all-target Clippy runs passed with warnings denied. The CLI-only configuration passed 223 Rust tests and the desktop configuration passed 285. The Python suite passed 24 tests and skipped six Windows-only installer fixtures.

The [shared-save test](src/gui/persistence.rs) ran two wrapper workers and the Hub persistence worker against a disposable database. It verified a single reward for duplicate deliveries, ordered task cancellation, provider pause, explicit wrapper rewards during pause, a guaranteed catch and factory reset. The [audit regression suite](src/tests/audit.rs) covers storage, ownership, event identity, discovery and gameplay. Windows execution, live provider sessions and manual native GUI interaction remain unverified.

### Local regression measurements

- With 1,000 and 10,000 historical files, initial seeding read 16 prefixes. Successive additions of 1, 35 and 1 transcripts produced 1, 35 and 1 tracker reads at each size. The 35 completions arrived across bounded polls with no historical rewards. The original 1,000-file case required 985 reads for one new transcript.
- With a competing writer holding an immediate transaction, five debug CLI runs had a median of 12.99 ms with no encounter and 14.52 ms with a live encounter. The original no-encounter observation was 5.20 seconds. A separate expired-encounter run after releasing the lock took 14.35 ms and removed the encounter.
- The 100-event locked-writer test checked accepted event count, EXP, coins and inventory against individual reward outcomes. The Hub worker processed 64 ordered events in two snapshots at each Box size of 10, 1,000 and 10,000. Polling its result channel under contention took 3.5–5.1 microseconds in one run. This measures the channel check only. Native frame rendering was not timed.
- A synthetic GIF stress test reached the 16 MiB pending-upload ceiling. The test process peaked at 44.7 MiB RSS. With decoded data available, the active partner received the first upload callback in 32.7 microseconds. This excludes download, decoding and native GPU presentation.
- Two concurrent CLI processes disabled different generations in one disposable profile. Both writes persisted. A separate invalid provider invocation exited with code 1.
- A child wrote 2 MiB before reading a 2 MiB patterned paste. The Unix PTY test verified every byte and the exit status. A separate saturation test checked the 64 KiB control queue and cancellation. The writer additionally holds up to four queued 4 KiB chunks and one in flight.

## Original audit priorities

| Priority | Finding | Evidence |
| --- | --- | --- |
| High | [H1. Cache cleanup can delete unrelated files](#h1-cache-cleanup-can-delete-unrelated-files) | A temporary file outside the cache was deleted |
| High | [H2. Integration install and removal can destroy custom files](#h2-integration-install-and-removal-can-destroy-custom-files) | A custom Claude skill was overwritten, then an edited version was removed |
| High | [H3. The macOS installer replaces unrelated commands](#h3-the-macos-installer-replaces-unrelated-commands) | A regular file named `poke` became a symlink |
| High | [H4. Reward queue overflow silently drops earned progress](#h4-reward-queue-overflow-silently-drops-earned-progress) | 100 accepted commit events produced 64 saved commits under contention |
| Medium | [M1–M5. Save integrity and settings](#save-integrity-and-settings) | Partial reset, schema downgrade, stale writes and false success messages |
| Medium | [M6–M10. Tracking and rewards](#tracking-and-rewards) | Unexpected EXP, missed or repeated events and incorrect task state |
| Medium | [M11–M12. Gameplay](#gameplay) | Impossible completion fractions and evolved starters |
| Low | [L1–L4. Feedback, assets and releases](#feedback-assets-and-releases) | Misleading integration status, stale actions, duplicate artwork and a CI policy conflict |
| Performance | [P1–P5. Optimization opportunities](#optimization-opportunities) | Start with the measured transcript reads and status delay |

**Suggested order.** Protect user files before shipping another installer. Then fix reward delivery and save consistency. For performance, repeat the P1 and P2 measurements before and after each change. The remaining performance candidates need profiling before assigning them a speedup.

## Original audit evidence and limits

- **Reproduced** means an isolated CLI, library or installer fixture exercised the behavior. **Inspected** means the code path or bundled data establishes the finding. UI observations from source are labeled separately from live behavior.
- Ran `./scripts/check_ci.sh` with pinned Rust 1.101.0 on macOS. Both locked feature configurations passed strict all-target Clippy and the Rust suites, including CLI, hooks and PTY tests. The Python suite reported 28 tests, 22 passed and 6 Windows-only skips. The initial sandbox run blocked loopback binds. The complete rerun with loopback access passed.
- Additional checks used temporary homes, config and data directories, synthetic SQLite saves and transcripts, a local installer archive and a temporary Rust caller linked to this checkout. No live provider accounts, real installs or user saves were used for the probes.
- Reviewed the GUI, tray, overlay, startup and audio paths from source and through the automated suites. Native interaction, real multi-monitor behavior, live provider sessions, remote sprite fetching, Windows execution and publishing a release remain unverified. This was a functional and performance audit. It did not include a dependency advisory scan.
- Parsed all nine JSON catalogs and decoded their PKSP packs. Verified 1,025 unique species IDs, 485 evolution rules with valid targets and referenced shop items, reverse evolution links, and 2,050 nonempty normal/shiny records with valid palette indices. Counted 49 shop keys, 49 item sprite records and 18 type PNGs. See L3 for an issue that record counts miss.

## High priority

### H1. Cache cleanup can delete unrelated files

**Reproduced** · [cache deletion](src/pet/mod.rs#L1533) · [legacy packs](src/data/packs.rs#L254) · [GUI action](src/gui/mod.rs#L1340) · [factory reset](src/game/mod.rs#L1203)

The cleanup routine opens each cache directory before checking the individual entries. It follows a linked cache directory and removes every regular file inside, regardless of its name. In a temporary profile, pointing `sprites/animated` at a separate fixture directory caused `clear_animated_gif_caches` to delete its `keep.txt` and report one GIF removed. The legacy pack cleanup similarly passes every entry to `remove_file`. Ordinary unrelated files inside real cache directories are also at risk.

**Fix and verify.** Reject linked or redirected directories beneath the configured data root, including intermediate components. Delete only recognized cache and legacy pack names. Report skipped locations and deletion failures. Test both sprite styles, a linked parent, a linked cache root, a linked entry and mixed user/cache files. Include Windows junctions on a Windows runner. Check that only owned files disappear.

### H2. Integration install and removal can destroy custom files

**Reproduced for Claude** · [asset writer](src/signals/hooks.rs#L904) · [plugin removal](src/signals/hooks.rs#L944) · [skill and command removal](src/signals/hooks.rs#L980) · [uninstall targets](src/signals/hooks.rs#L861)

The settings-file backup logic does not cover managed skills, Gemini commands or Antigravity plugin files. The asset writer passes no backup extension. Uninstall removes matching paths without checking contents or ownership. An existing custom `.claude/skills/pokecompanion/SKILL.md` was replaced with no backup. After another edit, uninstall deleted it. The no-provider uninstall visits all four targets.

**Fix and verify.** Recognize shipped versions by content or maintain an install manifest. Preserve unknown files, surface conflicts and retain edits made after installation. Test fresh install, repeated install, upgrades from a known version, a pre-existing custom file, an edited file and uninstall without prior install for every provider. Preflight all paths before changing provider settings.

### H3. The macOS installer replaces unrelated commands

**Reproduced** · [installer swap and links](scripts/install.sh#L197) · [fixture helpers](scripts/test_release_and_install.py#L520)

Using a local archive built by the repository fixture, the installer returned success and replaced a regular file at `$POKE_BIN_DIR/poke` with a symlink. Both command names use `ln -sf`. The app swap is marked complete before either link is installed, so a later link failure can leave a partial upgrade.

**Fix and verify.** Check both destinations before moving the app. Allow absent paths and recognized links to this installation. Preserve other commands and explain how to choose another bin directory. Stage both links and keep recovery information until both resolve correctly. Test a foreign executable, foreign symlink, directory, valid old link and failure while replacing the second link.

### H4. Reward queue overflow silently drops earned progress

**Reproduced under synthetic load** · [capacity](src/ui/session.rs#L56) · [enqueue](src/ui/session.rs#L583) · [floating bridge](src/ui/session.rs#L1030)

The 64-entry queue mixes durable rewards, task updates and mood changes. At capacity, all three enqueue paths remove the oldest item without checking its type. With a second connection holding a write transaction, I enqueued 100 distinct commit signals. Every enqueue returned true. After releasing the lock and calling `shutdown(true)`, the commit counter increased by 64. The exact loss depends on scheduling. Even one new mood update can evict a commit from a full queue.

**Fix and verify.** Centralize queue admission. Coalesce disposable updates by session and keep reward delivery separate. Use bounded backpressure off the terminal thread or a durable overflow path. Make any rejected reward visible to the caller. Repeat the locked-writer test with mixed events and verify every accepted unique reward, its coins and milestone drops exactly once while input stays responsive.

## Save integrity and settings

### M1. Factory reset can report failure after erasing progress

**Reproduced** · [reset sequence](src/game/mod.rs#L1166) · [GUI error path](src/gui/mod.rs#L1663)

The SQLite transaction commits before the default config is saved. A fixture with an unwritable config destination returned an error but the Box was already empty. The in-memory configuration had also changed. Later file cleanup is skipped on that error, and some cleanup errors are otherwise ignored.

**Fix and verify.** Stage and validate the replacement config first. Keep a recoverable backup or reset journal across the database and filesystem steps. Distinguish a failed reset from completed progress deletion with cleanup pending. Inject failures at config preparation, replacement, SQLite commit and cache cleanup. Verify the saved state and the message after reopening.

### M2. Opening a newer save rewrites its schema version

**Reproduced with a simulated future version** · [schema check](src/db/mod.rs#L57) · [migration](src/db/mod.rs#L91) · [version write](src/db/mod.rs#L215)

Changing only `meta.schema_version` from 3 to 4 and running `poke status` changed it back to 3. Every version other than the exact current value enters migration. This confirms metadata loss on downgrade. The fixture did not simulate future table changes or prove loss of Pokémon rows.

**Fix and verify.** Read and validate the version before schema changes. Migrate only known older versions and reject newer or malformed versions with an actionable error. Test fresh, supported legacy, current, future and invalid saves. Compare schema and rows before and after rejected opens.

### M3. A long-running client can undo another client's settings

**Reproduced through two config instances** · [load and save](src/config.rs#L358) · [GUI startup](src/gui/mod.rs#L2231) · [GUI polling](src/gui/mod.rs#L1044) · [CLI packs](src/main.rs#L781)

Load the same settings twice. Disable Gen 9 in one instance and save. Toggle gentle roaming in the older instance and save. Reloading restored Gen 9. Atomic file replacement prevents torn writes but the entire stale config is still serialized. GUI polling refreshes SQLite and runtime files without refreshing `config.toml`.

**Fix and verify.** Serialize read-modify-write across processes, reload under the lock and apply only the intended field change. Refresh long-running consumers when config changes, including generation filters, connector state and reward settings. Test concurrent unrelated edits and a CLI factory reset while the Hub stays open.

### M4. Several settings report success after a failed write

**Inspected** · [pet settings](src/gui/mod.rs#L1319) · [trainer and connectors](src/gui/mod.rs#L1450) · [generations](src/gui/mod.rs#L1562) · [terminal settings](src/ui/launcher.rs#L645)

Many actions discard `config.save` errors and continue updating the display. The trainer-name action also discards the database result and always reports success. A failed write can leave the Hub, the save and a subsequent process showing different values.

**Fix and verify.** Use a shared fallible settings operation. Publish persisted state after successful writes and keep any unsaved preview clearly marked. Define one authoritative trainer name and reconcile partial failure. Test a failed config write and a busy database independently, then reopen both clients.

### M5. An old nickname action can silently succeed or target a new starter

**Reproduced at the engine, inspected in the TUI** · [nickname update](src/game/mod.rs#L1023) · [rename input](src/ui/box_view.rs#L317) · [rename start](src/ui/box_view.rs#L394) · [snapshot refresh](src/ui/box_view.rs#L451)

After a reset, setting a nickname on the old ID returned `Ok(())` with zero rows changed. The TUI also stores a selected index and text during rename, then looks up the ID at Enter. If another client resets and chooses a new starter while the editor is open, index zero can now refer to the new starter.

**Fix and verify.** Capture the original ID when editing starts. Cancel the edit if that ID disappears and return a stale-action error on zero affected rows. Test two clients with a reset and a new starter between opening the editor and confirming.

## Tracking and rewards

### M6. Paused providers still process installed hooks

**Reproduced for Codex** · [Hub toggle](src/gui/mod.rs#L1460) · [daemon gate](src/signals/connectors.rs#L663) · [hook endpoint](src/main.rs#L413) · [provider aliases](src/signals/hooks.rs#L206)

With `connections.codex = false`, a valid completion sent to `hook-emit` still awarded 28 EXP. The daemon checks the provider flag. Hook processing checks the global auto-launch switch and can still process tasks, launch the GUI and award EXP. The Hub describes the provider as paused. I did not launch the GUI in this probe.

**Fix and verify.** Define whether pause covers all background integrations. The safer default is to check the normalized provider before hook processing, including session start. Keep JSON acknowledgements intact. If the switch intentionally controls only passive monitoring, label that narrower behavior in the Hub. Test disabled and re-enabled providers, including `agy` and `claude` aliases, separately from explicitly wrapped commands.

### M7. Malformed or irrelevant hook input can award EXP

**Reproduced** · [stdin reader](src/main.rs#L641) · [hook parsing](src/signals/hooks.rs#L386) · [fallback kind](src/signals/hooks.rs#L462) · [manual compatibility test](tests/hook_emit_cli.rs#L107)

A Codex `approval-requested` object and malformed JSON each awarded 0 EXP as positional arguments but 28 EXP each over stdin. The Codex type and parse guards depend on `payload.is_some()`. A complete Claude tool error awarded 0 EXP, while the same input missing the final brace awarded 12 EXP. Invalid input can fall through to the legacy manual-event path.

**Fix and verify.** Distinguish absent input, valid input, parse failure, size overflow and timeout. Validate supplied JSON consistently across both transports. Preserve intentional payload-free calls and `--json-ack`. For every rejected input, assert no activity, dedup row, reward, mood write or launch.

### M8. Hook event keys can both merge distinct events and miss retries

**Reproduced with synthetic IDs** · [hook ID selection](src/signals/hooks.rs#L397) · [key construction](src/signals/hooks.rs#L477) · [log keys](src/signals/log_tail.rs#L954) · [database checks](src/game/mod.rs#L297)

Two Codex threads with the same turn ID produced EXP deltas of 28 and 0. The exact key omits the session and is checked before the session-aware overlap rule. Conversely, replaying a Claude tool payload containing only `session_id`, `tool_use_id` and `tool_name` awarded 12 EXP twice. The tool ID is ignored and the overlap rule excludes same-source retries. The cross-thread case matters for providers with session-local IDs. Its frequency in real sessions is unknown.

**Fix and verify.** Share a provider-aware identity builder between hooks and logs. Use a stable tool-call ID for tool events and include the session where IDs are scoped locally. Preserve matching when only one source knows the session. Cover same-event replay, different threads, multiple tools within one turn and hook/log overlap in both orders.

### M9. An aborted task can appear to be running again

**Reproduced using the tracker and delivery order** · [log polling](src/signals/log_tail.rs#L225) · [Codex abort](src/signals/adapters.rs#L533) · [daemon dispatch](src/signals/connectors.rs#L670) · [task state](src/signals/task_context.rs#L464)

A Codex `function_call` followed by `turn_aborted` for the same thread in one poll produces a reward-bearing signal and a separate task update. Consumers forward standalone updates first. Applying that order delivered `Finished` then `Doing`, leaving `has_running_session` true after the abort. The same split appears in the [wrapped watcher](src/signals/adapters.rs#L82). A stale task can occupy the active display for up to 180 seconds.

**Fix and verify.** Keep a single ordered stream of task and reward events or carry a per-session sequence through both queues. Apply cooldown only to reward eligibility. Test tool → abort, completion → new prompt, tool → error and interleaved sessions in one poll. Assert final phase as well as EXP.

### M10. Git watchers overcount shared diffs and miss rapid commits

**Reproduced through watcher state and the reward engine** · [poll loop](src/signals/git_watcher.rs#L275) · [commit check](src/signals/git_watcher.rs#L149) · [diff event](src/signals/git_watcher.rs#L234) · [reward checks](src/game/mod.rs#L297)

- Two watcher instances observing the same clean-to-dirty transition against one save each earned 25 EXP. Diff cooldown is per watcher and the event has no key. Multiple wrappers in one worktree multiply rewards.
- With linear history A → B → C between polls, the watcher last saw A and receives C with parent B. It emits no commit and advances its baseline to C. Both commits are missed. The poll interval is about four seconds.

**Fix and verify.** Coordinate diff rewards by worktree and change episode across processes. Avoid permanently suppressing later identical edits. On same-ref jumps, inspect a bounded history and define which local commit transitions qualify. Preserve protections for branch switches, resets and already-seen commits. Test two wrappers, two independent worktrees, two quick commits, merges and fast-forwards.

## Gameplay

### M11. Pokédex completion can exceed 100%

**Reproduced** · [SQL counts](src/db/mod.rs#L282) · [enabled count](src/data/mod.rs#L117) · [status](src/main.rs#L570) · [Hub](src/gui/hub.rs#L1247) · [Trainer Card](src/ui/card.rs#L69) · [HUD](src/ui/hud.rs#L193)

A save with all 151 Gen 1 species caught and only Gen 6 enabled displayed `151/72 caught`. The numerator counts the entire save and the denominator counts the enabled catalog. Several views use the same combination.

**Fix and verify.** Use all 1,025 species for lifetime progress or filter caught, seen, shiny and total by the same enabled set. Label the scope consistently and keep lifetime gameplay counters independent. Test switching the fixture between Gen 1, Gen 6 and all generations without losing any catches. A Gen 6-only view should show 0/72 and lifetime progress should show 151/1,025.

### M12. Disabling a generation makes fully evolved species eligible starters

**Reproduced** · [eligibility](src/data/mod.rs#L124) · [starter transaction](src/game/mod.rs#L159) · [picker wording](src/gui/hub.rs#L629) · [existing baby exception](src/gui/hub.rs#L2723)

With only Gen 2 enabled, `choose_starter` accepted Crobat (#169) at level 5. The fallback permits any species whose immediate predecessor is disabled. The documented exception covers base Pokémon with a disabled baby predecessor. The test for Magmar covers the intended exception but does not exclude later evolutionary stages.

**Fix and verify.** Represent the baby relationship explicitly in the catalog or maintain a tested list of eligible exceptions. Keep Pikachu's special rule. Check Crobat and Steelix with Gen 1 disabled, Magmar with Gen 2 disabled, and all special-species exclusions. If every first available stage is intentional, update the picker text and tests to specify that rule.

## Feedback, assets and releases

### L1. Integration status can falsely claim a complete installation

**Inspected, with CLI checks** · [provider validation](src/signals/hooks.rs#L708) · [custom notify](src/signals/hooks.rs#L797) · [backup condition](src/signals/hooks.rs#L1243) · [Hub result](src/gui/mod.rs#L1537)

The Codex installer preserves a custom `notify` and prints a skip message, but returns success to the Hub, which announces a full hook installation and backup. A fresh Claude install also printed a backup claim when no prior settings file existed. An unknown provider printed a warning and exited successfully.

**Fix and verify.** Return structured outcomes for each component and any backup actually created. Render the same outcome in CLI and Hub. Return a nonzero exit for invalid explicit providers. Test fresh, already installed, custom notify, partial install and typo cases.

### L2. Terminal dismissal can report success when nothing changed

**Inspected** · [ball picker](src/ui/session.rs#L1829) · [HUD shortcut](src/ui/session.rs#L1900) · [engine result](src/game/mod.rs#L990)

Both paths discard the dismissal result and show “Got away safely!” even when the encounter changed or SQLite failed. The [GUI](src/gui/mod.rs#L1184) already distinguishes these outcomes.

**Fix and verify.** Share a handler that distinguishes removal, stale encounter and failure. Open the picker in one client, replace the encounter in another and dismiss from the stale client. Verify the replacement survives and the message reflects the outcome.

### L3. Seven offline shiny variants are identical to their normal sprites

**Inspected bundled bytes** · [Gen 9 pack](assets/gen9_sprites.bin) · [packing](scripts/build_all_assets.py#L993) · [coverage](src/tests.rs#L110)

After decoding the pack, normal and shiny dimensions, palettes and pixel indices matched exactly for Pawmo (#922), Naclstack (#933), Wattrel (#940), Toedscruel (#949), Rellor (#953), Rabsca (#954) and Farigiraf (#981). The offline image cannot distinguish these variants. Online animations were not compared.

**Fix and verify.** Flag identical rendered pairs during asset generation and review the seven sources. Keep explicit exceptions for any intentionally identical pairs. Test actual rendered colors as well as record presence.

### L4. Release commits can violate the repository's CI rule

**Inspected** · [repository rule](AGENTS.md#L8) · [release commit](scripts/publish_release_guard.py#L274) · [macOS checks](.github/workflows/release.yml#L122) · [Windows checks](.github/workflows/release.yml#L248)

The guard stages both Cargo files and the changelog, then unconditionally adds `[skip ci]` when a commit is needed. The repository explicitly excludes Cargo changes from that exception. Release jobs run default-feature Rust checks, while the normal CI matrix also covers CLI-only and installer tests.

**Fix and verify.** Inspect staged paths before choosing the commit message. Omit the marker whenever a Cargo file changes and run the complete required matrix against prepared release inputs. Add guard tests for changelog-only and Cargo-changing commits. No publication was attempted.

## Optimization opportunities

### P1. Bound transcript discovery before opening historical files

**Measured** · [active-file limit](src/signals/log_tail.rs#L15) · [directory scan](src/signals/log_tail.rs#L409) · [registration](src/signals/log_tail.rs#L494) · [eviction](src/signals/log_tail.rs#L609)

Seeded one directory with 1,000 day-old JSONL files, each 97 bytes. Initial seeding recorded 16 reads. Adding one new completion file increased cumulative `file_reads` from 16 to 1,001, a delta of **985 reads**. A second new file added 986. The changed-directory path registers historical files and reads their prefixes before evicting excess entries at the end of the poll. The 16-file limit applies too late. These are tracker counters, not physical disk I/O measurements.

**Improve and verify.** Select candidates by metadata before opening them, retain the active set and process genuinely new files in bounded batches. Count prefix reads in byte metrics too. Test 1,000 and 10,000 historical files with repeated additions, including more than 16 genuinely active files. Ensure no historical EXP replays or lost new completions.

### P2. Keep status responsive when another process is writing

**Measured** · [status](src/main.rs#L542) · [expiry](src/game/mod.rs#L745) · [write transaction](src/db/mod.rs#L354) · [busy timeout](src/db/mod.rs#L14)

With a current WAL database, no wild encounter and a separate connection holding `BEGIN IMMEDIATE`, one debug-build run measured **5.20 seconds for status** and **0.01 seconds for log**. Status attempts an immediate write before checking whether expiry is needed, ignores the timeout error and then reads the summary. This measures a deliberately contended case.

**Improve and verify.** Read the summary first. Only attempt expiry when the encounter is due, pass its ID and recheck the deadline in the transaction. Refresh the summary after a change. Repeat with no encounter, a live encounter and an expired one. The first two should finish while the competing writer still holds its lock.

### P3. Limit database work on the GUI thread

**Inspected** · [connector drain](src/gui/mod.rs#L930) · [reward and refresh](src/gui/mod.rs#L981) · [snapshot](src/db/mod.rs#L305)

Every awarded connector event can write to SQLite and reload the full Box, Pokédex, inventory and timeline before the next frame. The receive loop has no per-frame budget. A busy writer can also block the GUI for the database timeout.

**Improve and verify.** Keep ordered writes off the render thread, bound work per frame and refresh once per committed batch while preserving individual milestones. Compare frame latency, snapshot loads, event order and final totals at 10, 1,000 and 10,000 Box entries under a burst and a held writer lock.

### P4. Extend GIF memory budgets across disk reads and pending uploads

**Inspected** · [limits](src/gui/textures.rs#L21) · [disk read](src/gui/textures.rs#L870) · [pending uploads](src/gui/textures.rs#L1116) · [frame pump](src/gui/textures.rs#L1470)

The disk path reads the entire file before enforcing the 2 MiB decode limit. The network path already caps the read. The worker result queue tracks bytes, but draining it moves decoded frames into another queue without an aggregate byte ceiling. Up to eight animations enter per frame while only 16 individual frames upload. Completed GPU entries have a separate budget.

**Improve and verify.** Cap disk reads at the configured limit plus one byte. Track pending decoded bytes, pause draining when full and prioritize visible sprites. Stress-test oversized cache files and rapid preview changes with long animations. Record peak pending bytes, resident memory and time to the active partner's first frame.

### P5. Bound input buffering and keep PTY output moving

**Inspected** · [input queue](src/ui/session.rs#L164) · [control drain](src/ui/session.rs#L674) · [stdin pump](src/ui/session.rs#L923) · [PTY writer](src/pty/mod.rs#L347)

The reader enqueues 1 KiB chunks in an unbounded queue. The main loop drains all controls and writes synchronously before servicing output. A large paste to a slow reader can grow the queue and delay output or cancellation. Existing output budgets do not limit this work.

**Improve and verify.** Bound queued input bytes, preserve byte order, reserve a cancellation path and isolate blocking writes from output draining. Test a child that writes heavily before reading, a multi-megabyte paste, resize and cancellation. Check byte-for-byte input, bounded memory, output progress and prompt shutdown.

## Original verification checklist

1. Add focused regression tests alongside the existing Rust and Python fixtures. Keep all destructive scenarios inside disposable profiles and installer directories.
2. Run `./scripts/check_ci.sh` on the final tree. Validate Windows-specific paths on Windows, including installer recovery, redirected cache directories and ConPTY behavior.
3. Exercise two simultaneous wrappers and the desktop Hub against one disposable save. Check event ordering, settings changes, disabled connectors, task cancellation, catch and reset behavior.
4. Repeat the measured contention and transcript fixtures. Record changes in reads and latency alongside correct reward totals. Keep performance figures separate from unmeasured estimates.
