//! Blink entrypoint. The native desktop shell targets Windows (layered
//! windows, WS_EX_NOACTIVATE, SetWinEventHook, EnumWindows, a global
//! keyboard hook); on other platforms the pure crates (blink-annotate,
//! blink-orb, blink-overlay) still build and test.

#[cfg(windows)]
fn main() {
    blink_app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Blink's native desktop shell builds on Windows. Core logic: cargo test --workspace");
}
