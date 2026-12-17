mod boot;
mod monitors;
mod offline;
mod pipeline;
mod screen_impl;
mod settings;
mod voice;

use agent_core::agent::{run_with_openrouter, AgentConfig, RunHandle, RunHooks, StepEvent};
use agent_core::openrouter::{ChatClient, OpenRouter};
use agent_core::screen::ScreenSource;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

pub struct AppShared {
    pub session: Mutex<Option<RunHandle>>,
    pub last_frame: Mutex<Option<String>>,
    pub scale: Mutex<f64>,
    /// per-monitor orb rect in virtual-desktop physical px (published by each
    /// overlay for hover hit-testing; keyed by monitor index)
    pub orb_rects: Mutex<std::collections::HashMap<usize, (i32, i32, i32)>>,
    /// monitor snapshot shared by every overlay lane (refreshed at startup)
    pub monitors: Mutex<Vec<monitors::MonitorInfo>>,
    /// fullscreen-exclusive state per monitor (§6.6): hides the Orb there
    pub fullscreen: Mutex<std::collections::HashMap<usize, bool>>,
    /// last published walls signature (change detection for the walls lane)
    pub walls_sig: Mutex<u64>,
}

impl Default for AppShared {
    fn default() -> Self {
        Self {
            session: Mutex::new(None),
            last_frame: Mutex::new(None),
            scale: Mutex::new(1.0),
            orb_rects: Mutex::new(Default::default()),
            monitors: Mutex::new(Default::default()),
            fullscreen: Mutex::new(Default::default()),
            walls_sig: Mutex::new(0),
        }
    }
}

type SharedState<'a> = State<'a, AppShared>;

fn emit_event(app: &AppHandle, e: &StepEvent, scale: f64) {
    let payload = json!({
        "kind": e.kind,
        "step": e.step,
        "label": e.label,
        "x": e.x,
        "y": e.y,
        "scale": scale,
    });
    let _ = app.emit("blink://event", payload);
}

fn primary_monitor() -> (u32, u32, i32, i32, f64) {
    match xcap::Monitor::all() {
        Ok(mons) => {
            if let Some(m) = mons.into_iter().next() {
                let s = m.scale_factor().unwrap_or(1.0) as f64;
                (
                    m.width().unwrap_or(1280),
                    m.height().unwrap_or(800),
                    m.x().unwrap_or(0),
                    m.y().unwrap_or(0),
                    if s <= 0.0 { 1.0 } else { s },
                )
            } else {
                (1280, 800, 0, 0, 1.0)
            }
        }
        Err(_) => (1280, 800, 0, 0, 1.0),
    }
}

/// Overlay window label for a monitor index (monitor 0 keeps the legacy
/// "overlay" label; the rest are "overlay-mN").
fn overlay_label_for(index: usize) -> String {
    if index == 0 {
        "overlay".into()
    } else {
        format!("overlay-m{index}")
    }
}

/// Parse the monitor index back out of an overlay window label.
fn monitor_index_from_label(label: &str) -> usize {
    if label == "overlay" {
        0
    } else {
        label
            .strip_prefix("overlay-m")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }
}

/// One fullscreen transparent overlay per monitor (Addendum §6, Option A):
/// the Orb and the annotation canvas are DOM elements inside it. Windows are
/// placed with explicit *physical* coordinates so multi-monitor DPI layouts
/// (negative origins, mixed scale factors) land exactly on their monitor.
fn ensure_overlays(app: &AppHandle) -> Result<usize, String> {
    let mons = monitors::enumerate();
    let mut created = 0usize;
    for m in &mons {
        let label = overlay_label_for(m.index);
        if app.get_webview_window(&label).is_some() {
            continue;
        }
        let w = WebviewWindowBuilder::new(app, &label, WebviewUrl::App("overlay/index.html".into()))
            .title("Blink overlay")
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .focused(false)
            .shadow(false)
            .build()
            .map_err(|e| e.to_string())?;
        // physical px, virtual-desktop space — builder units are ambiguous,
        // the setters are not
        let _ = w.set_position(tauri::PhysicalPosition::new(m.x, m.y));
        let _ = w.set_inner_size(tauri::PhysicalSize::new(m.w, m.h));
        let _ = w.set_ignore_cursor_events(true);
        created += 1;
    }
    *app.state::<AppShared>().monitors.lock().unwrap() = mons;
    Ok(created)
}

