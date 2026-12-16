//! Agent control server (std-only, spec §5).
//!
//! The Tauri version exposed the agent tool schema as tauri commands over the
//! webview bridge. The native shell replaces that bridge with a loopback-only
//! JSON server: one `POST /` carrying `{"method": "...", "params": {...}}`,
//! answered with `{"ok": true, ...}` or `{"ok": false, "error": "..."}`.
//! No external runtime, no HTTP framework — a hand-rolled request loop on
//! `std::net::TcpListener`, bound to 127.0.0.1 so nothing off-host can reach
//! the Orb.
//!
//! Methods (parity with the tauri command surface):
//! `annotate`, `orb_move`, `orb_state`, `orb_click`, `orb_park`,
//! `orb_reset_position`, `task_complete`, `annotations_clear`,
//! `annotations_clear_user`, `get_config`, `apply_feel`,
//! `set_window_collision`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use blink_annotate::Annotation;
use blink_orb::config::OrbFeelOverride;
use blink_orb::state::OrbState;
use serde_json::{json, Value};

use crate::runtime::{Event, OrbRuntime, Shared};
use blink_orb::events::OrbStatePayload;

/// Default loopback port; kept stable so agent integrations can pin it.
pub const DEFAULT_PORT: u16 = 7777;

/// One request outcome: a JSON reply plus an optional thing to paint.
#[derive(Debug)]
pub struct IpcOutcome {
    pub reply: Value,
    pub paint: Option<Event>,
}

impl IpcOutcome {
    fn reply(v: Value) -> Self {
        Self { reply: v, paint: None }
    }
    fn paint(v: Value, ev: Event) -> Self {
        Self { reply: v, paint: Some(ev) }
    }
}

/// Handle one decoded request against the runtime. Pure + testable.
pub fn dispatch(rt: &mut OrbRuntime, method: &str, params: &Value) -> Result<IpcOutcome, String> {
    match method {
        "annotate" => {
            let primitive: Annotation = serde_json::from_value(
                params.get("primitive").cloned().unwrap_or(Value::Null),
            )
            .map_err(|e| format!("primitive: {e}"))?;
            let task_id = params.get("task_id").and_then(|v| v.as_str()).map(String::from);
            let user_drawn = params.get("user_drawn").and_then(|v| v.as_bool());
            let id = rt.cmd_annotate(primitive, task_id, user_drawn)?;
            Ok(IpcOutcome::reply(json!({ "ok": true, "id": id })))
        }
        "orb_move" => {
            let x = num(params, "x")?;
            let y = num(params, "y")?;
            let tween_ms = params.get("tween_ms").and_then(|v| v.as_u64()).map(|v| v as u32);
            let generation = rt.cmd_orb_move(x, y, tween_ms)?;
            Ok(IpcOutcome::paint(
                json!({ "ok": true, "generation": generation }),
                Event::OrbState(OrbStatePayload {
                    state: OrbState::Acting,
                    reason: "agent-move".into(),
                }),
            ))
        }
        "orb_state" => {
            let state: OrbState = serde_json::from_value(
                params.get("state").cloned().unwrap_or(Value::Null),
            )
            .map_err(|e| format!("state: {e}"))?;
            let reason = params.get("reason").and_then(|v| v.as_str()).map(String::from);
            let ev = rt.cmd_orb_state(state, reason)?;
            Ok(IpcOutcome::paint(
                json!({ "ok": true, "state": ev.to }),
                Event::OrbState(OrbStatePayload { state: ev.to, reason: ev.reason }),
            ))
        }
        "orb_click" => {
            let x = num(params, "x")?;
            let y = num(params, "y")?;
            let (monitor, lx, ly) = rt.cmd_orb_click(x, y)?;
            Ok(IpcOutcome::paint(
                json!({ "ok": true }),
                Event::Ripple { monitor, x: lx, y: ly },
            ))
        }
        "orb_park" => {
            let generation = rt.cmd_orb_park()?;
            Ok(IpcOutcome::reply(json!({ "ok": true, "generation": generation })))
        }
        "orb_reset_position" => {
            let (x, y) = rt.cmd_orb_reset_position()?;
            Ok(IpcOutcome::reply(json!({ "ok": true, "x": x, "y": y })))
        }
        "task_complete" => {
            let task_id = params
                .get("task_id")
                .and_then(|v| v.as_str())
                .ok_or("task_id is required")?
                .to_string();
            let cleared = rt.cmd_task_complete(&task_id);
            Ok(IpcOutcome::reply(json!({ "ok": true, "cleared": cleared })))
        }
        "annotations_clear" => {
            let task_id = params.get("task_id").and_then(|v| v.as_str()).map(String::from);
            let cleared = rt.cmd_annotations_clear(task_id.as_deref(), false);
            Ok(IpcOutcome::reply(json!({ "ok": true, "cleared": cleared })))
        }
        "annotations_clear_user" => {
            let cleared = rt.cmd_annotations_clear(None, true);
            Ok(IpcOutcome::reply(json!({ "ok": true, "cleared": cleared })))
        }
        "get_config" => Ok(IpcOutcome::reply(
            serde_json::to_value(rt.get_config()).map_err(|e| e.to_string())?,
        )),
        "apply_feel" => {
            let over: OrbFeelOverride = serde_json::from_value(
                params.get("over").cloned().unwrap_or(Value::Null),
            )
            .map_err(|e| format!("over: {e}"))?;
            let orb = rt.cmd_apply_feel(over)?;
            Ok(IpcOutcome::reply(json!({ "ok": true, "orb": orb })))
        }
        "set_window_collision" => {
            let enabled = params
                .get("enabled")
                .and_then(|v| v.as_bool())
                .ok_or("enabled is required")?;
            let orb = rt.cmd_set_window_collision(enabled);
            Ok(IpcOutcome::reply(json!({ "ok": true, "orb": orb })))
        }
        other => Err(format!("unknown method {other:?}")),
    }
}

