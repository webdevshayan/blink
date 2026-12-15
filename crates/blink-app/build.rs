fn main() {
    // Build scripts always compile for the host; the Tauri codegen hook is
    // Windows-only for Blink, so gate the crate reference itself.
    #[cfg(target_os = "windows")]
    tauri_build::build();
}
