mod pipeline;
mod screen_impl;
mod settings;
mod visual;
mod voice;
mod win32_glue;

use agent_core::agent::{run_with_openrouter, AgentConfig, RunHandle, RunHooks, StepEvent};
use agent_core::openrouter::{ChatClient, OpenRouter};
use agent_core::screen::ScreenSource;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use blink_orb::state::OrbState;
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder};

pub struct AppShared {
    pub session: Mutex<Option<RunHandle>>,
    pub last_frame: Mutex<Option<String>>,
    pub scale: Mutex<f64>,
    /// orb rect in physical px (published by the overlay for hover hit-testing)
    pub orb_rect: Mutex<(i32, i32, i32)>,
    /// hit-test override for the visual lanes that are not the Orb itself:
    /// Right-Alt user drawing + the Orb settings menu (spec §4.1, §2.4)
    pub hittest_override: std::sync::atomic::AtomicBool,
}

impl Default for AppShared {
    fn default() -> Self {
        Self {
            session: Mutex::new(None),
            last_frame: Mutex::new(None),
            scale: Mutex::new(1.0),
            orb_rect: Mutex::new((0, 0, 0)),
            hittest_override: std::sync::atomic::AtomicBool::new(false),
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

fn ensure_overlay(app: &AppHandle) -> Result<(), String> {
    if let Some(_w) = app.get_webview_window("overlay") {
        return Ok(());
    }
    let (mw, mh, mox, moy, msc) = primary_monitor();
    let w = WebviewWindowBuilder::new(app, "overlay", WebviewUrl::App("overlay/index.html".into()))
        .title("Blink overlay")
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .focused(false)
        .shadow(false)
        .position(mox as f64, moy as f64)
        .inner_size(mw as f64 / msc, mh as f64 / msc)
        .build()
        .map_err(|e| e.to_string())?;
    let _ = w.set_ignore_cursor_events(true);
    Ok(())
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
    let app_orb = app.clone();
    let hooks = RunHooks {
        on_event: Arc::new(move |e: StepEvent| {
            if e.kind == "action" {
                if let (Some(x), Some(y)) = (e.x, e.y) {
                    *exp3.lock().unwrap() = (x, y);
                    // The Orb is the agent's body: move + ripple on every
                    // action, visual-only and off the critical path (§3.1).
                    visual::agent_act_at(&app_orb, x as f64, y as f64);
                }
            } else if e.kind == "start" {
                visual::agent_set_state(&app_orb, OrbState::Listening, "agent-start");
            } else if e.kind == "screen" {
                visual::agent_set_state(&app_orb, OrbState::Thinking, "screen-scan");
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

    // One visual task scope per agent session (§4.5: its annotations die
    // with it, on success or failure).
    let task_id = format!(
        "task-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );

    let app_end = app.clone();
    let app_for_runner = app.clone();
    let task_for_session = task_id.clone();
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
        let errored = res.is_err();
        let label = match &res {
            Ok(s) => s.clone(),
            Err(e) => format!("error: {e}"),
        };
        // Visual settle: task annotations die, Orb goes idle (or flashes red
        // on error and auto-recovers, §3.2).
        visual::agent_session_end(&app_end, &task_for_session, errored);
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

/// Overlay publishes the orb's physical-px rect so the watcher can toggle
/// click-through when the cursor hovers it (the Orb is the only
/// hit-testable element on the overlay, §6).
#[tauri::command]
async fn orb_rect(state: SharedState<'_>, x: i32, y: i32, size: i32) -> Result<(), String> {
    *state.orb_rect.lock().unwrap() = (x, y, size);
    Ok(())
}

/// Overlay drag/throw finished → persist the orb's resting position.
#[tauri::command]
async fn orb_settle(app: AppHandle, x: f64, y: f64, resting: bool) -> Result<(), String> {
    let mut s = settings::Settings::load();
    s.orb_x = x;
    s.orb_y = y;
    let _ = s.save();
    // Keep the visual runtime's [orb] config.toml in sync (§2.6).
    visual::note_orb_settle(&app, x, y, resting);
    let _ = app.emit(
        "blink://event",
        json!({"kind": "orb", "state": if resting { "idle" } else { "acting" }, "x": x, "y": y}),
    );
    Ok(())
}

/// Hit-test override for the non-Orb visual lanes: while the user draws
/// (Right-Alt held) or the Orb settings menu is open, the overlay window must
/// accept pointer events even though the cursor is not over the Orb (§4.1).
#[tauri::command]
async fn overlay_hittest(app: AppHandle, enabled: bool) -> Result<(), String> {
    let state = app.state::<AppShared>();
    state
        .hittest_override
        .store(enabled, Ordering::SeqCst);
    if let Some(w) = app.get_webview_window("overlay") {
        let _ = w.set_ignore_cursor_events(!enabled);
    }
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
    state: SharedState<'_>,
    key: String,
    model: String,
    message: String,
    with_screen: bool,
) -> Result<String, String> {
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
    tauri::Builder::default()
        .manage(AppShared::default())
        .manage(pipeline::PipelineState::default())
        .manage(voice::VoiceState::default())
        .invoke_handler(tauri::generate_handler![
            visual::annotate,
            visual::orb_move,
            visual::orb_state,
            visual::orb_click,
            visual::orb_park,
            visual::orb_grabbed,
            visual::orb_released,
            visual::orb_moved_to,
            visual::annotations_clear,
            visual::task_complete,
            visual::get_config,
            visual::overlay_ready,
            visual::orb_apply_feel,
            visual::orb_set_window_collision,
            visual::orb_reset_position,
            visual::annotate_user,
            visual::annotations_clear_user,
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
            orb_rect,
            orb_settle,
            overlay_hittest
        ])
        .setup(|app| {
            WebviewWindowBuilder::new(app, "panel", WebviewUrl::App("panel/index.html".into()))
                .title("Blink")
                .inner_size(430.0, 780.0)
                .min_inner_size(360.0, 580.0)
                .resizable(true)
                .always_on_top(true)
                .build()?;
            let _ = ensure_overlay(app.handle());
            // Visual layer runtime + Win32 hardening (§6.5, §6.6): the
            // overlay never steals focus; fullscreen apps hide the Orb.
            visual::init(app);
            if let Some(w) = app.get_webview_window("overlay") {
                win32_glue::harden_window(&w);
            }
            if let Some(w) = app.get_webview_window("panel") {
                win32_glue::harden_window(&w);
            }
            win32_glue::start_fullscreen_watcher(app.handle().clone());
            pipeline::spawn_interrupt_watcher(app.handle().clone());
            spawn_orb_hover_watcher(app.handle().clone());
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Blink")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                // Persist the Orb's last resting position (§2.6).
                visual::on_exit(app);
            }
        });
}

/// Orb hover watcher (§6.5): the overlay is click-through everywhere except
/// over the Orb itself — the cursor is polled and click-through is toggled.
fn spawn_orb_hover_watcher(app: AppHandle) {
    let mut was_enabled = false;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(80));
        let Some(window) = app.get_webview_window("overlay") else { continue };
        let shared = app.state::<AppShared>();
        let rect = *shared.orb_rect.lock().unwrap();
        let (ox, oy, osz) = rect;
        let cursor = screen_impl::current_cursor();
        let hover = osz > 0
            && cursor.0 >= ox
            && cursor.0 <= ox + osz
            && cursor.1 >= oy
            && cursor.1 <= oy + osz;
        let enabled = hover || shared.hittest_override.load(Ordering::SeqCst);
        if enabled != was_enabled {
            was_enabled = enabled;
            let _ = window.set_ignore_cursor_events(!enabled);
        }
    }
}