// ---------------- visual autopilot (agent-core cloud loop) ----------------

#[tauri::command]
async fn start_agent(
    app: AppHandle,
    state: SharedState<'_>,
    goal: String,
    key: String,
    model: String,
    speed: Option<String>,
    custom_instructions: Option<String>,
) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("Add your OpenRouter API key in Settings first (BYOK).".into());
    }
    if model.trim().is_empty() {
        return Err("Pick a model in Settings first.".into());
    }
    if goal.trim().is_empty() {
        return Err("Type a goal first.".into());
    }
    {
        let guard = state.session.lock().unwrap();
        if let Some(prev) = guard.as_ref() {
            prev.stop.store(true, Ordering::Relaxed);
        }
    }
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    ensure_overlay(&app)?;

    let step_delay = match speed.as_deref().unwrap_or("normal") {
        "fastest" => 350u64,
        _ => 1100u64,
    };
    let (_mw, _mh, _mox, _moy, msc) = primary_monitor();
    *state.scale.lock().unwrap() = msc;

    let handle = RunHandle::new();
    *state.session.lock().unwrap() = Some(handle.clone());

    let app2 = app.clone();
    let handle2 = handle.clone();
    let expected = Arc::new(Mutex::new(screen_impl::current_cursor()));
    let frame_cache: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let watcher_app = app.clone();
    let w_stop = handle.stop.clone();
    let w_paused = handle.paused.clone();
    let exp2 = expected.clone();
    screen_impl::spawn_watcher(watcher_app, w_stop, w_paused, exp2);

    let scale = msc;
    let exp3 = expected.clone();
    let hooks = RunHooks {
        on_event: Arc::new(move |e: StepEvent| {
            if e.kind == "action" {
                if let (Some(x), Some(y)) = (e.x, e.y) {
                    *exp3.lock().unwrap() = (x, y);
                }
            }
            emit_event(&app2, &e, scale);
        }),
    };

    let cfg = AgentConfig {
        key,
        model,
        goal,
        max_steps: 30,
        step_delay_ms: step_delay,
        custom_instructions,
    };

    let app_end = app.clone();
    let app_for_runner = app.clone();
    tauri::async_runtime::spawn(async move {
        let screen_actor = screen_impl::ScreenActor::spawn(frame_cache.clone());
        let screen: Arc<dyn ScreenSource> = Arc::new(screen_actor);
        let sink: Arc<dyn agent_core::screen::ActionSink> = Arc::new(screen_impl::SinkActor::spawn());
        let app_mirror = app_for_runner.clone();
        let mirror_cache = frame_cache.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                if let Some(b64) = mirror_cache.lock().unwrap().clone() {
                    if let Some(st) = app_mirror.try_state::<AppShared>() {
                        *st.last_frame.lock().unwrap() = Some(b64);
                    }
                }
            }
        });
        let res = run_with_openrouter(cfg, screen, sink, handle2, hooks).await;
        let label = match &res {
            Ok(s) => s.clone(),
            Err(e) => format!("error: {e}"),
        };
        let _ = app_end.emit(
            "blink://event",
            json!({"kind": "session-end", "step": 0, "label": label, "x": null, "y": null, "scale": scale}),
        );
    });

    Ok(())
}

#[tauri::command]
async fn stop_agent(state: SharedState<'_>) -> Result<(), String> {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.stop.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[tauri::command]
async fn resume_agent(state: SharedState<'_>, app: AppHandle) -> Result<(), String> {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.paused.store(false, Ordering::Relaxed);
    }
    let _ = app.emit(
        "blink://event",
        json!({"kind":"resumed","step":0,"label":"resumed by user","x":null,"y":null,"scale":1.0}),
    );
    Ok(())
}

