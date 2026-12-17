mod boot;
mod draw;
mod offline;
mod pipeline;
mod placement;
mod screen_impl;
mod settings;
mod voice;

use agent_core::agent::{run_with_openrouter, AgentConfig, RunHandle, RunHooks, StepEvent};
use agent_core::openrouter::{ChatClient, OpenRouter};
use agent_core::screen::ScreenSource;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder, WebviewWindow};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

pub struct AppShared {
    pub session: Mutex<Option<RunHandle>>,
    pub scale: Mutex<f64>,
    /// Active Right-Alt draw session (monitor the draw window lives on).
    pub draw: Mutex<Option<draw::DrawSession>>,
}

impl Default for AppShared {
    fn default() -> Self {
        Self {
            session: Mutex::new(None),
            scale: Mutex::new(1.0),
            draw: Mutex::new(None),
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

/// The Orb: its own tiny always-on-top window (NOT a full-screen overlay —
/// the full-screen transparent webview was the v0.4.x memory hog: WebView2
/// kept compositing the whole screen every frame and the panel starved).
/// One small window ≈ 160×160 px, CSS-only glow (compositor-only, no RAF).
fn ensure_orb(app: &AppHandle) -> Result<WebviewWindow, String> {
    if let Some(w) = app.get_webview_window("orb") {
        return Ok(w);
    }
    let s = settings::Settings::load();
    // window is larger than the orb itself: room for the bloom + context menu
    let size = (s.orb_size_px.max(44.0) + 96.0).clamp(140.0, 220.0);
    // Restore the saved virtual-desktop PHYSICAL position on the monitor it
    // belongs to (Addendum §2.5/§2.6): route -> clamp into that monitor ->
    // place with an explicit physical position. The old restore divided by
    // the primary monitor's scale and clamped into primary-local [0, w-size],
    // which (a) drifted positions by the DPI scale on scaled displays and
    // (b) snapped the orb back to primary from any secondary monitor, and
    // also treated x <= 0 (monitors left of primary, §2.5) as "unset".
    let (px, py) = {
        let monitors = monitor_rects();
        match placement::restore_position(s.orb_x, s.orb_y, &monitors, size) {
            Some((x, y, _)) => (x, y),
            // No displays enumerated: bottom-right of the first monitor.
            // Physical px (the old default path wrote logical into a physical
            // position, off by the DPI scale on scaled displays).
            None => {
                let (mw, mh, _, _, _) = primary_monitor();
                ((mw as f64 - size - 30.0).max(0.0), (mh as f64 - size - 30.0).max(0.0))
            }
        }
    };
    let win = WebviewWindowBuilder::new(app, "orb", WebviewUrl::App("orb/index.html".into()))
        .title("Blink orb")
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .focused(false)
        .shadow(false)
        .inner_size(size, size)
        .build()
        .map_err(|e| e.to_string())?;
    // Explicit PHYSICAL placement (§2.5/§6.4): virtual-desktop px are
    // unambiguous across monitors and DPI scales; builder `.position()` takes
    // logical px whose scale depends on the monitor the window lands on, so
    // the mapping is applied after build instead.
    let _ = win.set_position(tauri::PhysicalPosition::new(px as i32, py as i32));
    Ok(win)
}

/// Every connected monitor as a virtual-desktop PHYSICAL rect (§2.5).
pub(crate) fn monitor_rects() -> Vec<placement::MonitorRect> {
    match xcap::Monitor::all() {
        Ok(mons) => mons
            .iter()
            .map(|m| placement::MonitorRect {
                x: m.x().unwrap_or(0) as i64,
                y: m.y().unwrap_or(0) as i64,
                w: m.width().unwrap_or(1280),
                h: m.height().unwrap_or(800),
                scale: m.scale_factor().unwrap_or(1.0) as f64,
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// The Settings desktop app: a real, decorated window (not a panel tab).
fn ensure_settings(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("settings/index.html".into()))
        .title("Blink Settings")
        .inner_size(600.0, 760.0)
        .min_inner_size(480.0, 560.0)
        .resizable(true)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn panel_open_in(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("panel") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn orb_show_in(app: &AppHandle) {
    if settings::Settings::load().orb_visible {
        match ensure_orb(app) {
            Ok(w) => {
                let _ = w.show();
            }
            Err(e) => boot::log(&format!("orb show failed: {e}")),
        }
    }
}

fn orb_hide_in(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("orb") {
        let _ = w.hide();
    }
}

fn orb_toggle_in(app: &AppHandle) {
    match app.get_webview_window("orb") {
        Some(w) => {
            if w.is_visible().unwrap_or(false) {
                let _ = w.hide();
            } else {
                orb_show_in(app);
            }
        }
        None => orb_show_in(app),
    }
}

/// (Re)register the global hotkeys from settings. Safe to call any time —
/// unregisters everything first, then registers what is configured.
fn register_hotkeys(app: &AppHandle) {
    let gm = app.global_shortcut();
    let _ = gm.unregister_all();
    let s = settings::Settings::load();
    let orb_hk = s.hotkey_orb.trim().to_string();
    if !orb_hk.is_empty() {
        match orb_hk.parse::<Shortcut>() {
            Ok(sc) => {
                let res = gm.on_shortcut(sc, |app, _sc, event| {
                    if event.state == ShortcutState::Pressed {
                        orb_toggle_in(app);
                    }
                });
                if let Err(e) = res {
                    boot::log(&format!("hotkey '{orb_hk}' failed: {e}"));
                }
            }
            Err(e) => boot::log(&format!("bad orb hotkey '{orb_hk}': {e}")),
        }
    }
    let panel_hk = s.hotkey_panel.trim().to_string();
    if !panel_hk.is_empty() {
        match panel_hk.parse::<Shortcut>() {
            Ok(sc) => {
                let res = gm.on_shortcut(sc, |app, _sc, event| {
                    if event.state == ShortcutState::Pressed {
                        if let Some(w) = app.get_webview_window("panel") {
                            let visible = w.is_visible().unwrap_or(false);
                            let focused = w.is_focused().unwrap_or(false);
                            if visible && focused {
                                let _ = w.hide();
                            } else {
                                let _ = w.unminimize();
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                    }
                });
                if let Err(e) = res {
                    boot::log(&format!("hotkey '{panel_hk}' failed: {e}"));
                }
            }
            Err(e) => boot::log(&format!("bad panel hotkey '{panel_hk}': {e}")),
        }
    }
    // Right-Alt reverse-annotation lane (Addendum Phase 2): hold to draw a
    // region over the screen, release submits "look here". Press opens the
    // temporary draw window on the monitor under the cursor; release tells
    // the window to submit (or cancel when nothing was drawn).
    match "altgr".parse::<Shortcut>() {
        Ok(sc) => {
            let res = gm.on_shortcut(sc, |app, _sc, event| {
                if event.state == ShortcutState::Pressed {
                    if let Err(e) = draw::open_draw_window(app) {
                        boot::log(&format!("draw window: {e}"));
                    }
                } else if let Some(w) = app.get_webview_window("draw") {
                    let _ = w.emit("blink://draw-release", ());
                }
            });
            if let Err(e) = res {
                boot::log(&format!("draw hotkey failed: {e}"));
            }
        }
        Err(e) => boot::log(&format!("bad draw hotkey: {e}")),
    }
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
    tauri::async_runtime::spawn(async move {
        let screen_actor = screen_impl::ScreenActor::spawn(frame_cache.clone());
        let screen: Arc<dyn ScreenSource> = Arc::new(screen_actor);
        let sink: Arc<dyn agent_core::screen::ActionSink> = Arc::new(screen_impl::SinkActor::spawn());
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
async fn settings_set(app: AppHandle, settings: serde_json::Value) -> Result<(), String> {
    let mut s = settings::Settings::load();
    let patch: settings::Settings = serde_json::from_value(settings).map_err(|e| e.to_string())?;
    s = patch;
    s.save()?;
    // hotkeys may have changed — re-register them (unregisters all first)
    register_hotkeys(&app);
    Ok(())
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

/// Left-press on the orb: start the OS drag loop. When it returns, decide
/// click-vs-drag: unchanged position = click → open the panel; either way
/// persist the resting position (physical px).
#[tauri::command]
async fn orb_press(app: AppHandle) -> Result<(), String> {
    let Some(w) = app.get_webview_window("orb") else {
        return Ok(());
    };
    let before = w.outer_position().map_err(|e| e.to_string())?;
    w.start_dragging().map_err(|e| e.to_string())?;
    let after = w.outer_position().unwrap_or(before);
    if after == before {
        panel_open_in(&app);
    }
    let mut s = settings::Settings::load();
    s.orb_x = after.x as f64;
    s.orb_y = after.y as f64;
    let _ = s.save();
    Ok(())
}

#[tauri::command]
async fn orb_toggle(app: AppHandle) -> Result<(), String> {
    orb_toggle_in(&app);
    Ok(())
}

#[tauri::command]
async fn orb_hide(app: AppHandle) -> Result<(), String> {
    orb_hide_in(&app);
    Ok(())
}

/// Apply a visibility change from the Settings app (show if `visible`).
#[tauri::command]
async fn orb_apply_visible(app: AppHandle, visible: bool) -> Result<(), String> {
    if visible {
        orb_show_in(&app);
    } else {
        orb_hide_in(&app);
    }
    Ok(())
}

#[tauri::command]
async fn orb_resize(app: AppHandle, size_px: f64) -> Result<(), String> {
    let Some(w) = app.get_webview_window("orb") else {
        return Ok(());
    };
    let win = (size_px.max(44.0) + 96.0).clamp(140.0, 220.0);
    let _ = w.set_size(tauri::LogicalSize::new(win, win));
    Ok(())
}

#[tauri::command]
async fn settings_open(app: AppHandle) -> Result<(), String> {
    ensure_settings(&app)
}

#[tauri::command]
async fn panel_open(app: AppHandle) -> Result<(), String> {
    panel_open_in(&app);
    Ok(())
}

#[tauri::command]
async fn app_quit(app: AppHandle) -> Result<(), String> {
    app.exit(0);
    Ok(())
}

/// Reveal the folder holding the boot log in the OS file manager.
#[tauri::command]
async fn open_log_dir() -> Result<(), String> {
    let path = boot::log_path();
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or(path);
    #[cfg(target_os = "windows")]
    let opener = "explorer";
    #[cfg(not(target_os = "windows"))]
    let opener = "xdg-open";
    std::process::Command::new(opener)
        .arg(&dir)
        .spawn()
        .map_err(|e| e.to_string())?;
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
        let fleet_key = offline::fleet_api_key(&app)?;
        let mut msgs = vec![json!({"role": "system", "content": "You are Blink's assistant — concise, friendly, practical. Answer briefly."})];
        if with_screen {
            // capture on demand: no background capture loop is running
            let frame = screen_impl::capture_now().ok().map(|f| f.jpeg_b64);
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
        let msg = blink_local::chat_once(&http, &url, Some(&fleet_key), serde_json::Value::Array(msgs), None, 512)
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
        // capture on demand: no background capture loop is running
        let frame = screen_impl::capture_now().ok().map(|f| f.jpeg_b64);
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
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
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
            orb_press,
            orb_toggle,
            orb_hide,
            orb_resize,
            orb_apply_visible,
            settings_open,
            draw::draw_submit,
            draw::draw_cancel,
            panel_open,
            app_quit,
            open_log_dir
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
            pipeline::spawn_interrupt_watcher(app.handle().clone());
            // panel + orb + settings windows; hotkeys from settings
            boot::log("setup: registering hotkeys");
            register_hotkeys(app.handle());
            let visible = settings::Settings::load().orb_visible;
            if visible {
                boot::log("setup: creating orb window");
                if let Err(e) = ensure_orb(app.handle()) {
                    boot::log(&format!("setup: orb skipped: {e}"));
                } else {
                    boot::log("setup: orb ok");
                }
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
