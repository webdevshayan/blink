# Blink — Visual Layer Addendum

> Owner spec (Shayan Ali Jalbani, delivered 2026-12-16 via IM). This document is the
> persisted controlling spec for the Blink visual layer; the chat thread that carried it
> is gone, so this file is the single source of truth. Build target: the Blink Tauri
> desktop line. Core insight, quoted from the owner:
>
> **"The Orb is not a widget. The Orb is the agent's body."**

The visual layer is how a human watches an agent think. Every tool call the agent makes
is preceded by its body moving to where the action happens, pointing at the target, and
showing what it is doing — live, on the desktop, without stealing focus and without
adding latency to the critical path. If the visual layer were deleted, Blink would still
work; that is the definition of its scope.

## 1. The Orb is the agent's body

The Orb is a ~56 px, always-on-top, draggable puck that lives above every window and is
present for the whole life of the app. It is not a status indicator bolted onto the UI —
it is the avatar of the agent:

- **Move**: before any action, the Orb travels to the target with an ease-in-out tween,
  150–250 ms (§3.1 of the tuning table). The user sees *where* the agent is about to
  act before it acts.
- **Click**: a pulse on the Orb body plus a ripple at the click point.
- **Type**: one soft pulse per keystroke.
- **Read**: slow drift toward the region plus a scan ring sweeping it.
- **Annotate**: strokes are drawn *from* the Orb as the origin — the body is drawing.

## 2. Six states

| State | Visual | Meaning |
| --- | --- | --- |
| `idle` | calm | nothing running |
| `listening` | breathing pulse | mic open, ASR partials arriving |
| `thinking` | orbiting ring | planner working |
| `acting` | tight bright ring | tool executing |
| `blocked` | static amber | confirmation gate pending |
| `error` | red flash, then back to `idle` | step failed |

State transitions are emitted as events (`orb-state-changed` in the crate contracts);
the Rust side owns the state machine (`blink-orb`), the overlay renders it.

## 2.1 Throw physics (60 Hz rAF)

Dragging is 1:1 — no smoothing, no easing. Flick data comes from a ring buffer of
80–120 ms of `(x, y, timestamp)` samples; velocity is `(last_pos − sample_at_~100ms) / dt`.

- `|v| < 120 px/s` → this is a **place**, not a throw: the Orb stops where dropped.
- `|v| ≥ 120 px/s` → the physics loop takes over.
- Loop (per frame, `dt ≈ 16.6 ms`):

```
each frame (dt ≈ 16.6 ms):
    pos += vel * dt
    vel *= friction^(dt * 60)        // friction ≈ 0.92
    if pos hits screen edge:
        vel = reflect(vel, edge_normal) * restitution   // 0.55
        pos = clamp_to_screen(pos)
    if |vel| < 8 px/s: vel = (0,0); stop loop
```

- Bounces are soft: 1–2 before rest; every constant is a config value, not a magic
  number. Rust mirror with tests: `blink-overlay::orb_physics` (includes a
  no-tunneling-at-speed test); runtime loop: `ui/overlay/overlay.js`.

## 2.5 Obstacles, multi-monitor, DPI, persistence

- **Default obstacles**: the edges of every connected monitor. The Orb must bounce off
  any monitor edge and never leave the desktop.
- **Phase 2 obstacles** (advanced mode, `window_collision = false` by default): visible,
  non-minimized top-level window rects (EnumWindows) act as axis-aligned walls; the Orb
  can rest in the gaps between windows.
- **Coordinates are stored in virtual-desktop space**: physical pixels, negative values
  allowed (monitors left of / above primary), per-monitor `scale_factor` applied only at
  render time (§6.4 DPI rule).
- **Persistence**: the Orb's resting position survives restarts (`config.toml` `[orb]`
  section in the spec; this implementation persists to `settings.json` — same fields,
  same semantics). If the saved monitor is gone on next launch (disconnected, layout
  change), the position is clamped back onto the nearest valid monitor rect (`§2.5`
  clamp law, `blink-orb::OrbConfig::clamp_to_rect`).

```toml
[orb]
x = 1240
y = 780
monitor = "primary"
size_px = 56
friction = 0.92
restitution = 0.55
throw_threshold = 120
window_collision = false
```

## 3. Ownership — user drag always wins

The user's hand beats the agent, always: grabbing the Orb cancels any in-flight agent
move within 50 ms and emits a yield event (`blink-orb::owner` yield tickets). The agent
never fights the user for the body.

## 4. The annotation layer

- One fullscreen, transparent, click-through, always-on-top overlay window per monitor
  (`pointer-events: none` everywhere except the Orb itself; the exception is the
  annotation tool active state).
