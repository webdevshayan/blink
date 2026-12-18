//! Monitor-aware placement math for the Orb window (Visual Layer Addendum
//! §2.5 virtual-desktop coordinates, §2.6 persistence + lost-monitor clamp).
//!
//! Pure geometry over the virtual desktop: no OS, Tauri, or xcap imports, so
//! the unit tests run on any host (`rustc --test placement.rs`). Every input
//! and output is in PHYSICAL pixels in virtual-desktop coordinates — the
//! primary monitor's top-left is (0,0) and monitors left of / above it carry
//! negative coordinates. Placement is applied at the window boundary with
//! `set_position(PhysicalPosition)`, which on Windows maps directly onto the
//! virtual desktop and needs no scale conversion (§2.5/§6.4).

/// One monitor's rectangle in virtual-desktop PHYSICAL px + its DPI scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorRect {
    /// Left edge in virtual-desktop physical px (negative = left of primary).
    pub x: i64,
    /// Top edge in virtual-desktop physical px (negative = above primary).
    pub y: i64,
    /// Width in physical px.
    pub w: u32,
    /// Height in physical px.
    pub h: u32,
    /// DPI scale factor (1.0 = 100%). Values <= 0 are treated as 1.0.
    pub scale: f64,
}

impl MonitorRect {
    /// Right edge in virtual-desktop physical px.
    pub fn right(&self) -> i64 {
        self.x + self.w as i64
    }

    /// Bottom edge in virtual-desktop physical px.
    pub fn bottom(&self) -> i64 {
        self.y + self.h as i64
    }

    /// Does the virtual-desktop PHYSICAL point lie inside this monitor?
    /// Half-open rect: the left/top edge contains, the right/bottom edge
    /// belongs to the next monitor (§2.5).
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x as f64
            && px < self.right() as f64
            && py >= self.y as f64
            && py < self.bottom() as f64
    }

    /// Squared distance from a point to this rect (0 when inside). Used for
    /// nearest-monitor routing when the saved monitor no longer exists.
    fn dist2(&self, px: f64, py: f64) -> f64 {
        let dx = if px < self.x as f64 {
            self.x as f64 - px
        } else if px >= self.right() as f64 {
            px - self.right() as f64
        } else {
            0.0
        };
        let dy = if py < self.y as f64 {
            self.y as f64 - py
        } else if py >= self.bottom() as f64 {
            py - self.bottom() as f64
        } else {
            0.0
        };
        dx * dx + dy * dy
    }
}

/// Index of the monitor that owns a virtual-desktop PHYSICAL point: the
/// containing monitor when there is one, otherwise the NEAREST monitor by
/// rect distance (§2.6 — a position on a monitor that was disconnected
/// routes to the closest surviving one). Empty list -> None.
pub fn route(px: f64, py: f64, monitors: &[MonitorRect]) -> Option<usize> {
    if monitors.is_empty() {
        return None;
    }
    if let Some(i) = monitors.iter().position(|m| m.contains(px, py)) {
        return Some(i);
    }
    let mut best = 0usize;
    let mut best_d2 = f64::INFINITY;
    for (i, m) in monitors.iter().enumerate() {
        let d2 = m.dist2(px, py);
        if d2 < best_d2 {
            best_d2 = d2;
            best = i;
        }
    }
    Some(best)
}

/// Clamp a top-left window position so a `size`-px window stays fully on
/// monitor `m` (origin-aware; negative coordinates are preserved for
/// monitors left of / above primary, §2.5). Guards degenerate monitors
/// smaller than the window by pinning to the monitor origin.
pub fn clamp_into(px: f64, py: f64, m: &MonitorRect, size: f64) -> (f64, f64) {
    let max_x = (m.right() as f64 - size).max(m.x as f64);
    let max_y = (m.bottom() as f64 - size).max(m.y as f64);
    (px.clamp(m.x as f64, max_x), py.clamp(m.y as f64, max_y))
}

