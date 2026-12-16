//! Native runtime core (platform-agnostic, spec §2–§5).
//!
//! This is the head of the Tauri-free Blink: one `Runtime` owns the config,
//! the Orb state machine, agent/user ownership arbitration, the annotation
//! store, per-monitor physics, and ripples. The platform shell (winit on
//! Windows) pumps `dt` into `tick()` and drains `Event`s to paint; the IPC
//! server and the global hotkey hook feed commands in through the same
//! thread-safe front door.
//!
//! Coordinates (§6.4): everything the runtime stores is **virtual-desktop
//! physical px**; monitors are described to the runtime as plain rects +
//! scale factors, so no OS types leak in here and the whole file tests on
//! any platform.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use blink_annotate::Annotation;
use blink_orb::config::{BlinkConfig, OrbConfig, OrbFeelOverride};
use blink_orb::events::OrbStatePayload;
use blink_orb::owner::OrbOwnership;
use blink_orb::state::{OrbState, OrbStateChanged, OrbStateMachine};
use blink_overlay::annotation_store::AnnotationStore;
use blink_overlay::orb_physics::{PhysicsParams, PhysicsState, Rect};

/// A monitor as the runtime sees it: union-of-desktop bookkeeping only.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorInfo {
    pub index: usize,
    /// Position in virtual-desktop physical px.
    pub x: f64,
    pub y: f64,
    /// Size in physical px.
    pub w: f64,
    pub h: f64,
    pub scale: f64,
}

impl MonitorInfo {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    /// Virtual physical → monitor-local logical px (§6.4).
    pub fn to_local(&self, x: f64, y: f64) -> (f64, f64) {
        ((x - self.x) / self.scale, (y - self.y) / self.scale)
    }
    /// Monitor-local logical → virtual physical px.
    pub fn to_virtual(&self, x: f64, y: f64) -> (f64, f64) {
        (self.x + x * self.scale, self.y + y * self.scale)
    }
    pub fn logical_bounds(&self) -> Rect {
        Rect::new(0.0, 0.0, self.w / self.scale, self.h / self.scale)
    }
}

/// Union rect of every monitor, virtual physical px (§2.5).
pub fn desktop_bounds(monitors: &[MonitorInfo]) -> Option<(f64, f64, f64, f64)> {
    let mut out: Option<(f64, f64, f64, f64)> = None;
    for m in monitors {
        out = Some(match out {
            None => (m.x, m.y, m.x + m.w, m.y + m.h),
            Some((min_x, min_y, max_x, max_y)) => (
                min_x.min(m.x),
                min_y.min(m.y),
                max_x.max(m.x + m.w),
                max_y.max(m.y + m.h),
            ),
        });
    }
    out
}

pub fn monitor_at(monitors: &[MonitorInfo], x: f64, y: f64) -> Option<&MonitorInfo> {
    monitors.iter().find(|m| m.contains(x, y))
}

// ---------------------------------------------------------------------------
// Events the shell paints (the native replacement for the tauri event bus)
// ---------------------------------------------------------------------------

/// Internal message: the shell paints whatever the runtime asks for.
#[derive(Debug, Clone)]
pub enum Event {
    /// Orb state changed (idle/acting/listening/... §3.2).
    OrbState(OrbStatePayload),
    /// A ripple ring appeared at monitor-local logical px.
    Ripple { monitor: usize, x: f64, y: f64 },
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

pub struct OrbRuntime {
    pub config: BlinkConfig,
    pub config_path: PathBuf,
    pub ownership: OrbOwnership,
    pub machine: OrbStateMachine,
    pub store: AnnotationStore,
    /// Last known Orb position, virtual-desktop physical px (§2.5).
    pub orb_pos: (f64, f64),
    pub current_monitor: usize,
    /// Per-monitor physics (one Orb element per overlay; only the monitor
    /// carrying the Orb moves it, per §6.3 handoff).
    pub physics: PhysicsState,
    pub obstacles: Vec<Rect>,
    pub params: PhysicsParams,
    pub window_collision: bool,
    /// True while the user holds the Orb (drag wins over every tween, §3.3).
    pub dragging: bool,
    pub monitors: Vec<MonitorInfo>,
    /// Hitbox in monitor-local logical px for the shell's click-through toggle.
    pub orb_hitbox: Option<(f64, f64, f64)>,
    /// Time of the last persist, so rest-persistence throttles to disk.
    last_rest_save: Option<Instant>,
}

impl OrbRuntime {
    pub fn load(config_path: &Path) -> Self {
        let config = BlinkConfig::load_or_default(config_path);
        let params = PhysicsParams {
            friction: config.orb.friction,
            restitution: config.orb.restitution,
            rest_threshold: config.orb.rest_threshold,
            throw_threshold: config.orb.throw_threshold,
        };
        let orb_x = config.orb.x;
        let orb_y = config.orb.y;
        let window_collision = config.orb.window_collision;
        Self {
            config,
            config_path: config_path.to_path_buf(),
            ownership: OrbOwnership::new(),
            machine: OrbStateMachine::new(),
            store: AnnotationStore::new(),
            orb_pos: (orb_x, orb_y),
            current_monitor: 0,
            physics: PhysicsState::new(orb_x, orb_y),
            obstacles: Vec::new(),
            params,
            window_collision,
            dragging: false,
            monitors: Vec::new(),
            orb_hitbox: None,
            last_rest_save: None,
        }
    }

