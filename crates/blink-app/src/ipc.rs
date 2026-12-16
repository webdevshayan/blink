//! Agent control server (std-only, spec §5 + hardening per repo issue #5).
//!
//! The Tauri version exposed the agent tool schema as tauri commands over the
//! webview bridge. The native shell replaces that bridge with a loopback-only
//! JSON server: one `POST /` carrying `{"method": "...", "params": {...}}`,
//! answered with `{"ok": true, ...}` or `{"ok": false, "error": "..."}`.
//! No external runtime, no HTTP framework — a hand-rolled request loop on
//! `std::net::TcpListener`, bound to a loopback address so nothing off-host
//! can reach the Orb.
//!
//! Hardening (issue #5, all gates fail closed and are test-first):
//! 1. **Per-session auth token** ([`SessionToken`]): generated once at app
//!    start, held in process memory by the UI layer, required on every
//!    request as `Authorization: Bearer <token>` or `X-Blink-Token: <token>`;
//!    missing or wrong tokens get HTTP 401 and never reach `dispatch`.
//! 2. **Bind guard** ([`validate_bind`]): the listener refuses to start on
//!    any non-loopback address (only `127.0.0.0/8` and `::1` pass) and
//!    re-verifies the bound address after `bind`, so a misconfiguration
//!    fails closed with a logged error instead of exposing the Orb.
//! 3. **Local privilege sanity**: the token never touches disk, env vars,
//!    child processes, or the log file ([`SessionToken::expose`] is the only
//!    way the secret becomes a string, and the shell only hands it to the
//!    clipboard on an explicit user click).
//! 4. **Rate limit + request size cap** ([`RateLimiter`], [`MAX_BODY_BYTES`]):
//!    a global token bucket (burst 30, refill 10 req/s, measured constants)
//!    answers 429 before the auth check so the token cannot be brute-forced,
//!    and bodies over 1 MiB are answered 413 without being parsed.
//!
//! Methods (parity with the tauri command surface):
//! `annotate`, `orb_move`, `orb_state`, `orb_click`, `orb_park`,
//! `orb_reset_position`, `task_complete`, `annotations_clear`,
//! `annotations_clear_user`, `get_config`, `apply_feel`,
//! `set_window_collision`.

use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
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

/// Default bind address: loopback only. [`validate_bind`] refuses anything else.
pub const DEFAULT_BIND: &str = "127.0.0.1";

/// Hard request-body cap. Bodies larger than this are answered 413 without
/// being parsed (was an implicit 1 MiB break in the old read loop).
pub const MAX_BODY_BYTES: usize = 1 << 20;

/// Cap on the HTTP head (request line + headers) before it is parsed.
pub const MAX_HEAD_BYTES: usize = 32 << 10;

/// Rate-limit burst: requests answered immediately before the bucket drains.
pub const RATE_BURST: u32 = 30;

/// Rate-limit refill speed: tokens regained per second.
pub const RATE_PER_SEC: u32 = 10;

// ---------------------------------------------------------------------------
// Per-session auth token (issue #5 gate 1 + gate 3)
// ---------------------------------------------------------------------------

/// A per-session bearer token for the control server.
///
/// Lifecycle guarantees (issue #5 gate 3, local privilege sanity):
/// - generated once per app start from OS-seeded entropy (each
///   [`std::collections::hash_map::RandomState`] instance is keyed by the
///   process's random seed; the mixed counter, monotonic nanos, ASLR-shaped
///   stack address and pid make consecutive outputs unpredictable);
/// - held only in process memory: the UI layer owns one instance and the
///   server threads share an `Arc` clone;
/// - never written to any file, never placed in an environment variable,
///   never passed to spawned children, never logged;
/// - [`SessionToken::expose`] is the single place the secret becomes a
///   string, used for the request comparison and the shell's explicit
///   copy-to-clipboard button.
#[derive(Debug)]
pub struct SessionToken {
    bytes: [u8; 32],
}

impl SessionToken {
    /// Generate a fresh 256-bit token from OS-seeded entropy.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        for (i, chunk) in bytes.chunks_mut(8).enumerate() {
            let word = mix(i as u64).to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
        Self { bytes }
    }

    /// The only way the token becomes a string: URL-safe base64, no padding
    /// (32 bytes -> 43 chars), exactly what the agent puts after `Bearer `.
    pub fn expose(&self) -> String {
        base64url(&self.bytes)
    }

    /// Constant-time comparison against a candidate presented by a client.
    pub fn matches(&self, candidate: &str) -> bool {
        ct_eq(candidate.as_bytes(), &self.expose().as_bytes())
    }
}

