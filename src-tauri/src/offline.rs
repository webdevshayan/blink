//! Offline mode (§ offline mode): Tauri state + commands for the built-in
//! fleet. The engine is the bundled `llama-server` (resource `bin/`), the
//! models are the `blink_local::FLEET` GGUFs in `%APPDATA%/blink/models`.
//! When the settings provider is "offline" no cloud call is made anywhere:
//! the pipeline planner uses the tools expert, VLM grounding uses the vision
//! model, chat uses decision/vision — all on 127.0.0.1.

use blink_local::{Fleet, FleetRole, ModelStore, FLEET};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

pub struct OfflineState {
    /// resolved bundled engine (or BLINK_LLAMA_SERVER / PATH fallback)
    pub engine: Mutex<Option<PathBuf>>,
    pub fleet: Mutex<Option<Arc<Fleet>>>,
    /// the model store in use: bundled `<resource>/models` (installer ships
    /// the whole fleet — zero download step) or the user store fallback
    store: Mutex<Option<ModelStore>>,
}

impl Default for OfflineState {
    fn default() -> Self {
        Self { engine: Mutex::new(None), fleet: Mutex::new(None), store: Mutex::new(None) }
    }
}

impl OfflineState {
    /// env var → Tauri resource dir (`bin/llama-server(.exe)`) → PATH.
    pub fn resolve_engine(resource_dir: Option<PathBuf>) -> Option<PathBuf> {
        let exe = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
        let mut candidates = Vec::new();
        if let Ok(p) = std::env::var("BLINK_LLAMA_SERVER") {
            if !p.is_empty() {
                candidates.push(PathBuf::from(p));
            }
        }
        if let Some(rd) = resource_dir {
            candidates.push(rd.join("bin").join(exe));
        }
        blink_local::find_engine(&candidates)
    }

    /// Bundled models first: `<resource>/models` wins when it contains the
    /// decision model (the installer ships the whole fleet). Otherwise the
    /// classic user store (`%APPDATA%/blink/models`, download-on-demand).
    pub fn resolve_store(models_dir: Option<&PathBuf>) -> ModelStore {
        let user = ModelStore::new(ModelStore::default_dir());
        if let Some(md) = models_dir {
            let bundled = ModelStore::new(md);
            let decision = blink_local::default_for(blink_local::FleetRole::Decision);
            if bundled.is_downloaded(decision) {
                return bundled;
            }
        }
        user
    }

    /// The store resolved at setup (bundled → user fallback).
    pub fn store(&self) -> ModelStore {
        self.store
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| ModelStore::new(ModelStore::default_dir()))
    }

    /// Called once from setup with the resolved resource models dir.
    pub fn set_store(&self, store: ModelStore) {
        *self.store.lock().unwrap() = Some(store);
    }

    fn fleet(&self) -> Result<Arc<Fleet>, String> {
        let engine = self
            .engine
            .lock()
            .unwrap()
            .clone()
            .ok_or("offline engine not found — reinstall Blink, or set BLINK_LLAMA_SERVER to a llama-server binary")?;
        let mut guard = self.fleet.lock().unwrap();
        if let Some(f) = guard.as_ref() {
            return Ok(f.clone());
        }
        let f = Arc::new(Fleet::new(engine, self.store()));
        *guard = Some(f.clone());
        Ok(f)
    }
}

/// Ensure a role's server is running; returns its OpenAI-compatible `/v1`
/// base URL. The error text tells the user exactly which file to download.
pub async fn ensure_role(app: &AppHandle, role: FleetRole) -> Result<String, String> {
    let state = app.state::<OfflineState>();
    let fleet = state.fleet()?;
    fleet.ensure(role).await.map_err(|e| e.to_string())
}

/// The fleet's per-session auth token (issue #5): every fleet client must
/// send it as `Authorization: Bearer <key>`. Creates the `Fleet` lazily
/// (cheap, spawns nothing) so callers can pair it with `ensure_role`.
pub fn fleet_api_key(app: &AppHandle) -> Result<String, String> {
    let state = app.state::<OfflineState>();
    let fleet = state.fleet()?;
    Ok(fleet.api_key().to_string())
}

