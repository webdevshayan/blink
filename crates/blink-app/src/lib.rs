//! Blink desktop shell (Windows): wires the pure crates to Tauri 2.
//!
//! Design rules honored here (spec §3, §5, §6):
//! - `annotate` and `orb_move` are **visual-only**: they emit events to the
//!   overlay UI and never block the critical path, preserving the master
//!   spec's ≤ 1.5 s time-to-first-action budget.
//! - The Orb is the agent's cursor: `orb_move` tweens there, `orb_click`
//!   ripples, `orb_state` restyles, and the user's grab always wins (§3.3).
//! - Coordinates enter as virtual-desktop **physical** px (the agent's UIA
//!   space) and are converted per-monitor to **local logical** px at the
//!   window boundary (§6.4).
//! - The Orb's resting position persists on exit and on every rest (§2.6).

#![cfg(windows)]

use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

use blink_annotate::{Annotation, LASER_FADE_MS};
use blink_orb::config::BlinkConfig;
use blink_orb::events::*;
use blink_orb::owner::OrbOwnership;
use blink_orb::state::{OrbState, OrbStateChanged, OrbStateMachine};
use blink_overlay::annotation_store::AnnotationStore;
use blink_overlay::orb_window::{OverlayManager, ORB_HITBOXES};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewWindow};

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
    /// Last known Orb position, virtual-desktop physical px (§2.5).
    pub orb_pos: (f64, f64),
    pub current_monitor: usize,
}

pub struct DragFlag(pub AtomicBool);

impl OrbRuntime {
    fn load(app: &AppHandle) -> Self {
        let path = config_path(app);
        let mut config = BlinkConfig::load_or_default(&path);
        // Clamp a stale (monitor removed) position onto the current desktop.
        if let Ok(monitors) = app.available_monitors() {
            if let Some(b) = desktop_bounds(&monitors) {
                config.orb.clamp_to_rect(b.0, b.1, b.2, b.3);
            }
        }
        let orb_pos = (config.orb.x, config.orb.y);
        Self {
            config,
            ownership: OrbOwnership::new(),
            machine: OrbStateMachine::new(),
            store: AnnotationStore::new(),
            orb_pos,
            current_monitor: 0,
        }
    }

    fn persist(&self, app: &AppHandle) {
        let mut cfg = self.config.clone();
        cfg.orb.x = self.orb_pos.0;
        cfg.orb.y = self.orb_pos.1;
        let _ = cfg.save(&config_path(app));
    }
}

fn config_path(app: &AppHandle) -> std::path::PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("config.toml")
}

