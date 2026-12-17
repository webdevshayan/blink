# Blink

**A voice-driven, tool-first desktop agent for Windows — the open-source take on agentic computer use.**

Speak or type a goal; Blink sees your screen, plans tool calls, and operates your PC — opening apps, clicking accessible controls, launching URLs, annotating what it's about to do — while you watch live and stay in control: move your mouse and it yields instantly.

- **Install and it works — completely local, zero setup (v0.6.0).** Blink IS the orb: one glowing orb on your desktop, no panel, no settings app. Everything ships inside the installer — the llama.cpp engine, the whole 6-model offline fleet (~2.4 GB of sub-1B Apache-2.0 GGUF specialists: decision, tool-calling, vision, judge, code) and whisper.cpp speech-to-text with its model. No keys, no model downloads, no Ollama — after install, zero internet, zero cloud. BYOK cloud (OpenRouter) and Ollama tiers remain available for power users via `%APPDATA%/blink/settings.json`; keys live in the **OS key store** (Windows Credential Manager), never on disk, never in the frontend.
- **Tool-first, pixel-last.** The execution ladder tries, in order: UIA patterns (no mouse movement) → OCR-grounded clicks → VLM grounding → raw coordinates — verifying the screen actually changed after every step and advancing a tier when it didn't. That is why Blink is fast *and* reliable on the apps you actually use.

## How it works

```
Voice (cpal mic → 16 ms VAD → streaming ASR)  or  typed goal
        ↓
Intent router (Rust state machine over ASR partials — starts on the first verb)
        ↓
Speculative executor (pre-warm reversible targets while you speak, commit on final, roll back on redirect)
        ↓
Tool-call planner (local Ollama or BYOK cloud, JSON tool schema)
        ↓
Safety judge (reversible / irreversible / dangerous — heuristic + local Tev; gates + undo receipts)
        ↓
Execution ladder: UIA → OCR → VLM → raw   (+ verification loop)
        ↓
The Blink Orb (what you see)
```

### The Blink Orb
The Orb IS the app (v0.6.0): a small, always-on-top glowing orb window (pure-CSS bloom — no render loops, ~0 idle CPU). Drag it anywhere (it stays), **click it and it expands into the input card**: an auto-resizing task box, a hold-to-talk mic button (speech-to-text runs on the bundled whisper.cpp server, fully local), a **live screen lane** and a **live mic lane**, and the task feed where the agent's steps, answers and safety gates (inline Approve/Deny) appear. Toggle the orb with the **global hotkey** (default `Alt+Space`), open the card with `Alt+B`. It has six states (idle, listening, thinking, acting, blocked, error) and remembers its position across restarts. There is no panel and no settings window — the pipeline defaults to the bundled offline fleet, and the few advanced knobs live in `settings.json`.

### Annotations

The agent points the way a human would: circles, arrows, highlights, text labels, freehand strokes, laser dots — all with fades (default 4 s), all visual-only so they never add latency to a task.

### Safety (default-on, non-negotiable)

- Irreversible actions (send, delete, purchase, submit, pay) **require your explicit confirmation** before anything happens; a pending gate dies the moment you move the mouse.
- Dangerous actions are blocked outright unless you flip the policy switch in settings.
- Every action carries an undo receipt; moving your physical mouse yields control within ~120 ms; Esc ×2 and the word "stop" both stop everything.
- Zero telemetry. Network is used only for explicit model downloads and optional BYOK calls.

## Repo layout

```
crates/
  blink-intent       # verb/slot state machine over ASR partials, redirects, fuzzy app match
  blink-audio        # 16 ms VAD frames, push-to-talk, PCM ring
  blink-asr          # VAD-segmented streaming ASR (partials + finals), cloud provider
  blink-llm          # tool schema, CloudPlanner (OpenRouter) + OllamaPlanner, tolerant parser
  blink-exec         # execution ladder (UIA → OCR → VLM → raw) + verification, Windows backends
  blink-speculator   # pre-warm / commit / rollback, undo receipts
  blink-safety       # heuristic + Tev judge, confirmation gates, interrupt expiry
  blink-models       # manifest, packs, resumable SHA-256 downloads, Ollama detection, keyring
  blink-local        # offline fleet: sub-1B specialist GGUFs, model store, bundled llama-server manager, fixed 127.0.0.1 ports
  blink-mcp          # MCP stdio client (initialize / tools/list / tools/call)
  blink-orb          # orb state machine, ownership, config
  blink-annotate     # annotation wire schema (circle, rect, arrow, line, highlight, text, freehand, laser, clear)
  blink-overlay      # orb physics, annotation store
agent-core           # cloud visual autopilot (BYOK free vision models) — the "watch it click" mode
src-tauri            # Tauri 2 shell: pipeline runner, voice lane, bundled whisper ASR, gates, global hotkeys, orb window
ui/orb               # the Orb + the expanded input card (task box, mic, live screen/audio, feed)
```

## Getting started (Windows 10/11 x64)

1. Download `Blink_0.6.0_x64-setup.exe` from **Releases** and install (WebView2 auto-installs if missing). The installer bundles the whole local fleet + whisper — nothing is downloaded later.
2. The orb appears. Click it, type a goal → **Run** — or hold the mic and just say it. Everything runs locally on 127.0.0.1; nothing leaves your machine.
3. Watch the live screen lane and the task feed; approve/deny safety gates inline. Move your mouse anytime to take over.
4. Toggle the orb with `Alt+Space`; open the card with `Alt+B`. Power-user knobs (BYOK OpenRouter, cloud models, orb position/size) live in `%APPDATA%/blink/settings.json`.

## Development

```bash
cargo test --workspace            # pure crates, 120+ tests, runs everywhere
cargo check --workspace           # full build incl. Windows backends
cargo tauri build                 # NSIS installer
```

Coding standards: Rust 2021, `thiserror` for errors, no `unwrap()` in library code, all model calls through `blink-llm`, all OS automation through `blink-exec`.

## Status — v0.6.0

Shipped and CI-verified (windows-latest): the full pipeline architecture, execution ladder with real UIA/OCR/enigo/xcap backends, safety gates, Orb-only UI (click-to-expand input card with autoresize textarea, hold-to-talk mic, live screen + mic lanes, task feed, inline gates), global hotkeys, MCP client, BYOK + keyring — and now **everything bundled**: llama.cpp engine, the whole 6-model offline fleet (~2.4 GB, SHA-256 verified in CI) and a whisper.cpp local ASR server + model ship inside the NSIS installer, so there is no Settings app, no Models tab and no download step. Loopback hardening (issues #5/#7): every fleet server binds 127.0.0.1 only AND requires a per-session 256-bit auth token (`--api-key`, regenerated every app start) — another local process that knows the ports gets 401; in-app clients also throttle through a shared 30 req/s token bucket and refuse chat bodies over 2 MB. The installer kills leftover Blink/llama-server/whisper processes before copying files (the v0.5.0 locked-dll upgrade bug), and the release gate installs + launches the app on a clean Windows runner before the exe is considered good.

Roadmap: GPU layer auto-detect (`BLINK_FLEET_NGL`) presets · window-edge collision mode for the Orb · Excalidraw/browser MCP servers wired end-to-end · 50-task benchmark suite · macOS/Linux ports.

## License

MIT. Models keep their own licenses (all bundled fleet + whisper models are Apache-2.0).
