//! Blink entrypoint. A real desktop app: one GPU-rendered window, no
//! console subsystem on Windows (windows_subsystem = "windows"), errors
//! logged to %APPDATA%\blink\blink.log instead of stdout.

#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    if let Err(e) = blink_app::run() {
        blink_app::log_error(&format!("eframe exited with an error: {e}"));
    }
}