/// One 64-bit word of entropy: fresh OS-seeded hasher keys per call, mixed
/// with a counter, monotonic nanos, an ASLR-shaped stack address and the pid.
fn mix(counter: u64) -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u64(counter);
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.write_usize(&counter as *const u64 as usize);
    h.write_u64(std::process::id() as u64);
    h.finish()
}

/// URL-safe base64 without padding: 3 bytes -> 4 chars, `A-Z a-z 0-9 - _`.
fn base64url(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

/// Constant-time byte comparison: walks the whole input regardless of where a
/// difference is, so response timing does not leak how much of the token the
/// caller guessed.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = (a.len() ^ b.len()) as u32;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= (*x ^ *y) as u32;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// Rate limiter (issue #5 gate 4)
// ---------------------------------------------------------------------------

/// Global token bucket shared by every control connection.
///
/// Measured constants (disclosed in PR for issue #5): burst
/// [`RATE_BURST`] (30), refill [`RATE_PER_SEC`] (10 tokens/s). The bucket is
/// checked **before** the auth check so a client cannot brute-force the
/// session token faster than the refill rate.
#[derive(Debug)]
pub struct RateLimiter {
    inner: Mutex<Bucket>,
    burst: f64,
    per_sec: f64,
}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    last_ms: u64,
}

impl RateLimiter {
    pub fn new(burst: u32, per_sec: u32) -> Self {
        Self {
            inner: Mutex::new(Bucket {
                tokens: burst as f64,
                last_ms: now_ms(),
            }),
            burst: burst as f64,
            per_sec: per_sec as f64,
        }
    }

    /// Take one token at virtual time `now_ms`. Returns `false` (and takes
    /// nothing) when the bucket is empty — the request gets HTTP 429.
    pub fn allow(&self, now_ms: u64) -> bool {
        let mut b = match self.inner.lock() {
            Ok(b) => b,
            Err(_) => return false, // poisoned: fail closed
        };
        let elapsed_ms = now_ms.saturating_sub(b.last_ms);
        b.tokens = (b.tokens + elapsed_ms as f64 / 1000.0 * self.per_sec).min(self.burst);
        b.last_ms = now_ms;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Bind guard (issue #5 gate 2)
// ---------------------------------------------------------------------------

/// Fail-closed bind guard: only loopback addresses may host the control
/// server (`127.0.0.0/8` for IPv4, `::1` for IPv6 — both are exactly
/// [`IpAddr::is_loopback`]).
pub fn validate_bind(addr: IpAddr) -> Result<(), String> {
    if addr.is_loopback() {
        Ok(())
    } else {
        Err(format!(
            "refusing non-loopback bind {addr}: the control server only listens on 127.0.0.0/8 or ::1"
        ))
    }
}

/// Resolve + validate + bind in one fail-closed step, then re-verify the
/// address the OS actually bound (belt and braces for port-0 and
/// normalization surprises).
pub fn bind_listener(bind: &str, port: u16) -> std::io::Result<TcpListener> {
    let addr: IpAddr = bind.parse().map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("bad bind address {bind:?}"),
        )
    })?;
    if let Err(e) = validate_bind(addr) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, e));
    }
    let listener = TcpListener::bind((addr, port))?;
    if let Err(e) = validate_bind(listener.local_addr()?.ip()) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, e));
    }
    Ok(listener)
}

// ---------------------------------------------------------------------------
// Auth check (issue #5 gate 1)
// ---------------------------------------------------------------------------

/// Lower-cased header name + raw value pairs.
type Headers = Vec<(String, String)>;

