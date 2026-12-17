//! Multi-monitor enumeration and DPI-correct coordinate mapping for the
//! visual layer (Visual Layer Addendum §2.5 / §6).
//!
//! Coordinate spaces:
//!
//! * **virtual-desktop physical px** — the canonical store. One absolute space
//!   covering every connected monitor; negative values are normal (a monitor
//!   can sit left of / above the primary). Positions persist in this space.
//! * **monitor-local logical px** — what a webview draws. Per-monitor:
//!   `local = (virtual_physical − monitor_origin) / scale_factor`.
//!
//! Everything here is pure logic over [`MonitorInfo`] snapshots, so it is unit
//! tested on every host (the xcap call itself is thin I/O).

/// One connected monitor snapshot (physical px + DPI scale).
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    /// Stable per-enumeration index; overlay window labels derive from it.
    pub index: usize,
    /// Human-readable identity (used as the persisted `orb_monitor` value).
    pub name: String,
    /// Monitor origin in virtual-desktop physical px.
    pub x: i32,
    pub y: i32,
    /// Monitor size in physical px.
    pub w: u32,
    pub h: u32,
    /// Per-monitor DPI scale (`1.0` when the platform lies with 0/negative).
    pub scale: f64,
}

impl MonitorInfo {
    /// Does this monitor contain the virtual-desktop physical point?
    pub fn contains_physical(&self, px: i32, py: i32) -> bool {
        px >= self.x
            && px < self.x + self.w as i32
            && py >= self.y
            && py < self.y + self.h as i32
    }

    /// Convert a point in virtual-desktop physical px to this monitor's
    /// local logical px (§6.4 DPI rule).
    pub fn to_local_logical(&self, px: i32, py: i32) -> (f64, f64) {
        let s = if self.scale <= 0.0 { 1.0 } else { self.scale };
        ((px - self.x) as f64 / s, (py - self.y) as f64 / s)
    }

    /// Convert monitor-local logical px back to virtual-desktop physical px.
    pub fn to_physical(&self, lx: f64, ly: f64) -> (i32, i32) {
        let s = if self.scale <= 0.0 { 1.0 } else { self.scale };
        (self.x + (lx * s).round() as i32, self.y + (ly * s).round() as i32)
    }

    /// Clamp a virtual-desktop physical point onto this monitor's rect.
    fn clamp_physical(&self, px: i32, py: i32) -> (i32, i32) {
        (
            px.clamp(self.x, self.x + self.w as i32 - 1),
            py.clamp(self.y, self.y + self.h as i32 - 1),
        )
    }
}

/// Enumerate connected monitors, ordered deterministically (x then y).
/// Falls back to a single synthetic primary monitor when the platform
/// snapshot fails, so the overlay lane can never strand the Orb.
pub fn enumerate() -> Vec<MonitorInfo> {
    let mut out: Vec<MonitorInfo> = match xcap::Monitor::all() {
        Ok(mons) => mons
            .into_iter()
            .enumerate()
            .map(|(i, m)| MonitorInfo {
                index: i,
                name: m.name().unwrap_or_default(),
                x: m.x().unwrap_or(0),
                y: m.y().unwrap_or(0),
                w: m.width().unwrap_or(1280),
                h: m.height().unwrap_or(800),
                scale: {
                    let s = m.scale_factor().unwrap_or(1.0) as f64;
                    if s <= 0.0 { 1.0 } else { s }
                },
            })
            .collect(),
        Err(_) => vec![],
    };
    if out.is_empty() {
        out.push(MonitorInfo {
            index: 0,
            name: "primary".into(),
            x: 0,
            y: 0,
            w: 1280,
            h: 800,
            scale: 1.0,
        });
    }
    out.sort_by_key(|m| (m.x, m.y));
    for (i, m) in out.iter_mut().enumerate() {
        m.index = i;
    }
    out
}

/// The monitor whose rect contains the virtual-desktop physical point.
pub fn monitor_at(mons: &[MonitorInfo], px: i32, py: i32) -> Option<&MonitorInfo> {
    mons.iter().find(|m| m.contains_physical(px, py))
}

/// Map a virtual-desktop physical point to `(monitor_index, local_x, local_y,
/// scale)`. Unmatched points (gap-less layouts make this rare) snap to the
/// nearest monitor.
pub fn to_monitor_local(mons: &[MonitorInfo], px: i32, py: i32) -> Option<(usize, f64, f64, f64)> {
    let m = monitor_at(mons, px, py).or_else(|| nearest(mons, px, py))?;
    let (lx, ly) = m.to_local_logical(px, py);
    let s = if m.scale <= 0.0 { 1.0 } else { m.scale };
    Some((m.index, lx, ly, s))
}

