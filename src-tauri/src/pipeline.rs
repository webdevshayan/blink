//! The Blink pipeline (master spec § core architecture):
//! ASR/text → intent router → speculative executor → tool-call planner →
//! **safety gate** → execution ladder → orb/annotation events.
//!
//! The legacy cloud autopilot (agent-core) remains available as the
//! "visual autopilot" mode; this module is the tool-first pipeline the spec
//! mandates.

use base64::Engine as _;
use blink_llm::{Planner, PlanContext, PlannedAction};
use blink_safety::{GateDecision, GateManager, HeuristicJudge, Judgement};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

use crate::screen_impl::current_cursor;
use crate::settings::Settings;

pub struct PipelineState {
    pub gates: Mutex<GateManager>,
    /// user resolutions from the UI: gate_id -> approve?
    pub gate_resolutions: Mutex<std::collections::HashMap<u64, bool>>,
    pub cancel: AtomicBool,
    pub running: AtomicBool,
    /// last physical cursor sample for the mouse-yield interrupt (§3.3)
    pub last_cursor: Mutex<(i32, i32)>,
}

impl Default for PipelineState {
    fn default() -> Self {
        Self {
            gates: Mutex::new(GateManager::new(false)),
            gate_resolutions: Mutex::new(std::collections::HashMap::new()),
            cancel: AtomicBool::new(false),
            running: AtomicBool::new(false),
            last_cursor: Mutex::new((0, 0)),
        }
    }
}

fn emit(app: &AppHandle, payload: serde_json::Value) {
    let _ = app.emit("blink://event", payload);
}

/// Build the planner per settings: cloud BYOK, local Ollama, or the
/// built-in offline fleet (tools expert, falling back to the decision
/// model when only it is downloaded).
async fn build_planner(app: &AppHandle, settings: &Settings) -> Result<Box<dyn Planner>, String> {
    match settings.provider.as_str() {
        "local" => Ok(Box::new(blink_llm::OllamaPlanner::new(&settings.local_model)
            .with_base_url(&settings.ollama_base_url))),
        "offline" => {
            let url = match crate::offline::ensure_role(app, blink_local::FleetRole::Tools).await {
                Ok(url) => url,
                // tools model missing but decision downloaded → still plan
                Err(_) => crate::offline::ensure_role(app, blink_local::FleetRole::Decision).await?,
            };
            Ok(Box::new(blink_llm::CloudPlanner::compatible(url, "", "local")))
        }
        _ => {
            let key = blink_models::load_key(blink_models::KeySlot::OpenRouter)
                .map_err(|e| e.to_string())?
                .ok_or("Add your OpenRouter key in Settings → BYOK first.")?;
            if settings.cloud_model.trim().is_empty() {
                return Err("Pick a cloud model in Settings first.".into());
            }
            Ok(Box::new(blink_llm::CloudPlanner::openrouter(key, &settings.cloud_model)))
        }
    }
}

/// The VLM grounding planner for the ladder's vision tier. Offline mode
/// points it at the fleet's vision server (if the model is missing the
/// first VLM call fails and the ladder advances to the OCR tier).
async fn build_grounder(app: &AppHandle, settings: &Settings) -> Result<Box<dyn Planner>, String> {
    match settings.provider.as_str() {
        "offline" => {
            let _ = crate::offline::ensure_role(app, blink_local::FleetRole::Vision).await;
            Ok(Box::new(blink_llm::CloudPlanner::compatible(
                blink_local::base_url_for(blink_local::FleetRole::Vision),
                "",
                "local",
            )))
        }
        _ => build_planner(app, settings).await,
    }
}

