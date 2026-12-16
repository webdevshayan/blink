//! Blink visual-layer runtime: the Orb + annotation command surface and the
//! agent-loop wiring (Visual Layer Addendum §3–§6), integrated with the
//! v0.2.0 shell's `blink://event` vocabulary.
//!
//! Design rules honored here (spec §3, §5, §6):
//! - `annotate` and `orb_move` are **visual-only**: they emit events to the
//!   overlay UI and never block the critical path, preserving the master
//!   spec's ≤ 1.5 s time-to-first-action budget.
//! - The Orb is the agent's cursor: `orb_move` tweens there, `orb_click`
//!   ripples, `orb_state` restyles, and the user's grab always wins (§3.3).
//! - Agent tool coordinates enter as virtual-desktop **physical** px and are
//!   converted to the overlay window's **local logical** px at the boundary
//!   (§6.4). The overlay reports user positions in local logical px and the
//!   runtime stores physical px in `config.toml [orb]` (§2.5/§2.6).
//! - Feel knobs persist in `config.toml [orb]`; the shell's settings.json
//!   keeps its own orb position flow, and `orb_settle` syncs both.

use std::sync::Mutex;

use blink_annotate::{Annotation, LASER_FADE_MS};
use blink_orb::config::BlinkConfig;
use blink_orb::events::*;
use blink_orb::owner::OrbOwnership;
use blink_orb::state::{OrbState, OrbStateMachine};
use blink_overlay::annotation_store::AnnotationStore;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

#[derive(Debug, Serialize)]
pub struct CommandError {
    pub error: String,
}

impl From<String> for CommandError {
    fn from(e: String) -> Self {
        Self { error: e }
    }
}

type Runtime<'a> = tauri::State<'a, Mutex<OrbRuntime>>;

pub struct OrbRuntime {
    pub config: BlinkConfig,
    pub ownership: OrbOwnership,
    pub machine: OrbStateMachine,
    pub store: AnnotationStore,
    /// Last known Orb position, primary-overlay local logical px (§2.5).
    pub orb_pos: (f64, f64),
}

impl OrbRuntime {
    fn load(app: &AppHandle) -> Self {
        let path = config_path(app);
        let mut config = BlinkConfig::load_or_default(&path);
        // Clamp a stale (monitor removed) position onto the current desktop.
        let sf = primary_scale(app);
        if let Some(b) = desktop_bounds_physical(app) {
            config.orb.clamp_to_rect(b.0, b.1, b.2, b.3);
        }
        let orb_pos = (config.orb.x / sf, config.orb.y / sf);
        Self {
            config,
            ownership: OrbOwnership::new(),
            machine: OrbStateMachine::new(),
            store: AnnotationStore::new(),
            orb_pos,
        }
    }

    /// Persist the Orb's last resting position as virtual-desktop physical px
    /// (§2.6): local logical × primary scale.
    fn persist(&self, app: &AppHandle) {
        let sf = primary_scale(app);
        let mut cfg = self.config.clone();
        cfg.orb.x = self.orb_pos.0 * sf;
        cfg.orb.y = self.orb_pos.1 * sf;
        let _ = cfg.save(&config_path(app));
    }
}

fn config_path(app: &AppHandle) -> std::path::PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("config.toml")
}

/// Scale factor of the monitor the overlay lives on (primary, §6.4).
fn primary_scale(app: &AppHandle) -> f64 {
    if let Ok(monitors) = app.available_monitors() {
        if let Some(m) = monitors.first() {
            let s = m.scale_factor();
            if s > 0.0 {
                return s;
            }
        }
    }
    1.0
}

/// Union rect of every connected monitor in virtual physical px (§2.5).
fn desktop_bounds_physical(app: &AppHandle) -> Option<(f64, f64, f64, f64)> {
    let monitors = app.available_monitors().ok()?;
    let mut out: Option<(f64, f64, f64, f64)> = None;
    for m in monitors {
        let p = m.position();
        let s = m.size();
        let (mx, my) = (p.x as f64, p.y as f64);
        let (mw, mh) = (s.width as f64, s.height as f64);
        out = Some(match out {
            None => (mx, my, mx + mw, my + mh),
            Some((min_x, min_y, max_x, max_y)) => (
                min_x.min(mx),
                min_y.min(my),
                max_x.max(mx + mw),
                max_y.max(my + mh),
            ),
        });
    }
    out
}