#[tauri::command]
async fn steer_agent(state: SharedState<'_>, text: String) -> Result<(), String> {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.steer.lock().unwrap().push(text);
    }
    Ok(())
}

#[tauri::command]
async fn pause_agent(state: SharedState<'_>) -> Result<(), String> {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.paused.store(true, Ordering::Relaxed);
    }
    Ok(())
}

// ---------------- tool-first pipeline (master spec) ----------------

#[tauri::command]
async fn pipeline_run(app: AppHandle, goal: String) -> Result<String, String> {
    pipeline::run_goal(app, goal).await
}

#[tauri::command]
async fn pipeline_cancel(app: AppHandle) -> Result<(), String> {
    app.state::<pipeline::PipelineState>().cancel.store(true, Ordering::SeqCst);
    Ok(())
}

#[tauri::command]
async fn gate_resolve(app: AppHandle, gate_id: u64, approve: bool) -> Result<(), String> {
    app.state::<pipeline::PipelineState>()
        .gate_resolutions
        .lock()
        .unwrap()
        .insert(gate_id, approve);
    Ok(())
}

// ---------------- voice lane ----------------

#[tauri::command]
async fn voice_start(app: AppHandle, always_on: bool) -> Result<(), String> {
    let s = app.state::<voice::VoiceState>();
    s.always_on.store(always_on, Ordering::SeqCst);
    voice::start_voice(app)
}

#[tauri::command]
async fn voice_stop(app: AppHandle) -> Result<(), String> {
    voice::stop_voice(&app);
    Ok(())
}

#[tauri::command]
async fn ptt_press(app: AppHandle) -> Result<(), String> {
    let s = app.state::<voice::VoiceState>();
    s.ptt_ring.lock().unwrap().drain();
    s.ptt_armed.store(true, Ordering::SeqCst);
    Ok(())
}

#[tauri::command]
async fn ptt_release(app: AppHandle) -> Result<(), String> {
    voice::ptt_release(&app);
    Ok(())
}

// ---------------- settings + BYOK + models ----------------

#[tauri::command]
async fn settings_get() -> Result<serde_json::Value, String> {
    let s = settings::Settings::load();
    serde_json::to_value(s).map_err(|e| e.to_string())
}

#[tauri::command]
async fn settings_set(settings: serde_json::Value) -> Result<(), String> {
    let mut s = settings::Settings::load();
    let patch: settings::Settings = serde_json::from_value(settings).map_err(|e| e.to_string())?;
    s = patch;
    s.save()
}

