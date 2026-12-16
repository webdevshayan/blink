# Master Prompt Addendum — Visual Layer (the Orb and annotations)

This file is the drop-in addition to the Blink Master Prompt, per the
"Visual Layer Addendum". Add it under **Core architecture**.

---

### Visual layer (the Orb and annotations)

Blink has a persistent visual presence on the desktop: the **Blink Orb**, a
draggable puck that is also the agent's cursor. It is rendered in a
full-screen transparent, always-on-top, focus-less, click-through overlay
window on every monitor, with the Orb as the only hit-testable element.

The Orb supports:
- Drag (follows cursor exactly)
- Throw (fast drag + release → momentum + friction + bounce off screen edges)
- Six states: idle, listening, thinking, acting, blocked, error
- Persistence of position across sessions and monitors
- User-drag always wins over agent-move (yield within 50 ms)

A second layer in the same overlay window provides **annotations**:
circle, rect, arrow, line, highlight, text, freehand, laser, clear — all
with optional `duration_ms` fade. Agent emits them via the `annotate` tool;
they are visual-only and never on the critical path.

Physics constants (all tunable in config):
- friction = 0.92 per 60fps frame
- restitution = 0.55
- throw_threshold = 120 px/s
- rest_threshold = 8 px/s
- velocity sample window = 100 ms

Optional advanced mode: window edges as obstacles (Orb bounces off visible
top-level windows and can rest in gaps between them).

The Orb and annotation overlay MUST use `WS_EX_NOACTIVATE` (Tauri
`focus: false`) — they never steal focus from the user's app.

---

## Tool schema additions (§5)

```json
{
  "tools": [
    "open_app", "focus_window", "launch_url",
    "uia_invoke", "uia_toggle", "uia_value", "uia_scroll",
    "ocr_click", "vlm_click",
    "annotate",
    "orb_move", "orb_click", "orb_state", "orb_park",
    "confirm", "undo"
  ]
}
```

`orb_move` and `annotate` are visual-only and never appear on the critical
path — they are emitted alongside or after the real action, so they add zero
latency to the ≤ 1.5 s time-to-first-action target.

Example compound:

```json
[
  {"tool": "annotate", "args": {"kind": "circle", "x": 400, "y": 300, "r": 50}},
  {"tool": "orb_move", "args": {"x": 400, "y": 300}},
  {"tool": "uia_invoke", "args": {"element_id": 17}},
  {"tool": "orb_state", "args": {"state": "idle"}}
]
```

## Implementation map

| Spec section | Code |
| --- | --- |
| §1 concept, §3.2 states | `crates/blink-orb/src/state.rs`, `ui/overlay/overlay.js` (`setOrbState` classes) |
| §2 physics | `crates/blink-overlay/src/orb_physics.rs` (Rust truth) ⇄ `ui/overlay/overlay.js` physics loop (rAF) |
| §2.4 obstacles (Phase 2 toggle) | physics obstacle bounce + `src-tauri/src/win32_glue.rs::top_level_window_rects` + `orb:obstacles` |
| §2.5 multi-monitor + DPI | `src-tauri/src/visual.rs` (`monitor_at`, `to_local`, `primary_scale`); per-monitor overlays remain open work |
| §2.6 persistence | `crates/blink-orb/src/config.rs` (`config.toml [orb]`), `OrbRuntime::persist`, `orb_settle` sync |
| §3.1 cursor integration | `visual.rs` `agent_act_at` / `orb_move` / `orb_click`, overlay tween + ripple |
| §3.3 yield | `blink-orb/src/owner.rs` (tested), `orb_grabbed` command → `orb:yield` |
| §4 annotations | `crates/blink-annotate`, `annotation_store.rs`, overlay canvas + Right-Alt user lane |
| §5 tool schema | `src-tauri/src/visual.rs` invoke commands |
| §6 windows | `src-tauri/src/win32_glue.rs` (NOACTIVATE, fullscreen hook, EnumWindows), `src-tauri/src/lib.rs` |