/// Resolve the monitor containing a virtual physical point.
fn monitor_at(app: &AppHandle, x: f64, y: f64) -> Option<(usize, tauri::Monitor)> {
    let monitors = app.available_monitors().ok()?;
    monitors.into_iter().enumerate().find(|(_, m)| {
        let p = m.position();
        let s = m.size();
        let (mx, my) = (p.x as f64, p.y as f64);
        let (mw, mh) = (s.width as f64, s.height as f64);
        x >= mx && x < mx + mw && y >= my && y < my + mh
    })
}

fn to_local(monitor: &tauri::Monitor, x: f64, y: f64) -> (f64, f64) {
    let p = monitor.position();
    let sf = monitor.scale_factor();
    ((x - p.x as f64) / sf, (y - p.y as f64) / sf)
}

/// Agent tool coordinates are virtual physical px; the overlay window covers
/// the primary monitor, so its local logical space is the render space (§6.4).
/// Never fails: shapes/targets outside the desktop are clamped by the UI.
fn overlay_local(app: &AppHandle, x: f64, y: f64) -> Result<(f64, f64), String> {
    let monitors = app.available_monitors().map_err(|e| e.to_string())?;
    let primary = monitors
        .first()
        .ok_or_else(|| "desktop has no monitors".to_string())?;
    Ok(to_local(primary, x, y))
}

// ---------------------------------------------------------------------------
// Agent-facing commands (master prompt §5 tool schema)
// ---------------------------------------------------------------------------

/// `annotate` — visual-only, zero-latency on the critical path (§4.3).
#[tauri::command]
pub fn annotate(
    app: AppHandle,
    runtime: Runtime<'_>,
    primitive: Annotation,
    task_id: Option<String>,
    user_drawn: Option<bool>,
) -> Result<serde_json::Value, CommandError> {
    if let Err(e) = primitive.validate() {
        return Err(CommandError { error: e.to_string() });
    }

    // Clear is an action, not a shape: wipe every overlay (§4.1).
    let user_drawn = user_drawn.unwrap_or(false);
    if matches!(primitive, Annotation::Clear) {
        let cleared = if user_drawn {
            runtime.lock().unwrap().store.clear_user()
        } else {
            runtime.lock().unwrap().store.clear_all()
        };
        let _ = app.emit(
            EV_ANNOTATION_CLEAR,
            AnnotationClear { task_id: None, user_only: user_drawn },
        );
        return Ok(serde_json::json!({ "ok": true, "cleared": cleared }));
    }

    let (id, duration_ms) = {
        let mut rt = runtime.lock().unwrap();
        let id = rt
            .store
            .apply(primitive.clone(), user_drawn, task_id)
            .map_err(|e| CommandError { error: e.to_string() })?;
        let duration_ms = match &primitive {
            Annotation::Laser { .. } => Some(LASER_FADE_MS),
            other => Some(
                other
                    .requested_duration_ms()
                    .unwrap_or(rt.config.orb.annotation_duration_ms),
            ),
        };
        (id, duration_ms)
    };

    let anchor = primitive
        .anchor()
        .ok_or_else(|| CommandError { error: "shape without anchor".into() })?;
    // Virtual physical → overlay-local logical (§6.4).
    let monitors = app.available_monitors().map_err(|e| CommandError { error: e.to_string() })?;
    let primary = monitors
        .first()
        .ok_or_else(|| CommandError { error: "desktop has no monitors".into() })?;
    let local = primitive.map_coords(
        &mut |x, y| {
            let (lx, ly) = to_local(primary, x, y);
            (lx, ly)
        },
        1.0 / primary.scale_factor(),
    );
    let _ = anchor;
    let _ = app.emit(
        "blink://event",
        serde_json::json!({ "kind": "annotate", "annotation": local, "duration_ms": duration_ms }),
    );
    Ok(serde_json::json!({ "ok": true, "id": id }))
}