#[tauri::command]
async fn byok_set(slot: String, key: String) -> Result<(), String> {
    let slot = parse_slot(&slot)?;
    blink_models::save_key(slot, key.trim()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn byok_clear(slot: String) -> Result<(), String> {
    blink_models::delete_key(parse_slot(&slot)?).map_err(|e| e.to_string())
}

#[tauri::command]
async fn byok_status() -> Result<serde_json::Value, String> {
    let has = |slot| blink_models::load_key(slot).map(|v| v.is_some()).unwrap_or(false);
    Ok(json!({
        "openrouter": has(blink_models::KeySlot::OpenRouter),
        "openai": has(blink_models::KeySlot::OpenAi),
        "anthropic": has(blink_models::KeySlot::Anthropic),
        "gemini": has(blink_models::KeySlot::Gemini),
        "asr": has(blink_models::KeySlot::Asr),
    }))
}

fn parse_slot(slot: &str) -> Result<blink_models::KeySlot, String> {
    match slot {
        "openrouter" => Ok(blink_models::KeySlot::OpenRouter),
        "openai" => Ok(blink_models::KeySlot::OpenAi),
        "anthropic" => Ok(blink_models::KeySlot::Anthropic),
        "gemini" => Ok(blink_models::KeySlot::Gemini),
        "asr" => Ok(blink_models::KeySlot::Asr),
        other => Err(format!("unknown key slot {other}")),
    }
}

#[tauri::command]
async fn models_list() -> Result<serde_json::Value, String> {
    let manifest = blink_models::Manifest::default_manifest();
    let ollama = blink_models::ollama_models(&settings::Settings::load().ollama_base_url)
        .await
        .unwrap_or_default();
    let local_names: Vec<String> = ollama.iter().map(|m| m.name.clone()).collect();
    Ok(json!({
        "packs": [
            {"name": "minimal", "size_mb": 600, "models": manifest.pack_models(blink_models::Pack::Minimal).iter().map(|m| json!({"id": m.id, "role": m.role, "size_mb": m.size_mb, "license": m.license})).collect::<Vec<_>>()},
            {"name": "standard", "size_mb": 1200, "models": manifest.pack_models(blink_models::Pack::Standard).iter().map(|m| json!({"id": m.id, "role": m.role, "size_mb": m.size_mb, "license": m.license})).collect::<Vec<_>>()},
            {"name": "power", "size_mb": 4000, "models": manifest.pack_models(blink_models::Pack::Power).iter().map(|m| json!({"id": m.id, "role": m.role, "size_mb": m.size_mb, "license": m.license})).collect::<Vec<_>>()},
        ],
        "ollama": {
            "available": !ollama.is_empty(),
            "models": local_names,
        }
    }))
}

/// Pull a model into local Ollama (`ollama pull <id>`); streams progress.
#[tauri::command]
async fn model_pull(app: AppHandle, id: String) -> Result<(), String> {
    use tokio::io::AsyncBufReadExt;
    let mut child = tokio::process::Command::new("ollama")
        .args(["pull", &id])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run `ollama pull {id}`: {e} — install Ollama first (ollama.com)"))?;
    if let Some(out) = child.stdout.take() {
        let app2 = app.clone();
        let reader = tokio::io::BufReader::new(out);
        let mut lines = reader.lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = app2.emit("blink://event", json!({"kind": "model-pull", "model": id, "label": line.trim().to_string()}));
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("ollama pull {id} failed"));
    }
    Ok(())
}

// ---------------- orb ----------------

/// Per-overlay monitor context for the webview: which monitor this window
/// covers (index, name, virtual-desktop physical rect, DPI scale).
#[tauri::command]
async fn overlay_info(
    window: tauri::WebviewWindow,
    state: SharedState<'_>,
) -> Result<serde_json::Value, String> {
    let label = window.label().map_err(|e| e.to_string())?;
    let idx = monitor_index_from_label(&label);
    let mons = state.monitors.lock().unwrap().clone();
    let m = mons.get(idx).cloned().unwrap_or(monitors::MonitorInfo {
        index: 0,
        name: "primary".into(),
        x: 0,
        y: 0,
        w: 1280,
        h: 800,
        scale: 1.0,
    });
    Ok(json!({
        "index": m.index,
        "name": m.name,
        "x": m.x,
        "y": m.y,
        "w": m.w,
        "h": m.h,
        "scale": m.scale,
    }))
}

/// Overlay publishes the orb's monitor-local logical rect; the runtime maps
/// it to virtual-desktop physical px (§6.4) so the hover watcher can toggle
/// click-through when the cursor hovers it (the Orb is the only
/// hit-testable element on the overlay, §6).
#[tauri::command]
async fn orb_rect(
    window: tauri::WebviewWindow,
    state: SharedState<'_>,
    x: f64,
    y: f64,
    size: f64,
) -> Result<(), String> {
    let label = window.label().map_err(|e| e.to_string())?;
    let idx = monitor_index_from_label(&label);
    let mons = state.monitors.lock().unwrap().clone();
    let m = mons.get(idx);
    let (px, py) = m
        .map(|m| m.to_physical(x, y))
        .unwrap_or((x as i32, y as i32));
    let scale = m.map(|m| m.scale).unwrap_or(1.0);
    let scale = if scale <= 0.0 { 1.0 } else { scale };
    state
        .orb_rects
        .lock()
        .unwrap()
        .insert(idx, (px, py, (size * scale) as i32));
    Ok(())
}

/// Overlay drag/throw finished → persist the orb's resting position in the
/// canonical virtual-desktop physical space (§2.6), clamped onto a live
/// monitor (§2.5 lost-monitor recovery), with the monitor name recorded so
/// the next launch routes the restore to the right overlay.
#[tauri::command]
async fn orb_settle(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: SharedState<'_>,
    x: f64,
    y: f64,
    resting: bool,
) -> Result<(), String> {
    let label = window.label().map_err(|e| e.to_string())?;
    let idx = monitor_index_from_label(&label);
    let mons = state.monitors.lock().unwrap().clone();
    let (mut px, mut py) = monitors::to_physical(&mons, idx, x, y).unwrap_or((x as i32, y as i32));
    let clamped = monitors::clamp_point(&mons, px, py);
    px = clamped.0;
    py = clamped.1;
    let mut s = settings::Settings::load();
    s.orb_x = px as f64;
    s.orb_y = py as f64;
    s.orb_monitor = mons
        .get(idx)
        .map(|m| m.name.clone())
        .unwrap_or_default();
    let _ = s.save();
    // tween feedback routed to the owning monitor (monitor-local logical)
    let (lx, ly) = mons
        .get(idx)
        .map(|m| m.to_local_logical(px, py))
        .unwrap_or((x, y));
    let _ = app.emit(
        "blink://event",
        json!({"kind": "orb", "state": if resting { "idle" } else { "acting" }, "x": lx, "y": ly, "monitor": idx}),
    );
    Ok(())
}

// ---------------- chat (screen-aware, cloud) ----------------

#[tauri::command]
async fn openrouter_validate(key: String) -> Result<serde_json::Value, String> {
    let or = OpenRouter::new(key.trim());
    match or.validate().await {
        Ok(info) => Ok(json!({
            "ok": true,
            "label": info.label,
            "usage": info.usage,
            "limit": info.limit,
            "is_free_tier": info.is_free_tier,
        })),
        Err(e) => Ok(json!({"ok": false, "error": e.to_string()})),
    }
}

#[tauri::command]
async fn openrouter_models(key: String) -> Result<serde_json::Value, String> {
    let or = OpenRouter::new(key.trim());
    let vision = or
        .vision_free_models()
        .await
        .map_err(|e| format!("could not fetch models: {e}"))?;
    let free = or
        .free_models()
        .await
        .map_err(|e| format!("could not fetch models: {e}"))?;
    let slim = |m: &agent_core::ModelInfo| {
        json!({"id": m.id, "name": m.name, "ctx": m.context_length})
    };
    Ok(json!({
        "vision": vision.iter().take(60).map(slim).collect::<Vec<_>>(),
        "free_count": free.len(),
    }))
}

#[tauri::command]
async fn chat_send(
    app: AppHandle,
    state: SharedState<'_>,
    key: String,
    model: String,
    message: String,
    with_screen: bool,
) -> Result<String, String> {
    // offline fleet chat: no key, no cloud — decision model for text, the
    // vision grounder when the question is about the current screen.
    if settings::Settings::load().provider == "offline" {
        let role = if with_screen {
            blink_local::FleetRole::Vision
        } else {
            blink_local::FleetRole::Decision
        };
        let url = offline::ensure_role(&app, role).await?;
        let mut msgs = vec![json!({"role": "system", "content": "You are Blink's assistant — concise, friendly, practical. Answer briefly."})];
        if with_screen {
            let frame = state.last_frame.lock().unwrap().clone();
            match frame {
                Some(b64) => msgs.push(json!({
                    "role": "user",
                    "content": [
                        {"type": "text", "text": format!("Here is the current screen.\n\nQuestion: {message}")},
                        {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}}
                    ]
                })),
                None => msgs.push(json!({"role": "user", "content": format!("(no screen captured yet)\n\n{message}")})),
            }
        } else {
            msgs.push(json!({"role": "user", "content": message}));
        }
        let http = reqwest::Client::new();
        let msg = blink_local::chat_once(&http, &url, serde_json::Value::Array(msgs), None, 512)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(msg.get("content").and_then(|c| c.as_str()).unwrap_or("(empty reply)").to_string());
    }
    if key.trim().is_empty() {
        return Err("Add your OpenRouter API key in Settings first (BYOK).".into());
    }
    let or = OpenRouter::new(key.trim());
    let mut msgs = vec![json!({"role": "system", "content": "You are Blink's assistant — concise, friendly, practical."})];
    if with_screen {
        let frame = state.last_frame.lock().unwrap().clone();
        match frame {
            Some(b64) => msgs.push(json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": format!("Here is the current screen.\n\nQuestion: {message}")},
                    {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}}
                ]
            })),
            None => msgs.push(json!({"role": "user", "content": format!("(no screen captured yet)\n\n{message}")})),
        }
    } else {
        msgs.push(json!({"role": "user", "content": message}));
    }
    let turn = ChatClient::complete(&or, &model, &msgs, None, 0.4)
        .await
        .map_err(|e| e.to_string())?;
    Ok(turn.content.unwrap_or_else(|| "(empty reply)".into()))
}

