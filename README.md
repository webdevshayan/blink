# Blink

**A voice-driven, tool-first desktop agent for Windows — the open-source take on agentic computer use.**

Speak or type a goal; Blink sees your screen, plans tool calls, and operates your PC — opening apps, clicking accessible controls, launching URLs, annotating what it's about to do — while you watch live and stay in control: move your mouse and it yields instantly.

- **Local-first by design.** Tiny models run via Ollama (`qwen3:0.8b` planner, `tev1:0.8b` judge, vision grounders); nothing leaves your machine. Model packs (Minimal ~600 MB / Standard ~1.2 GB / Power ~4 GB) download on first run via the built-in model manager — the installer bundles no weights.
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
The Blink Orb + annotation overlay (what you see)
```

### The Blink Orb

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
  blink-mcp          # MCP stdio client (initialize / tools/list / tools/call)
  blink-orb          # orb state machine, ownership, config
  blink-annotate     # annotation wire schema (circle, rect, arrow, line, highlight, text, freehand, laser, clear)
  blink-overlay      # orb physics, annotation store
agent-core           # cloud visual autopilot (BYOK free vision models) — the "watch it click" mode
src-tauri            # Tauri 2 shell: pipeline runner, voice lane, gates, model manager, orb hover watcher
ui/panel             # 5-tab control surface: Session, Voice, Models, Chat, Settings
ui/overlay           # the Orb (drag/throw physics) + annotation canvas + status chip
```

## Getting started (Windows 10/11 x64)

1. Download `Blink_0.2.0_x64-setup.exe` from **Releases** and install (WebView2 auto-installs if missing).
2. Pick your brain in **Settings**:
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

## Status — v0.2.0

Shipped and CI-verified (windows-latest): the full pipeline architecture, execution ladder with real UIA/OCR/enigo/xcap backends, voice lane (cpal + VAD + cloud ASR), safety gates, speculative pre-warm, Orb + annotation overlay, model manager, MCP client, BYOK + keyring.

Roadmap: local whisper ASR pack · window-edge collision mode for the Orb · Excalidraw/browser MCP servers wired end-to-end · 50-task benchmark suite · macOS/Linux ports.

## License

MIT. Models keep their own licenses (shown before download).
