//! Blink settings — persisted to %APPDATA%\blink\settings.json. BYOK keys
//! never live here: they go to the OS key store (Windows Credential Manager)
//! via blink-models.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

impl Settings {
    pub fn load() -> Self {
        std::fs::read_to_string(settings_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(settings_path(), json).map_err(|e| e.to_string())
    }
}