pub fn run() {
    boot::init();
    boot::log("run: building tauri app");
    let app = match tauri::Builder::default()
        .manage(AppShared::default())
        .manage(pipeline::PipelineState::default())
        .manage(voice::VoiceState::default())
        .manage(offline::OfflineState::default())
        .invoke_handler(tauri::generate_handler![
            start_agent,
            stop_agent,
            resume_agent,
            pause_agent,
            steer_agent,
            chat_send,
            openrouter_validate,
            openrouter_models,
            pipeline_run,
            pipeline_cancel,
            gate_resolve,
            voice_start,
            voice_stop,
            ptt_press,
            ptt_release,
            settings_get,
            settings_set,
            byok_set,
            byok_clear,
            byok_status,
            models_list,
            model_pull,
            offline::offline_list,
            offline::offline_download,
            offline::offline_delete,
            offline::offline_test,
            offline::offline_stop_all,
            orb_rect,
            orb_settle,
            overlay_info
        ])
        .setup(|app| {
            // resolve the bundled offline engine once: env → resource dir → PATH
            boot::log("setup: resolving offline engine");
            let resource = app.path().resolve("bin", tauri::path::BaseDirectory::Resource).ok();
            let engine = offline::OfflineState::resolve_engine(resource);
            boot::log(&format!(
                "setup: engine {}",
                engine.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "NOT FOUND".into())
            ));
            *app.state::<offline::OfflineState>().engine.lock().unwrap() = engine;
            boot::log("setup: creating panel window");
            if let Err(e) = WebviewWindowBuilder::new(app, "panel", WebviewUrl::App("panel/index.html".into()))
                .title("Blink")
                .inner_size(430.0, 780.0)
                .min_inner_size(360.0, 580.0)
                .resizable(true)
                .always_on_top(true)
                .build()
            {
                boot::log(&format!("setup: panel window FAILED: {e}"));
                return Err(Box::new(e));
            }
            boot::log("setup: panel window ok");
            let overlays = ensure_overlays(app.handle());
            match &overlays {
                Err(e) => boot::log(&format!("setup: overlays skipped: {e}")),
                Ok(n) => boot::log(&format!("setup: overlays ok ({n} monitor windows created)")),
            }
            pipeline::spawn_interrupt_watcher(app.handle().clone());
            // MUST be a background thread — a blocking loop here never
            // returns, the event loop never starts, and the app shows
            // nothing (the v0.3.0-and-below silent-launch bug).
            let orb_app = app.handle().clone();
            let _ = std::thread::Builder::new()
                .name("orb-hover-watcher".into())
                .spawn(move || spawn_orb_hover_watcher(orb_app));
            #[cfg(windows)]
            {
                let fs_app = app.handle().clone();
                let _ = std::thread::Builder::new()
                    .name("orb-fullscreen-watcher".into())
                    .spawn(move || spawn_fullscreen_watcher(fs_app));
                let walls_app = app.handle().clone();
                let _ = std::thread::Builder::new()
                    .name("orb-walls-watcher".into())
                    .spawn(move || spawn_walls_watcher(walls_app));
            }
            boot::log("setup: complete");
            Ok(())
        })
        .build(tauri::generate_context!())
    {
        Ok(app) => app,
        Err(e) => {
            // fatal startup failure (missing WebView2, bad install, …) —
            // surface it natively instead of dying silently
            let msg = format!(
                "Blink failed to start: {e}\n\nIf this repeats, reinstall Blink (the installer repairs WebView2) and check the log:\n{}",
                boot::log_path().display()
            );
            boot::log(&format!("run: FATAL: {e}"));
            boot::alert("Blink failed to start", &msg);
            return;
        }
    };
    boot::log("run: event loop starting");
    app.run(|app_handle, event| {
        // fleet servers must never outlive the app
        if let tauri::RunEvent::ExitRequested { .. } = event {
            offline::kill_all(app_handle);
        }
    });
    boot::log("run: event loop ended");
}