/// Agent move core (§3.1): the Orb IS the agent's cursor, tweened to the
/// target. Returns the ownership generation so callers can log cancels.
pub fn agent_orb_move(app: &AppHandle, x: f64, y: f64, tween_ms: Option<u32>) -> Result<u64, String> {
    // Spec §3.1: 150–250 ms tween. 220 ms reads as deliberate but fast.
    let _tween = tween_ms.unwrap_or(220).clamp(120, 400);
    let state = app
        .try_state::<Mutex<OrbRuntime>>()
        .ok_or_else(|| "visual runtime unavailable".to_string())?;
    let mv = {
        let mut rt = state.lock().map_err(|_| "visual runtime poisoned".to_string())?;
        let mv = rt.ownership.request_agent_move(x, y, _tween).map_err(|e| e.to_string())?;
        rt.orb_pos = (x / primary_scale(app), y / primary_scale(app));
        mv
    };
    let (lx, ly) = overlay_local(app, x, y)?;
    // Their overlay vocabulary: the "orb" event restyles AND tweens.
    let _ = app.emit(
        "blink://event",
        serde_json::json!({ "kind": "orb", "state": "acting", "x": lx, "y": ly, "scale": 1.0 }),
    );
    Ok(mv.generation)
}

/// `orb_move` — agent tool surface (§5). Visual-only: never blocks the
/// critical path, and a user-held Orb makes it yield immediately.
#[tauri::command]
pub fn orb_move(
    app: AppHandle,
    x: f64,
    y: f64,
    tween_ms: Option<u32>,
) -> Result<serde_json::Value, CommandError> {
    agent_orb_move(&app, x, y, tween_ms)
        .map(|generation| serde_json::json!({ "ok": true, "generation": generation }))
        .map_err(|e| CommandError { error: e })
}

/// Agent ripple core (§3.1): the Orb pulses and a ripple ring expands at the
/// click point; the real click is carried by the input layer, this paints.
pub fn agent_orb_click(app: &AppHandle, x: f64, y: f64) -> Result<(), String> {
    let (lx, ly) = overlay_local(app, x, y)?;
    let _ = app.emit(
        "blink://event",
        serde_json::json!({ "kind": "orb-click", "x": lx, "y": ly, "scale": 1.0 }),
    );
    Ok(())
}

/// `orb_click` — agent tool surface (§5).
#[tauri::command]
pub fn orb_click(app: AppHandle, x: f64, y: f64) -> Result<serde_json::Value, CommandError> {
    agent_orb_click(&app, x, y)
        .map(|_| serde_json::json!({ "ok": true }))
        .map_err(|e| CommandError { error: e })
}

/// `orb_state` — six-state machine (§3.2).
#[tauri::command]
pub fn orb_state(
    app: AppHandle,
    runtime: Runtime<'_>,
    state: OrbState,
    reason: Option<String>,
) -> Result<serde_json::Value, CommandError> {
    let ev = runtime
        .lock()
        .unwrap()
        .machine
        .transition(state, reason.unwrap_or_else(|| "agent".into()))
        .map_err(|e| CommandError { error: e.to_string() })?;
    emit_state(&app, ev.to);
    Ok(serde_json::json!({ "ok": true, "state": ev.to }))
}

fn emit_state(app: &AppHandle, state: OrbState) {
    let _ = app.emit(
        "blink://event",
        serde_json::json!({ "kind": "orb", "state": state }),
    );
}

/// `orb_park` — return the Orb to its configured home position.
#[tauri::command]
pub fn orb_park(app: AppHandle, runtime: Runtime<'_>) -> Result<serde_json::Value, CommandError> {
    let (x, y) = {
        let rt = runtime.lock().unwrap();
        let sf = primary_scale(&app);
        (rt.config.orb.x / sf, rt.config.orb.y / sf)
    };
    agent_orb_move(&app, x, y, Some(250))
        .map(|generation| serde_json::json!({ "ok": true, "generation": generation }))
        .map_err(|e| CommandError { error: e })
}

// ---------------------------------------------------------------------------
// UI-facing commands (the overlay reports back)
// ---------------------------------------------------------------------------