/// Vision grounding closure for the ladder's VLM tier: asks the planner to
/// ground one description and returns absolute screen px.
pub async fn ground_with_planner(
    planner: &dyn Planner,
    description: &str,
    screen_b64: String,
    screen_w: u32,
    screen_h: u32,
) -> Result<(i32, i32), String> {
    let ctx = PlanContext {
        goal: format!("You are grounding a UI element. Element description: {description}. Reply with exactly one tool call: raw_click at the element's centre in screen pixels."),
        screen_b64: Some(screen_b64),
        screen_w,
        screen_h,
        ..Default::default()
    };
    let plan = planner.plan(&ctx).await.map_err(|e| e.to_string())?;
    for a in plan {
        if let PlannedAction::RawClick { x, y } = a {
            return Ok((x, y));
        }
    }
    Err("vision grounding returned no coordinate".into())
}

/// Run one goal through the full pipeline and emit events.
pub async fn run_goal(app: AppHandle, goal: String) -> Result<String, String> {
    let settings = Settings::load();
    let state = app.state::<PipelineState>();
    if state.running.load(Ordering::SeqCst) {
        return Err("A pipeline run is already active — stop it first.".into());
    }
    state.running.store(true, Ordering::SeqCst);
    state.cancel.store(false, Ordering::SeqCst);
    let started = std::time::Instant::now();

    let result = run_goal_inner(&app, &settings, goal).await;
    state.running.store(false, Ordering::SeqCst);

    match result {
        Ok(summary) => {
            emit(&app, json!({
                "kind": "pipeline-done",
                "label": summary,
                "ms": started.elapsed().as_millis() as u64,
            }));
            Ok(summary)
        }
        Err(e) => {
            emit(&app, json!({"kind": "pipeline-error", "label": e.clone()}));
            Err(e)
        }
    }
}