/// Orb hover watcher (§6.5): every overlay is click-through everywhere except
/// over the Orb itself — the cursor is polled and click-through is toggled on
/// the owning monitor's window only.
fn spawn_orb_hover_watcher(app: AppHandle) {
    let mut was_hover: std::collections::HashMap<String, bool> = Default::default();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(80));
        let st = app.state::<AppShared>();
        let mons = st.monitors.lock().unwrap().clone();
        let rects = st.orb_rects.lock().unwrap().clone();
        let cursor = screen_impl::current_cursor();
        let cursor_monitor = monitors::monitor_at(&mons, cursor.0, cursor.1).map(|m| m.index);
        for m in &mons {
            let Some(window) = app.get_webview_window(&overlay_label_for(m.index)) else {
                continue;
            };
            let on_orb_monitor = cursor_monitor == Some(m.index);
            let hover = on_orb_monitor
                && rects.get(&m.index).is_some_and(|&(ox, oy, osz)| {
                    osz > 0
                        && cursor.0 >= ox
                        && cursor.0 <= ox + osz
                        && cursor.1 >= oy
                        && cursor.1 <= oy + osz
                });
            let key = overlay_label_for(m.index);
            let was = was_hover.get(&key).copied().unwrap_or(false);
            if hover != was {
                was_hover.insert(key, hover);
                let _ = window.set_ignore_cursor_events(!hover);
            }
        }
    }
}

