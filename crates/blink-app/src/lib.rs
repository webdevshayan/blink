//! Blink desktop shell — the native runtime (no Tauri, no WebView2).
//!
//! Modules:
//! - [`runtime`]: platform-agnostic core (config, state machine, ownership,
//!   annotation store, physics bookkeeping) — builds and tests everywhere.
//! - [`ipc`]: loopback-only JSON control server exposing the agent tool
//!   schema (§5) — std-only, builds and tests everywhere.
//! - [`paint`]: premultiplied-BGRA software rasterizer for the layered
//!   overlay windows — builds and tests everywhere.
//! - [`shell`]: the Win32 shell (layered windows, drag, Right-Alt lanes,
//!   global hooks) — Windows only.

pub mod ipc;
pub mod paint;
pub mod runtime;

#[cfg(windows)]
pub mod shell;

/// Bootstrap the native desktop shell.
#[cfg(windows)]
pub fn run() {
    shell::run();
}
