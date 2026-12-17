//! The bundled local ASR lane (zero setup): `whisper-server.exe` ships in
//! the installer resources (`bin/whisper/`) together with its model
//! (`models/ggml-base.bin`). The first mic use spawns it on 127.0.0.1:8761
//! and it is killed on app exit. No cloud, no key, no model-download step —
//! the user installs Blink and speaks.

use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

pub const PORT: u16 = 8761;
pub const BASE_URL: &str = "http://127.0.0.1:8761";
pub const MODEL_FILE: &str = "ggml-base.bin";

pub struct AsrState {
    child: Mutex<Option<tokio::process::Child>>,
}

impl Default for AsrState {
    fn default() -> Self {
        Self { child: Mutex::new(None) }
    }
}

/// `<resource>/bin` (the engine dir the Tauri bundle unpacks).
fn resource_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .resolve("bin", tauri::path::BaseDirectory::Resource)
        .ok()
}

/// `<resource>/models` (bundled fleet GGUFs + the whisper model).
fn resource_models_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .resolve("models", tauri::path::BaseDirectory::Resource)
        .ok()
}

fn resolve_bin(app: &AppHandle) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("BLINK_WHISPER_SERVER") {
        if !p.is_empty() && PathBuf::from(&p).is_file() {
            return Some(PathBuf::from(p));
        }
    }
    let rd = resource_dir(app)?;
    let exe = if cfg!(windows) { "whisper-server.exe" } else { "whisper-server" };
    let p = rd.join("whisper").join(exe);
    p.is_file().then_some(p)
}

fn resolve_model(app: &AppHandle) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("BLINK_WHISPER_MODEL") {
        if !p.is_empty() && PathBuf::from(&p).is_file() {
            return Some(PathBuf::from(p));
        }
    }
    let p = resource_models_dir(app)?.join(MODEL_FILE);
    p.is_file().then_some(p)
}

impl AsrState {
    fn child_alive(&self) -> bool {
        let mut guard = self.child.lock().unwrap();
        match guard.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Spawn-or-reuse the bundled whisper server; returns its `/inference`
    /// base URL. `Err` when the build does not bundle the ASR lane (then
    /// voice.rs falls back to cloud BYOK).
    pub async fn ensure_server(&self, app: &AppHandle) -> Result<String, String> {
        if self.child_alive() {
            return Ok(BASE_URL.to_string());
        }
        let exe = resolve_bin(app).ok_or("no bundled whisper-server")?;
        let model = resolve_model(app).ok_or("no bundled whisper model")?;
        let mut cmd = tokio::process::Command::new(&exe);
        cmd.args([
            "--host", "127.0.0.1",
            "--port", &PORT.to_string(),
            "-m", &model.display().to_string(),
            "-t", "4",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW — no console flash
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("whisper-server spawn failed: {e}"))?;
        *self.child.lock().unwrap() = Some(child);
        // the server loads the model BEFORE it starts listening, so a TCP
        // connect success is the readiness signal
        let started = std::time::Instant::now();
        loop {
            if started.elapsed() > std::time::Duration::from_secs(30) {
                self.stop();
                return Err("whisper-server did not open its port within 30s".into());
            }
            if self.child.lock().unwrap().as_mut().map(|c| matches!(c.try_wait(), Ok(Some(_)))).unwrap_or(true) {
                return Err("whisper-server exited immediately — bundled ASR unusable".into());
            }
            if tokio::net::TcpStream::connect(("127.0.0.1", PORT)).await.is_ok() {
                return Ok(BASE_URL.to_string());
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    }

    pub fn stop(&self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.start_kill();
        }
    }
}

/// Called from the Tauri exit handler (sync — start_kill only).
pub fn kill_all(app: &AppHandle) {
    if let Some(state) = app.try_state::<AsrState>() {
        state.stop();
    }
}

/// Convenience for voice.rs: ensure the bundled local server is up.
pub async fn ensure_local(app: &AppHandle) -> Result<String, String> {
    app.state::<AsrState>().ensure_server(app).await
}
