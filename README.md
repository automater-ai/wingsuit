# Wingsuit — Automater™ Mini

**Say the word. Mini does it.**

Voice-first desktop control (**Wingsuit**), free local dictation, AI agent monitor & approvals, local session search + Recall MCP — in one small floating bar.

MPL-2.0 · Windows · macOS · Linux · Local-first by default · No telemetry · No account required

[Download Installer](https://automater.ai/downloads/?app=mini)
· [Product Page](https://automater.ai/mini/)
· [Changelog](https://automater.ai/changelog/?app=mini)
· [Standalone Recall MCP](https://github.com/automater-ai/recall)

> **Source-build note:** This repository builds **Automater Mini (community build)** with local-first defaults and zero background telemetry. Wingsuit desktop control, Monitor, local Search, Recall MCP, and BYOK/local AI planners work out of the box from source. Local voice dictation and talk-back require the separate [`automater-voice`](https://github.com/automater-ai/automater-voice) worker binary and its native libraries (not bundled in this repo); set `AUTOMATER_MINI_VOICE_WORKER` or place the worker beside the executable. Official signed installers from [automater.ai/downloads](https://automater.ai/downloads/?app=mini) bundle the speech worker.

---

## What Wingsuit & Mini do

- **Wingsuit desktop control:** Start a spoken sentence with **"Wingsuit"** (or press `Ctrl+Alt+W` and type) to run multi-step jobs on your computer — open, click, type, scroll, and switch apps. Every risky action (send, delete, buy, publish, merge, close) pauses and asks for your explicit approval. Password fields are never filled and are blacked out fail-closed before any cloud planner sees a screenshot. Press `Esc` twice from any app to abort immediately.
- **Small orders run 100% locally with zero AI:** Commands like *"open Calculator"*, *"scroll down"*, *"next tab"*, *"save"*, *"copy"*, *"paste"*, *"undo"*, and *"check my AIs"* execute deterministically on your machine without touching any model.
- **Three execution modes:** **Background** (default — keeps your mouse free), **Drive** (takes pointer/keyboard step-by-step with a visible screen-edge glow and click ring), and **Live** (voice-duplex or local Hands-Free loop).
- **Free local voice typing:** Leave out the wake word and Mini dictates locally using open weights (**Parakeet TDT 0.6B v3**, **Streaming Zipformer 20M**, **Silero VAD**) and reads agent replies aloud via **Kokoro 82M**. No word cap, no trial clock, no account.
- **Monitor & native approvals:** Watch **Claude Code**, **OpenAI Codex**, and **Gemini CLI** for waiting prompts and approve or deny Claude Code and Codex permission requests natively from the bar via `automater-mini hook`. Install free **Automater Lite** alongside Mini to stream live AI quota rings and usage bars across six providers locally into the same bar (Mini never reads your AI login tokens).
- **Local Search & built-in Recall MCP:** Unified `Ctrl+K` search across Core 5 local chats (Claude Code, Codex, Gemini CLI, Grok CLI, Grok Bot) and dictation history in a local SQLite FTS5 index with 16 secret-masking rules. Shares its index with [standalone Recall](https://github.com/automater-ai/recall) (`~/.automater-recall/index.db`).

---

## Platform support (honest 3-tier matrix)

| Capability | Windows 10/11 (x64) | macOS (Apple silicon) | Linux (x64, X11) |
| --- | --- | --- | --- |
| **Signed official installer** | Primary | Voice typing, Monitor & Search | Voice typing, Monitor & Search (`.deb`, AppImage) |
| **Wingsuit desktop control** | Full (Drive, Background, Live, click ring, `Esc×2` stop) | Accessibility preview (source build; requires Accessibility & Screen Recording permissions) | Experimental X11 source build (`xdotool`, `xclip`); **Wayland not supported** |
| **Local voice typing** | Pastes into focused window + live pill | Pastes with Accessibility permission, or Copy from bar | Pastes on X11 (`xdotool`/`xclip`), Copy from bar elsewhere |
| **Monitor, Search & Recall MCP** | Full | Full | Full |

---

## Local-first defaults & optional Automater Fast

Official installers and community source builds ship with **identical neutral, local-first defaults**:

- **Zero network calls on cold start:** No background ticker, no silent provider probing, no automatic session restore in local-only mode.
- **Bring your own planner:** Use local models (**Ollama** or **LM Studio**), your installed **Claude Code** or **Codex** CLI, or your own API key (**Anthropic**, **OpenAI**, **Google Gemini**, **OpenRouter**).
- **Optional Automater Fast (off by default):** If you want instant zero-key desktop control without configuring an API key or local model, you can explicitly opt in from **Settings → Control** with your email address and a 6-digit verification code. Starter credits are included; paid top-ups apply afterward. Mini sends `Sec-GPC: 1` and companion sign-in never triggers ad-network conversion reporting.
- **Want zero hosted code in the binary?** Compile with hosted opt-in completely stripped out:

```sh
cargo build -p automater-mini --release --locked --no-default-features --features custom-protocol
```

---

## Exact network behavior

| Feature | When it connects | Destination |
| --- | --- | --- |
| **Cold start (default)** | Never | None (0 bytes sent) |
| **Small orders & local models** | Never | Stays on your computer (`localhost` Ollama / LM Studio only) |
| **Local Search & Recall MCP** | Never | Local SQLite FTS5 index only |
| **Speech model downloads** | Only when you enable local voice typing (once, hash-verified) | Upstream model host catalogued in `crates/automater-voice-models` |
| **BYOK cloud planners** | Only while a Wingsuit job or Live session runs (after first-run consent) | Your chosen provider (`api.anthropic.com`, `api.openai.com`, `generativelanguage.googleapis.com`, `openrouter.ai`) |
| **Usage rings** | Never (read locally from Automater Lite’s shared cache) | Stays on your computer (zero provider API calls or token reads) |
| **Automater Fast (opt-in)** | Only if you explicitly sign in from Settings | `api.automater.ai` (`Sec-GPC: 1`, accessibility tree & prompt only — no screenshots) |
| **Auto-updater** | Disabled in community builds | None |

---

## Build from source

Install Rust, Node.js 22, pnpm 10.29.2, Python 3, and the [Tauri v2 prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS. On Debian/Ubuntu, also install `libasound2-dev`. On Windows, use an MSVC Rust toolchain.

```sh
pnpm install --frozen-lockfile
pnpm typecheck
pnpm test
pnpm build
cargo test --locked --workspace
pnpm tauri build --no-bundle -- --locked
```

> **Note:** The pinned lockfiles pair `@tauri-apps/api` `2.12.5` / `@tauri-apps/cli` `2.12.6` with the `tauri` Rust crate `2.11.5`. If your Tauri CLI enforces matching minor versions, pass `--ignore-version-mismatches` before `--`.

To build a strictly local-only binary with **Automater Fast** compiled out:

```sh
cargo build -p automater-mini --release --locked --no-default-features --features custom-protocol
```

---

## Who builds this

Built by **Alien Lab**. Our own AI usage, live on the Automater leaderboard. Mini uploads no usage.

<p align="center">
  <a href="https://automater.ai/leaderboard/u/alienlab">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://automater.ai/leaderboard/cards/alienlab.svg?format=insights&period=all_time&theme=dark">
      <source media="(prefers-color-scheme: light)" srcset="https://automater.ai/leaderboard/cards/alienlab.svg?format=insights&period=all_time&theme=light">
      <img src="https://automater.ai/leaderboard/cards/alienlab.svg?format=insights&period=all_time&theme=dark" alt="Alien Lab live AI usage insights card on the Automater leaderboard" width="560">
    </picture>
  </a>
</p>

---

## Licenses & acknowledgments

- **Mini application code & neutral assets:** [MPL-2.0](LICENSE)
- **Shared Wingsuit, OS control, overlay, hotkey, dictation & voice-model crates:** [Apache-2.0](LICENSE-APACHE)
- **Shared JSON, SQLite, local chat-index & Recall crates:** [MIT](LICENSE-MIT)
- **Third-party credits:** Secret masking adapted from `kenn-io/agentsview` (MIT); voice activity detection adapted from `walidboulanouar/freefall` (MIT); speech weights include NVIDIA Parakeet TDT 0.6B v3 (CC BY 4.0) and optional separately supplied `automater-voice` binaries link native libraries including GPL-3.0 `espeak-ng`. See [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md), [TRADEMARKS.md](TRADEMARKS.md), and [CONTRIBUTING.md](CONTRIBUTING.md).

Automater, Automater Mini, and Wingsuit are trademarks of Automater; see [TRADEMARKS.md](TRADEMARKS.md).