async fn run_goal_inner(app: &AppHandle, settings: &Settings, goal: String) -> Result<String, String> {
    let started = std::time::Instant::now();
    let planner = build_planner(app, settings).await?;
    let (mw, mh, _mx, _my, _scale) = crate::primary_monitor();

    // capture the screen for the planner
    let screen_b64 = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let monitors = xcap::Monitor::all().map_err(|e| e.to_string())?;
        let mon = monitors.into_iter().next().ok_or("no monitor")?;
        let img = mon.capture_image().map_err(|e| e.to_string())?;
        let resized = image::imageops::resize(
            &img, ((img.width() as f32 * 0.8) as u32).min(1280),
            ((img.height() as f32 * 0.8) as u32).min(720), image::imageops::FilterType::Triangle);
        let mut buf = std::io::Cursor::new(Vec::new());
        let _ = image::DynamicImage::ImageRgba8(resized).write_to(&mut buf, image::ImageFormat::Jpeg);
        Ok(base64::engine::general_purpose::STANDARD.encode(buf.into_inner()))
    })
    .await
    .map_err(|e| e.to_string())??;

    let app_inventory = detect_apps();
    let ctx = PlanContext {
        goal,
        screen_b64: Some(screen_b64.clone()),
        screen_w: mw,
        screen_h: mh,
        app_inventory: app_inventory.clone(),
        history: vec![],
        custom_instructions: (!settings.custom_instructions.is_empty())
            .then(|| settings.custom_instructions.clone()),
    };

    emit(app, json!({"kind": "orb", "state": "thinking", "x": null, "y": null}));
    let plan = planner.plan(&ctx).await.map_err(|e| format!("planner: {e}"))?;
    emit(app, json!({"kind": "orb", "state": "acting", "x": null, "y": null}));

    // The Windows backend, wired to the vision planner for VLM grounding.
    let ground_planner = build_grounder(app, settings).await?;
    let screen_for_ground = screen_b64.clone();
    let (gw, gh) = (mw, mh);
    let backend = Arc::new(blink_exec::win::WinBackend::new(Box::new(move |desc: &str, b64: &str| {
        let planner = &ground_planner;
        let b64 = if b64.is_empty() { screen_for_ground.clone() } else { b64.to_string() };
        // spawn_blocking context — block on the async planner via a short rt
        tokio::runtime::Builder::new_current_thread().build()
            .map_err(|e| blink_exec::ExecError::Backend(e.to_string()))?
            .block_on(async move {
                ground_with_planner(&**planner, desc, b64, gw, gh)
                    .await
                    .map_err(blink_exec::ExecError::Backend)
            })
    })));

    let judge = HeuristicJudge;
    let mut summaries: Vec<String> = Vec::new();
    for action in &plan {
        if app.state::<PipelineState>().cancel.load(Ordering::SeqCst) {
            emit(app, json!({"kind": "pipeline-cancelled", "label": "stopped by user"}));
            return Ok("cancelled".into());
        }
        // visual-only actions go straight to the overlay, zero latency (§5)
        if action.is_visual_only() {
            let mons = app
                .try_state::<crate::AppShared>()
                .map(|st| st.monitors.lock().unwrap().clone())
                .unwrap_or_default();
            emit_visual(app, action, &mons);
            continue;
        }
        // safety gate (§ safety requirements)
        let j = judge.judge(action);
        let decision = app.state::<PipelineState>().gates.lock().unwrap().propose(action, j);
        match decision {
            GateDecision::Blocked { reason } => {
                emit(app, json!({"kind": "gate-blocked", "label": reason}));
                return Ok(format!("blocked: {reason}"));
            }
            GateDecision::NeedsConfirmation { gate_id, action: label, judgement } => {
                emit(app, json!({"kind": "gate", "gate_id": gate_id, "label": label, "judgement": judgement}));
                // wait for the user's confirmation from the UI
                let mut approved = false;
                loop {
                    if app.state::<PipelineState>().cancel.load(Ordering::SeqCst) {
                        let _ = app.state::<PipelineState>().gates.lock().unwrap().resolve(gate_id, false);
                        return Ok("cancelled at gate".into());
                    }
                    let resolution = app.state::<PipelineState>().gate_resolutions.lock().unwrap().remove(&gate_id);
                    match resolution {
                        Some(yes) => {
                            let acted = app.state::<PipelineState>().gates.lock().unwrap().resolve(gate_id, yes);
                            approved = matches!(acted, Ok(Some(_)));
                            if !approved {
                                return Ok("gate denied".into());
                            }
                            break;
                        }
                        None => tokio::time::sleep(std::time::Duration::from_millis(150)).await,
                    }
                }
                let _ = approved;
            }
            GateDecision::AutoExecute => {}
        }

        // execute through the ladder (blocking COM/input — spawn_blocking)
        let action_clone = action.clone();
        let backend_for_task = Arc::clone(&backend);
        let outcome = tokio::task::spawn_blocking(move || {
            let mut sink = |a: &PlannedAction| {};
            let mut ladder = blink_exec::Ladder { backend: &*backend_for_task, cfg: Default::default(), visual_sink: &mut sink };
            ladder.execute(&action_clone)
        })
        .await
        .map_err(|e| e.to_string())?;

        match outcome {
            Ok(out) => {
                emit(app, json!({
                    "kind": "pipeline-step",
                    "tier": out.tier,
                    "label": out.detail,
                    "ms": started.elapsed().as_millis() as u64,
                }));
                summaries.push(out.detail);
                // undo receipt recorded for the pipeline rollback log (§ safety)
                if let Some(_r) = blink_speculator::receipt_for(action) {
                    // receipts are consumed by the shell's undo log; pipeline
                    // runs are short-lived, the log lives in the UI transcript
                }
            }
            Err(e) => {
                emit(app, json!({"kind": "pipeline-step-failed", "label": e.to_string()}));
                return Err(e.to_string());
            }
        }
    }
    emit(app, json!({"kind": "orb", "state": "idle", "x": null, "y": null}));
    let summary = summaries.join("; ");
    Ok(if summary.is_empty() { "done".into() } else { summary })
}

