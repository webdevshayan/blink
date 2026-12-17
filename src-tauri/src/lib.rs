mod asr;
mod boot;
mod offline;
mod pipeline;
mod physics;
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
}

impl Default for AppShared {
    fn default() -> Self {
        Self {
            session: Mutex::new(None),
            scale: Mutex::new(1.0),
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
    let (mw, mh, _, _, msc) = primary_monitor();
    let x = if s.orb_x > 0.0 {
        (s.orb_x / msc).min((mw as f64 - size).max(0.0)).max(0.0)
    } else {
        (mw as f64 - size - 30.0).max(0.0)
    };
    let y = if s.orb_y > 0.0 {
        (s.orb_y / msc).min((mh as f64 - size).max(0.0)).max(0.0)
    } else {
        (mh as f64 - size - 30.0).max(0.0)
    };
    WebviewWindowBuilder::new(app, "orb", WebviewUrl::App("orb/index.html".into()))
        .title("Blink orb")
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .focused(false)
        .shadow(false)
        .position(x, y)
        .inner_size(size, size)
        .build()
        .map_err(|e| e.to_string())
}

/// The Settings desktop app was REMOVED (v0.6.0 — user directive): Blink is
/// the orb and nothing else. All configuration is either automatic (bundled
/// fleet + whisper, offline-first) or lives in %APPDATA%/blink/settings.json
/// for power users to hand-edit.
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
                        // the panel window is gone (v0.6.0 orb-only): expand
                        // the orb card instead
                        if let Some(w) = app.get_webview_window("orb") {
                            let _ = w.show();
                            let _ = w.emit("blink://orb-expand", true);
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

// ---------------- orb ----------------

/// Left-press on the orb: start the OS drag loop. When it returns, decide
/// click-vs-drag: unchanged position = click → the frontend expands the
/// input card; either way persist the resting position (physical px).
/// Returns `true` when the gesture was a click.
#[tauri::command]
async fn orb_press(app: AppHandle) -> Result<bool, String> {
    let Some(w) = app.get_webview_window("orb") else {
        return Ok(false);
    };
    let before = w.outer_position().map_err(|e| e.to_string())?;

    // §2.4 USER-DRAG ALWAYS WINS: kill any in-flight agent glide (tween or
    // throw) before the OS drag takes over the window.
    cancel_current_glide();

    // §2.3 throw: sample the OS drag while it runs, estimate release velocity
    // from the last ~120 ms, and glide when the flick clears the threshold.
    let drag_w = w.clone();
    let samples = std::sync::Arc::new(std::sync::Mutex::new(physics::SampleBuffer::default()));
    let sampler_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sampler = {
        let samples = samples.clone();
        let stop = sampler_stop.clone();
        std::thread::spawn(move || {
            let mut last_pos: Option<(i32, i32)> = None;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(pos) = drag_w.outer_position() {
                    if Some((pos.x, pos.y)) != last_pos {
                        last_pos = Some((pos.x, pos.y));
                        let now = std::time::Instant::now();
                        let mut buf = samples.lock().unwrap();
                        buf.push(physics::Sample {
                            t_ms: now.elapsed().as_millis() as u64,
                            x: pos.x as f64,
                            y: pos.y as f64,
                        });
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
        })
    };

    w.start_dragging().map_err(|e| e.to_string())?;
    sampler_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = sampler.join();

    let after = w.outer_position().unwrap_or(before);
    let clicked = after == before;
    let cfg = settings::Settings::load();
    let thrown = {
        let (vx, vy) = samples.lock().unwrap().velocity().unwrap_or((0.0, 0.0));
        physics::should_throw(vx, vy, &physics::ThrowConfig {
            friction: cfg.friction,
            restitution: cfg.restitution,
            throw_threshold: cfg.throw_threshold,
            rest_threshold: cfg.rest_threshold,
        })
    };

    if thrown {
        // Glide in a background thread: the command returns immediately (the
        // click semantics stay untouched) and the rest position is persisted
        // when the physics stops (§2.6 persistence, physical px).
        let glide_w = w.clone();
        let start = (after.x as f64, after.y as f64);
        let (vx, vy) = samples.lock().unwrap().velocity().unwrap_or((0.0, 0.0));
        let bounds = physics_desktop_bounds();
        let pcfg = physics::ThrowConfig {
            friction: cfg.friction,
            restitution: cfg.restitution,
            throw_threshold: cfg.throw_threshold,
            rest_threshold: cfg.rest_threshold,
        };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        cancel_current_glide();
        register_glide(stop.clone());
        std::thread::spawn(move || {
            // cooperative stop: bail out the moment a user grab cancels us
            let (rest, _steps) = {
                let mut cur = start;
                let mut vel = (vx, vy);
                let mut done = (start, 0usize);
                for _ in 0..900 {
                    if stop.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    let (np, nv, _b) = physics::step(cur, vel, 1000.0 / 60.0, &bounds, &pcfg);
                    let _ = glide_w.set_position(tauri::PhysicalPosition::new(
                        np.0.round() as i32,
                        np.1.round() as i32,
                    ));
                    cur = np;
                    vel = nv;
                    if physics::speed(nv.0, nv.1) < pcfg.rest_threshold {
                        done = (np, 1);
                        break;
                    }
                }
                done
            };
            let _ = glide_w.set_position(tauri::PhysicalPosition::new(
                rest.0.round() as i32,
                rest.1.round() as i32,
            ));
            let mut s = settings::Settings::load();
            s.orb_x = rest.0;
            s.orb_y = rest.1;
            let _ = s.save();
        });
        return Ok(clicked);
    }

    let mut s = cfg;
    s.orb_x = after.x as f64;
    s.orb_y = after.y as f64;
    let _ = s.save();
    Ok(clicked)
}

/// Monitor rectangles for the throw clamp (§2.3 reflect off every screen
/// edge; §2.6 the orb never escapes the virtual desktop). Independent of
/// placement.rs on purpose: this branch wires physics only.
/// The currently running orb glide (agent orb_move tween or throw glide).
/// §2.4 USER-DRAG ALWAYS WINS: orb_press cancels whatever glide is in flight
/// within one sampler tick (~16 ms, well inside the 50 ms budget) before the
/// OS drag takes the window.
static CURRENT_GLIDE: std::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
    std::sync::Mutex::new(None);

fn cancel_current_glide() {
    if let Ok(guard) = CURRENT_GLIDE.lock() {
        if let Some(flag) = guard.as_ref() {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

fn register_glide(flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    if let Ok(mut guard) = CURRENT_GLIDE.lock() {
        *guard = Some(flag);
    }
}

/// §2.2 agent orb_move: glide the orb window to (tx, ty) physical virtual-
/// desktop px over ~`ms` (default 220 ms, inside the 150-250 ms tween band)
/// with smoothstep ease-in-out. Interruptible every frame via the §2.4
/// cancel flag; runs on its own thread so the action critical path (the
/// time-to-first-action budget) is never blocked — visual-only by law.
pub fn orb_glide_to(app: &AppHandle, tx: f64, ty: f64, ms: f64) {
    let Some(w) = app.get_webview_window("orb") else {
        return;
    };
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    cancel_current_glide();
    register_glide(stop.clone());
    let start = match w.outer_position() {
        Ok(p) => (p.x as f64, p.y as f64),
        Err(_) => return,
    };
    let frames = physics::tween_frames(ms);
    std::thread::spawn(move || {
        for i in 1..=frames {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let t = i as f64 / frames as f64;
            let k = physics::ease_in_out(t);
            let x = start.0 + (tx - start.0) * k;
            let y = start.1 + (ty - start.1) * k;
            let _ = w.set_position(tauri::PhysicalPosition::new(
                x.round() as i32,
                y.round() as i32,
            ));
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    });
}

fn physics_desktop_bounds() -> Vec<physics::Rect> {
    match xcap::Monitor::all() {
        Ok(mons) => mons
            .iter()
            .map(|m| physics::Rect {
                x: m.x().unwrap_or(0) as i64,
                y: m.y().unwrap_or(0) as i64,
                w: m.width().unwrap_or(1280) as i64,
                h: m.height().unwrap_or(800) as i64,
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Expand/collapse the orb into the input card (autoresize textarea + mic
/// + live screen/audio lanes + task feed). Sizes are logical; the window
/// is repositioned to stay fully on-screen.
#[tauri::command]
async fn orb_expand(app: AppHandle, expand: bool) -> Result<(), String> {
    let Some(w) = app.get_webview_window("orb") else {
        return Ok(());
    };
    if !expand {
        let s = settings::Settings::load();
        let size = (s.orb_size_px.max(44.0) + 96.0).clamp(140.0, 220.0);
        let _ = w.set_size(tauri::LogicalSize::new(size, size));
        let _ = w.set_focusable(false);
        return Ok(());
    }
    let (mw, mh, _, _, msc) = primary_monitor();
    let (ew, eh) = (430.0f64, 600.0f64);
    let _ = w.set_focusable(true);
    let _ = w.set_size(tauri::LogicalSize::new(ew, eh));
    // clamp so the card never spills off the monitor
    if let Ok(pos) = w.outer_position() {
        let max_x = (mw as f64 - ew * msc).max(0.0) as i32;
        let max_y = (mh as f64 - eh * msc).max(0.0) as i32;
        let nx = pos.x.min(max_x).max(0);
        let ny = pos.y.min(max_y).max(0);
        let _ = w.set_position(tauri::PhysicalPosition::new(nx, ny));
    }
    let _ = w.set_focus();
    Ok(())
}

/// One live screen frame for the orb's screen lane (JPEG base64). Cached
/// ~0.9 s so a 1.2 s poll loop never double-captures.
#[tauri::command]
async fn screen_preview() -> Result<String, String> {
    static LAST: std::sync::OnceLock<Mutex<Option<(std::time::Instant, String)>>> =
        std::sync::OnceLock::new();
    let cache = LAST.get_or_init(|| Mutex::new(None));
    {
        let g = cache.lock().unwrap();
        if let Some((t, b64)) = g.as_ref() {
            if t.elapsed() < std::time::Duration::from_millis(900) {
                return Ok(b64.clone());
            }
        }
    }
    let frame = tokio::task::spawn_blocking(|| screen_impl::capture_now().ok().map(|f| f.jpeg_b64))
        .await
        .map_err(|e| e.to_string())?
        .ok_or("no screen frame")?;
    *cache.lock().unwrap() = Some((std::time::Instant::now(), frame.clone()));
    Ok(frame)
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
        .manage(asr::AsrState::default())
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
            offline::offline_list,
            offline::offline_download,
            offline::offline_delete,
            offline::offline_test,
            offline::offline_stop_all,
            orb_press,
            orb_toggle,
            orb_hide,
            orb_expand,
            screen_preview,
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
            // bundled model store: the installer ships the whole fleet —
            // zero model-download step for the user
            let models = app.path().resolve("models", tauri::path::BaseDirectory::Resource).ok();
            let store = offline::OfflineState::resolve_store(models.as_ref());
            boot::log(&format!("setup: model store {}", store.dir.display()));
            app.state::<offline::OfflineState>().set_store(store);
            pipeline::spawn_interrupt_watcher(app.handle().clone());
            // THE orb window (v0.6.0 is orb-only: no panel, no settings app)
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
        // fleet + whisper servers must never outlive the app
        if let tauri::RunEvent::ExitRequested { .. } = event {
            offline::kill_all(app_handle);
            asr::kill_all(app_handle);
        }
    });
    boot::log("run: event loop ended");
}
