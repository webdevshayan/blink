//! Orb throw physics — Visual Layer Addendum §2.3 ("the flick"), pure math.
//!
//! No OS, Tauri, or xcap imports, so the unit tests run on any host
//! (`rustc --test physics.rs`). Every position and velocity is in PHYSICAL
//! pixels of the virtual desktop (primary monitor top-left = (0,0), monitors
//! left of / above primary carry negative coordinates), matching placement.rs
//! and settings.orb_x/orb_y persistence (§2.5/§2.6).
//!
//! The v0.6.0 settings surface already carries friction / restitution /
//! throw_threshold / rest_threshold (defaults 0.92 / 0.55 / 120 / 8, Addendum
//! §2 tuning table) and blink-orb/config.rs validates them, but nothing
//! consumed them — this module is the consumer. The simulation runs in Rust
//! on a plain thread that repositions the OS window each tick; the orb window
//! JS stays compositor-only by design (no rAF loops, see ui/orb/index.html).

use std::collections::VecDeque;

/// One drag-position sample: milliseconds since a fixed epoch + physical px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// Monotonic milliseconds.
    pub t_ms: u64,
    pub x: f64,
    pub y: f64,
}

/// A monitor rectangle in virtual-desktop PHYSICAL px (same axes as Sample).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    /// Left edge (negative = left of primary).
    pub x: i64,
    /// Top edge (negative = above primary).
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

impl Rect {
    pub fn right(&self) -> i64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i64 {
        self.y + self.h
    }
    pub fn contains(&self, px: i64, py: i64) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
}

/// Throw-tuning constants (Addendum §2.3; mirrored by settings defaults).
#[derive(Debug, Clone, Copy)]
pub struct ThrowConfig {
    /// Applied per frame as `vel *= friction^(dt_ms * 60 / 1000)`.
    pub friction: f64,
    /// Velocity kept after an edge bounce, in (0,1).
    pub restitution: f64,
    /// Release speed (px/s) at or above which a flick becomes a throw.
    pub throw_threshold: f64,
    /// Speed (px/s) below which the glide stops.
    pub rest_threshold: f64,
}

impl Default for ThrowConfig {
    fn default() -> Self {
        Self {
            friction: 0.92,
            restitution: 0.55,
            throw_threshold: 120.0,
            rest_threshold: 8.0,
        }
    }
}

/// Sample-buffer capacity: ~120 ms at the 16 ms sampler cadence (§2.3 keeps
/// the last 80–120 ms of drag samples for velocity estimation).
pub const SAMPLE_WINDOW_MS: u64 = 120;
const MAX_SAMPLES: usize = 16;

/// Ring buffer of drag samples (oldest dropped beyond the window capacity).
#[derive(Debug, Default)]
pub struct SampleBuffer {
    samples: VecDeque<Sample>,
}

