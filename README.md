# Blink

**A voice-driven, tool-first desktop agent for Windows — the open-source take on agentic computer use.**

Speak or type a goal; Blink sees your screen, plans tool calls, and operates your PC — opening apps, clicking accessible controls, launching URLs, annotating what it's about to do — while you watch live and stay in control: move your mouse and it yields instantly.

- **Local-first by design — including a fully offline mode.** Three ways to run, your pick in Settings → Planner: **Offline** (new in v0.3.0): Blink downloads a curated fleet of open-source, sub-1B Apache-2.0 GGUF specialists once (~1.0 GB core trio) and serves them with the bundled llama.cpp engine on 127.0.0.1 — after that, zero internet, zero keys, zero cloud: a **decision model** (Qwen3-0.6B), a **tool-calling expert** (Qwen2.5-0.5B), a **vision grounder** (SmolVLM-500M, 256M fast variant available), a **safety judge** (SmolLM2-360M) and a single-task **code expert** (Qwen2.5-Coder-0.5B). No Ollama needed — the engine ships inside the installer. **Ollama tier**: point Blink at a running Ollama (`qwen3:0.8b` planner, `tev1:0.8b` judge). **BYOK cloud tier**: paste an OpenRouter key (free vision models work great). Keys live in the **OS key store** (Windows Credential Manager), never on disk, never in the frontend.
- **BYOK cloud tier.** Or plug in an OpenRouter key (free vision models work great) — keys live in the **OS key store** (Windows Credential Manager), never on disk, never in the frontend.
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
The Orb is the agent's body on your desktop: a small, always-on-top glowing orb window (Skydive-style, pure-CSS bloom — no render loops, ~0 idle CPU). It is NOT a full-screen overlay: v0.4.x's full-screen transparent webview was the memory hog (WebView2 re-composited the whole screen every frame and the panel starved → GBs of RAM, "Not Responding"). v0.5 makes the Orb its own tiny window: drag it anywhere (it stays), **click it to open the panel**, right-click for the menu (panel / settings / hide / quit), and toggle it instantly with the **global hotkey** (default `Alt+Space`, configurable). It has six states (idle, listening, thinking, acting, blocked, error) and remembers its position across restarts.

The Orb is the agent's body on your desktop: a draggable puck above every window. Drag it anywhere and it stays; **throw it** and it slides with real momentum, decelerates with friction (0.92/frame), and bounces off screen edges (restitution 0.55) until it comes to rest — thresholds are all tunable in `settings.json`. It has six states (idle, listening, thinking, acting, blocked, error), is the origin of every annotation, and **yields the instant you touch it**. It remembers its position across restarts. The overlay is click-through everywhere except the Orb itself.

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
src-tauri            # Tauri 2 shell: pipeline runner, voice lane, gates, model manager, global hotkeys, orb + settings windows
ui/panel             # 5-tab control surface: Session, Voice, Models, Chat, Settings
ui/orb               # the Orb (its own always-on-top window)
ui/settings          # the Settings desktop app (provider/BYOK/voice/hotkeys/orb)
```

## Getting started (Windows 10/11 x64)

1. Download `Blink_0.2.0_x64-setup.exe` from **Releases** and install (WebView2 auto-installs if missing).
2. Pick your brain in **Settings → Planner**:
   - *Offline* (recommended for privacy): Models tab → **Offline fleet** → download the core trio (~1.0 GB, SHA-256 verified) → pick "Offline" in Settings → Run. Nothing leaves your machine from then on.
   - *Cloud*: paste a free OpenRouter key → **Refresh models** → pick one → Save. (Keys go to Windows Credential Manager.)
   - *Local*: install [Ollama](https://ollama.com), then pull models from the **Models** tab (Minimal pack first).
3. **Session** → type a goal → **Run**. Or **Voice** → hold the PTT button / enable always-listening → just say it.
4. Watch the Orb act on your screen. Move your mouse anytime to take over.

## Development

```bash
cargo test --workspace            # pure crates, 120+ tests, runs everywhere
cargo check --workspace           # full build incl. Windows backends
cargo tauri build                 # NSIS installer
```

Coding standards: Rust 2021, `thiserror` for errors, no `unwrap()` in library code, all model calls through `blink-llm`, all OS automation through `blink-exec`.

## Status — v0.3.0

Shipped and CI-verified (windows-latest): the full pipeline architecture, execution ladder with real UIA/OCR/enigo/xcap backends, voice lane (cpal + VAD + cloud ASR), safety gates, speculative pre-warm, Orb window + Settings desktop app + global hotkeys, model manager, MCP client, BYOK + keyring — and now the **offline fleet**: bundled llama.cpp engine, app-managed sub-1B specialist downloads (resumable + SHA-256 verified), role-routed planners (tools → decision fallback, vision grounding), offline chat, one-click latency self-test, fixed loopback ports, engines stopped on app exit. Loopback hardening (issues #5/#7): every fleet server binds 127.0.0.1 only AND requires a per-session 256-bit auth token (`--api-key`, regenerated every app start) — another local process that knows the ports gets 401; in-app clients also throttle through a shared 30 req/s token bucket and refuse chat bodies over 2 MB. The engine + fleet flow is live-tested end-to-end (spawn → health → chat 158 ms → correct `open_app` tool call).

Roadmap: offline whisper ASR pack (voice without a key) · GPU layer auto-detect (`BLINK_FLEET_NGL`) presets · window-edge collision mode for the Orb · Excalidraw/browser MCP servers wired end-to-end · 50-task benchmark suite · macOS/Linux ports.

## License

MIT. Models keep their own licenses (shown before download).