/// Convert monitor-local logical px on monitor `index` back to the canonical
/// virtual-desktop physical space.
pub fn to_physical(mons: &[MonitorInfo], index: usize, lx: f64, ly: f64) -> Option<(i32, i32)> {
    mons.iter().find(|m| m.index == index).map(|m| m.to_physical(lx, ly))
}

/// Clamp a persisted point back onto a valid monitor (lost-monitor recovery,
/// §2.5): keep it where it is when its monitor still exists, otherwise snap
/// onto the nearest monitor's rect.
pub fn clamp_point(mons: &[MonitorInfo], px: i32, py: i32) -> (i32, i32) {
    if monitor_at(mons, px, py).is_some() {
        return (px, py);
    }
    match nearest(mons, px, py) {
        Some(m) => m.clamp_physical(px, py),
        // enumerate() never returns an empty vec, but stay total anyway
        None => (px, py),
    }
}

/// Nearest monitor by squared distance from the point to the rect.
fn nearest(mons: &[MonitorInfo], px: i32, py: i32) -> Option<&MonitorInfo> {
    mons.iter().min_by_key(|m| {
        let dx = if px < m.x {
            m.x - px
        } else if px >= m.x + m.w as i32 {
            px - (m.x + m.w as i32 - 1)
        } else {
            0
        };
        let dy = if py < m.y {
            m.y - py
        } else if py >= m.y + m.h as i32 {
            py - (m.y + m.h as i32 - 1)
        } else {
            0
        };
        (dx as i64) * (dx as i64) + (dy as i64) * (dy as i64)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_monitors() -> Vec<MonitorInfo> {
        vec![
            MonitorInfo {
                index: 0,
                name: "primary".into(),
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
                scale: 1.5,
            },
            MonitorInfo {
                index: 1,
                name: "left".into(),
                x: -2560,
                y: 0,
                w: 2560,
                h: 1440,
                scale: 1.0,
            },
        ]
    }

    #[test]
    fn virtual_to_monitor_local_uses_origin_and_scale() {
        // Addendum §6.4 example family: virtual (1300, 500) on a 1.5×
        // monitor at origin (0,0) → local logical (866.67, 333.33).
        let mons = two_monitors();
        let (idx, lx, ly, s) = to_monitor_local(&mons, 1300, 500).unwrap();
        assert_eq!(idx, 0);
        assert_eq!(s, 1.5);
        assert!((lx - 1300.0 / 1.5).abs() < 1e-9);
        assert!((ly - 500.0 / 1.5).abs() < 1e-9);
    }

    #[test]
    fn negative_virtual_coordinates_route_to_the_left_monitor() {
        let mons = two_monitors();
        let (idx, lx, ly, s) = to_monitor_local(&mons, -2400, 720).unwrap();
        assert_eq!(idx, 1);
        assert_eq!(s, 1.0);
        assert!((lx - 160.0).abs() < 1e-9);
        assert!((ly - 720.0).abs() < 1e-9);
    }

    #[test]
    fn round_trip_physical_logical_physical_is_lossless() {
        let mons = two_monitors();
        for &(px, py) in &[(0, 0), (1919, 1079), (-2560, 0), (-1, 1079), (640, 480)] {
            let (idx, lx, ly, _) = to_monitor_local(&mons, px, py).unwrap();
            let (rx, ry) = to_physical(&mons, idx, lx, ly).unwrap();
            assert_eq!((rx, ry), (px, py), "round trip failed for {px},{py}");
        }
    }

    #[test]
    fn clamp_keeps_points_on_live_monitors_and_recovers_lost_ones() {
        let mons = vec![two_monitors().remove(0)]; // the left monitor died
        // still-valid point untouched
        assert_eq!(clamp_point(&mons, 100, 100), (100, 100));
        // lost-monitor point snaps onto the nearest rect (§2.5)
        assert_eq!(clamp_point(&mons, -2400, 720), (0, 720));
        assert_eq!(clamp_point(&mons, 9999, 9999), (1919, 1079));
    }

    #[test]
    fn monitor_at_hits_edges_exactly() {
        let mons = two_monitors();
        assert_eq!(monitor_at(&mons, 0, 0).unwrap().index, 0);
        assert_eq!(monitor_at(&mons, 1919, 1079).unwrap().index, 0);
        assert!(monitor_at(&mons, 1920, 1079).is_none());
        assert_eq!(monitor_at(&mons, -2560, 0).unwrap().index, 1);
    }

    #[test]
    fn zero_or_negative_scale_is_treated_as_one() {
        let mons = vec![MonitorInfo {
            index: 0,
            name: "bad".into(),
            x: 0,
            y: 0,
            w: 1000,
            h: 1000,
            scale: 0.0,
        }];
        let (idx, lx, _, s) = to_monitor_local(&mons, 500, 0).unwrap();
        assert_eq!((idx, s), (0, 1.0));
        assert!((lx - 500.0).abs() < 1e-9);
    }
}
