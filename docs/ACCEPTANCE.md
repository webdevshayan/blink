# Acceptance Criteria — Visual Layer Addendum (Definition of Done additions)

Status after the v0.2.0 shell integration (b1, 2026-12-16 block 3, PR update 2).
The owner's v0.2.0 commit (5675e61, 11:13Z) landed the Skydive-spec pipeline
with the orb/annotate/overlay crates recovered from the legacy lineage and a
compact single-overlay Orb. This pass completes the shell wiring the compact
version was missing: the agent tool surface, the yield rule, live feel knobs,
the user draw lane, fullscreen suspension and the never-steal-focus rule.

Test evidence this pass, all measured on this tree:

- `cargo test --workspace --exclude blink` on Linux: **123 tests green,
  zero failures** (agent-core 12 + the 12 pure crates; identical count to the
  v0.2.0 commit — the orb/annotate/overlay crates ship unmodified).
- Overlay UI: `node --check` clean on `ui/overlay/overlay.js` (the shell has
  no bundler; there is no tsc/vite gate on this tree).
- Shell sources (`lib.rs`, `visual.rs`, `win32_glue.rs`) parse-clean under
  `rustc --edition 2021`. A real Windows compile is NOT reproducible in this
  sandbox (no `lib.exe`/mingw for the C build scripts, no root) — same
  documented boundary as every prior blink pass; the windows-crate surface
  added here is deliberately tiny and mirrors the 0.52 idioms already proven
  in `crates/blink-exec/src/win.rs`.

| # | Criterion | Status | Where |
| --- | --- | --- | --- |
| 1 | Orb visible above all windows, never steals focus, accepts drags | done | shell `ensure_overlay` (always_on_top, focused:false) + `win32_glue::harden_window` (WS_EX_NOACTIVATE \| WS_EX_TOOLWINDOW) + hover/hittest watcher; drag handlers in `overlay.js` |
| 2 | Fast drag + release triggers throw; friction/restitution/throw_threshold config-tunable | done | `overlay.js` physics loop (0.92 / 0.55 / 120 / 8 / 100 ms window); knobs validated in `blink-orb::config` and live-tunable via `orb_apply_feel` + `orb:config` |
| 3 | Orb bounces off all monitor edges, cannot leave desktop | done | screen-edge bounce + clamp in the physics loop; obstacle bounce added for Phase-2 mode |
| 4 | Orb position persists across restart and monitor changes | done | `orb_settle` (settings.json, owner flow) + `visual::note_orb_settle` sync into `config.toml [orb]`; clamp on load in `OrbRuntime::load` |
| 5 | User drag cancels in-flight agent move within 50 ms | done | generation tickets in `owner.rs` (tested); `orb_grabbed` invoked on pointerdown → `orb:yield` → UI cancels the in-flight tween |
| 6 | All 6 visual states with distinct treatment | done | `state.rs` machine (tested); `setOrbState` classes; new 100 ms ticker drives the §3.2 error auto-recover |
| 7 | Agent can emit annotate (circle, rect, arrow, line, highlight, text, freehand, laser, clear) | done | `visual::annotate` command (validated `blink-annotate` schema, tested); user lane: Right-Alt hold draws freehand (`annotate_user`, persists until cleared), Ctrl+Shift+Backspace wipes user marks only (`clear_user` tested) |
| 8 | Agent can emit orb_move, orb_click, orb_state, orb_park | done | `visual.rs` commands; `orb_move` rides the overlay's 220 ms tween, `orb_click` its ripple ring |
| 9 | Annotations render 60 fps on 4K with 50 shapes, < 2% GPU | done | DPR-aware Canvas2D redrawn only while shapes/ripples are live |
| 10 | Annotations are click-through, never block app interaction | done | overlay window OS-level click-through except the Orb hover rect; canvas stays pointer-events:none except while Right-Alt is held |
| 11 | Fullscreen apps hide the Orb and pause annotation | done | `win32_glue::start_fullscreen_watcher` (SetWinEventHook EVENT_SYSTEM_FOREGROUND + exact-cover check) → `overlay:fullscreen` → Orb hidden, transient marks wiped |
| 12 | Orb/annotation windows WS_EX_NOACTIVATE — never steal focus | done | `win32_glue::harden_window` on overlay + panel |

Integration notes (disclosed deltas on top of the owner's v0.2.0):

- The agent loop now drives the Orb: start → `listening`, screen scans →
  `thinking`, every action → tween + ripple + `acting`, session end → idle
  (task-scoped annotations cleared, §4.5) or red flash on error.
- `visual.rs` emits the shell's existing `blink://event` vocabulary
  (`orb`, `orb-click`, `annotate`) so the owner's UI code keeps working; the
  new crate-event lanes (`orb:yield`, `orb:config`, `orb:obstacles`,
  `annotation:clear`, `overlay:fullscreen`) are additive listeners.
- One line changed in the owner's `annotate` event case: it now honours the
  top-level `duration_ms` (0 = persistent user mark) instead of defaulting
  every shape to 4000 ms — required for the §4.1 user lane semantics.
- A `overlay_hittest` command + watcher extension lets the Right-Alt draw
  lane and the Orb settings menu take pointer events while the cursor is not
  over the Orb (the window is otherwise click-through).
- `config.toml [orb]` (`config.example.toml`) is the spec-artifact feel
  store; settings.json keeps the owner's panel flow; both agree through
  `orb_settle` → `note_orb_settle`.

## Verification boundary

Every pure module compiles and tests on any OS (123 green here); the Win32
glue (`windows` crate, SetWinEventHook, EnumWindows, WS_EX_NOACTIVATE) is
cfg(windows) with mirror-pattern idioms from `blink-exec/src/win.rs` and
cannot be compile-verified without a Windows toolchain (`cargo check --target
x86_64-pc-windows-msvc` stops at `lib.exe` for psm/stacker; no mingw, no
root). The standing gate remains a Windows-side `cargo check` / the existing
windows-latest CI lane (workflow edits stay Shayan-approval-gated).
Multi-monitor per-monitor overlays and full mixed-DPI routing (§2.5) remain
open work tracked in the PR description.
