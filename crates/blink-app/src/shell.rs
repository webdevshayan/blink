//! The Blink desktop shell — one real eframe/egui window.
//!
//! Layout: a central **Orb stage** (drag the Orb, throw it, watch it bounce;
//! agent annotations and ripples render on top) and a right **settings rail**
//! (live feel sliders, draw mode, always-on-top, park/reset/clears).
//!
//! The agent drives everything through the loopback JSON server
//! ([`crate::ipc`]) — same tool schema as before. No webview, no console, no
//! invisible windows: what you see is the app.

use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui;
use egui::{Color32, Pos2, Rect, Rounding, Sense, Shape, Stroke, Vec2};

use blink_orb::config::OrbFeelOverride;
use blink_orb::state::OrbState;
use blink_overlay::orb_physics::{PhysicsState, VelocitySampler};

use crate::ipc;
use crate::runtime::{Event, MonitorInfo, OrbRuntime, Shared};

pub fn run() -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Blink — Orb")
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([780.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "blink",
        options,
        Box::new(|_cc| Ok(Box::new(BlinkApp::new()) as Box<dyn eframe::App>)),
    )
    .map_err(|e| e.to_string())
}

struct DragState {
    offset: Vec2,
    sampler: VelocitySampler,
    last_sample: Instant,
}

struct Ripple {
    pos: Pos2,
    age_ms: f32,
}

struct BlinkApp {
    shared: Shared,
    paint_rx: Receiver<Event>,
    /// Per-session control-server token (repo issue #5): generated once at
    /// app start and held here, in process memory, by the UI layer. Never
    /// written to disk, never placed in an env var, never logged; the only
    /// string form leaves the process via the explicit copy button above.
    session_token: Option<Arc<ipc::SessionToken>>,
    ripples: Vec<Ripple>,
    stroke: Option<Vec<Pos2>>,
    drag: Option<DragState>,
    draw_mode: bool,
    always_on_top: bool,
    state: OrbState,
    last_frame: Instant,
    last_stage: Option<Vec2>,
}

impl BlinkApp {
    fn new() -> Self {
        let shared: Shared = Arc::new(Mutex::new(OrbRuntime::load(&config_file())));
        let (paint_tx, paint_rx) = channel();
        // Gate 1 + gate 2 (repo issue #5): one token per session, loopback
        // bind enforced inside ipc::serve (fail closed + logged on refusal).
        let token = Arc::new(ipc::SessionToken::generate());
        {
            let shared = Arc::clone(&shared);
            let token = Arc::clone(&token);
            std::thread::spawn(move || {
                if let Err(e) = ipc::serve(
                    shared,
                    paint_tx,
                    ipc::DEFAULT_BIND,
                    ipc::DEFAULT_PORT,
                    token,
                ) {
                    crate::log_error(&format!("control server failed: {e}"));
                }
            });
        }
        Self {
            shared,
            paint_rx,
            session_token: Some(token),
            ripples: Vec::new(),
            stroke: None,
            drag: None,
            draw_mode: false,
            always_on_top: false,
            state: OrbState::Idle,
            last_frame: Instant::now(),
            last_stage: None,
        }
    }

    fn stage_monitor(&self) -> MonitorInfo {
        // The stage is the runtime's one monitor: local logical px, scale 1.
        MonitorInfo {
            index: 0,
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            scale: 1.0,
        }
    }
}

fn config_file() -> std::path::PathBuf {
    let dir = std::env::var("APPDATA")
        .map(|d| std::path::PathBuf::from(d).join("blink"))
        .unwrap_or_else(|_| std::env::temp_dir().join("blink"));
    let _ = std::fs::create_dir_all(&dir);
    dir.join("config.toml")
}

fn state_color(state: OrbState) -> Color32 {
    match state {
        OrbState::Idle => Color32::from_rgb(0x25, 0x63, 0xEB),
        OrbState::Acting => Color32::from_rgb(0xF5, 0x9E, 0x0B),
        OrbState::Listening => Color32::from_rgb(0x8B, 0x5C, 0xF6),
        OrbState::Thinking => Color32::from_rgb(0x14, 0xB8, 0xA6),
        _ => Color32::from_rgb(0x25, 0x63, 0xEB),
    }
}

