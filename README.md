# Blink

**Agentic computer use, on your desktop. An open-source take on OpenAI's Blink: type a goal, watch the agent click, type and navigate your screen in real time, interrupt and steer it whenever you want.**

Powered by **your own OpenRouter key (BYOK)** — free models only, zero subscriptions.

## How it works

- You type a goal in the floating Blink panel.
- The agent takes a screenshot of your screen every step, reasons about it with a free vision model from OpenRouter, and performs **one action per step** (click, double-click, right-click, type, key combo, scroll).
- You watch everything live: a cyan highlight shows exactly where the agent is about to click, and the status chip narrates each step.
- **You are always in control** — Blink-style:
  - **Move your mouse** → the agent immediately pauses and hands control back to you.
  - **Esc twice** (or the Stop button) → instant stop, no actions are sent afterwards.
  - **Steer mid-flight** — type follow-up instructions while it works; it adapts on the next step.
  - Optional **custom instructions** are baked into every run.
- When the goal is done, the agent calls `done` with a summary — shown on the overlay and in the panel.
- There is also a **Chat** tab that can answer questions about your current screen (screenshot-aware chat), still BYOK.

## BYOK + free models (always)

- Add your OpenRouter API key once (stored locally on your device, never sent anywhere except OpenRouter).
- Press **Refresh** in Settings: the app pulls the live `/api/v1/models` catalog and filters it to **free** models with **vision** input — that's what computer use needs.
- Pick any model from the list; your choice is remembered. No paid models are ever used by default.

## Safety model

- The agent is instructed never to perform destructive actions (deleting data, sending money/messages) unless your goal explicitly demands it.
- Pause-on-mouse-move means a stray automation can't fight you for the cursor.
- Screenshots stay in memory for the current conversation turn; nothing is stored on disk.

## Platform

- Windows: `Blink_x.y.z_x64-setup.exe` (NSIS installer) — see Releases. Built from CI on every version tag.
- Input/screenshot stack: `xcap` (screen), `enigo` (mouse/keyboard), `device_query` (global Esc + cursor tracking).
- UI: Tauri 2 (panel + transparent click-through overlay window).

## Build from source

```bash
cargo install tauri-cli --version "^2"   # optional
cargo tauri build                        # or: cd src-tauri && cargo build --release
```

CI builds the Windows NSIS installer for every `v*` tag and publishes it to GitHub Releases.

## Testing (what we verify)

- `cargo test -p agent-core` — agent loop unit tests against mocks (tool parsing, coordinate mapping, steering, pause/resume, stop, max-steps, rate-limit recovery).
- `OPENROUTER_API_KEY=… cargo test -p agent-core --test live -- --ignored` — live tests: key validation (valid + invalid), free/vision model catalog, a **real vision click test** (model must click a rendered red button within tolerance) and a **full agent loop on a mock desktop** (double-click icon → click Save → click Save in dialog → done).

## Roadmap

- Voice input (speech-to-text via any free STT endpoint)
- Multi-monitor support
- Portable .exe build
- macOS/Linux polish (current input stack is cross-platform but only Windows is CI-tested)

License: MIT.
