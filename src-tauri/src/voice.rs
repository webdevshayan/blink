//! Voice lane: cpal mic capture → 16 ms VAD frames → segmented utterances →
//! streaming ASR (cloud BYOK; local provider when configured) → final
//! transcript runs the pipeline. Windows only (cpal); the pure VAD/segmenter
//! logic lives in blink-audio/blink-asr and is tested everywhere.
//!
//! The realtime audio callback only buffers; VAD + ASR run on a worker
//! thread so network latency never glitches the mic.

use blink_asr::{AsrEvent, CloudAsr, Segmenter};
use blink_audio::{AudioFrame, PcmRing, Vad, VadConfig};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

use blink_asr::StreamingAsr as _;
use blink_models::KeySlot;
use crate::settings::Settings;

pub struct VoiceState {
    /// mono 16 kHz capture ring (fed by the realtime callback)
    pub ring: Arc<Mutex<PcmRing>>,
    /// push-to-talk: buffered ring at press, drained at release
    pub ptt_ring: Arc<Mutex<PcmRing>>,
    pub ptt_armed: Arc<AtomicBool>,
    pub always_on: Arc<AtomicBool>,
    pub active: AtomicBool,
    /// live mic level for the orb's audio lane: RMS × 1000, 0..=1000
    pub level: Arc<AtomicU32>,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            ring: Arc::new(Mutex::new(PcmRing::new(16000 * 30))), // 30 s @16k
            ptt_ring: Arc::new(Mutex::new(PcmRing::new(16000 * 30))),
            ptt_armed: Arc::new(AtomicBool::new(false)),
            always_on: Arc::new(AtomicBool::new(false)),
            active: AtomicBool::new(false),
            level: Arc::new(AtomicU32::new(0)),
        }
    }
}

/// ASR provider: the bundled local whisper server first (zero setup — the
/// user never installs a model), cloud BYOK as the fallback when the
/// bundled engine is not present.
async fn asr_provider(app: &AppHandle) -> Result<Box<dyn blink_asr::StreamingAsr>, String> {
    if let Ok(url) = crate::asr::ensure_local(app).await {
        return Ok(Box::new(blink_asr::LocalWhisper::new(url)));
    }
    Ok(Box::new(asr_cloud()?))
}

fn asr_cloud() -> Result<CloudAsr, String> {
    let s = Settings::load();
    let from_slot = |slot: KeySlot| blink_models::load_key(slot).map_err(|e| e.to_string());
    let key = match from_slot(KeySlot::Asr)? {
        Some(k) => Some(k),
        None => from_slot(KeySlot::OpenRouter)?,
    };
    let key = key.ok_or("No local ASR bundled and no ASR key set — install the full Blink build (bundled whisper) or add an ASR key.")?;
    Ok(CloudAsr::new(&s.asr_base_url, key, &s.asr_model))
}