fn num(params: &Value, key: &str) -> Result<f64, String> {
    params
        .get(key)
        .and_then(|v| v.as_f64())
        .ok_or_else(|| format!("{key} (number) is required"))
}

/// Serve loopback control connections forever. Events the shell must paint
/// go through `paint_tx`; replies go straight to the socket.
pub fn serve(shared: Shared, paint_tx: Sender<Event>, port: u16) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(_) => continue,
        };
        let shared = Arc::clone(&shared);
        let paint_tx = paint_tx.clone();
        std::thread::spawn(move || handle_conn(stream, shared, paint_tx));
    }
    Ok(())
}

fn handle_conn(mut stream: TcpStream, shared: Shared, paint_tx: Sender<Event>) {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut body_start = 0usize;
    let mut content_len: Option<usize> = None;
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if content_len.is_none() {
                    if let Some(pos) = find_header_end(&buf) {
                        body_start = pos;
                        content_len = parse_content_length(&buf[..pos]);
                    }
                }
                match content_len {
                    Some(len) if buf.len() >= body_start + len => break,
                    None if buf.len() > 1 << 20 => break,
                    _ => {}
                }
            }
            Err(_) => break,
        }
    }
    let body = &buf[body_start.min(buf.len())..];
    let body = std::str::from_utf8(body).unwrap_or("");
    let (reply, paint) = match serde_json::from_str::<Value>(body) {
        Ok(v) => {
            let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
            let params = v.get("params").cloned().unwrap_or(json!({}));
            let mut rt = match shared.lock() {
                Ok(r) => r,
                Err(_) => return,
            };
            match dispatch(&mut rt, &method, &params) {
                Ok(out) => (out.reply, out.paint),
                Err(e) => (json!({ "ok": false, "error": e }), None),
            }
        }
        Err(e) => (json!({ "ok": false, "error": format!("bad json: {e}") }), None),
    };
    if let Some(ev) = paint {
        let _ = paint_tx.send(ev);
    }
    let payload = serde_json::to_string(&reply).unwrap_or_else(|_| "{\"ok\":false}".into());
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(payload.as_bytes());
    let _ = stream.flush();
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn parse_content_length(head: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(head).ok()?;
    for line in text.split("\r\n") {
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::MonitorInfo;
    use std::path::Path;

    fn rt() -> OrbRuntime {
        OrbRuntime::load(Path::new("/tmp/blink-test-config.toml"))
    }

    #[test]
    fn annotate_roundtrip() {
        let mut r = rt();
        let out = dispatch(&mut r, "annotate", &json!({ "primitive": { "kind": "clear" } }))
            .expect("clear works");
        assert_eq!(out.reply["ok"], json!(true));
    }

    #[test]
    fn orb_move_outside_desktop_is_rejected() {
        let mut r = rt();
        let err = dispatch(&mut r, "orb_move", &json!({ "x": 9e6, "y": 9e6 })).unwrap_err();
        assert!(err.contains("outside the desktop"), "{err}");
    }

    #[test]
    fn orb_move_after_set_monitors_tweens() {
        let mut r = rt();
        r.set_monitors(vec![MonitorInfo {
            index: 0,
            x: 0.0,
            y: 0.0,
            w: 2560.0,
            h: 1440.0,
            scale: 1.0,
        }]);
        let out = dispatch(&mut r, "orb_move", &json!({ "x": 100.0, "y": 100.0 })).expect("in-bounds");
        assert_eq!(out.reply["ok"], json!(true));
        match out.paint {
            Some(Event::OrbState(p)) => assert_eq!(p.state, OrbState::Acting),
            other => panic!("expected paint, got {other:?}"),
        }
    }

    #[test]
    fn orb_click_paints_a_ripple() {
        let mut r = rt();
        r.set_monitors(vec![MonitorInfo {
            index: 0,
            x: 0.0,
            y: 0.0,
            w: 2560.0,
            h: 1440.0,
            scale: 1.0,
        }]);
        let out = dispatch(&mut r, "orb_click", &json!({ "x": 40.0, "y": 60.0 })).expect("in-bounds");
        match out.paint {
            Some(Event::Ripple { monitor, x, y }) => {
                assert_eq!(monitor, 0);
                assert_eq!((x, y), (40.0, 60.0));
            }
            other => panic!("expected ripple, got {other:?}"),
        }
    }

    #[test]
    fn unknown_method_is_an_error() {
        let mut r = rt();
        assert!(dispatch(&mut r, "hax", &json!({})).is_err());
    }

    #[test]
    fn content_length_parsing() {
        let head = b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 42\r\n\r\n";
        assert_eq!(parse_content_length(head), Some(42));
    }
}