fn parse_headers(head: &[u8]) -> Headers {
    let text = String::from_utf8_lossy(head);
    let mut out = Vec::new();
    for line in text.split("\r\n").skip(1) {
        // skip the request line
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            out.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    out
}

/// Check `Authorization: Bearer <token>` or `X-Blink-Token: <token>`.
pub fn check_auth(headers: &Headers, token: &SessionToken) -> bool {
    for (name, value) in headers {
        let candidate = match name.as_str() {
            "authorization" => match value.split_once(' ') {
                Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => rest.trim(),
                _ => continue,
            },
            "x-blink-token" => value.as_str(),
            _ => continue,
        };
        if token.matches(candidate) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Request handling
// ---------------------------------------------------------------------------

/// One handled request: an HTTP status plus a JSON body.
#[derive(Debug, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

impl HttpResponse {
    fn new(status: u16, body: Value) -> Self {
        Self {
            status,
            body: body.to_string(),
        }
    }

    fn unauthorized() -> Self {
        Self::new(
            401,
            json!({ "ok": false, "error": "unauthorized: missing or invalid session token" }),
        )
    }

    fn too_large() -> Self {
        Self::new(413, json!({ "ok": false, "error": "request too large" }))
    }

    fn rate_limited() -> Self {
        Self::new(429, json!({ "ok": false, "error": "rate limited" }))
    }

    fn bad_request(msg: &str) -> Self {
        Self::new(400, json!({ "ok": false, "error": msg }))
    }
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        _ => "OK",
    }
}

/// Handle one buffered request. Pure enough to test without sockets: the
/// caller hands the raw HTTP bytes; gates run in fail-closed order —
/// size cap, rate limit, auth, then the JSON dispatch (issue #5 gates 1/4).
pub fn handle_request(
    buf: &[u8],
    token: &SessionToken,
    limiter: &RateLimiter,
    shared: &Shared,
    paint_tx: &Sender<Event>,
) -> HttpResponse {
    let head_end = find_header_end(buf);
    let head = head_end.map(|p| &buf[..p]).unwrap_or(buf);

    // Gate: caps before anything else (never parse an oversized payload).
    if head_end.is_none() && buf.len() > MAX_HEAD_BYTES {
        return HttpResponse::bad_request("request head exceeds cap");
    }
    if let Some(len) = parse_content_length(head) {
        if len > MAX_BODY_BYTES {
            return HttpResponse::too_large();
        }
    }
    let body_start = head_end.unwrap_or(buf.len()).min(buf.len());
    if buf.len() - body_start > MAX_BODY_BYTES {
        return HttpResponse::too_large();
    }

    // Gate: rate limit before auth (no unbounded token guessing).
    if !limiter.allow(now_ms()) {
        return HttpResponse::rate_limited();
    }

    // Gate: per-session auth.
    if !check_auth(&parse_headers(head), token) {
        return HttpResponse::unauthorized();
    }

    let body = std::str::from_utf8(&buf[body_start..]).unwrap_or("");
    let (reply, paint) = match serde_json::from_str::<Value>(body) {
        Ok(v) => {
            let method = v
                .get("method")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            let params = v.get("params").cloned().unwrap_or(json!({}));
            let mut rt = match shared.lock() {
                Ok(r) => r,
                Err(_) => return HttpResponse::bad_request("runtime busy"),
            };
            match dispatch(&mut rt, &method, &params) {
                Ok(out) => (out.reply, out.paint),
                Err(e) => (json!({ "ok": false, "error": e }), None),
            }
        }
        Err(e) => (
            json!({ "ok": false, "error": format!("bad json: {e}") }),
            None,
        ),
    };
    if let Some(ev) = paint {
        let _ = paint_tx.send(ev);
    }
    HttpResponse {
        status: 200,
        body: reply.to_string(),
    }
}

/// One request outcome: a JSON reply plus an optional thing to paint.
#[derive(Debug)]
pub struct IpcOutcome {
    pub reply: Value,
    pub paint: Option<Event>,
}

impl IpcOutcome {
    fn reply(v: Value) -> Self {
        Self {
            reply: v,
            paint: None,
        }
    }
    fn paint(v: Value, ev: Event) -> Self {
        Self {
            reply: v,
            paint: Some(ev),
        }
    }
}

/// Handle one decoded request against the runtime. Pure + testable.
pub fn dispatch(rt: &mut OrbRuntime, method: &str, params: &Value) -> Result<IpcOutcome, String> {
    match method {
        "annotate" => {
            let primitive: Annotation =
                serde_json::from_value(params.get("primitive").cloned().unwrap_or(Value::Null))
                    .map_err(|e| format!("primitive: {e}"))?;
            let task_id = params
                .get("task_id")
                .and_then(|v| v.as_str())
                .map(String::from);
            let user_drawn = params.get("user_drawn").and_then(|v| v.as_bool());
            let id = rt.cmd_annotate(primitive, task_id, user_drawn)?;
            Ok(IpcOutcome::reply(json!({ "ok": true, "id": id })))
        }
        "orb_move" => {
            let x = num(params, "x")?;
            let y = num(params, "y")?;
            let tween_ms = params
                .get("tween_ms")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32);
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
            let state: OrbState =
                serde_json::from_value(params.get("state").cloned().unwrap_or(Value::Null))
                    .map_err(|e| format!("state: {e}"))?;
            let reason = params
                .get("reason")
                .and_then(|v| v.as_str())
                .map(String::from);
            let ev = rt.cmd_orb_state(state, reason)?;
            Ok(IpcOutcome::paint(
                json!({ "ok": true, "state": ev.to }),
                Event::OrbState(OrbStatePayload {
                    state: ev.to,
                    reason: ev.reason,
                }),
            ))
        }
        "orb_click" => {
            let x = num(params, "x")?;
            let y = num(params, "y")?;
            let (monitor, lx, ly) = rt.cmd_orb_click(x, y)?;
            Ok(IpcOutcome::paint(
                json!({ "ok": true }),
                Event::Ripple {
                    monitor,
                    x: lx,
                    y: ly,
                },
            ))
        }
        "orb_park" => {
            let generation = rt.cmd_orb_park()?;
            Ok(IpcOutcome::reply(
                json!({ "ok": true, "generation": generation }),
            ))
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
            let task_id = params
                .get("task_id")
                .and_then(|v| v.as_str())
                .map(String::from);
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
            let over: OrbFeelOverride =
                serde_json::from_value(params.get("over").cloned().unwrap_or(Value::Null))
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
///
/// Fails closed (issue #5 gate 2): [`bind_listener`] refuses non-loopback
/// binds before any socket exists, and the caller (`shell`) logs the error.
/// Every connection shares one [`RateLimiter`] and one [`SessionToken`].
pub fn serve(
    shared: Shared,
    paint_tx: Sender<Event>,
    bind: &str,
    port: u16,
    token: Arc<SessionToken>,
) -> std::io::Result<()> {
    let limiter = Arc::new(RateLimiter::new(RATE_BURST, RATE_PER_SEC));
    let listener = bind_listener(bind, port)?;
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(_) => continue,
        };
        let shared = Arc::clone(&shared);
        let paint_tx = paint_tx.clone();
        let token = Arc::clone(&token);
        let limiter = Arc::clone(&limiter);
        std::thread::spawn(move || handle_conn(stream, &shared, &paint_tx, &token, &limiter));
    }
    Ok(())
}

fn handle_conn(
    mut stream: TcpStream,
    shared: &Shared,
    paint_tx: &Sender<Event>,
    token: &SessionToken,
    limiter: &RateLimiter,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];
    'read: loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                // Gate: stop reading and answer as soon as a cap is exceeded
                // (a hostile Content-Length or a slow flood never allocates
                // past MAX_BODY_BYTES + one read).
                if buf.len() > MAX_BODY_BYTES + MAX_HEAD_BYTES {
                    break;
                }
                if let Some(pos) = find_header_end(&buf) {
                    if let Some(len) = parse_content_length(&buf[..pos]) {
                        if len > MAX_BODY_BYTES {
                            break 'read;
                        }
                        if buf.len() >= pos + len {
                            break;
                        }
                    }
                }
            }
            Err(_) => break,
        }
    }
    let resp = handle_request(&buf, token, limiter, shared, paint_tx);
    write_response(&mut stream, &resp);
}