impl eframe::App for BlinkApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let dt_ms = (now - self.last_frame).as_secs_f64() * 1000.0;
        self.last_frame = now;

        // ---- drain IPC paint events -------------------------------------
        while let Ok(ev) = self.paint_rx.try_recv() {
            match ev {
                Event::Ripple { x, y, .. } => {
                    self.ripples.push(Ripple {
                        pos: Pos2::new(x as f32, y as f32),
                        age_ms: 0.0,
                    });
                }
                Event::OrbState(p) => self.state = p.state,
            }
        }

        // ---- settings rail ----------------------------------------------
        egui::SidePanel::right("settings").show(ctx, |ui| self.settings_rail(ui, ctx));

        // ---- stage -------------------------------------------------------
        let now = Instant::now();
        egui::CentralPanel::default().show(ctx, |ui| self.stage_ui(ui, ctx, dt_ms, now));

        // ---- animation clock ---------------------------------------------
        for r in &mut self.ripples {
            r.age_ms += dt_ms as f32;
        }
        self.ripples.retain(|r| r.age_ms < 600.0);
        self.shared.lock().unwrap().store.tick(dt_ms);
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
}

impl BlinkApp {
    fn stage_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, dt_ms: f64, now: Instant) {
        let stage = ui.max_rect();
        let stage_sz = Vec2::new(stage.width(), stage.height());

        // Keep the runtime's monitor synced with the real stage size; this
        // also clamps a stale orb position back on-stage after a resize.
        if self.last_stage != Some(stage_sz) {
            self.last_stage = Some(stage_sz);
            let mut rt = self.shared.lock().unwrap();
            rt.set_monitors(vec![MonitorInfo {
                index: 0,
                x: 0.0,
                y: 0.0,
                w: stage_sz.x as f64,
                h: stage_sz.y as f64,
                scale: 1.0,
            }]);
        }

        let mut rt = self.shared.lock().unwrap();
        rt.tick(dt_ms);

        let painter = ui.painter().with_clip_rect(stage);
        let drawing_lane = self.draw_mode || ctx.input(|i| i.modifiers.alt);

        // ---- annotations (agent + persisted user marks) ------------------
        for inst in rt.store.items() {
            let alpha = inst.alpha();
            if alpha <= 0.01 {
                continue;
            }
            let c = primitive_color(&inst.primitive);
            let color =
                Color32::from_rgba_unmultiplied(c[0], c[1], c[2], ((alpha * 255.0) as u8).min(255));
            let sw = inst.primitive.resolve_stroke_width().max(2.0) as f32;
            paint_primitive(&painter, &inst.primitive, color, sw);
        }

        // ---- live user stroke ---------------------------------------------
        if let Some(pts) = &self.stroke {
            if pts.len() >= 2 {
                for w in pts.windows(2) {
                    painter.line_segment(
                        [w[0], w[1]],
                        Stroke::new(4.0, Color32::from_rgb(0xFA, 0xCC, 0x15)),
                    );
                }
            } else if let Some(p) = pts.first() {
                painter.circle_filled(*p, 2.5, Color32::from_rgb(0xFA, 0xCC, 0x15));
            }
        }

        // ---- ripples -------------------------------------------------------
        for r in &self.ripples {
            let t = (r.age_ms / 600.0).min(1.0);
            let a = ((1.0 - t) * 200.0) as u8;
            painter.circle_stroke(
                r.pos,
                12.0 + 34.0 * t,
                Stroke::new(3.0, Color32::from_rgba_unmultiplied(255, 255, 255, a)),
            );
        }

        // ---- the Orb --------------------------------------------------------
        let (ox, oy, orb_size) = (rt.orb_pos.0, rt.orb_pos.1, rt.config.orb.size_px);
        let orb_center = Pos2::new(ox as f32, oy as f32);
        let radius = (orb_size / 2.0) as f32;
        let base = state_color(self.state);
        painter.circle_filled(orb_center, radius + 5.0, base.gamma_multiply(0.22));
        painter.circle_filled(orb_center, radius, base);
        painter.circle_stroke(
            orb_center,
            radius * 0.55,
            Stroke::new(3.0, Color32::from_rgba_unmultiplied(255, 255, 255, 235)),
        );

        // ---- interaction ----------------------------------------------------
        let stage_resp = ui.interact(stage, egui::Id::new("stage"), Sense::click_and_drag());
        let pointer = stage_resp.interact_pointer_pos();

        // Draw lane: hold Alt or toggle Draw mode → pointer paints freehand.
        if drawing_lane {
            if let Some(p) = pointer {
                if stage.contains(p) {
                    if stage_resp.dragged() {
                        let pts = self.stroke.get_or_insert_with(Vec::new);
                        if pts.last().map(|l| l.distance(p) > 2.0).unwrap_or(true) {
                            pts.push(p);
                        }
                    }
                    if stage_resp.drag_stopped() {
                        if let Some(pts) = self.stroke.take() {
                            if pts.len() >= 2 {
                                let points: Vec<[f64; 2]> =
                                    pts.iter().map(|p| [p.x as f64, p.y as f64]).collect();
                                let primitive = blink_annotate::Annotation::Freehand {
                                    points,
                                    color: Some(blink_annotate::Color::rgb(0xFA, 0xCC, 0x15)),
                                    stroke_width: Some(4.0),
                                    duration_ms: None,
                                };
                                let _ = rt.cmd_annotate(primitive, None, Some(true));
                            }
                        }
                    }
                }
            }
        } else {
            // Orb lane: grab, drag with velocity sampling, release = throw.
            let orb_resp = ui.interact(
                Rect::from_center_size(orb_center, Vec2::splat((orb_size + 16.0) as f32)),
                egui::Id::new("orb"),
                Sense::click_and_drag(),
            );
            if orb_resp.drag_started() {
                let _ = rt.user_grabbed(); // agent yields (§3.3)
                let offset = pointer.map(|p| p - orb_center).unwrap_or(Vec2::ZERO);
                rt.physics = PhysicsState::new(ox, oy);
                self.drag = Some(DragState {
                    offset,
                    sampler: VelocitySampler::new(80.0),
                    last_sample: Instant::now(),
                });
            }
            if orb_resp.dragged() {
                if let (Some(d), Some(p)) = (self.drag.as_mut(), pointer) {
                    let x = (p.x - d.offset.x) as f64;
                    let y = (p.y - d.offset.y) as f64;
                    let dt = (now - d.last_sample).as_secs_f64() * 1000.0;
                    d.last_sample = now;
                    d.sampler.push(dt, x, y);
                    rt.physics.x = x;
                    rt.physics.y = y;
                    rt.physics.resting = false;
                    rt.physics.vx = 0.0;
                    rt.physics.vy = 0.0;
                    rt.orb_moved_to(0, x, y, false);
                }
            }
            if orb_resp.drag_stopped() {
                if let Some(d) = self.drag.take() {
                    let (vx, vy) = d.sampler.velocity();
                    rt.physics.vx = vx;
                    rt.physics.vy = vy;
                    rt.physics.resting =
                        !PhysicsState::is_throw(vx, vy, rt.config.orb.throw_threshold);
                    rt.user_released();
                    if rt.physics.resting {
                        rt.persist();
                    }
                }
            }
            // Plain click on the orb → ripple + idle state flourish (§3.1).
            if orb_resp.clicked() {
                self.ripples.push(Ripple {
                    pos: orb_center,
                    age_ms: 0.0,
                });
            }
        }
    }

    fn settings_rail(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Blink");
        ui.add_space(6.0);
        let mut rt = self.shared.lock().unwrap();
        let cfg = rt.get_config();

        ui.horizontal(|ui| {
            let dot = state_color(self.state);
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
            ui.painter().circle_filled(rect.center(), 6.0, dot);
            ui.label(format!("{:?}", self.state));
        });
        ui.add_space(8.0);

        let mut feel = OrbFeelOverride::default();
        let mut size = cfg.orb.size_px;
        if ui
            .add(egui::Slider::new(&mut size, 28.0..=96.0).text("Orb size"))
            .changed()
        {
            feel.size_px = Some(size);
        }
        let mut friction = cfg.orb.friction;
        if ui
            .add(
                egui::Slider::new(&mut friction, 0.80..=0.999)
                    .step_by(0.001)
                    .text("Friction"),
            )
            .changed()
        {
            feel.friction = Some(friction);
        }
        let mut restitution = cfg.orb.restitution;
        if ui
            .add(
                egui::Slider::new(&mut restitution, 0.10..=0.95)
                    .step_by(0.01)
                    .text("Bounciness"),
            )
            .changed()
        {
            feel.restitution = Some(restitution);
        }
        let mut fade_s = (cfg.orb.annotation_duration_ms / 1000) as i64;
        if ui
            .add(egui::Slider::new(&mut fade_s, 1..=20).text("Annotation fade (s)"))
            .changed()
        {
            feel.annotation_duration_ms = Some((fade_s * 1000) as u64);
        }
        if !feel.is_empty() {
            let _ = rt.cmd_apply_feel(feel);
        }

        ui.add_space(8.0);
        ui.checkbox(&mut self.draw_mode, "Draw mode (or hold Alt)");
        if ui
            .checkbox(&mut self.always_on_top, "Always on top")
            .changed()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if self.always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            }));
        }

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Park orb").clicked() {
                let _ = rt.cmd_orb_park();
            }
            if ui.button("Reset position").clicked() {
                let _ = rt.cmd_orb_reset_position();
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Clear annotations").clicked() {
                rt.cmd_annotations_clear(None, false);
            }
            if ui.button("Clear my marks").clicked() {
                rt.cmd_annotations_clear(None, true);
            }
        });

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        ui.small("Agents drive the Orb over 127.0.0.1:7777");
        ui.small("token-protected (repo issue #5): every request");
        ui.small("needs Authorization: Bearer <session token>");
        if let Some(token) = &self.session_token {
            if ui.button("Copy session token").clicked() {
                ctx.copy_text(token.expose());
            }
            ui.small("copy on click only - never written to disk, never logged");
        }
        ui.small("orb_move · orb_state · orb_click · annotate");
        ui.small("task_complete · apply_feel · get_config");
        ui.small("see docs/ for the tool schema");
    }
}