/// Start the mic + worker loop.
pub fn start_voice(app: AppHandle) -> Result<(), String> {
    let state = app.state::<VoiceState>();
    if state.active.load(Ordering::SeqCst) {
        return Ok(());
    }
    state.active.store(true, Ordering::SeqCst);

    #[cfg(windows)]
    {
        // realtime capture thread: mic → 16 kHz mono → ring
        let app_cap = app.clone();
        std::thread::spawn(move || -> Result<(), String> {
            // v0.6.0 fix (b1 adversarial pass): a failed capture start used to
            // return Err into the void — the thread Result was dropped,
            // `active` stayed true, start_voice early-returned Ok on every
            // retry, the mic never captured, and the worker thread ticked
            // forever at zero level. capture_exit flips the flag back off so
            // the guard re-opens, and the error is surfaced to the orb.
            let started = (|| -> Result<(), String> {
                use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
            let host = cpal::default_host();
            let device = host.default_input_device().ok_or("no microphone found")?;
            let cfg = device.default_input_config().map_err(|e| e.to_string())?;
            let in_rate = cfg.sample_rate().0;
            let channels = cfg.channels() as usize;
            let ring = Arc::clone(&app_cap.state::<VoiceState>().ring);
            let ptt_armed = app_cap.state::<VoiceState>().ptt_armed.clone();
            let ptt_ring = Arc::clone(&app_cap.state::<VoiceState>().ptt_ring);
            let level1000 = Arc::clone(&app_cap.state::<VoiceState>().level);
            let down = move |samples: &[f32]| -> Vec<i16> {
                // BUGFIX (v0.6.0): this loop used to index `samples[i * channels]`
                // while iterating `i < samples.len()` — for any multi-channel mic
                // the index ran past the end and panicked with
                // "range start index 966 out of range for slice of length 960".
                // Iterate FRAMES (samples.len() / channels), never raw samples.
                let channels = channels.max(1);
                let frames = samples.len() / channels;
                let step = (in_rate as f32 / 16000.0).max(1.0);
                let mut out = Vec::with_capacity(frames + 1);
                let mut i = 0.0f32;
                while (i as usize) < frames {
                    let s = samples[i as usize * channels];
                    out.push((s.clamp(-1.0, 1.0) * 32767.0) as i16);
                    i += step;
                }
                out
            };
            let err_fn = |e| eprintln!("cpal: {e}");
            let stream = device
                .build_input_stream(
                    &cfg.into(),
                    move |data: &[f32], _: &_| {
                        let mono = down(data);
                        // live meter for the orb's audio lane (RMS of the chunk)
                        if !mono.is_empty() {
                            let rms = (mono.iter().map(|&s| (s as f32 / 32768.0)).map(|s| s * s)
                                .sum::<f32>() / mono.len() as f32)
                                .sqrt();
                            let lvl = ((rms * 1000.0).min(1000.0).max(0.0)) as u32;
                            level1000.store(lvl, Ordering::Relaxed);
                        }
                        ring.lock().unwrap().push(&mono);
                        if ptt_armed.load(Ordering::SeqCst) {
                            ptt_ring.lock().unwrap().push(&mono);
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())?;
            stream.play().map_err(|e| e.to_string())?;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(300));
                if !app_cap.state::<VoiceState>().active.load(Ordering::SeqCst) {
                    break;
                }
            }
            drop(stream);
            Ok(())
            })();
            let out = capture_exit(&app_cap.state::<VoiceState>().active, started);
            if let Err(e) = &out {
                let _ = app_cap.emit(
                    "blink://event",
                    json!({"kind": "voice-error", "label": e.clone()}),
                );
            }
            out
        });

        // worker thread: ring → VAD → segmenter → ASR → events → pipeline
        let app_work = app.clone();
        std::thread::spawn(move || {
            let vad = Mutex::new(Vad::new(VadConfig::default()));
            let seg = Mutex::new(Segmenter::new(16000));
            let mut meter_tick: u32 = 0;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(16));
                if !app_work.state::<VoiceState>().active.load(Ordering::SeqCst) {
                    break;
                }
                // live audio lane: ~5 events/s while the mic lane is up
                meter_tick = meter_tick.wrapping_add(1);
                if meter_tick % 12 == 0 {
                    let lvl = app_work.state::<VoiceState>().level.load(Ordering::Relaxed);
                    let _ = app_work.emit("blink://event", json!({"kind": "voice-meter", "level": lvl}));
                }
                if !app_work.state::<VoiceState>().always_on.load(Ordering::SeqCst) {
                    continue; // push-to-talk mode handles its own drain
                }
                let chunk = app_work.state::<VoiceState>().ring.lock().unwrap().drain();
                if chunk.is_empty() {
                    continue;
                }
                process_chunk(&app_work, &vad, &seg, &chunk);
            }
        });
    }

    #[cfg(not(windows))]
    {
        let _ = &state;
        return Err("Voice capture is Windows-only in v0.2; type the goal instead.".into());
    }
    Ok(())
}

/// Pure exit decision for the capture thread (v0.6.0 fix, b1 adversarial
/// pass). A failed mic-capture start MUST flip `VoiceState::active` back off
/// so `start_voice`'s early-return guard re-opens (retry becomes possible and
/// the worker thread exits at its next tick), and the error must reach the
/// caller so the UI can surface it. Success leaves the flag untouched.
fn capture_exit(active: &AtomicBool, res: Result<(), String>) -> Result<(), String> {
    match res {
        Ok(()) => Ok(()),
        Err(e) => {
            active.store(false, Ordering::SeqCst);
            Err(e)
        }
    }
}

pub fn stop_voice(app: &AppHandle) {
    let state = app.state::<VoiceState>();
    state.active.store(false, Ordering::SeqCst);
    state.always_on.store(false, Ordering::SeqCst);
}

