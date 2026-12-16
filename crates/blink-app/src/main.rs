// Blink entrypoint. The desktop shell targets Windows (WS_EX_NOACTIVATE,
// SetWinEventHook, EnumWindows); on other platforms the pure crates
// (blink-annotate, blink-orb, blink-overlay) still build and test.
#[cfg(windows)]
fn main() {
    blink_app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Blink's desktop shell builds on Windows. Core logic: cargo test --workspace");
}