/// Per-primitive ink: the agent's explicit color wins, else the role default.
fn primitive_color(p: &blink_annotate::Annotation) -> [u8; 3] {
    use blink_annotate::Annotation;
    match p {
        Annotation::Circle { color, .. }
        | Annotation::Rect { color, .. }
        | Annotation::Arrow { color, .. }
        | Annotation::Line { color, .. }
        | Annotation::Highlight { color, .. }
        | Annotation::Text { color, .. }
        | Annotation::Freehand { color, .. } => {
            color.unwrap_or_else(|| p.default_color()).channels()
        }
        _ => p.default_color().channels(),
    }
}

fn paint_primitive(
    painter: &egui::Painter,
    p: &blink_annotate::Annotation,
    color: Color32,
    sw: f32,
) {
    use blink_annotate::Annotation;
    match p {
        Annotation::Circle { x, y, r, .. } => {
            painter.circle_stroke(
                Pos2::new(*x as f32, *y as f32),
                *r as f32,
                Stroke::new(sw, color),
            );
        }
        Annotation::Rect {
            x, y, w, h, fill, ..
        } => {
            let rect = Rect::from_min_size(
                Pos2::new(*x as f32, *y as f32),
                Vec2::new(*w as f32, *h as f32),
            );
            if fill.unwrap_or(false) {
                painter.rect_filled(rect, Rounding::same(2.0), color.gamma_multiply(0.35));
            }
            painter.rect_stroke(rect, Rounding::same(2.0), Stroke::new(sw, color));
        }
        Annotation::Highlight { x, y, w, h, .. } => {
            let rect = Rect::from_min_size(
                Pos2::new(*x as f32, *y as f32),
                Vec2::new(*w as f32, *h as f32),
            );
            painter.rect_filled(rect, Rounding::same(2.0), color.gamma_multiply(0.4));
            painter.rect_stroke(rect, Rounding::same(2.0), Stroke::new(sw, color));
        }
        Annotation::Arrow { from, to, .. } | Annotation::Line { from, to, .. } => {
            let a = Pos2::new(from[0] as f32, from[1] as f32);
            let b = Pos2::new(to[0] as f32, to[1] as f32);
            painter.line_segment([a, b], Stroke::new(sw, color));
            if matches!(p, Annotation::Arrow { .. }) {
                let ang = (b.y - a.y).atan2(b.x - a.x);
                for off in [-2.4f32, 2.4] {
                    let tip = ang + off * 0.5;
                    painter.line_segment(
                        [b, b - Vec2::new(tip.cos() * 14.0, tip.sin() * 14.0)],
                        Stroke::new(sw, color),
                    );
                }
            }
        }
        Annotation::Freehand { points, .. } => {
            for w in points.windows(2) {
                painter.line_segment(
                    [
                        Pos2::new(w[0][0] as f32, w[0][1] as f32),
                        Pos2::new(w[1][0] as f32, w[1][1] as f32),
                    ],
                    Stroke::new(sw, color),
                );
            }
        }
        Annotation::Laser { x, y } => {
            painter.circle_filled(Pos2::new(*x as f32, *y as f32), 6.0, color);
        }
        Annotation::Text {
            x, y, text, size, ..
        } => {
            painter.text(
                Pos2::new(*x as f32, *y as f32),
                egui::Align2::LEFT_TOP,
                text,
                egui::FontId::proportional(size.unwrap_or(blink_annotate::DEFAULT_TEXT_SIZE) as f32),
                color,
            );
        }
        _ => {}
    }
}