/// Push-to-talk release: transcribe the buffered ring as one utterance.
pub fn ptt_release(app: &AppHandle) {
    let state = app.state::<VoiceState>();
    state.ptt_armed.store(false, Ordering::SeqCst);
    let pcm = state.ptt_ring.lock().unwrap().drain();
    if pcm.len() < 16000 / 4 {
        return; // <250 ms — ignore
    }
    let app2 = app.clone();
    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread().build() {
            Ok(rt) => rt,
            Err(_) => return,
        };
        // resolve the provider inside the rt — the local whisper server may
        // need to spawn first (bundled, zero setup)
        let asr = match rt.block_on(asr_provider(&app2)) {
            Ok(a) => a,
            Err(e) => {
                let _ = app2.emit("blink://event", json!({"kind": "asr-error", "label": e}));
                return;
            }
        };
        match rt.block_on(asr.transcribe(&pcm, 16000)) {
            Ok(text) if !text.trim().is_empty() => {
                let _ = app2.emit("blink://event", json!({"kind": "asr-final", "label": text}));
                run_from_voice(app2, text);
            }
            Ok(_) => {}
            Err(e) => {
                let _ = app2.emit("blink://event", json!({"kind": "asr-error", "label": e.to_string()}));
            }
        }
    });
}

fn process_chunk(app: &AppHandle, vad: &Mutex<Vad>, seg: &Mutex<Segmenter>, chunk: &[i16]) {
    let mut vad = vad.lock().unwrap();
    let mut seg = seg.lock().unwrap();
    for frame_start in (0..chunk.len()).step_by(512) {
        let slice = &chunk[frame_start..(frame_start + 512).min(chunk.len())];
        let frame = AudioFrame { samples: slice.to_vec(), sample_rate: 16000 };
        let ev = vad.process(&frame);
        let is_boundary = matches!(
            ev,
            blink_audio::VadEvent::UtterancePause { .. } | blink_audio::VadEvent::SpeechEnd { .. }
        );
        if !is_boundary {
            // speech frames just buffer inside the segmenter
            let _ = seg.on_vad(ev, slice, |_, _| Ok(String::new()));
            continue;
        }
        // boundary: transcribe the whole utterance buffer (local whisper —
        // bundled — or cloud BYOK; one blocking call on the worker thread)
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() {
            if let Ok(asr) = rt.block_on(asr_provider(app)) {
                let out = seg.on_vad(ev, slice, |pcm, rate| {
                    rt.block_on(asr.transcribe(&pcm, rate))
                });
                for a_ev in out {
                    emit_asr(app, a_ev);
                }
            } else {
                // no provider available: still reset the segmenter on boundaries
                let _ = seg.on_vad(ev, slice, |_, _| Ok(String::new()));
            }
        }
    }
}

fn emit_asr(app: &AppHandle, ev: AsrEvent) {
    match ev {
        AsrEvent::Partial { text } => {
            let _ = app.emit("blink://event", json!({"kind": "asr-partial", "label": text}));
        }
        AsrEvent::Final { text } => {
            let _ = app.emit("blink://event", json!({"kind": "asr-final", "label": text.clone()}));
            run_from_voice(app.clone(), text);
        }
        AsrEvent::Error { message } => {
            let _ = app.emit("blink://event", json!({"kind": "asr-error", "label": message}));
        }
    }
}

/// Voice finals drive the pipeline — unless the user says stop (§ intent).
fn run_from_voice(app: AppHandle, text: String) {
    let goal = text.trim().to_string();
    if goal.len() < 3 {
        return;
    }
    let lower = goal.to_lowercase();
    if lower == "stop" || lower == "cancel" || lower.contains("never mind") {
        let state = app.state::<crate::pipeline::PipelineState>();
        state.cancel.store(true, Ordering::SeqCst);
        let _ = app.emit("blink://event", json!({"kind": "pipeline-cancelled", "label": "stopped by voice"}));
        return;
    }
    tauri::async_runtime::spawn(async move {
        let _ = crate::pipeline::run_goal(app, goal).await;
    });
}

#[cfg(test)]
mod capture_exit_tests {
    use super::*;

    #[test]
    fn failure_reopens_start_guard_and_passes_error_through() {
        let active = AtomicBool::new(true);
        let err = capture_exit(&active, Err("no microphone found".into())).unwrap_err();
        assert_eq!(err, "no microphone found");
        assert!(
            !active.load(Ordering::SeqCst),
            "a failed start must flip active off (start_voice's early-return guard re-opens)"
        );
    }

    #[test]
    fn success_is_a_noop_on_the_flag() {
        let active = AtomicBool::new(true);
        assert!(capture_exit(&active, Ok(())).is_ok());
        assert!(active.load(Ordering::SeqCst), "success must not flip the flag");
    }

    #[test]
    fn retry_after_failure_attempts_a_fresh_capture() {
        let active = AtomicBool::new(true);
        let _ = capture_exit(&active, Err("device stream error".into()));
        // simulate start_voice's early-return guard: it proceeds only when
        // active is false
        assert!(!active.load(Ordering::SeqCst), "retry must not early-return");
    }
}