/// Union rect of every connected monitor in virtual physical px.
fn desktop_bounds(
    monitors: &[tauri::Monitor],
) -> Option<(f64, f64, f64, f64)> {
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

fn broadcast_state(app: &AppHandle, ev: &OrbStateChanged) {
    for label in OverlayManager::labels(app) {
        let _ = app.emit_to(
            &label,
            EV_ORB_STATE,
            OrbStatePayload { state: ev.to, reason: ev.reason.clone() },
        );
    }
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
        for label in OverlayManager::labels(&app) {
            let _ = app.emit_to(
                &label,
                EV_ANNOTATION_CLEAR,
                AnnotationClear { task_id: None, user_only: user_drawn },
            );
        }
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
    let (_, monitor) = monitor_at(&app, anchor[0], anchor[1])
        .ok_or_else(|| CommandError { error: format!("annotation anchor {:?} is outside the desktop", anchor) })?;

    // Virtual physical → monitor-local logical (§6.4).
    let sf = monitor.scale_factor();
    let local = primitive.map_coords(
        &mut |x, y| {
            let (lx, ly) = to_local(&monitor, x, y);
            (lx, ly)
        },
        1.0 / sf,
    );
    let payload = AnnotationEmit { id, primitive: local, duration_ms, user_drawn };
    let label = OverlayManager::labels(&app)
        .into_iter()
        .find(|l| l == &overlay_label_for(&app, &monitor))
        .unwrap_or_else(|| format!("overlay-0"));
    app.emit_to(&label, EV_ANNOTATION_EMIT, payload)
        .map_err(|e| CommandError { error: e.to_string() })?;
    Ok(serde_json::json!({ "ok": true, "id": id }))
}

fn overlay_label_for(app: &AppHandle, monitor: &tauri::Monitor) -> String {
    let monitors = app.available_monitors().unwrap_or_default();
    let idx = monitors
        .iter()
        .position(|m| m.name() == monitor.name() && m.position() == monitor.position())
        .unwrap_or(0);
    blink_overlay::orb_window::overlay_label(idx)
}

/// `orb_move` — the Orb IS the agent's cursor: tween to the target (§3.1).
#[tauri::command]
pub fn orb_move(
    app: AppHandle,
    runtime: Runtime<'_>,
    x: f64,
    y: f64,
    tween_ms: Option<u32>,
) -> Result<serde_json::Value, CommandError> {
    // Spec §3.1: 150–250 ms tween. 220 ms reads as deliberate but fast.
    let tween = tween_ms.unwrap_or(220).clamp(120, 400);
    let (mv, prev_monitor) = {
        let mut rt = runtime.lock().unwrap();
        let mv = rt
            .ownership
            .request_agent_move(x, y, tween)
            .map_err(|e| CommandError { error: e.to_string() })?;
        let prev = rt.current_monitor;
        rt.orb_pos = (x, y);
        (mv, prev)
    };

    let (_, monitor) = monitor_at(&app, x, y)
        .ok_or_else(|| CommandError { error: format!("orb_move target ({x},{y}) is outside the desktop") })?;
    let monitors = app.available_monitors().unwrap_or_default();
    let index = monitors
        .iter()
        .position(|m| m.name() == monitor.name() && m.position() == monitor.position())
        .unwrap_or(0);
    runtime.lock().unwrap().current_monitor = index;

    let (lx, ly) = to_local(&monitor, x, y);
    let label = blink_overlay::orb_window::overlay_label(index);

    // Cross-monitor handoff: detach on the old overlay, attach on the new.
    if index != prev_monitor {
        let _ = app.emit_to(
            &blink_overlay::orb_window::overlay_label(prev_monitor),
            EV_ORB_DETACH,
            OrbDetach { monitor: prev_monitor },
        );
        let _ = app.emit_to(
            &label,
            EV_ORB_ATTACH,
            OrbAttach { monitor: index, x: lx, y: ly, size_px: runtime.lock().unwrap().config.orb.size_px },
        );
    }

    app.emit_to(&label, EV_ORB_MOVE, OrbMoveTo { x: lx, y: ly, tween_ms: tween })
        .map_err(|e| CommandError { error: e.to_string() })?;
    let _ = app.emit_to(&label, EV_ORB_STATE, OrbStatePayload { state: OrbState::Acting, reason: "agent-move".into() });
    Ok(serde_json::json!({ "ok": true, "generation": mv.generation }))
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
    broadcast_state(&app, &ev);
    Ok(serde_json::json!({ "ok": true, "state": ev.to }))
}

/// `orb_click` — visual ripple at the click point; the real click is carried
/// by the UIA layer, this only paints (§3.1).
#[tauri::command]
pub fn orb_click(app: AppHandle, x: f64, y: f64) -> Result<serde_json::Value, CommandError> {
    let (_, monitor) = monitor_at(&app, x, y)
        .ok_or_else(|| CommandError { error: format!("click ({x},{y}) is outside the desktop") })?;
    let (lx, ly) = to_local(&monitor, x, y);
    let label = blink_overlay::orb_window::overlay_label(monitor_index_of(&app, &monitor));
    app.emit_to(&label, EV_ORB_RIPPLE, OrbRipple { x: lx, y: ly })
        .map_err(|e| CommandError { error: e.to_string() })?;
    Ok(serde_json::json!({ "ok": true }))
}

/// `orb_park` — return the Orb to its configured home position.
#[tauri::command]
pub fn orb_park(app: AppHandle, runtime: Runtime<'_>) -> Result<serde_json::Value, CommandError> {
    let (x, y) = {
        let rt = runtime.lock().unwrap();
        (rt.config.orb.x, rt.config.orb.y)
    };
    orb_move(app, runtime, x, y, Some(250))
}

fn monitor_index_of(app: &AppHandle, monitor: &tauri::Monitor) -> usize {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .position(|m| m.name() == monitor.name() && m.position() == monitor.position())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// UI-facing commands (overlay windows report back)
// ---------------------------------------------------------------------------

/// The user grabbed the Orb → agent yields immediately (§3.3).
#[tauri::command]
pub fn orb_grabbed(app: AppHandle, runtime: Runtime<'_>) -> serde_json::Value {
    OverlayManager::set_dragging(true);
    let notice = runtime.lock().unwrap().ownership.begin_user_drag();
    for label in OverlayManager::labels(&app) {
        let _ = app.emit_to(
            &label,
            EV_ORB_YIELD,
            OrbYield {
                cancelled_generation: notice.cancelled_generation,
                reason: notice.reason.into(),
            },
        );
    }
    serde_json::json!({ "ok": true, "cancelled_generation": notice.cancelled_generation })
}

#[tauri::command]
pub fn orb_released(runtime: Runtime<'_>) -> serde_json::Value {
    OverlayManager::set_dragging(false);
    runtime.lock().unwrap().ownership.end_user_drag();
    serde_json::json!({ "ok": true })
}

/// Orb reports its position: monitor-local logical in, virtual physical stored.
#[tauri::command]
pub fn orb_moved_to(
    app: AppHandle,
    runtime: Runtime<'_>,
    monitor: usize,
    x: f64,
    y: f64,
    resting: bool,
) -> serde_json::Value {
    let monitors = app.available_monitors().unwrap_or_default();
    let mut rt = runtime.lock().unwrap();
    if let Some(m) = monitors.get(monitor) {
        let p = m.position();
        let sf = m.scale_factor();
        rt.orb_pos = (p.x as f64 + x * sf, p.y as f64 + y * sf);
        rt.current_monitor = monitor;
        rt.config.orb.x = rt.orb_pos.0;
        rt.config.orb.y = rt.orb_pos.1;
        if resting {
            rt.persist(&app);
        }
    }
    serde_json::json!({ "ok": true })
}

/// Orb element reports its hitbox (monitor-local logical px) so the Windows
/// poller can toggle click-through exactly around it (§6.1).
#[tauri::command]
pub fn orb_hitbox(monitor: usize, x: f64, y: f64, size_px: f64) -> serde_json::Value {
    OverlayManager::update_hitbox(monitor, x, y, size_px);
    serde_json::json!({ "ok": true })
}

#[tauri::command]
pub fn annotations_clear(
    app: AppHandle,
    runtime: Runtime<'_>,
    task_id: Option<String>,
) -> serde_json::Value {
    let cleared = match &task_id {
        Some(id) => runtime.lock().unwrap().store.clear_task(id),
        None => runtime.lock().unwrap().store.clear_all(),
    };
    for label in OverlayManager::labels(&app) {
        let _ = app.emit_to(&label, EV_ANNOTATION_CLEAR, AnnotationClear { task_id, user_only: false });
    }
    serde_json::json!({ "ok": true, "cleared": cleared })
}

/// On task complete: task-scoped annotations die automatically (§4.5).
#[tauri::command]
pub fn task_complete(
    app: AppHandle,
    runtime: Runtime<'_>,
    task_id: String,
) -> serde_json::Value {
    let cleared = runtime.lock().unwrap().store.clear_task(&task_id);
    for label in OverlayManager::labels(&app) {
        let _ = app.emit_to(&label, EV_ANNOTATION_CLEAR, AnnotationClear { task_id: Some(task_id.clone()), user_only: false });
    }
    let ev = runtime
        .lock()
        .unwrap()
        .machine
        .transition(OrbState::Idle, "task-complete");
    if let Ok(ev) = ev {
        broadcast_state(&app, &ev);
    }
    serde_json::json!({ "ok": true, "cleared": cleared })
}

#[tauri::command]
pub fn get_config(runtime: Runtime<'_>) -> BlinkConfig {
    runtime.lock().unwrap().config.clone()
}

/// Visible top-level window rects for one monitor, monitor-local logical px
/// (§2.4). Shared by `overlay_ready` and the live window-collision toggle.
fn window_rects_for(m: &tauri::Monitor) -> Vec<[f64; 4]> {
    let sf = m.scale_factor();
    let p = m.position();
    blink_overlay::orb_window::top_level_window_rects()
        .into_iter()
        .map(|r| {
            [
                (r.left as f64 - p.x as f64) / sf,
                (r.top as f64 - p.y as f64) / sf,
                (r.right as f64 - p.x as f64) / sf,
                (r.bottom as f64 - p.y as f64) / sf,
            ]
        })
        .collect()
}

/// Re-ship obstacles to every overlay after a `window_collision` flip.
fn rebroadcast_obstacles(app: &AppHandle, rt: &OrbRuntime) {
    if !rt.config.orb.window_collision {
        for label in OverlayManager::labels(app) {
            let _ = app.emit_to(&label, EV_ORB_OBSTACLES, Obstacles { monitor: monitor_index_of_label(label), rects: Vec::new() });
        }
        return;
    }
    let monitors = app.available_monitors().unwrap_or_default();
    for (idx, m) in monitors.iter().enumerate() {
        let rects = window_rects_for(m);
        let _ = app.emit_to(
            &blink_overlay::orb_window::overlay_label(idx),
            EV_ORB_OBSTACLES,
            Obstacles { monitor: idx, rects },
        );
    }
}

fn monitor_index_of_label(label: String) -> usize {
    label
        .strip_prefix("overlay-")
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0)
}

/// Broadcast the current `[orb]` config so every overlay re-reads its
/// physics params live (Phase 4c settings surface).
fn broadcast_config(app: &AppHandle, orb: &blink_orb::config::OrbConfig) {
    let payload = OrbConfigChanged { orb: orb.clone() };
    for label in OverlayManager::labels(app) {
        let _ = app.emit_to(&label, EV_ORB_CONFIG, payload.clone());
    }
}

/// Overlay window handshake: registers itself and receives the Orb if it
/// currently lives on this monitor (§6.3).
#[tauri::command]
pub fn overlay_ready(
    app: AppHandle,
    runtime: Runtime<'_>,
    window: WebviewWindow,
    monitor: usize,
) -> serde_json::Value {
    let rt = runtime.lock().unwrap();
    let monitors = app.available_monitors().unwrap_or_default();
    if let Some(m) = monitors.get(monitor) {
        let (lx, ly) = to_local(m, rt.orb_pos.0, rt.orb_pos.1);
        if rt.current_monitor == monitor {
            let _ = app.emit_to(
                window.label(),
                EV_ORB_ATTACH,
                OrbAttach { monitor, x: lx, y: ly, size_px: rt.config.orb.size_px },
            );
        }
        // Advanced collision mode: ship visible window rects (§2.4).
        if rt.config.orb.window_collision {
            let rects = window_rects_for(m);
            let _ = app.emit_to(window.label(), EV_ORB_OBSTACLES, Obstacles { monitor, rects });
        }
    }
    let _ = window.set_ignore_cursor_events(true);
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
    broadcast_config(&app, &snapshot);
    Ok(serde_json::json!({ "ok": true, "orb": snapshot }))
}

/// Flip the Phase-2 advanced window-collision mode live (§2.4). Ships (or
/// clears) the visible window rects on every overlay and persists the flag.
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
    {
        let rt = runtime.lock().unwrap();
        rebroadcast_obstacles(&app, &rt);
    }
    broadcast_config(&app, &snapshot);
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
    let (label, lx, ly) = {
        let mut rt = runtime.lock().unwrap();
        rt.orb_pos = (defaults.x, defaults.y);
        if let Ok(monitors) = app.available_monitors() {
            if let Some(b) = desktop_bounds(&monitors) {
                let (min_x, min_y, max_x, max_y) = (b.0, b.1, b.2 - defaults.size_px, b.3 - defaults.size_px);
                rt.orb_pos.0 = rt.orb_pos.0.clamp(min_x, max_x);
                rt.orb_pos.1 = rt.orb_pos.1.clamp(min_y, max_y);
            }
        }
        let (idx, monitor) = monitor_at(&app, rt.orb_pos.0, rt.orb_pos.1)
            .ok_or_else(|| CommandError { error: "desktop has no monitors".into() })?;
        rt.current_monitor = idx;
        rt.persist(&app);
        let (lx, ly) = to_local(&monitor, rt.orb_pos.0, rt.orb_pos.1);
        (blink_overlay::orb_window::overlay_label(idx), lx, ly)
    };
    // Detach everywhere, re-attach where the Orb now lives. The detach
    // payload carries each overlay's own monitor index so the UI unmounts.
    for l in OverlayManager::labels(&app) {
        if l != label {
            let _ = app.emit_to(
                &l,
                EV_ORB_DETACH,
                OrbDetach { monitor: monitor_index_of_label(l.clone()) },
            );
        }
    }
    let idx = monitor_index_of_label(label.clone());
    let size_px = runtime.lock().unwrap().config.orb.size_px;
    let _ = app.emit_to(
        &label,
        EV_ORB_ATTACH,
        OrbAttach { monitor: idx, x: lx, y: ly, size_px },
    );
    blink_overlay::orb_window::update_hitbox(idx, lx, ly, size_px);
    Ok(serde_json::json!({ "ok": true, "x": lx, "y": ly }))
}