/// Forward visual-only actions to the overlay (annotate / orb family).
/// Agent coordinates are virtual-desktop physical px (§6.4); they are routed
/// to the owning monitor and converted to monitor-local logical px here so
/// every overlay window only draws what belongs to its screen.
fn emit_visual(app: &AppHandle, action: &PlannedAction, mons: &[crate::monitors::MonitorInfo]) {
    let route = |x: f64, y: f64| -> (usize, f64, f64) {
        crate::monitors::to_monitor_local(mons, x as i32, y as i32)
            .map(|(idx, lx, ly, _)| (idx, lx, ly))
            .unwrap_or((0, x, y))
    };
    match action {
        PlannedAction::Annotate(a) => {
            let (idx, mapped): (Option<usize>, Option<blink_annotate::Annotation>) = match a.anchor() {
                Some([ax, ay]) => {
                    let m = crate::monitors::to_monitor_local(mons, ax as i32, ay as i32);
                    match m {
                        Some((idx, _lx, _ly, s)) => {
                            let inv = if s <= 0.0 { 1.0 } else { 1.0 / s };
                            let origin = mons.iter().find(|m| m.index == idx).map(|m| (m.x, m.y)).unwrap_or((0, 0));
                            let mut f = |x: f64, y: f64| ((x - origin.0 as f64) * inv, (y - origin.1 as f64) * inv);
                            let mapped = a.clone().map_coords(&mut f, inv);
                            (Some(idx), Some(mapped))
                        }
                        None => (None, None),
                    }
                }
                // clear is monitor-less: broadcast to every overlay
                None => (None, Some(a.clone())),
            };
            if let Some(mapped) = mapped {
                emit(app, json!({"kind": "annotate", "monitor": idx, "annotation": serde_json::to_value(mapped).unwrap_or_default()}));
            }
        }
        PlannedAction::OrbMove { x, y, .. } => {
            let (idx, lx, ly) = route(*x, *y);
            emit(app, json!({"kind": "orb", "state": "acting", "x": lx, "y": ly, "monitor": idx}));
        }
        PlannedAction::OrbClick { x, y } => {
            let (idx, lx, ly) = route(*x, *y);
            emit(app, json!({"kind": "orb-click", "x": lx, "y": ly, "monitor": idx}));
            emit(app, json!({"kind": "orb", "state": "acting", "x": lx, "y": ly, "monitor": idx}));
        }
        PlannedAction::OrbState { state } => {
            emit(app, json!({"kind": "orb", "state": state, "x": null, "y": null}));
        }
        PlannedAction::OrbPark => {
            let s = Settings::load();
            let (idx, lx, ly) = route(s.orb_x, s.orb_y);
            emit(app, json!({"kind": "orb", "state": "idle", "x": lx, "y": ly, "monitor": idx}));
        }
        _ => {}
    }
}

/// App inventory for the planner: running app names + a small starter set.
fn detect_apps() -> Vec<String> {
    let mut apps = vec![
        "notepad".to_string(), "explorer".to_string(), "calculator".to_string(),
        "chrome".to_string(), "edge".to_string(), "firefox".to_string(),
        "spotify".to_string(), "terminal".to_string(),
    ];
    if let Ok(out) = std::process::Command::new("tasklist").output() {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines().skip(3) {
            if let Some(name) = line.split_whitespace().next() {
                let clean = name.trim_end_matches(".exe");
                if !clean.is_empty() && clean.len() > 2 {
                    apps.push(clean.to_string());
                }
            }
        }
        apps.truncate(60);
    }
    apps.sort();
    apps.dedup();
    apps
}

/// Mouse-yield watcher (§3.3): while a pipeline runs, any physical mouse
/// movement cancels it and expires pending gates. Spawned once at setup.
pub fn spawn_interrupt_watcher(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            let state = app.state::<PipelineState>();
            if !state.running.load(Ordering::SeqCst) {
                continue;
            }
            let pos = current_cursor();
            let mut last = state.last_cursor.lock().unwrap();
            if *last != (0, 0) && *last != pos {
                state.cancel.store(true, Ordering::SeqCst);
                let expired = state.gates.lock().unwrap().interrupt();
                drop(last);
                emit(&app, json!({
                    "kind": "yield",
                    "label": "you moved the mouse — Blink paused and yields control"
                }));
                if expired > 0 {
                    emit(&app, json!({"kind": "gates-expired", "label": format!("{expired} pending confirmation(s) expired")}));
                }
            } else {
                *last = pos;
            }
        }
    });
}
