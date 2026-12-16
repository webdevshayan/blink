//! blink-overlay — visual-layer runtime logic.
//!
//! Pure, platform-independent modules:
//! - [`orb_physics`]: momentum / friction / bounce model (spec §2)
//! - [`annotation_store`]: primitive lifecycle, fades, task-scoped clears (§4.5)
//!
//! Windows-only glue (kept behind `cfg(windows)`):
//! - [`orb_window`]: overlay window spawning, DPI, multi-monitor, hit-test
//!   toggling, fullscreen and display-change hooks (§6)

pub mod annotation_store;
pub mod events;
pub mod orb_physics;

#[cfg(windows)]
pub mod orb_window;