/// Full restore path (§2.6): route the saved virtual-desktop PHYSICAL
/// position to its monitor, clamp it there, and return the clamped PHYSICAL
/// top-left plus the routed monitor index. None only when `monitors` is
/// empty (no displays enumerated — the caller falls back to defaults).
pub fn restore_position(
    saved_px: f64,
    saved_py: f64,
    monitors: &[MonitorRect],
    size: f64,
) -> Option<(f64, f64, usize)> {
    let idx = route(saved_px, saved_py, monitors)?;
    let (px, py) = clamp_into(saved_px, saved_py, &monitors[idx], size);
    Some((px, py, idx))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Virtual desktop: primary 1920x1080 @1.0 at (0,0), a 1.25-scaled
    // secondary to the right at (1920,0), a secondary to the LEFT of primary
    // at (-1600,900).
    fn desktop() -> Vec<MonitorRect> {
        vec![
            MonitorRect { x: 0, y: 0, w: 1920, h: 1080, scale: 1.0 },
            MonitorRect { x: 1920, y: 0, w: 2560, h: 1440, scale: 1.25 },
            MonitorRect { x: -1600, y: 900, w: 1600, h: 900, scale: 1.0 },
        ]
    }

    #[test]
    fn routes_point_inside_secondary() {
        assert_eq!(route(3000.0, 700.0, &desktop()), Some(1));
    }

    #[test]
    fn routes_negative_coordinates_to_left_monitor() {
        // Addendum §2.5: monitors left of primary have negative x; the saved
        // position must survive, not be clamped to primary.
        assert_eq!(route(-200.0, 1000.0, &desktop()), Some(2));
    }

    #[test]
    fn routes_disconnected_monitor_to_nearest() {
        // Saved on a monitor that no longer exists (e.g. was at x=5000):
        // nearest surviving monitor is the secondary (edge distance 1920+2560-5000 -> 0? no:
        // point (5000,700) sits inside secondary [1920,4480) x? 5000 >= 4480 -> outside;
        // distances: secondary right edge 4480 -> 520px, primary right edge 1920 -> 3080px).
        assert_eq!(route(5000.0, 700.0, &desktop()), Some(1));
    }

    #[test]
    fn routes_far_outside_to_nearest_monitor() {
        assert_eq!(route(100000.0, 100000.0, &desktop()), Some(1));
    }

    #[test]
    fn route_empty_list_is_none() {
        assert_eq!(route(10.0, 10.0, &[]), None);
    }

    #[test]
    fn clamp_keeps_negative_coordinates() {
        let m = MonitorRect { x: -1600, y: 900, w: 1600, h: 900, scale: 1.0 };
        let (x, y) = clamp_into(-1600.0, 900.0, &m, 200.0);
        assert_eq!((x, y), (-1600.0, 900.0));
    }

    #[test]
    fn clamp_is_origin_aware_on_right_edge() {
        let m = MonitorRect { x: 1920, y: 0, w: 2560, h: 1440, scale: 1.25 };
        let (x, _) = clamp_into(5000.0, 10.0, &m, 200.0);
        // right edge 4480 minus size 200 -> 4280, NOT 1920- or 0-relative
        assert_eq!(x, 4280.0);
    }

    #[test]
    fn clamp_pins_to_origin_on_tiny_monitor() {
        let m = MonitorRect { x: 100, y: 100, w: 50, h: 50, scale: 1.0 };
        let (x, y) = clamp_into(300.0, 300.0, &m, 200.0);
        assert_eq!((x, y), (100.0, 100.0));
    }

    #[test]
    fn restore_roundtrips_through_clamp() {
        let monitors = desktop();
        let (px, py, idx) = restore_position(3000.0, 700.0, &monitors, 200.0).unwrap();
        assert_eq!(idx, 1);
        assert!(monitors[idx].contains(px, py));
        // still fully on the monitor: top-left + size stays inside
        assert!(px + 200.0 <= monitors[idx].right() as f64);
        assert!(py + 200.0 <= monitors[idx].bottom() as f64);
    }

    #[test]
    fn restore_preserves_exact_saved_position_when_fits() {
        let monitors = desktop();
        let (px, py, _) = restore_position(2500.0, 500.0, &monitors, 200.0).unwrap();
        assert_eq!((px, py), (2500.0, 500.0));
    }

    #[test]
    fn restore_is_none_without_monitors() {
        assert_eq!(restore_position(10.0, 10.0, &[], 200.0), None);
    }

    #[test]
    fn contains_is_half_open() {
        let m = MonitorRect { x: 0, y: 0, w: 100, h: 100, scale: 1.0 };
        assert!(m.contains(0.0, 0.0));
        assert!(m.contains(99.9, 50.0));
        assert!(!m.contains(100.0, 50.0));
    }
}

/// Window-boundary conversion, monitor-local LOGICAL -> virtual-desktop
/// PHYSICAL (inverse of the §6.4 mapping used by the old overlay line).
pub fn local_to_physical(lx: f64, ly: f64, m: &MonitorRect) -> (f64, f64) {
    let s = if m.scale <= 0.0 { 1.0 } else { m.scale };
    (m.x as f64 + lx * s, m.y as f64 + ly * s)
}