/// The user grabbed the Orb → agent yields immediately (§3.3).
#[tauri::command]
pub fn orb_grabbed(app: AppHandle, runtime: Runtime<'_>) -> serde_json::Value {
    let notice = runtime.lock().unwrap().ownership.begin_user_drag();
    let _ = app.emit(
        EV_ORB_YIELD,
        OrbYield {
            cancelled_generation: notice.cancelled_generation,
            reason: notice.reason.into(),
        },
    );
    serde_json::json!({ "ok": true, "cancelled_generation": notice.cancelled_generation })
}

#[tauri::command]
pub fn orb_released(runtime: Runtime<'_>) -> serde_json::Value {
    runtime.lock().unwrap().ownership.end_user_drag();
    serde_json::json!({ "ok": true })
}

/// Orb reports its resting position: overlay-local logical in, physical
/// stored in config.toml (§2.6). The shell's `orb_settle` (settings.json)
/// also syncs here, so both persistence flows agree.
#[tauri::command]
pub fn orb_moved_to(
    app: AppHandle,
    runtime: Runtime<'_>,
    monitor: usize,
    x: f64,
    y: f64,
    resting: bool,
) -> serde_json::Value {
    let _ = monitor; // single-overlay shell: the primary overlay (monitor 0)
    let mut rt = runtime.lock().unwrap();
    rt.orb_pos = (x, y);
    rt.config.orb.x = x * primary_scale(&app);
    rt.config.orb.y = y * primary_scale(&app);
    if resting {
        rt.persist(&app);
    }
    serde_json::json!({ "ok": true })
}

/// On task complete: task-scoped annotations die automatically (§4.5).
#[tauri::command]
pub fn task_complete(
    app: AppHandle,
    runtime: Runtime<'_>,
    task_id: String,
) -> serde_json::Value {
    let cleared = runtime.lock().unwrap().store.clear_task(&task_id);
    let _ = app.emit(
        EV_ANNOTATION_CLEAR,
        AnnotationClear { task_id: Some(task_id.clone()), user_only: false },
    );
    emit_state(&app, OrbState::Idle);
    serde_json::json!({ "ok": true, "cleared": cleared })
}

#[tauri::command]
pub fn get_config(runtime: Runtime<'_>) -> BlinkConfig {
    runtime.lock().unwrap().config.clone()
}

/// Visible top-level window rects for the overlay, overlay-local logical px
/// (§2.4). Shared by `overlay_ready` and the live window-collision toggle.
fn window_rects_for(app: &AppHandle) -> Vec<[f64; 4]> {
    let sf = primary_scale(app);
    crate::win32_glue::top_level_window_rects()
        .into_iter()
        .map(|r| [r[0] as f64 / sf, r[1] as f64 / sf, r[2] as f64 / sf, r[3] as f64 / sf])
        .collect()
}

/// Overlay window handshake: receives the live config and, when the Phase-2
/// collision mode is on, the visible window rects (§2.4, §6.3).
#[tauri::command]
pub fn overlay_ready(app: AppHandle, runtime: Runtime<'_>) -> serde_json::Value {
    let rt = runtime.lock().unwrap();
    let _ = app.emit(EV_ORB_CONFIG, OrbConfigChanged { orb: rt.config.orb.clone() });
    if rt.config.orb.window_collision {
        let rects = window_rects_for(&app);
        let _ = app.emit(EV_ORB_OBSTACLES, Obstacles { monitor: 0, rects });
    }
    serde_json::json!({ "ok": true })
}

// ---------------------------------------------------------------------------
// Settings surface (Phase 4c): live feel knobs + window-collision toggle
// ---------------------------------------------------------------------------

/// Apply clamped feel knobs live, persist them, and rebroadcast the config.
#[tauri::command]
pub fn orb_apply_feel(
    app: AppHandle,
    runtime: Runtime<'_>,
    over: blink_orb::config::OrbFeelOverride,
) -> Result<serde_json::Value, CommandError> {
    let snapshot = {
        let mut rt = runtime.lock().unwrap();
        over.apply_to(&mut rt.config.orb);
        rt.config
            .orb
            .validate()
            .map_err(|e| CommandError { error: e.to_string() })?;
        rt.persist(&app);
        rt.config.orb.clone()
    };
    let _ = app.emit(EV_ORB_CONFIG, OrbConfigChanged { orb: snapshot.clone() });
    Ok(serde_json::json!({ "ok": true, "orb": snapshot }))
}