// ---------------- fullscreen + window walls (Windows) ----------------

/// Fullscreen watcher (§6.6): a fullscreen-exclusive foreground app on a
/// monitor hides the Orb + annotations there. Implemented with the
/// already-present windows-sys features only (no dependency changes): the
/// foreground window rect is compared against every monitor rect, and only
/// state *changes* are emitted on the `overlay:fullscreen` contract.
#[cfg(windows)]
fn spawn_fullscreen_watcher(app: AppHandle) {
    loop {
        std::thread::sleep(std::time::Duration::from_millis(400));
        let Some(st) = app.try_state::<AppShared>() else { continue };
        let mons = st.monitors.lock().unwrap().clone();
        if mons.is_empty() {
            continue;
        }
        let mut next: std::collections::HashMap<usize, bool> =
            st.fullscreen.lock().unwrap().clone();
        let (fg, fw, fh, foreign) = foreground_window_info();
        for m in &mons {
            let covers_monitor = foreign
                && fw >= m.w as i32
                && fh >= m.h as i32
                && fg.0 <= m.x
                && fg.1 <= m.y
                && fg.0 + fw >= m.x + m.w as i32
                && fg.1 + fh >= m.y + m.h as i32;
            next.insert(m.index, covers_monitor);
            if next.get(&m.index) != st.fullscreen.lock().unwrap().get(&m.index) {
                let _ = app.emit(
                    "overlay:fullscreen",
                    json!({"monitor": m.index, "active": covers_monitor}),
                );
            }
        }
        *st.fullscreen.lock().unwrap() = next;
    }
}