/// Fleet inventory for the (bundled) fleet: catalog × store status.
#[tauri::command]
pub async fn offline_list(state: State<'_, OfflineState>) -> Result<serde_json::Value, String> {
    let store = state.store();
    let models: Vec<serde_json::Value> = FLEET
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "role": m.role,
                "label": m.label,
                "params": m.params,
                "mb": m.total_mb(),
                "license": m.license,
                "core": m.core,
                "default": m.default,
                "downloaded": store.is_downloaded(m),
            })
        })
        .collect();
    let core_ready = FLEET.iter().filter(|m| m.core).all(|m| store.is_downloaded(m));
    let engine = state.engine.lock().unwrap().is_some();
    Ok(json!({
        "models": models,
        "core_ready": core_ready,
        "engine": engine,
        "dir": store.dir.display().to_string(),
    }))
}

/// Download one fleet entry (GGUF + mmproj twin) with resumable HTTP and
/// SHA-256 verification, streaming progress to the UI.
#[tauri::command]
pub async fn offline_download(app: AppHandle, id: String) -> Result<(), String> {
    let m = FLEET.iter().find(|m| m.id == id).ok_or_else(|| format!("unknown fleet model {id}"))?;
    let store = app.state::<OfflineState>().store();
    let app2 = app.clone();
    let id2 = id.clone();
    let path = blink_local::download_model(&store, m, move |done, total| {
        let _ = app2.emit(
            "blink://event",
            json!({"kind": "offline-dl", "model": id2, "done": done, "total": total}),
        );
    })
    .await
    .map_err(|e| e.to_string())?;
    let _ = app.emit(
        "blink://event",
        json!({"kind": "offline-dl-done", "model": id, "path": path.display().to_string()}),
    );
    Ok(())
}

/// Delete a downloaded fleet model (both GGUF and mmproj twin).
#[tauri::command]
pub async fn offline_delete(app: AppHandle, id: String) -> Result<(), String> {
    let m = FLEET.iter().find(|m| m.id == id).ok_or_else(|| format!("unknown fleet model {id}"))?;
    let store = app.state::<OfflineState>().store();
    for p in [Some(store.gguf_path(m)), store.mmproj_path(m)].into_iter().flatten() {
        if p.exists() {
            std::fs::remove_file(&p).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Warm up a role's server and time one tiny completion — the "亲测" button:
/// proves the engine really runs on this machine and reports the latency.
#[tauri::command]
pub async fn offline_test(app: AppHandle, role: String) -> Result<serde_json::Value, String> {
    let fleet_role = match role.as_str() {
        "decision" => FleetRole::Decision,
        "tools" => FleetRole::Tools,
        "vision" => FleetRole::Vision,
        "judge" => FleetRole::Judge,
        "expert" => FleetRole::Expert,
        other => return Err(format!("unknown fleet role {other}")),
    };
    let url = ensure_role(&app, fleet_role).await?;
    let key = fleet_api_key(&app)?;
    let started = std::time::Instant::now();
    let http = reqwest::Client::new();
    let messages = json!([
        {"role": "user", "content": "Reply with exactly: OK"}
    ]);
    let msg = blink_local::chat_once(&http, &url, Some(&key), messages, None, 16)
        .await
        .map_err(|e| e.to_string())?;
    let ms = started.elapsed().as_millis() as u64;
    let reply = msg.get("content").and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
    Ok(json!({"role": role, "ms": ms, "reply": reply.trim(), "url": url}))
}

/// Kill every fleet server (Models tab button; also run on app exit).
#[tauri::command]
pub async fn offline_stop_all(app: AppHandle) -> Result<(), String> {
    let state = app.state::<OfflineState>();
    if let Some(f) = state.fleet.lock().unwrap().as_ref() {
        f.stop_all();
    }
    Ok(())
}

/// Called from the Tauri exit handler (sync — start_kill only).
pub fn kill_all(app: &AppHandle) {
    if let Some(state) = app.try_state::<OfflineState>() {
        if let Some(f) = state.fleet.lock().unwrap().as_ref() {
            f.stop_all();
        }
    }
}