/// Flip the Phase-2 advanced window-collision mode live (§2.4). Ships (or
/// clears) the visible window rects on the overlay and persists the flag.
#[tauri::command]
pub fn orb_set_window_collision(
    app: AppHandle,
    runtime: Runtime<'_>,
    enabled: bool,
) -> Result<serde_json::Value, CommandError> {
    let snapshot = {
        let mut rt = runtime.lock().unwrap();
        rt.config.orb.window_collision = enabled;
        rt.persist(&app);
        rt.config.orb.clone()
    };
    if enabled {
        let rects = window_rects_for(&app);
        let _ = app.emit(EV_ORB_OBSTACLES, Obstacles { monitor: 0, rects });
    } else {
        let _ = app.emit(EV_ORB_OBSTACLES, Obstacles { monitor: 0, rects: Vec::new() });
    }
    let _ = app.emit(EV_ORB_CONFIG, OrbConfigChanged { orb: snapshot });
    Ok(serde_json::json!({ "ok": true, "window_collision": enabled }))
}

/// Settings "reset position": put the Orb back at the spec default resting
/// spot, clamped onto the current desktop, persisted (§2.6 + §2.5).
#[tauri::command]
pub fn orb_reset_position(
    app: AppHandle,
    runtime: Runtime<'_>,
) -> Result<serde_json::Value, CommandError> {
    let defaults = blink_orb::config::OrbConfig::default();
    let (lx, ly) = {
        let mut rt = runtime.lock().unwrap();
        let sf = primary_scale(&app);
        rt.orb_pos = (defaults.x / sf, defaults.y / sf);
        if let Some(b) = desktop_bounds_physical(&app) {
            let (min_x, min_y, max_x, max_y) = (b.0, b.1, b.2 - defaults.size_px, b.3 - defaults.size_px);
            rt.orb_pos.0 = rt.orb_pos.0.clamp(min_x / sf, max_x / sf);
            rt.orb_pos.1 = rt.orb_pos.1.clamp(min_y / sf, max_y / sf);
        }
        rt.config.orb.x = rt.orb_pos.0 * sf;
        rt.config.orb.y = rt.orb_pos.1 * sf;
        rt.persist(&app);
        rt.orb_pos
    };
    let _ = app.emit(
        "blink://event",
        serde_json::json!({ "kind": "orb", "state": "idle", "x": lx, "y": ly, "scale": 1.0 }),
    );
    let orb = runtime.lock().unwrap().config.orb.clone();
    let _ = app.emit(EV_ORB_CONFIG, OrbConfigChanged { orb });
    Ok(serde_json::json!({ "ok": true, "x": lx, "y": ly }))
}

/// `annotate` for the user lane (Phase 4c): shapes arrive already in
/// overlay-local logical px from the overlay canvas, so no desktop-space
/// conversion happens here. User shapes persist until cleared (§4.1).
#[tauri::command]
pub fn annotate_user(
    app: AppHandle,
    runtime: Runtime<'_>,
    primitive: Annotation,
    monitor: usize,
) -> Result<serde_json::Value, CommandError> {
    if let Err(e) = primitive.validate() {
        return Err(CommandError { error: e.to_string() });
    }
    let _ = monitor; // single-overlay shell: coordinates are already local
    let (id, duration_ms) = {
        let mut rt = runtime.lock().unwrap();
        let id = rt
            .store
            .apply(primitive.clone(), true, None)
            .map_err(|e| CommandError { error: e.to_string() })?;
        let duration_ms = match &primitive {
            Annotation::Laser { .. } => Some(LASER_FADE_MS),
            _ => Some(0), // 0 = no fade: user marks persist until cleared
        };
        (id, duration_ms)
    };
    let _ = app.emit(
        "blink://event",
        serde_json::json!({ "kind": "annotate", "annotation": primitive, "duration_ms": duration_ms }),
    );
    Ok(serde_json::json!({ "ok": true, "id": id }))
}

