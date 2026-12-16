mod screen_impl;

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
}

impl Default for AppShared {
    fn default() -> Self {
        Self {
            session: Mutex::new(None),
            last_frame: Mutex::new(None),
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
    // stop any previous session (drop the lock before awaiting)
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
        // mirror frames into app state for chat-with-screen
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
        .invoke_handler(tauri::generate_handler![
            start_agent,
            stop_agent,
            resume_agent,
            pause_agent,
            steer_agent,
            chat_send,
            openrouter_validate,
            openrouter_models
        ])
        .setup(|app| {
            WebviewWindowBuilder::new(app, "panel", WebviewUrl::App("panel/index.html".into()))
                .title("Blink")
                .inner_size(430.0, 760.0)
                .min_inner_size(360.0, 560.0)
                .resizable(true)
                .always_on_top(true)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Blink");
}