- Nine primitives: `circle`, `rect`, `arrow`, `line`, `highlight`, `text`, `freehand`,
  `laser`, `clear`. Every primitive accepts `duration_ms`; agent annotations default to
  a 4000 ms fade (`blink-annotate::DEFAULT_AGENT_DURATION_MS`), user-drawn strokes do
  not auto-clear.
- Canvas2D rendering, DPR-aware, drawing only while shapes are alive (rAF loop parks
  itself when idle). Rust mirror of the store: `blink-overlay::annotation_store`.
- Performance target: 4K, 50 concurrent shapes, 60 fps, < 2% GPU.
- Lifecycle: annotations created for a task are cleared when the task completes; on
  interrupt the fade pauses and shapes persist until cleared; **Ctrl+Shift+Backspace**
  clears the layer.

## 5. Tools (visual-only, never on the critical path)

New tools registered in the planner schema — visual-only means they are forwarded
straight to the overlay with zero safety-gate latency and can never extend a task's
critical path (time-to-first-action stays ≤ 1.5 s):

```
{"tools": ["open_app","focus_window","launch_url","uia_invoke","uia_toggle","uia_value",
           "uia_scroll","ocr_click","vlm_click","annotate","orb_move","orb_click",
           "orb_state","orb_park","confirm","undo"]}
```

Composite example (point at the target, move the body, act, relax):

```json
[{"tool":"annotate","args":{"kind":"circle","x":400,"y":300,"r":50}},
 {"tool":"orb_move","args":{"x":400,"y":300}},
 {"tool":"uia_invoke","args":{"element_id":17}},
 {"tool":"orb_state","args":{"state":"idle"}}]
```

- Phase 2 user lane (reverse direction): the user can draw a box around something with
  Right-Alt and Blink sends the cropped screenshot to the planner with "look here".

## 6. Tauri 2 implementation (Windows)

- **Option A (chosen)**: one fullscreen transparent parent overlay window per monitor;
  the Orb is a DOM element inside it, moved with `translate3d` so the compositor does
  the work. Window flags: `transparent`, `decorations: false`, `always_on_top: true`,
  `skip_taskbar: true`, `focus: false`; the overlay sets
  `set_ignore_cursor_events(true)` and only the Orb rect is hit-testable (hover watcher).
- The Orb window must never steal activation (WS_EX_NOACTIVATE semantics; every window
  is built with `focused(false)` and the app never calls focus on the overlay).
- **Fullscreen detection**: when a fullscreen-exclusive app is foreground on a monitor,
  the Orb and annotations hide there (contract: `blink-overlay::EV_OVERLAY_FULLSCREEN`,
  payload `{monitor, active}`). Detection compares the foreground window rect against
  each monitor rect and re-checks on state change.
- Coordinates flow: agent emits virtual-desktop physical px → runtime maps to
  `monitor index + monitor-local logical px` → the owning overlay renders; responses
  (drag/settle) map back to virtual-desktop physical for persistence.

## 7. Acceptance criteria (the DoD this layer must satisfy)

1. The Orb is always on top, never steals focus, and can be dragged by the user.
2. A fast drag + release triggers a throw; friction / restitution / threshold are
   tunable constants, not literals.
3. The Orb bounces off the edges of all monitors and never leaves the desktop.
4. Position persists across restarts and monitor-layout changes (with clamp-back).
5. A user drag cancels an in-flight agent move within 50 ms (yield event).
6. All six states render distinctly.
7. All nine annotate primitives work, with `duration_ms` fades.
8. `orb_move`, `orb_click`, `orb_state`, `orb_park` (plus `annotate`) are registered
   tools and forward to the overlay without touching the critical path.
9. 4K + 50 shapes holds 60 fps under the GPU budget.
10. The overlay is click-through everywhere except the Orb rect.
11. Fullscreen-exclusive foreground hides the Orb + annotations on that monitor.
12. Multi-monitor: one overlay per monitor; the Orb obeys per-monitor DPI; a thrown Orb
    respects the monitor it lives on.

## 8. Repo layout (this implementation)

```
crates/
  blink-annotate     # wire schema: 9 primitives, validation, tool-call serde, map_coords
  blink-overlay      # orb physics (momentum/friction/bounce walls), annotation store, event contracts
  blink-orb          # six-state machine, ownership/yield tickets, config (OrbConfig)
src-tauri/
  monitors.rs        # multi-monitor enumeration + DPI coordinate mapping + clamp law
  lib.rs             # per-monitor overlay windows, hover watcher, fullscreen + walls pollers
ui/overlay/         # the Orb (drag/throw physics, six states), annotation canvas, walls
```

Phase mapping: everything above through §7 is the base layer; §2.5 window-collision
walls and §5's Right-Alt reverse lane are the Phase-2 stretch behind feature flags.