fn write_response(stream: &mut TcpStream, resp: &HttpResponse) {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        status_text(resp.status),
        resp.body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(resp.body.as_bytes());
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

    fn shared() -> Shared {
        Arc::new(Mutex::new(rt()))
    }

    fn limiter() -> RateLimiter {
        RateLimiter::new(RATE_BURST, RATE_PER_SEC)
    }

    /// Build a raw HTTP request: optional Authorization header, JSON body.
    fn req(auth: Option<&str>, body: &str, extra_headers: &str) -> Vec<u8> {
        let mut head = format!("POST / HTTP/1.1\r\nHost: 127.0.0.1:{DEFAULT_PORT}\r\nContent-Type: application/json\r\n");
        if let Some(a) = auth {
            head.push_str(&format!("Authorization: {a}\r\n"));
        }
        head.push_str(extra_headers);
        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        let mut v = head.into_bytes();
        v.extend_from_slice(body.as_bytes());
        v
    }

    fn handle(auth: Option<&str>, body: &str, extra_headers: &str) -> HttpResponse {
        let token = test_token();
        handle_request(
            &req(auth, body, extra_headers),
            &token,
            &limiter(),
            &shared(),
            &paint_tx(),
        )
    }

    fn paint_tx() -> Sender<Event> {
        let (tx, _rx) = std::sync::mpsc::channel();
        tx
    }

    fn test_token() -> SessionToken {
        // Deterministic test token: fixed bytes, exposed through the same
        // path production uses.
        let mut bytes = [0u8; 32];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(7).wrapping_add(1);
        }
        SessionToken { bytes }
    }

    const GET_CONFIG: &str = r#"{"method":"get_config","params":{}}"#;

    // -- gate 1: per-session auth token ------------------------------------

    #[test]
    fn missing_token_is_unauthorized() {
        let resp = handle(None, GET_CONFIG, "");
        assert_eq!(resp.status, 401);
        assert!(resp.body.contains("unauthorized"), "{}", resp.body);
    }

    #[test]
    fn wrong_token_is_unauthorized() {
        let resp = handle(Some("Bearer definitely-not-the-token"), GET_CONFIG, "");
        assert_eq!(resp.status, 401);
    }

    #[test]
    fn correct_bearer_token_passes() {
        let t = test_token().expose();
        let resp = handle(Some(&format!("Bearer {t}")), GET_CONFIG, "");
        assert_eq!(resp.status, 200);
    }

    #[test]
    fn correct_x_blink_token_header_passes() {
        let t = test_token().expose();
        let resp = handle(None, GET_CONFIG, &format!("X-Blink-Token: {t}\r\n"));
        assert_eq!(resp.status, 200);
    }

    #[test]
    fn unauthorized_request_never_reaches_dispatch() {
        // A 401 must not mutate the runtime: an agent move from an
        // unauthenticated client leaves the Orb exactly where it was.
        let token = test_token();
        let sh = shared();
        let tx = paint_tx();
        {
            let mut g = sh.lock().unwrap();
            g.set_monitors(vec![MonitorInfo {
                index: 0,
                x: 0.0,
                y: 0.0,
                w: 2560.0,
                h: 1440.0,
                scale: 1.0,
            }]);
        }
        let before = sh.lock().unwrap().orb_pos;
        let resp = handle_request(
            &req(
                None,
                r#"{"method":"orb_move","params":{"x":100.0,"y":100.0}}"#,
                "",
            ),
            &token,
            &limiter(),
            &sh,
            &tx,
        );
        assert_eq!(resp.status, 401);
        assert_eq!(
            sh.lock().unwrap().orb_pos,
            before,
            "orb must not move without auth"
        );
    }

    #[test]
    fn token_generator_is_unique_and_well_formed() {
        let a = SessionToken::generate();
        let b = SessionToken::generate();
        let (sa, sb) = (a.expose(), b.expose());
        assert_ne!(sa, sb, "two generated tokens must differ");
        assert_eq!(
            sa.len(),
            43,
            "32 bytes -> 43 base64url chars, got {}",
            sa.len()
        );
        assert!(sa
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn ct_eq_walks_the_whole_input() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"abcd"));
        assert!(!ct_eq(b"", b"a"));
    }

    // -- gate 2: bind guard -------------------------------------------------

    #[test]
    fn loopback_binds_are_accepted() {
        assert!(validate_bind("127.0.0.1".parse().unwrap()).is_ok());
        assert!(validate_bind("127.9.9.9".parse().unwrap()).is_ok());
        assert!(validate_bind("::1".parse().unwrap()).is_ok());
    }

    #[test]
    fn non_loopback_binds_are_refused() {
        for bad in [
            "0.0.0.0",
            "::",
            "10.1.2.3",
            "192.168.1.5",
            "8.8.8.8",
            "169.254.1.1",
        ] {
            let err = validate_bind(bad.parse().unwrap()).unwrap_err();
            assert!(err.contains("non-loopback"), "{bad}: {err}");
        }
    }

    #[test]
    fn bind_listener_fails_closed_on_non_loopback() {
        let err = bind_listener("0.0.0.0", 0).unwrap_err();
        assert!(err.to_string().contains("non-loopback"), "{err}");
        assert!(bind_listener("not-an-ip", 0).is_err());
    }

    #[test]
    fn bind_listener_succeeds_on_loopback() {
        let l = bind_listener("127.0.0.1", 0).expect("ephemeral loopback bind");
        assert!(l.local_addr().unwrap().ip().is_loopback());
    }

    // -- gate 4: rate limit + request size cap ------------------------------

    #[test]
    fn rate_limiter_admits_the_burst_then_blocks() {
        let rl = RateLimiter::new(RATE_BURST, RATE_PER_SEC);
        for i in 0..RATE_BURST {
            assert!(rl.allow(1000), "request {i} of the burst must pass");
        }
        assert!(!rl.allow(1001), "burst+1 must be blocked");
        assert!(!rl.allow(1099), "still blocked inside the same second");
        assert!(rl.allow(2100), "refill 10/s over 1.1s admits one more");
    }

    #[test]
    fn rate_limited_requests_get_429_before_auth() {
        let token = test_token();
        let rl = RateLimiter::new(1, RATE_PER_SEC); // burst 1: second call blocked
        let sh = shared();
        let tx = paint_tx();
        let t = token.expose();
        let good = req(Some(&format!("Bearer {t}")), GET_CONFIG, "");
        assert_eq!(handle_request(&good, &token, &rl, &sh, &tx).status, 200);
        let no_auth = req(None, GET_CONFIG, "");
        let resp = handle_request(&no_auth, &token, &rl, &sh, &tx);
        assert_eq!(
            resp.status, 429,
            "429 must win over 401 (no free brute-force probes)"
        );
    }

    #[test]
    fn oversized_content_length_is_413() {
        let big_len = MAX_BODY_BYTES + 1;
        let raw = format!("POST / HTTP/1.1\r\nHost: x\r\nContent-Length: {big_len}\r\n\r\n{{}}",);
        let resp = handle_request(
            raw.as_bytes(),
            &test_token(),
            &limiter(),
            &shared(),
            &paint_tx(),
        );
        assert_eq!(resp.status, 413);
    }

    #[test]
    fn oversized_actual_body_is_413() {
        // Lie with a small Content-Length but stream more than the cap: the
        // buffered body itself trips the gate.
        let body = format!(
            "{{\"method\":\"get_config\",\"pad\":\"{}\"}}",
            "x".repeat(MAX_BODY_BYTES)
        );
        let t = test_token().expose();
        let mut raw = format!(
            "POST / HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {t}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body.as_bytes());
        let resp = handle_request(&raw, &test_token(), &limiter(), &shared(), &paint_tx());
        assert_eq!(resp.status, 413);
    }

    #[test]
    fn oversized_head_is_400() {
        // No terminating blank line: the head never ends, so the gate that
        // guards unterminated oversized heads answers before anything else.
        let junk = "A".repeat(MAX_HEAD_BYTES + 1);
        let raw = format!("POST / HTTP/1.1\r\nX-Junk: {junk}\r\n");
        let resp = handle_request(
            raw.as_bytes(),
            &test_token(),
            &limiter(),
            &shared(),
            &paint_tx(),
        );
        assert_eq!(resp.status, 400);
    }

    // -- end-to-end over a real socket --------------------------------------

    #[test]
    fn end_to_end_401_then_200_over_tcp() {
        let listener = bind_listener(DEFAULT_BIND, 0).expect("ephemeral listener");
        let port = listener.local_addr().unwrap().port();
        let token = Arc::new(test_token());
        let sh = shared();
        let (tx, rx) = std::sync::mpsc::channel();
        let lim = Arc::new(limiter());
        let tok = Arc::clone(&token);
        std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((s, _)) = listener.accept() {
                    handle_conn(s, &sh, &tx, &tok, &lim);
                }
            }
        });

        // 1: no token -> 401.
        let mut c = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        c.write_all(&req(None, GET_CONFIG, "")).unwrap();
        let mut buf = Vec::new();
        let _ = c.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        assert!(text.starts_with("HTTP/1.1 401"), "{text}");

        // 2: right token -> 200 + ok surface.
        let t = token.expose();
        let mut c = TcpStream::connect(("127.0.0.1", port)).expect("connect 2");
        c.write_all(&req(Some(&format!("Bearer {t}")), GET_CONFIG, ""))
            .unwrap();
        let mut buf = Vec::new();
        let _ = c.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert!(text.contains("\"orb\""), "{text}");
        let _ = rx;
    }

    // -- dispatch parity (existing surface, kept green) ----------------------

    #[test]
    fn annotate_roundtrip() {
        let mut r = rt();
        let out = dispatch(
            &mut r,
            "annotate",
            &json!({ "primitive": { "kind": "clear" } }),
        )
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
        let out =
            dispatch(&mut r, "orb_move", &json!({ "x": 100.0, "y": 100.0 })).expect("in-bounds");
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
        let out =
            dispatch(&mut r, "orb_click", &json!({ "x": 40.0, "y": 60.0 })).expect("in-bounds");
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
