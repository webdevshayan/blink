//! The Right-Alt reverse-annotation lane (Visual Layer Addendum Phase 2):
//! hold Right-Alt to draw a frame over the screen; on release Blink captures
//! the region and hands it to the agent as a "look here" steer, or pre-fills
//! the panel composer when no session is running.
//!
//! The draw surface is a temporary transparent window created on demand and
//! destroyed on submit/cancel — the v0.5 architecture keeps NO permanent
//! full-screen overlay (that was the WebView2 memory hog a858451 killed).

use crate::placement::{self, MonitorRect};
use device_query::DeviceQuery;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

/// The monitor the draw session happens on (the one under the cursor at
/// hotkey press). Held in AppShared so `draw_submit` can convert
/// monitor-local logical drag coords into virtual-desktop physical px.
#[derive(Debug, Clone, Copy)]
pub struct DrawSession {
    pub monitor_idx: usize,
    pub monitor: MonitorRect,
}

/// Open the temporary draw window on the monitor under the cursor.
pub fn open_draw_window(app: &AppHandle) -> Result<(), String> {
    if app.get_webview_window("draw").is_some() {
        return Ok(()); // already drawing
    }
    let monitors = crate::monitor_rects();
    let cursor = device_query::DeviceState::new().get_mouse().coords;
    let idx = placement::route(cursor.0 as f64, cursor.1 as f64, &monitors)
        .ok_or_else(|| "no monitor found for draw session".to_string())?;
    let m = monitors[idx];
    let scale = if m.scale <= 0.0 { 1.0 } else { m.scale };
    {
        let state = app.state::<crate::AppShared>();
        *state.draw.lock().unwrap() = Some(DrawSession { monitor_idx: idx, monitor: m });
    }
    let win = WebviewWindowBuilder::new(app, "draw", WebviewUrl::App("draw/index.html".into()))
        .title("Blink draw")
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .shadow(false)
        .inner_size(m.w as f64 / scale, m.h as f64 / scale)
        .build()
        .map_err(|e| e.to_string())?;
    // Explicit physical placement on the session monitor (§2.5/§6.4).
    let _ = win.set_position(tauri::PhysicalPosition::new(m.x as i32, m.y as i32));
    Ok(())
}

/// Close the draw window and clear the session.
pub fn close_draw(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("draw") {
        let _ = w.close();
    }
    let state = app.state::<crate::AppShared>();
    *state.draw.lock().unwrap() = None;
}

/// Submit: monitor-local logical drag rect -> virtual-desktop physical rect
/// -> capture + crop -> "look here" handoff (steer when a session is active,
/// event-bus emission + log otherwise; v0.6.0 removed the panel composer).
#[tauri::command]
pub async fn draw_submit(
    app: AppHandle,
    state: tauri::State<'_, crate::AppShared>,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
) -> Result<(), String> {
    let session = state.draw.lock().unwrap().take();
    let Some(s) = session else {
        return Ok(());
    };
    let m = s.monitor;
    let scale = if m.scale <= 0.0 { 1.0 } else { m.scale };
    let (lx, ly, lw, lh) = placement::normalize_rect(x1, y1, x2, y2);
    let (px, py) = placement::local_to_physical(lx, ly, &m);
    let (px, py, pw, ph) =
        placement::clamp_rect_into(px, py, lw * scale, lh * scale, &m);
    let monitor_idx = s.monitor_idx;
    let cap = tauri::async_runtime::spawn_blocking(move || {
        crate::screen_impl::capture_region(monitor_idx, (px, py, pw, ph))
    })
    .await
    .map_err(|e| e.to_string())??;
    close_draw(&app);

    let note = format!(
        "look here: user highlighted region x={:.0} y={:.0} w={:.0} h={:.0} on monitor {} (screenshot: {})",
        px, py, pw, ph, monitor_idx, cap.path
    );
    let active = {
        let guard = state.session.lock().unwrap();
        guard.is_some()
    };
    if active {
        // Steer the running loop: the next planner call sees the user turn.
        if let Some(h) = state.session.lock().unwrap().as_ref() {
            h.steer.lock().unwrap().push(note.clone());
        }
    } else {
        // v0.6.0 is orb-only (panel/settings removed by user directive): no
        // composer to pre-fill, so the handoff rides the event bus for the orb
        // UI and is logged so the capture is never silently dropped.
        crate::boot::log(&format!("draw_submit: no active session; {}", note));
        let _ = app.emit(
            "blink://look-here",
            serde_json::json!({
                "path": cap.path,
                "width": cap.width,
                "height": cap.height,
                "note": note,
            }),
        );
    }
    Ok(())
}

/// Cancel: close the draw window, no capture.
#[tauri::command]
pub async fn draw_cancel(
    app: AppHandle,
    state: tauri::State<'_, crate::AppShared>,
) -> Result<(), String> {
    {
        let mut guard = state.draw.lock().unwrap();
        *guard = None;
    }
    if let Some(w) = app.get_webview_window("draw") {
        let _ = w.close();
    }
    Ok(())
}