/// User hotkey clear (Ctrl+Shift+Backspace, §4.1): wipe user-drawn shapes
/// everywhere; agent annotations keep their own fade clocks.
#[tauri::command]
pub fn annotations_clear_user(app: AppHandle, runtime: Runtime<'_>) -> serde_json::Value {
    let cleared = runtime.lock().unwrap().store.clear_user();
    let _ = app.emit(
        EV_ANNOTATION_CLEAR,
        AnnotationClear { task_id: None, user_only: true },
    );
    serde_json::json!({ "ok": true, "cleared": cleared })
}

// ---------------------------------------------------------------------------
// Agent-loop integration (visual-only; never blocks the agent, §5)
// ---------------------------------------------------------------------------

fn with_runtime<R>(app: &AppHandle, f: impl FnOnce(&mut OrbRuntime) -> R) -> Option<R> {
    let state = app.try_state::<Mutex<OrbRuntime>>()?;
    let mut rt = state.lock().ok()?;
    Some(f(&mut rt))
}

/// Best-effort orb state transition from the agent loop. Illegal transitions
/// are ignored — the §3.2 graph stays owner-enforced; same-state is a no-op.
pub fn agent_set_state(app: &AppHandle, to: OrbState, reason: &str) {
    if let Some(ev) = with_runtime(app, |rt| rt.machine.transition(to, reason).ok()).flatten() {
        emit_state(app, ev.to);
    }
}

/// One agent action, seen by the user: Orb tweens to the target, ripples
/// there, and shows the acting ring (§3.1). Errors are swallowed — the real
/// action proceeds regardless, this is decoration with zero added latency.
pub fn agent_act_at(app: &AppHandle, x: f64, y: f64) {
    let _ = agent_orb_move(app, x, y, None);
    let _ = agent_orb_click(app, x, y);
    agent_set_state(app, OrbState::Acting, "agent-action");
}

/// Session finished: task-scoped annotations die, the Orb settles to idle or
/// flashes red on failure (§4.5, §3.2). The Error state auto-recovers via the
/// state ticker below.
pub fn agent_session_end(app: &AppHandle, task_id: &str, errored: bool) {
    if errored {
        agent_set_state(app, OrbState::Error, "agent-error");
        return;
    }
    let cleared = with_runtime(app, |rt| {
        let cleared = rt.store.clear_task(task_id);
        let _ = rt.machine.transition(OrbState::Idle, "task-complete");
        cleared
    })
    .unwrap_or(0);
    let _ = app.emit(
        EV_ANNOTATION_CLEAR,
        AnnotationClear { task_id: Some(task_id.to_string()), user_only: false },
    );
    emit_state(app, OrbState::Idle);
    let _ = cleared;
}

/// The shell's `orb_settle` (settings.json persistence) syncs the visual
/// runtime so both flows agree on the Orb's resting position (§2.6).
pub fn note_orb_settle(app: &AppHandle, x: f64, y: f64, resting: bool) {
    with_runtime(app, |rt| {
        rt.orb_pos = (x, y);
        rt.config.orb.x = x * primary_scale(app);
        rt.config.orb.y = y * primary_scale(app);
        if resting {
            rt.persist(app);
        }
    });
}

/// Drives `OrbStateMachine::tick` so the §3.2 red flash really recovers to
/// idle after 900 ms without any other traffic on the machine.
fn start_state_ticker(app: AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Some(ev) = with_runtime(&app, |rt| rt.machine.tick(100.0)).flatten() {
            emit_state(&app, ev.to);
        }
    });
}

// ---------------------------------------------------------------------------
// Bootstrap (called from the shell's setup / run-event hooks)
// ---------------------------------------------------------------------------

/// Manage the visual runtime. Window spawning stays with the shell; this
/// wires the state ticker and the runtime state.
pub fn init(app: &tauri::App) {
    let handle = app.handle().clone();
    let runtime = Mutex::new(OrbRuntime::load(&handle));
    app.manage(runtime);
    start_state_ticker(handle);
}

/// Save the Orb's last resting position on exit (§2.6).
pub fn on_exit(app: &AppHandle) {
    if let Some(state) = app.try_state::<Mutex<OrbRuntime>>() {
        if let Ok(rt) = state.lock() {
            rt.persist(app);
        }
    }
}