impl SampleBuffer {
    pub fn push(&mut self, s: Sample) {
        if self.samples.len() == MAX_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Velocity (px/s) from the newest sample minus the oldest sample inside
    /// the ~120 ms window. Needs two samples at least ~20 ms apart; anything
    /// closer together is too noisy to divide (dt guard, §2.3).
    pub fn velocity(&self) -> Option<(f64, f64)> {
        let newest = *self.samples.back()?;
        let oldest = self
            .samples
            .iter()
            .find(|s| newest.t_ms.saturating_sub(s.t_ms) >= 20 && **s != newest)?;
        let dt_s = (newest.t_ms - oldest.t_ms) as f64 / 1000.0;
        if dt_s <= 0.0 {
            return None;
        }
        Some(((newest.x - oldest.x) / dt_s, (newest.y - oldest.y) / dt_s))
    }
}

/// Release speed in px/s.
pub fn speed(vx: f64, vy: f64) -> f64 {
    (vx * vx + vy * vy).sqrt()
}

/// True when the release velocity clears the throw threshold (§2.3: below it
/// the gesture was a placement, not a throw).
pub fn should_throw(vx: f64, vy: f64, cfg: &ThrowConfig) -> bool {
    speed(vx, vy) >= cfg.throw_threshold
}

/// One 16.6 ms physics tick (Addendum §2.3 pseudocode):
/// `pos += vel*dt; vel *= friction^(dt*60)` with edge reflection at
/// `restitution` and hard clamp back inside the containing monitor.
/// Returns the new state plus whether a bounce happened this tick.
pub fn step(
    pos: (f64, f64),
    vel: (f64, f64),
    dt_ms: f64,
    bounds: &[Rect],
    cfg: &ThrowConfig,
) -> ((f64, f64), (f64, f64), bool) {
    let dt_s = (dt_ms / 1000.0).clamp(0.0, 0.05); // guard runaway dt
    let decay = cfg.friction.powf(dt_s * 60.0);
    let (mut x, mut y) = pos;
    let (mut vx, mut vy) = vel;
    x += vx * dt_s;
    y += vy * dt_s;
    vx *= decay;
    vy *= decay;

    let mut bounced = false;
    if let Some(rect) = containing_rect(bounds, x, y) {
        let size = ORB_SIZE_PX as f64;
        // left / right edges
        if x < rect.x as f64 {
            x = rect.x as f64;
            vx = -vx * cfg.restitution;
            bounced = true;
        } else if x + size > rect.right() as f64 {
            x = rect.right() as f64 - size;
            vx = -vx * cfg.restitution;
            bounced = true;
        }
        // top / bottom edges
        if y < rect.y as f64 {
            y = rect.y as f64;
            vy = -vy * cfg.restitution;
            bounced = true;
        } else if y + size > rect.bottom() as f64 {
            y = rect.bottom() as f64 - size;
            vy = -vy * cfg.restitution;
            bounced = true;
        }
    }
    ((x, y), (vx, vy), bounced)
}

/// The orb window's square size in physical px (settings.orb_size_px default;
/// physics keeps the same constant so tests stay OS-independent).
pub const ORB_SIZE_PX: i64 = 56;

/// The rect containing the point, or the nearest rect if the point is outside
/// every monitor (§2.6 lost-monitor clamp: never let the orb escape the
/// virtual desktop).
pub fn containing_rect(bounds: &[Rect], px: f64, py: f64) -> Option<Rect> {
    if bounds.is_empty() {
        return None;
    }
    let (px, py) = (px as i64, py as i64);
    if let Some(r) = bounds.iter().find(|r| r.contains(px, py)) {
        return Some(*r);
    }
    bounds
        .iter()
        .min_by_key(|r| {
            let dx = if px < r.x {
                r.x - px
            } else if px >= r.right() {
                px - (r.right() - 1)
            } else {
                0
            };
            let dy = if py < r.y {
                r.y - py
            } else if py >= r.bottom() {
                py - (r.bottom() - 1)
            } else {
                0
            };
            dx * dx + dy * dy
        })
        .copied()
}

/// Run the glide to rest. Starts at `pos` with `vel` (px/s), ticks at
/// FRAME_MS until speed drops below `rest_threshold` (or the step budget is
/// exhausted as a safety valve). Returns the resting position.
pub fn simulate(
    pos: (f64, f64),
    vel: (f64, f64),
    bounds: &[Rect],
    cfg: &ThrowConfig,
) -> ((f64, f64), usize) {
    const FRAME_MS: f64 = 1000.0 / 60.0;
    const MAX_STEPS: usize = 900; // 15 s safety valve
    let mut p = pos;
    let mut v = vel;
    let mut steps = 0;
    while speed(v.0, v.1) >= cfg.rest_threshold && steps < MAX_STEPS {
        let (np, nv, _bounced) = step(p, v, FRAME_MS, bounds, cfg);
        p = np;
        v = nv;
        steps += 1;
    }
    (p, steps)
}

/// Smoothstep ease-in-out (Addendum §2.1: agent moves glide over 150-250 ms,
/// not teleport). Maps t in [0,1] -> [0,1] with zero velocity at both ends:
/// `3t^2 - 2t^3`.
pub fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    3.0 * t * t - 2.0 * t * t * t
}

