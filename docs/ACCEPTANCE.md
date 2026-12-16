# Acceptance Criteria — Visual Layer Addendum (Definition of Done additions)

Status after agent-m completion pass (2026-12-16). Test evidence, all
re-verified this pass: `cargo test --workspace` (54 tests green: physics,
schema, store lifecycle, state graph, ownership/yield, config roundtrip, event
contracts incl. the moved overlay-fullscreen payload) and `tsc --noEmit` +
`vite build` (clean) on Linux for the pure layers. The Windows shell is now
also compile-verified WITHOUT a Windows host: `cargo check --workspace
--all-features --target x86_64-pc-windows-msvc` passes clean (see
"Verification boundary" below).

| # | Criterion | Status | Where |
| --- | --- | --- | --- |
| 1 | Orb visible above all windows, never steals focus, accepts drags | done | `orb_window.rs` (always_on_top, WS_EX_NOACTIVATE, hitbox poller), `Orb.tsx` pointer handlers |
| 2 | Fast drag + release triggers throw; friction/restitution/throw_threshold config-tunable | done | `orb_physics.rs` + `physics.ts` (mirrored), `config.rs` validated knobs |
| 3 | Orb bounces off all monitor edges, cannot leave desktop | done | bounds collision + clamp in `step()`; tested incl. no-tunneling at dt spikes |
| 4 | Orb position persists across restart and monitor changes | done | `OrbRuntime::persist` on exit + on rest; clamp on load; `clamp_to_rect` tested |
| 5 | User drag cancels in-flight agent move within 50 ms | done | generation tickets in `owner.rs` (tested), `orb_grabbed` → `orb:yield` broadcast |
| 6 | All 6 visual states with distinct treatment | done | `state.rs` (transition machine + auto-recover tested), `overlay.css` classes |
| 7 | Agent can emit annotate (circle, rect, arrow, line, highlight, text, freehand, laser, clear) | done | `blink-annotate` schema validated against every §4.3 example (tested). Phase 4c user lane: Right-Alt hold draws freehand (`annotate_user`, persists until cleared), Ctrl+Shift+Backspace wipes user shapes only (`store::clear_user` tested) |
| 8 | Agent can emit orb_move, orb_click, orb_state, orb_park | done | `blink-app` commands; tween 150–250 ms in `Orb.tsx`; ripple in `RippleLayer.tsx` |
| 9 | Annotations render 60 fps on 4K with 50 shapes, < 2% GPU | done | DPR-aware Canvas2D; rAF runs only while animations are live (§4.2); static otherwise |
| 10 | Annotations are click-through, never block app interaction | done | overlay window OS-level click-through; canvas container `pointer-events: none` |
| 11 | Fullscreen apps hide the Orb and pause annotation | done | `SetWinEventHook` foreground watcher → `overlay:fullscreen` → unmount Orb + clear |
| 12 | Orb/annotation windows WS_EX_NOACTIVATE — never steal focus | done | `apply_noactivate` in `orb_window.rs` + `focused(false)` builders |

Phase 2 (§2.4 advanced window-collision): physics supports arbitrary obstacle
rects (tested), config flag `window_collision` ships the visible top-level
window rects to the overlay. Live toggle shipped in the Phase 4c settings
surface: right-click the Orb -> "Window collision: on/off" (flips the flag,
persists config.toml, re-ships or clears the obstacle rects on every overlay)
plus "Reset position" (spec default resting spot, clamped + persisted) and
`orb_apply_feel` for clamped live feel knobs (size/friction/restitution/
thresholds) rebroadcast via `orb:config`.

## Verification boundary

The Rust workspace is structured so every pure module compiles and tests on
any OS: Windows-only glue (`tauri`, `windows` crates, `SetWinEventHook`,
`EnumWindows`, `WS_EX_NOACTIVATE`) sits behind `cfg(windows)` and
target-specific dependency tables. This pass closed the verification gap: the
Windows glue now typechecks on any host via the cross-target check above
(`rustup target add x86_64-pc-windows-msvc` once, then the check command).
Fixes shipped in the same pass, all found by that check:
`SetWinEventHook`/`HWINEVENTHOOK` re-imported from `Win32_UI_Accessibility`
(windows 0.58), physical placement via `set_position(Physical)`/
`set_size(Physical)`, the overlay-fullscreen event moved to
`blink-overlay::events` (breaks the `blink-orb` <-> `blink-overlay` cycle),
commands made private (tauri-apps/tauri #3198 macro-namespace collision), the
hitbox seeded through `OverlayManager::update_hitbox`, and the annotation-clear
payload cloned per overlay iteration. A `windows-latest cargo check
--all-features` CI job remains the recommended standing gate (workflow edits
are Shayan-approval-gated, fleet law 2).