    pub fn set_monitors(&mut self, monitors: Vec<MonitorInfo>) {
        if let Some(b) = desktop_bounds(&monitors) {
            self.config.orb.clamp_to_rect(b.0, b.1, b.2, b.3);
            self.orb_pos = (self.config.orb.x, self.config.orb.y);
        }
        self.monitors = monitors;
        self.reseed_physics_from_orb_pos();
    }

    fn reseed_physics_from_orb_pos(&mut self) {
        if let Some(m) = self.monitors.get(self.current_monitor) {
            let (lx, ly) = m.to_local(self.orb_pos.0, self.orb_pos.1);
            self.physics = PhysicsState::new(lx, ly);
            self.physics.resting = true;
        }
    }

    pub fn persist(&self) {
        let mut cfg = self.config.clone();
        cfg.orb.x = self.orb_pos.0;
        cfg.orb.y = self.orb_pos.1;
        let _ = cfg.save(&self.config_path);
    }

    fn monitor_of(&self, x: f64, y: f64) -> Option<&MonitorInfo> {
        monitor_at(&self.monitors, x, y)
    }

    // -- agent tool schema (§5) --------------------------------------------

    /// `annotate` — visual-only, never blocks the critical path (§4.3).
    /// Returns `Ok(Some(duration_ms))` on success.
    pub fn cmd_annotate(
        &mut self,
        primitive: Annotation,
        task_id: Option<String>,
        user_drawn: Option<bool>,
    ) -> Result<u64, String> {
        primitive.validate().map_err(|e| e.to_string())?;
        let user_drawn = user_drawn.unwrap_or(false);
        if matches!(primitive, Annotation::Clear) {
            let cleared = if user_drawn {
                self.store.clear_user()
            } else {
                self.store.clear_all()
            };
            let _ = cleared;
            return Ok(0);
        }
        let id = self
            .store
            .apply(primitive.clone(), user_drawn, task_id)
            .map_err(|e| e.to_string())?;
        let anchor = primitive
            .anchor()
            .ok_or_else(|| "shape without anchor".to_string())?;
        let monitor = self
            .monitor_of(anchor[0], anchor[1])
            .ok_or_else(|| format!("annotation anchor {:?} is outside the desktop", anchor))?;
        // Keep coordinates virtual-desktop physical: the shell converts per
        // monitor at paint time (single source of truth, §6.4).
        let _ = monitor;
        Ok(id)
    }

    /// `orb_move` — the Orb IS the agent's cursor (§3.1). Tween 120–400 ms.
    pub fn cmd_orb_move(&mut self, x: f64, y: f64, tween_ms: Option<u32>) -> Result<u64, String> {
        let tween = tween_ms.unwrap_or(220).clamp(120, 400);
        if self.monitor_of(x, y).is_none() {
            return Err(format!("orb_move target ({x},{y}) is outside the desktop"));
        }
        let mv = self
            .ownership
            .request_agent_move(x, y, tween)
            .map_err(|e| e.to_string())?;
        let prev = self.current_monitor;
        self.orb_pos = (x, y);
        if let Some(idx) = self.monitors.iter().position(|m| m.contains(x, y)) {
            self.current_monitor = idx;
        }
        // Cross-monitor handoff: reseed physics into the new monitor's space.
        if self.current_monitor != prev {
            self.reseed_physics_from_orb_pos();
        } else {
            let m = &self.monitors[self.current_monitor];
            let (lx, ly) = m.to_local(x, y);
            self.physics = PhysicsState::new(lx, ly);
            self.physics.resting = true;
        }
        Ok(mv.generation)
    }

    /// `orb_state` — six-state machine (§3.2).
    pub fn cmd_orb_state(&mut self, state: OrbState, reason: Option<String>) -> Result<OrbStateChanged, String> {
        self.machine
            .transition(state, reason.unwrap_or_else(|| "agent".into()))
            .map_err(|e| e.to_string())
    }

    /// `orb_click` — visual ripple only; the real click is the UIA layer's (§3.1).
    pub fn cmd_orb_click(&mut self, x: f64, y: f64) -> Result<(usize, f64, f64), String> {
        let monitor = self
            .monitor_of(x, y)
            .ok_or_else(|| format!("click ({x},{y}) is outside the desktop"))?;
        let idx = monitor.index;
        let (lx, ly) = monitor.to_local(x, y);
        Ok((idx, lx, ly))
    }

    /// `orb_park` — tween back to the configured home (§2.6).
    pub fn cmd_orb_park(&mut self) -> Result<u64, String> {
        let (x, y) = (self.config.orb.x, self.config.orb.y);
        self.cmd_orb_move(x, y, Some(250))
    }

