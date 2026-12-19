//! Blink settings — persisted to %APPDATA%\blink\settings.json. BYOK keys
//! never live here: they go to the OS key store (Windows Credential Manager)
//! via blink-models.
//!
//! Persistence guarantees:
//! - `save` is atomic (serialize → write `<settings>.tmp` → flush → rename
//!   over the live file), so a crash or a concurrent writer can never leave
//!   a truncated/partial settings.json behind.
//! - `load` quarantines an unparseable settings file next to the live path
//!   (`settings.json.corrupt-<unix_ts>`) before falling back to defaults, so
//!   the user's last recoverable config can never be silently overwritten by
//!   the next save.
//!
//! Multiple writers exist by design (the Settings app's `settings_set`, the
//! orb window's position persistence in `orb_press`, and future motion-layer
//! rest-position persistence): every writer reload-modifies-saves the whole
//! file, and atomic rename is what keeps their interleavings safe — readers
//! always observe either the complete old or the complete new payload.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct Settings {
    /// "cloud" (BYOK planner) or "local" (Ollama planner)
    pub provider: String,
    /// planner model for the cloud tier (free OpenRouter vision models)
    pub cloud_model: String,
    /// planner model for the local tier (e.g. qwen3:0.8b)
    pub local_model: String,
    pub ollama_base_url: String,
    /// "cloud" (OpenAI-compatible ASR) or "local" (when available)
    pub asr_provider: String,
    pub asr_base_url: String,
    pub asr_model: String,
    /// "normal" | "fastest"
    pub speed: String,
    pub allow_dangerous: bool,
    pub custom_instructions: String,
    /// orb feel (Visual Layer Addendum §2 tuning table)
    pub orb_x: f64,
    pub orb_y: f64,
    pub orb_size_px: f64,
    pub friction: f64,
    pub restitution: f64,
    pub throw_threshold: f64,
    pub rest_threshold: f64,
    /// whether the floating orb window is shown at all
    pub orb_visible: bool,
    /// global hotkey that shows/hides the orb (tauri accelerator syntax)
    pub hotkey_orb: String,
    /// global hotkey that shows/focuses the panel
    pub hotkey_panel: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: "offline".into(),
            cloud_model: String::new(),
            local_model: "qwen3:0.8b".into(),
            ollama_base_url: "http://127.0.0.1:11434".into(),
            asr_provider: "local".into(),
            asr_base_url: "https://api.groq.com/openai/v1".into(),
            asr_model: "whisper-large-v3".into(),
            speed: "normal".into(),
            allow_dangerous: false,
            custom_instructions: String::new(),
            orb_x: 1240.0,
            orb_y: 780.0,
            orb_size_px: 56.0,
            friction: 0.92,
            restitution: 0.55,
            throw_threshold: 120.0,
            rest_threshold: 8.0,
            orb_visible: true,
            hotkey_orb: "alt+space".into(),
            hotkey_panel: "alt+b".into(),
        }
    }
}

pub fn settings_path() -> PathBuf {
    let dir = std::env::var("APPDATA")
        .map(|d| PathBuf::from(d).join("blink"))
        .unwrap_or_else(|_| std::env::temp_dir().join("blink"));
    let _ = std::fs::create_dir_all(&dir);
    dir.join("settings.json")
}

/// Best-effort quarantine of an unparseable settings file: rename it to
/// `<live>.corrupt-<unix_ts>` beside the live path so the bytes stay
/// recoverable. Never panics; on failure the corrupt file simply stays where
/// it is (still recoverable by hand).
fn quarantine_corrupt(live: &Path) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut target = live.as_os_str().to_owned();
    target.push(format!(".corrupt-{}", ts));
    let _ = std::fs::rename(live, PathBuf::from(target));
}

/// Unique per-writer tmp path: writers may race (Settings app vs orb
/// position persistence), so every save gets its own tmp file name and only
/// ever renames its own bytes.
fn tmp_path_for(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let mut s = path.as_os_str().to_owned();
    s.push(format!(".tmp-{}-{}-{}", std::process::id(), nanos, n));
    PathBuf::from(s)
}