/// `annotate` for the user lane (Phase 4c): shapes arrive already in
/// monitor-local logical px from the overlay canvas, so no desktop-space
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
    let (id, duration_ms) = {
        let mut rt = runtime.lock().unwrap();
        let id = rt
            .store
            .apply(primitive.clone(), true, None)
            .map_err(|e| CommandError { error: e.to_string() })?;
        let duration_ms = match &primitive {
            Annotation::Laser { .. } => Some(LASER_FADE_MS),
            _ => None,
        };
        (id, duration_ms)
    };
    let label = blink_overlay::orb_window::overlay_label(monitor);
    let payload = AnnotationEmit { id, primitive, duration_ms, user_drawn: true };
    app.emit_to(&label, EV_ANNOTATION_EMIT, payload)
        .map_err(|e| CommandError { error: e.to_string() })?;
    Ok(serde_json::json!({ "ok": true, "id": id }))
}

/// User hotkey clear (Ctrl+Shift+Backspace, §4.1): wipe user-drawn shapes
/// everywhere; agent annotations keep their own fade clocks.
#[tauri::command]
pub fn annotations_clear_user(app: AppHandle, runtime: Runtime<'_>) -> serde_json::Value {
    let cleared = runtime.lock().unwrap().store.clear_user();
    for label in OverlayManager::labels(&app) {
        let _ = app.emit_to(
            &label,
            EV_ANNOTATION_CLEAR,
            AnnotationClear { task_id: None, user_only: true },
        );
    }
    serde_json::json!({ "ok": true, "cleared": cleared })
}

