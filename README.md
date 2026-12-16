# Blink

Voice-driven Windows desktop agent. You talk, Blink acts on your PC.

**The Blink Orb is the agent's body.** A persistent, draggable puck that lives
above every window, carries real throw physics (momentum, friction, edge
bounces), and doubles as the agent's cursor: when Blink acts, the Orb moves
there, ripples, and draws annotations that emanate from it. This repo
implements the **Visual Layer Addendum** — the Orb and the screen annotation
system — as one unified visual presence.

## Architecture

```
blink/
├── crates/
│   ├── blink-annotate/    # annotation schema: 9 primitives, validation, tool-call serde
│   ├── blink-orb/         # state machine, ownership/yield, event contracts, config.toml
│   ├── blink-overlay/     # orb physics, annotation lifecycle store (pure)
│   └── blink-app/         # native Win32 shell: layered windows, control server, hooks
├── (ui/ kept for reference — the native shell replaced the webview layer)
├── ui/
│   └── src/overlay/       # React: Orb.tsx, AnnotationCanvas.tsx, physics.ts (rAF loop)
└── docs/                  # master-prompt addendum + acceptance criteria mapping
```

**One layered window per monitor** (pure Win32: transparent + always-on-top +
`WS_EX_NOACTIVATE` + `UpdateLayeredWindow`) hosts both the Orb and the
annotation canvas, painted by a built-in premultiplied-BGRA software
rasterizer — no WebView2, no Tauri, no GPU stack, nothing to install. The
window is OS-level click-through; a poller re-enables hit-testing only over
the Orb (and while the user drags or holds Right-Alt).

## Build (Windows)

```powershell
# toolchain: rustup (MSVC) + Node 20+
npm --prefix ui install
cargo run -p blink-app   # dev run (Windows)
cargo build --release -p blink-app   # portable Blink.exe
```

Pure crates build and test everywhere (window glue is `cfg(windows)`):

```bash
cargo test --workspace   # 54 tests: physics, schema, store, states, ownership, config, events
npm --prefix ui run check  # TypeScript strict check
```

## Tuning the feel (config.toml)

Lives next to the executable or in `%APPDATA%/blink/config.toml` — every knob
from the spec §2.3 table:

```toml
[orb]
x = 1240                 # resting position, virtual-desktop physical px
y = 780
size_px = 56
friction = 0.92          # velocity multiplier per 60fps frame
restitution = 0.55       # bounce energy kept at edges
throw_threshold = 120    # px/s — below this a release is a drop
rest_threshold = 8       # px/s — clean stop
velocity_sample_window_ms = 100
window_collision = false # Phase 2: bounce off visible window edges
annotation_duration_ms = 4000
```

The Orb's last resting position is saved on exit and on every rest, restored
on launch, and clamped back onto the desktop if the monitor it lived on is
gone (§2.5–2.6).

## Agent tool surface (master prompt §5 additions)

`annotate`, `orb_move`, `orb_click`, `orb_state`, `orb_park` — plus runtime
commands `orb_grabbed` / `orb_released` / `orb_moved_to` / `orb_hitbox` /
`annotations_clear` / `task_complete`. All Orb + annotation traffic rides
A loopback-only JSON control server (127.0.0.1:7777) exposes the same
agent tool schema the tauri commands used to serve
contracts mirrored 1:1 between `crates/blink-orb/src/events.rs` and
`ui/src/overlay/types.ts`.

`annotate` and `orb_move` are visual-only and never on the critical path —
they add zero latency to the ≤ 1.5 s time-to-first-action budget.

## Safety rules baked into the code

- **User drag always wins**: grabbing the Orb cancels any in-flight agent move
  within 50 ms (generation tickets in `blink-orb/src/owner.rs`, §3.3).
- Overlay windows never steal focus: `focused(false)` + `WS_EX_NOACTIVATE`.
- Fullscreen apps hide the Orb and pause annotation fades (§6.6).
- Annotations are click-through, always; user drawings persist until cleared.
