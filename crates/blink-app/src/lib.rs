//! Blink — the real desktop app (no Tauri, no WebView2, no console window).
//!
//! One eframe/egui window hosts everything:
//! - the **Orb stage**: a canvas where the Orb lives, drags and throws with
//!   the pure-crate physics (momentum, friction, edge bounces);
//! - the **annotation canvas**: agent primitives from the loopback control
//!   server plus the user's own freehand lane;
//! - the **settings rail**: live feel sliders, collision mode, persistence.
//!
//! The agent drives the Orb exactly like before: the loopback-only JSON
//! server (`crate::ipc`, 127.0.0.1:7777) exposes the same tool schema the
//! tauri commands once served - now token-protected per repo issue #5
//! (per-session bearer token in process memory, loopback-only bind guard,
//! rate limit + request size cap, all fail closed). No webview, no hidden
//! windows, no console.

pub mod ipc;
pub mod runtime;
pub mod shell;

/// Bootstrap the desktop app. Errors go to a log file — the release build
/// has no console to print to.
pub fn run() -> Result<(), String> {
    shell::run()
}

/// Append an error line to the Blink log next to the config file.
pub fn log_error(msg: &str) {
    let dir = std::env::var("APPDATA")
        .map(|d| std::path::PathBuf::from(d).join("blink"))
        .unwrap_or_else(|_| std::env::temp_dir().join("blink"));
    let _ = std::fs::create_dir_all(&dir);
    let line = format!(
        "[{}] {msg}\n",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("blink.log"))
    {
        let _ = f.write_all(line.as_bytes());
    }
}