// ---------------------------------------------------------------------------
// Bootstrap
// ---------------------------------------------------------------------------

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let handle = app.handle().clone();
            let runtime = Mutex::new(OrbRuntime::load(&handle));
            app.manage(runtime);
            app.manage(DragFlag(AtomicBool::new(false)));

            // One overlay per monitor (§6.1–6.3).
            OverlayManager::spawn(&handle)?;
            // Click-through everywhere except the Orb (§6.1).
            OverlayManager::start_hitbox_poller(&handle);
            // Fullscreen + display-change handling (§6.6, §6.3).
            OverlayManager::start_watchers(&handle);

            // Warm the hitbox map so the poller has something sane on frame one.
            if let (Ok(monitors), Some(rt)) = (
                handle.available_monitors(),
                handle.try_state::<Mutex<OrbRuntime>>(),
            ) {
                let rt = rt.lock().unwrap();
                if let Some(m) = monitors.get(rt.current_monitor.min(monitors.len() - 1)) {
                    let (lx, ly) = to_local(m, rt.orb_pos.0, rt.orb_pos.1);
                    if let Ok(mut map) = ORB_HITBOXES
                        .get_or_init(|| std::sync::Mutex::new(Default::default()))
                        .lock()
                    {
                        map.insert(
                            blink_overlay::orb_window::overlay_label(rt.current_monitor),
                            [lx, ly, lx + rt.config.orb.size_px, ly + rt.config.orb.size_px],
                        );
                    }
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            annotate,
            orb_move,
            orb_state,
            orb_click,
            orb_park,
            orb_grabbed,
            orb_released,
            orb_moved_to,
            orb_hitbox,
            annotations_clear,
            task_complete,
            get_config,
            overlay_ready,
            orb_apply_feel,
            orb_set_window_collision,
            orb_reset_position,
            annotate_user,
            annotations_clear_user
        ])
        .build(tauri::generate_context!())
        .expect("failed to build blink")
        .run(|app, event| {
            // Save the Orb's last resting position on exit (§2.6).
            if let RunEvent::Exit = event {
                if let Some(rt) = app.try_state::<Mutex<OrbRuntime>>() {
                    rt.lock().unwrap().persist(app);
                }
            }
        });
}