/// Normalize a drag `(x1,y1)..(x2,y2)` (any corner order) into a rect
/// `(x, y, w, h)` with an 8-px minimum so a stray click never yields a
/// zero-area region.
pub fn normalize_rect(x1: f64, y1: f64, x2: f64, y2: f64) -> (f64, f64, f64, f64) {
    const MIN: f64 = 8.0;
    let x = x1.min(x2);
    let y = y1.min(y2);
    let w = (x2 - x1).abs().max(MIN);
    let h = (y2 - y1).abs().max(MIN);
    (x, y, w, h)
}

/// Keep a rect `(x, y, w, h)` fully inside monitor `m` (origin-aware,
/// physical px). Oversized rects shrink to the monitor; degenerate monitors
/// pin to the origin.
pub fn clamp_rect_into(x: f64, y: f64, w: f64, h: f64, m: &MonitorRect) -> (f64, f64, f64, f64) {
    let w = w.min(m.w as f64).max(1.0);
    let h = h.min(m.h as f64).max(1.0);
    let max_x = (m.right() as f64 - w).max(m.x as f64);
    let max_y = (m.bottom() as f64 - h).max(m.y as f64);
    (x.clamp(m.x as f64, max_x), y.clamp(m.y as f64, max_y), w, h)
}

#[cfg(test)]
mod rect_tests {
    use super::*;

    #[test]
    fn local_to_physical_applies_origin_and_scale() {
        let m = MonitorRect { x: 1920, y: 0, w: 2560, h: 1440, scale: 1.25 };
        let (px, py) = local_to_physical(100.0, 80.0, &m);
        assert_eq!((px, py), (2045.0, 100.0));
    }

    #[test]
    fn local_to_physical_zero_scale_guard() {
        let m = MonitorRect { x: -1600, y: 900, w: 1600, h: 900, scale: 0.0 };
        let (px, py) = local_to_physical(10.0, 10.0, &m);
        assert_eq!((px, py), (-1590.0, 910.0));
    }

    #[test]
    fn normalize_rect_accepts_any_corner_order() {
        let (x, y, w, h) = normalize_rect(300.0, 500.0, 100.0, 200.0);
        assert_eq!((x, y, w, h), (100.0, 200.0, 200.0, 300.0));
    }

    #[test]
    fn normalize_rect_enforces_minimum_size() {
        let (x, y, w, h) = normalize_rect(50.0, 50.0, 50.0, 50.0);
        assert_eq!((x, y, w, h), (50.0, 50.0, 8.0, 8.0));
    }

    #[test]
    fn clamp_rect_keeps_rect_inside_monitor() {
        let m = MonitorRect { x: 1920, y: 0, w: 2560, h: 1440, scale: 1.25 };
        let (x, y, w, h) = clamp_rect_into(4400.0, 1400.0, 200.0, 200.0, &m);
        assert_eq!((x, y, w, h), (4280.0, 1240.0, 200.0, 200.0));
    }

    #[test]
    fn clamp_rect_preserves_negative_origin() {
        let m = MonitorRect { x: -1600, y: 900, w: 1600, h: 900, scale: 1.0 };
        let (x, y, _, _) = clamp_rect_into(-1700.0, 950.0, 100.0, 100.0, &m);
        assert_eq!((x, y), (-1600.0, 950.0));
    }

    #[test]
    fn clamp_rect_shrinks_oversized_rect() {
        let m = MonitorRect { x: 0, y: 0, w: 500, h: 400, scale: 1.0 };
        let (_, _, w, h) = clamp_rect_into(0.0, 0.0, 800.0, 900.0, &m);
        assert_eq!((w, h), (500.0, 400.0));
    }

    #[test]
    fn local_to_physical_roundtrips_clamp() {
        let m = MonitorRect { x: 1920, y: 0, w: 2560, h: 1440, scale: 1.25 };
        let (lx, ly, lw, lh) = normalize_rect(2000.0, 100.0, 2100.0, 300.0);
        let (px, py) = local_to_physical(lx, ly, &m);
        let (pw, ph) = (lw * 1.25, lh * 1.25);
        let (px, py, pw, ph) = clamp_rect_into(px, py, pw, ph, &m);
        assert!(px >= m.x as f64 && py >= m.y as f64);
        assert!(px + pw <= m.right() as f64 && py + ph <= m.bottom() as f64);
    }
}