/// Frames (16.6 ms cadence) for a tween of `ms` milliseconds, min 1.
pub fn tween_frames(ms: f64) -> usize {
    ((ms / (1000.0 / 60.0)).round() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i64, y: i64, w: i64, h: i64) -> Rect {
        Rect { x, y, w, h }
    }

    fn cfg() -> ThrowConfig {
        ThrowConfig::default()
    }

    #[test]
    fn velocity_uses_window_ends() {
        let mut b = SampleBuffer::new_default();
        b.push(Sample { t_ms: 0, x: 0.0, y: 0.0 });
        b.push(Sample { t_ms: 50, x: 60.0, y: 0.0 });
        b.push(Sample { t_ms: 120, x: 180.0, y: 40.0 });
        let (vx, vy) = b.velocity().unwrap();
        // (180 - 0) px over 120 ms -> 1500 px/s; (40 - 0) over 120 ms
        assert!((vx - 1500.0).abs() < 1.0, "vx={vx}");
        assert!((vy - 333.33).abs() < 1.0, "vy={vy}");
    }

    #[test]
    fn velocity_rejects_single_sample_and_zero_dt() {
        let mut b = SampleBuffer::new_default();
        assert!(b.velocity().is_none());
        b.push(Sample { t_ms: 5, x: 1.0, y: 2.0 });
        assert!(b.velocity().is_none(), "one sample cannot estimate dt");
        b.push(Sample { t_ms: 5, x: 9.0, y: 9.0 });
        assert!(b.velocity().is_none(), "zero dt is not a usable sample pair");
    }

    #[test]
    fn buffer_drops_old_samples() {
        let mut b = SampleBuffer::new_default();
        for i in 0..40u64 {
            b.push(Sample { t_ms: i * 10, x: 0.0, y: 0.0 });
        }
        assert_eq!(b.len(), 16, "capacity is a fixed ring, not unbounded");
        let newest = Sample { t_ms: 400, x: 10.0, y: 10.0 };
        b.push(newest);
        assert!(b.samples.contains(&newest));
        // ring keeps the newest 16 samples; the final push (t=400) evicts
        // t=240, so the window now spans t = 250..=400 at this cadence
        assert_eq!(b.samples.front().unwrap().t_ms, 250);
    }

    #[test]
    fn threshold_gate() {
        assert!(should_throw(120.0, 0.0, &cfg()));
        assert!(!should_throw(119.9, 0.0, &cfg()));
        assert!(!should_throw(0.0, 0.0, &cfg()), "a placement is not a throw");
    }

    #[test]
    fn friction_decays_per_frame() {
        // one frame of 16.667 ms: vel *= friction^(dt_s*60) == friction^1
        let bounds = [rect(0, 0, 3840, 2160)];
        let (p, v, bounced) = step((1000.0, 1000.0), (100.0, 0.0), 1000.0 / 60.0, &bounds, &cfg());
        assert!((v.0 - 92.0).abs() < 0.001, "0.92^1 = 92 px/s, got {}", v.0);
        assert_eq!(bounced, false);
        // dt in seconds: x moves ~1.67 px in that frame
        assert!((p.0 - (1000.0 + 100.0 / 60.0)).abs() < 0.01, "pos={:?}", p);
    }

    #[test]
    fn dt_guard_blocks_runaway_frames() {
        let bounds = [rect(0, 0, 3840, 2160)];
        // a 5-second stall must clamp to 50 ms, not fling the orb off-screen
        let (p, _v, _b) = step((1000.0, 1000.0), (1000.0, 0.0), 5000.0, &bounds, &cfg());
        assert!(p.0 <= 1000.0 + 1000.0 * 0.05 + 0.01, "pos={:?}", p);
        let (p0, _v0, _b0) = step((1000.0, 1000.0), (1000.0, 0.0), 0.0, &bounds, &cfg());
        assert!((p0.0 - 1000.0).abs() < 0.001, "dt=0 must not move");
    }

    #[test]
    fn right_edge_reflects_with_restitution() {
        let bounds = [rect(0, 0, 1920, 1080)];
        let right_limit = (1920 - ORB_SIZE_PX) as f64;
        // start flush at the right edge moving out at 200 px/s
        let (p, v, bounced) = step(
            (right_limit, 500.0),
            (200.0, 0.0),
            1000.0 / 60.0,
            &bounds,
            &cfg(),
        );
        assert!(bounced, "edge hit must register");
        assert!((p.0 - right_limit).abs() < 0.001, "clamped at edge, got {}", p.0);
        // spec order: vel *= friction first, then reflect * restitution
        assert!(
            (v.0 - (-200.0 * 0.92 * 0.55)).abs() < 0.01,
            "reflected at restitution 0.55, got {}",
            v.0
        );
    }

    #[test]
    fn bottom_edge_reflects_and_clamps() {
        let bounds = [rect(0, 0, 1920, 1080)];
        let bottom_limit = (1080 - ORB_SIZE_PX) as f64;
        let (p, v, bounced) = step(
            (500.0, bottom_limit),
            (0.0, 900.0),
            1000.0 / 60.0,
            &bounds,
            &cfg(),
        );
        assert!(bounced);
        assert!((p.1 - bottom_limit).abs() < 0.001, "y clamped, got {}", p.1);
        assert!((v.1 - (-900.0 * 0.92 * 0.55)).abs() < 0.01);
    }

    #[test]
    fn negative_monitor_bounds_are_honored() {
        // monitor left of primary (§2.5: x <= 0 is real, not unset)
        let bounds = [rect(-1600, 0, 1600, 900), rect(0, 0, 1920, 1080)];
        let left_limit = -1600.0;
        let (p, v, bounced) = step((left_limit, 100.0), (-300.0, 0.0), 1000.0 / 60.0, &bounds, &cfg());
        assert!(bounced);
        assert!((p.0 - left_limit).abs() < 0.001, "x={}", p.0);
        assert!((v.0 - (300.0 * 0.92 * 0.55)).abs() < 0.01, "v={}", v.0);
    }

    #[test]
    fn containing_rect_prefers_inside_then_nearest() {
        let bounds = [rect(-1600, 0, 1600, 900), rect(0, 0, 1920, 1080)];
        let inside = containing_rect(&bounds, 100.0, 100.0).unwrap();
        assert_eq!(inside, bounds[1]);
        let nearest_left = containing_rect(&bounds, -1700.0, 100.0).unwrap();
        assert_eq!(nearest_left, bounds[0]);
        assert!(containing_rect(&[], 0.0, 0.0).is_none(), "no bounds, no clamp");
    }

    #[test]
    fn simulate_comes_to_rest() {
        let bounds = [rect(0, 0, 1920, 1080)];
        let (rest, steps) = simulate((400.0, 400.0), (1400.0, 900.0), &bounds, &cfg());
        assert!(steps > 0 && steps < 900, "steps={steps}");
        let r = bounds[0];
        assert!(rest.0 >= r.x as f64 && rest.0 + ORB_SIZE_PX as f64 <= r.right() as f64);
        assert!(rest.1 >= r.y as f64 && rest.1 + ORB_SIZE_PX as f64 <= r.bottom() as f64);
    }

    #[test]
    fn simulate_bounces_inside_walls_never_escapes() {
        let bounds = [rect(0, 0, 1280, 800)];
        let (rest, _steps) = simulate((640.0, 400.0), (5000.0, -5000.0), &bounds, &cfg());
        let r = bounds[0];
        assert!(rest.0 >= r.x as f64 && rest.0 + ORB_SIZE_PX as f64 <= r.right() as f64);
        assert!(rest.1 >= r.y as f64 && rest.1 + ORB_SIZE_PX as f64 <= r.bottom() as f64);
    }

    #[test]
    fn ease_in_out_endpoints_and_mid() {
        assert!((ease_in_out(0.0)).abs() < 1e-9);
        assert!((ease_in_out(1.0) - 1.0).abs() < 1e-9);
        assert!((ease_in_out(0.5) - 0.5).abs() < 1e-9);
        assert!((ease_in_out(0.25) - 0.15625).abs() < 1e-9, "slow start");
        assert!((ease_in_out(0.75) - 0.84375).abs() < 1e-9, "slow finish");
    }

    #[test]
    fn ease_in_out_clamps_out_of_range() {
        assert!((ease_in_out(-3.0)).abs() < 1e-9);
        assert!((ease_in_out(7.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn tween_frames_minimum_one() {
        assert_eq!(tween_frames(0.0), 1);
        assert_eq!(tween_frames(250.0), 15);
        assert_eq!(tween_frames(1000.0), 60);
    }

    #[test]
    fn slow_glide_stops_immediately() {
        let bounds = [rect(0, 0, 1920, 1080)];
        let (rest, steps) = simulate((500.0, 500.0), (4.0, 3.0), &bounds, &cfg());
        assert_eq!(steps, 0, "below rest_threshold the glide never starts");
        assert_eq!(rest, (500.0, 500.0));
    }
}

// VecDeque lacks a `new_default` in older editions; tiny helper keeps tests
// readable without importing the constructor everywhere.
#[cfg(test)]
impl SampleBuffer {
    fn new_default() -> Self {
        Self::default()
    }
}