/// Foreground window rect (physical) + whether it belongs to another process.
#[cfg(windows)]
fn foreground_window_info() -> ((i32, i32), i32, i32, bool) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    };
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return ((0, 0), 0, 0, false);
        }
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(hwnd, &mut r) == 0 {
            return ((0, 0), 0, 0, false);
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        ((r.left, r.top), w, h, pid != std::process::id())
    }
}

/// Window-collision walls lane (Phase 2, §2.5 — `settings.window_collision`):
/// visible, non-minimized, non-toolwindow top-level windows become
/// axis-aligned bounce walls, expressed per-monitor in monitor-local logical
/// px. Emitted only on change; off by default.
#[cfg(windows)]
fn spawn_walls_watcher(app: AppHandle) {
    loop {
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let Some(st) = app.try_state::<AppShared>() else { continue };
        if !settings::Settings::load().window_collision {
            if *st.walls_sig.lock().unwrap() != 0 {
                *st.walls_sig.lock().unwrap() = 0;
                let _ = app.emit("blink://walls", json!({"monitor": null, "walls": []}));
            }
            continue;
        }
        let mons = st.monitors.lock().unwrap().clone();
        if mons.is_empty() {
            continue;
        }
        let rects = visible_top_level_rects();
        let mut payload: std::collections::HashMap<usize, Vec<[f64; 4]>> = Default::default();
        let mut sig: u64 = 1469598103934665603;
        for m in &mons {
            let mut walls = Vec::new();
            for (l, t, r, b) in &rects {
                let il = (*l).max(m.x);
                let it = (*t).max(m.y);
                let ir = (*r).min(m.x + m.w as i32);
                let ib = (*b).min(m.y + m.h as i32);
                if ir - il < 24 || ib - it < 24 {
                    continue;
                }
                let (lx0, ly0) = m.to_local_logical(il, it);
                let (lx1, ly1) = m.to_local_logical(ir, ib);
                walls.push([lx0, ly0, lx1, ly1]);
            }
            if !walls.is_empty() {
                for w in &walls {
                    for v in w {
                        sig = sig.rotate_left(7) ^ (*v as i64 as u64);
                    }
                }
                payload.insert(m.index, walls);
            }
        }
        if sig != *st.walls_sig.lock().unwrap() {
            *st.walls_sig.lock().unwrap() = sig;
            for (idx, walls) in payload {
                let _ = app.emit("blink://walls", json!({"monitor": idx, "walls": walls}));
            }
        }
    }
}

/// Visible top-level window rects in virtual-desktop physical px (left, top,
/// right, bottom). Only windows-sys features already in Cargo.toml are used.
#[cfg(windows)]
fn visible_top_level_rects() -> Vec<(i32, i32, i32, i32)> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
    };
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> i32 {
        let out = &mut *(lparam as *mut Vec<(u32, i32, i32, i32, i32)>);
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if (ex as u32) & WS_EX_TOOLWINDOW != 0 {
            return 1;
        }
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(hwnd, &mut r) == 0 {
            return 1;
        }
        if r.right - r.left < 1 || r.bottom - r.top < 1 {
            return 1;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        out.push((pid, r.left, r.top, r.right, r.bottom));
        1
    }
    let mut raw: Vec<(u32, i32, i32, i32, i32)> = Vec::new();
    unsafe {
        EnumWindows(Some(cb), &mut raw as *mut _ as LPARAM);
    }
    let ours = std::process::id();
    raw.into_iter()
        .filter(|(pid, ..)| *pid != ours)
        .map(|(_, l, t, r, b)| (l, t, r, b))
        .collect()
}