    /// Reset position to spec default, clamped onto the desktop (§2.6).
    pub fn cmd_orb_reset_position(&mut self) -> Result<(f64, f64), String> {
        let defaults = OrbConfig::default();
        self.orb_pos = (defaults.x, defaults.y);
        if let Some(b) = desktop_bounds(&self.monitors) {
            let (min_x, min_y, max_x, max_y) =
                (b.0, b.1, b.2 - defaults.size_px, b.3 - defaults.size_px);
            self.orb_pos.0 = self.orb_pos.0.clamp(min_x, max_x);
            self.orb_pos.1 = self.orb_pos.1.clamp(min_y, max_y);
        }
        let monitor = self
            .monitor_of(self.orb_pos.0, self.orb_pos.1)
            .ok_or_else(|| "desktop has no monitors".to_string())?;
        let index = monitor.index;
        self.current_monitor = index;
        self.reseed_physics_from_orb_pos();
        self.persist();
        Ok(self.monitors[index].to_local(self.orb_pos.0, self.orb_pos.1))
    }

    /// Task complete: task-scoped annotations die automatically (§4.5).
    pub fn cmd_task_complete(&mut self, task_id: &str) -> usize {
        self.store.clear_task(task_id)
    }

    pub fn cmd_annotations_clear(&mut self, task_id: Option<&str>, user_only: bool) -> usize {
        match task_id {
            Some(id) => self.store.clear_task(id),
            None => {
                if user_only {
                    self.store.clear_user()
                } else {
                    self.store.clear_all()
                }
            }
        }
    }

    /// Settings surface (Phase 4c): live feel knobs, persisted, validated.
    pub fn cmd_apply_feel(&mut self, over: OrbFeelOverride) -> Result<OrbConfig, String> {
        over.apply_to(&mut self.config.orb);
        self.config
            .orb
            .validate()
            .map_err(|e| e.to_string())?;
        self.window_collision = self.config.orb.window_collision;
        self.persist();
        Ok(self.config.orb.clone())
    }

    pub fn cmd_set_window_collision(&mut self, enabled: bool) -> OrbConfig {
        self.config.orb.window_collision = enabled;
        self.window_collision = enabled;
        self.persist();
        self.config.orb.clone()
    }

    pub fn get_config(&self) -> BlinkConfig {
        self.config.clone()
    }

    // -- user lane -----------------------------------------------------------

    /// The user grabbed the Orb → the agent yields immediately (§3.3).
    pub fn user_grabbed(&mut self) -> blink_orb::owner::YieldNotice {
        self.dragging = true;
        self.ownership.begin_user_drag()
    }

    pub fn user_released(&mut self) {
        self.dragging = false;
        self.ownership.end_user_drag();
    }

    /// Orb reports a drag position: monitor-local logical in, virtual stored.
    pub fn orb_moved_to(&mut self, monitor: usize, x: f64, y: f64, resting: bool) {
        if let Some(m) = self.monitors.get(monitor) {
            self.orb_pos = m.to_virtual(x, y);
            self.current_monitor = monitor;
            self.config.orb.x = self.orb_pos.0;
            self.config.orb.y = self.orb_pos.1;
            if resting {
                // Persist on rest, throttled so throws do not hammer the disk.
                let now = Instant::now();
                if self
                    .last_rest_save
                    .map(|t| now.duration_since(t).as_millis() > 500)
                    .unwrap_or(true)
                {
                    self.persist();
                    self.last_rest_save = Some(now);
                }
            }
        }
    }

    pub fn update_hitbox(&mut self, _monitor: usize, x: f64, y: f64, size_px: f64) {
        self.orb_hitbox = Some((x, y, size_px));
    }

    // -- per-frame -----------------------------------------------------------

    /// Advance fade clocks + state-machine timers by `dt_ms` (§3.2, §4.1).
    pub fn tick(&mut self, dt_ms: f64) {
        self.store.tick(dt_ms);
        self.machine.tick(dt_ms);
        // Physics: runs whenever the Orb element is in motion — user grabs,
        // user throws, and post-release decay all live here (§2.3, §3.3).
        // Agent tweens reseed a resting physics state so they never fight it.
        if !self.physics.resting {
            if let Some(m) = self.monitors.get(self.current_monitor) {
                let outcome = self.physics.step(
                    &self.params,
                    &m.logical_bounds(),
                    &self.obstacles,
                    self.config.orb.size_px / 2.0,
                    dt_ms / 1000.0,
                );
                self.orb_pos = m.to_virtual(self.physics.x, self.physics.y);
                self.config.orb.x = self.orb_pos.0;
                self.config.orb.y = self.orb_pos.1;
                if outcome.came_to_rest {
                    self.persist();
                }
            }
        }
    }
}

/// Shared handle the IPC server + hotkey hook + event loop all hold.
pub type Shared = std::sync::Arc<Mutex<OrbRuntime>>;