impl Settings {
    pub fn load() -> Self {
        Self::load_from(&settings_path())
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&settings_path())
    }

    /// Load from an explicit path. Missing file -> defaults. Existing but
    /// unparseable file -> quarantine the bytes, then defaults.
    pub fn load_from(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(s) => s,
                Err(_) => {
                    quarantine_corrupt(path);
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    /// Atomically persist to an explicit path: serialize, write a unique tmp
    /// file, flush it, then rename over the live file. On rename failure the
    /// tmp file is removed and the error is returned; the live file was never
    /// touched, so callers can simply retry.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = tmp_path_for(path);
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        // best-effort durability: flush the tmp bytes before the rename so a
        // power loss cannot leave the renamed file without its content
        let _ = std::fs::File::open(&tmp).and_then(|f| f.sync_all());
        match std::fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e.to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    /// Unique hermetic root per test (safe under the default multi-threaded
    /// test harness; no environment mutation).
    fn fresh_root(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "blink-settings-test-{}-{}-{}-{}",
            tag,
            std::process::id(),
            nanos,
            n
        ));
        fs::create_dir_all(&dir).expect("create test root");
        dir
    }

    #[test]
    fn t1_missing_file_loads_defaults_without_touching_disk() {
        let p = fresh_root("t1").join("settings.json");
        let s = Settings::load_from(&p);
        assert_eq!(s.provider, "offline");
        assert_eq!(s.hotkey_orb, "alt+space");
        assert!(!p.exists(), "load must not create the settings file");
    }

    #[test]
    fn t2_save_then_load_roundtrip() {
        let p = fresh_root("t2").join("settings.json");
        let mut s = Settings::default();
        s.provider = "cloud".into();
        s.cloud_model = "test-model".into();
        s.orb_x = 111.5;
        s.orb_y = 222.5;
        s.hotkey_panel = "alt+shift+b".into();
        s.save_to(&p).expect("save must succeed");
        let back = Settings::load_from(&p);
        assert_eq!(back.provider, "cloud");
        assert_eq!(back.cloud_model, "test-model");
        assert_eq!(back.orb_x, 111.5);
        assert_eq!(back.orb_y, 222.5);
        assert_eq!(back.hotkey_panel, "alt+shift+b");
    }

    #[test]
    fn t3_partial_json_fills_defaults() {
        let p = fresh_root("t3").join("settings.json");
        // valid JSON but only one field — serde(default) must fill the rest
        fs::write(&p, r#"{"provider":"local"}"#).expect("write partial");
        let s = Settings::load_from(&p);
        assert_eq!(s.provider, "local");
        assert_eq!(s.local_model, "qwen3:0.8b");
        assert!(s.orb_visible);
    }

    #[test]
    fn t4_corrupt_file_defaults_and_quarantined() {
        let root = fresh_root("t4");
        let p = root.join("settings.json");
        let corrupt = "{\"provider\":\"cloud\",\"orb_x\":12.5"; // truncated mid-write
        fs::write(&p, corrupt).expect("write corrupt");

        let s = Settings::load_from(&p);
        assert_eq!(s.provider, "offline", "corrupt file must fall back to defaults");

        let quarantined: Vec<_> = fs::read_dir(&root)
            .expect("read dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("settings.json.corrupt"))
            .collect();
        assert!(
            !quarantined.is_empty(),
            "corrupt settings file must be quarantined, found files: {:?}",
            quarantined
        );
        let qbytes = fs::read(root.join(&quarantined[0])).expect("read quarantined");
        assert_eq!(
            String::from_utf8_lossy(&qbytes),
            corrupt,
            "quarantine must preserve the corrupt bytes"
        );
        assert!(!p.exists(), "corrupt file must not stay at the live path");
    }

    #[test]
    fn t5_no_tmp_leftover_after_save() {
        let root = fresh_root("t5");
        let p = root.join("settings.json");
        Settings::default().save_to(&p).expect("save");
        let leftovers: Vec<_> = fs::read_dir(&root)
            .expect("read dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "tmp files must be cleaned: {:?}", leftovers);
        assert!(p.exists(), "settings.json must exist after save");
    }

    #[test]
    fn t6_concurrent_writers_file_always_parses() {
        let p = fresh_root("t6").join("settings.json");
        let threads = 8;
        let rounds = 40;
        let mut handles = Vec::new();
        for t in 0..threads {
            let p_thread = p.clone();
            handles.push(std::thread::spawn(move || {
                for r in 0..rounds {
                    let mut s = Settings::load_from(&p_thread);
                    s.provider = "cloud".into();
                    s.custom_instructions = format!("writer-{t}-round-{r}");
                    s.orb_x = 100.0 + t as f64;
                    s.orb_y = 200.0 + r as f64;
                    s.save_to(&p_thread).expect("save in writer thread");
                    // observer sample: the file on disk must ALWAYS parse
                    let back = Settings::load_from(&p_thread);
                    assert!(
                        back.custom_instructions.starts_with("writer-"),
                        "torn read: settings file does not parse as a complete writer payload"
                    );
                }
            }));
        }
        for h in handles {
            h.join().expect("writer thread panicked");
        }
        let final_s = Settings::load_from(&p);
        assert!(final_s.custom_instructions.starts_with("writer-"));
    }
}
