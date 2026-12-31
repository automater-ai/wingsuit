<div align="center">
  <img src="docs/media/mini-logo.png" alt="Automater Mini" width="128" height="128">
  <h1>Wingsuit — Automater™ Mini</h1>
  <p><strong>Say the word. Mini does it.</strong></p>
  <p>
    Voice-first desktop control (<strong>Wingsuit</strong>), free local dictation, AI agent monitor &amp; native approvals, and local session search + Recall MCP — in one small floating bar.
  </p>
  <p>
    <code>MPL-2.0</code> · <code>Windows</code> · <code>macOS</code> · <code>Linux</code> · <code>Local-first by default</code> · <code>No telemetry</code> · <code>No account required</code>
  </p>
  <p>
    <a href="https://automater.ai/downloads/?app=mini&ref=github&utm_source=github&utm_medium=referral&utm_campaign=wingsuit-readme&utm_content=hero-download&src=github-wingsuit-readme"><strong>Download Installer</strong></a>
    &nbsp;·&nbsp;
    <a href="https://automater.ai/mini/?ref=github&utm_source=github&utm_medium=referral&utm_campaign=wingsuit-readme&utm_content=hero-product&src=github-wingsuit-readme">Product Page</a>
    &nbsp;·&nbsp;
    <a href="https://automater.ai/changelog/?app=mini&ref=github&utm_source=github&utm_medium=referral&utm_campaign=wingsuit-readme&utm_content=hero-changelog&src=github-wingsuit-readme">Changelog</a>
    &nbsp;·&nbsp;
    <a href="https://github.com/automater-ai/recall">Standalone Recall MCP</a>
  </p>
</div>

<br>

<p align="center">
  <a href="https://automater.ai/watch/wingsuit/?ref=github&utm_source=github&utm_medium=referral&utm_campaign=wingsuit-readme&utm_content=hero-film&src=github-wingsuit-readme" title="Watch the 1:03 1080p Mini + Wingsuit film with sound">
    <img src="docs/media/hero-video-poster.webp" alt="Play 1080p film: Automater Mini with Wingsuit (1:03)" width="880">
  </a>
  <br>
  <sub><em>▶ Tap or click for the standalone 1080p player with sound &amp; English captions — or expand below to play inline on GitHub Web.</em></sub>
</p>

<details>
<summary>▶ Play inline right here on GitHub (Web — stays on GitHub)</summary>

https://github.com/user-attachments/assets/e341b7db-cf92-4362-a278-a432ac1bf929

</details>

> **Source-build note:** This repository builds **Automater Mini (community build)** with local-first defaults and zero background telemetry. Wingsuit desktop control, Monitor, local Search, Recall MCP, and BYOK/local AI planners work out of the box from source. Local voice dictation and talk-back require the separate [`automater-voice`](https://github.com/automater-ai/automater-voice) worker binary and its native libraries (not bundled in this repo); set `AUTOMATER_MINI_VOICE_WORKER` or place the worker beside the executable. Official signed installers from [automater.ai/downloads](https://automater.ai/downloads/?app=mini&ref=github&utm_source=github&utm_medium=referral&utm_campaign=wingsuit-readme&utm_content=source-note&src=github-wingsuit-readme) bundle the speech worker.

---

## Wingsuit in action

Start a spoken sentence with **"Wingsuit"** (or press `Ctrl+Alt+W` and type) to run multi-step jobs on your computer — open, click, type, scroll, and switch apps.

<p align="center">
  <img src="docs/media/demo-wingsuit.gif" alt="Wingsuit running a multi-step desktop job from the floating bar" width="840">
</p>

<table>
  <tr>
    <td width="33%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/control-app.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/control-app.light.webp">
        <img src="docs/media/control-app.dark.webp" alt="1. Say or type what you want done" width="100%">
      </picture>
      <br>
      <strong>1. Say or type the job</strong><br>
      <sub>Start with "Wingsuit" or press <code>Ctrl+Alt+W</code>.</sub>
    </td>
    <td width="33%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/control-running.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/control-running.light.webp">
        <img src="docs/media/control-running.dark.webp" alt="2. Watch every step run live" width="100%">
      </picture>
      <br>
      <strong>2. Watch every step live</strong><br>
      <sub>Background, Drive, or Live duplex mode.</sub>
    </td>
    <td width="33%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/control-confirm-actions.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/control-confirm-actions.light.webp">
        <img src="docs/media/control-confirm-actions.dark.webp" alt="3. Approve risky actions before they fire" width="100%">
      </picture>
      <br>
      <strong>3. Approve risky actions</strong><br>
      <sub>Send, delete, buy, publish, merge, or close always pause first.</sub>
    </td>
  </tr>
</table>

### Three execution modes

- **Background (default):** Runs via accessibility & UI automation while keeping your mouse and keyboard free.
- **Drive:** Takes the pointer and keyboard step-by-step with a visible screen-edge glow and click ring so you can see every target before it clicks.
- **Live:** Voice-duplex or local Hands-Free loop that talks back as it works.

---

## Safety you can see on screen

When Wingsuit drives your desktop, the screen edge glows and every click target lights up. Password fields are **never filled** and are **blacked out fail-closed** before any cloud planner ever sees a screenshot. Press **`Esc` twice** from any app to abort immediately.

<p align="center">
  <img src="docs/media/demo-drive.gif" alt="Wingsuit Drive mode with visible click ring and edge glow" width="840">
</p>

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/desk-drive.webp" alt="Full desktop view during Wingsuit Drive mode" width="100%">
      <br>
      <strong>Visible Drive-mode edge glow</strong><br>
      <sub>Always obvious when Wingsuit is steering the pointer.</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/desk-ask.webp" alt="Full desktop view pausing for confirmation before a risky action" width="100%">
      <br>
      <strong>Explicit confirmation gate</strong><br>
      <sub>Pauses and asks before sending, deleting, buying, or publishing.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/control-drive.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/control-drive.light.webp">
        <img src="docs/media/control-drive.dark.webp" alt="Drive mode bar controls" width="100%">
      </picture>
      <br>
      <sub>Drive controls with instant pause &amp; <code>Esc×2</code> kill switch</sub>
    </td>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/control-confirm.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/control-confirm.light.webp">
        <img src="docs/media/control-confirm.dark.webp" alt="Confirmation prompt card in the floating bar" width="100%">
      </picture>
      <br>
      <sub>One-click Allow / Deny confirmation directly in the bar</sub>
    </td>
  </tr>
</table>

---

## Small orders — 100% local, zero AI

Common desktop orders execute deterministically on your machine without touching any model or sending a single byte:

> *"open Calculator"* · *"scroll down"* · *"next tab"* · *"save"* · *"copy"* · *"paste"* · *"undo"* · *"check my AIs"*

---

## Free local voice typing & talk-back

Leave out the wake word and Mini dictates locally into whatever app has focus using open weights — no word cap, no trial clock, no account.

<table>
  <tr>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/listening.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/listening.light.webp">
        <img src="docs/media/listening.dark.webp" alt="Live local dictation waveform and streaming transcript" width="100%">
      </picture>
      <br>
      <strong>Live local transcription</strong><br>
      <sub>Streaming words appear in real time while you speak.</sub>
    </td>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/pasted.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/pasted.light.webp">
        <img src="docs/media/pasted.dark.webp" alt="Clean text pasted directly into the focused app" width="100%">
      </picture>
      <br>
      <strong>Instant paste at cursor</strong><br>
      <sub>Drops clean text straight into your editor, chat, or browser.</sub>
    </td>
  </tr>
</table>

| Model | Role | Runs |
| --- | --- | --- |
| **Parakeet TDT 0.6B v3** | High-accuracy final transcription | 100% local |
| **Streaming Zipformer 20M** | Low-latency live word preview | 100% local |
| **Silero VAD** | Voice activity & silence detection | 100% local |
| **Kokoro 82M** | Natural talk-back for agent replies & alerts | 100% local |

---

## One small floating bar

Mini stays out of your way at rest, expands on hover or hotkey, and surfaces agent updates without stealing focus.

<table>
  <tr>
    <td width="33%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/bar-rest.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/bar-rest.light.webp">
        <img src="docs/media/bar-rest.dark.webp" alt="Compact floating bar at rest" width="100%">
      </picture>
      <br>
      <strong>At rest</strong>
    </td>
    <td width="33%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/bar-hover.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/bar-hover.light.webp">
        <img src="docs/media/bar-hover.dark.webp" alt="Floating bar expanded on hover" width="100%">
      </picture>
      <br>
      <strong>Hover controls</strong>
    </td>
    <td width="33%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/bar-news.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/bar-news.light.webp">
        <img src="docs/media/bar-news.dark.webp" alt="Floating bar showing an incoming agent status update" width="100%">
      </picture>
      <br>
      <strong>Ambient agent status</strong>
    </td>
  </tr>
</table>

---

## Monitor, native approvals, local Search & Recall MCP

Watch **Claude Code**, **OpenAI Codex**, and **Gemini CLI** for waiting prompts and approve or deny Claude Code and Codex permission requests natively from the bar via `automater-mini hook`. Press `Ctrl+K` for instant local SQLite FTS5 search across Core 5 local chats (Claude Code, Codex, Gemini CLI, Grok CLI, Grok Bot) and dictation history with 16 secret-masking rules — sharing the same `~/.automater-recall/index.db` index as [standalone Recall](https://github.com/automater-ai/recall).

<table>
  <tr>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/question.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/question.light.webp">
        <img src="docs/media/question.dark.webp" alt="Native AI agent permission prompt in the bar" width="100%">
      </picture>
      <br>
      <strong>Native agent approvals</strong><br>
      <sub>Approve or deny Claude Code &amp; Codex tool prompts from anywhere.</sub>
    </td>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/search.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/search.light.webp">
        <img src="docs/media/search.dark.webp" alt="Unified Ctrl+K local search across chats and dictations" width="100%">
      </picture>
      <br>
      <strong>Unified <code>Ctrl+K</code> local search</strong><br>
      <sub>SQLite FTS5 across local AI sessions and voice transcripts.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/search-chat.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/search-chat.light.webp">
        <img src="docs/media/search-chat.dark.webp" alt="Reading a matched local AI session with secret masking" width="100%">
      </picture>
      <br>
      <strong>Inspect sessions with secret masking</strong><br>
      <sub>16 masking rules keep API keys and tokens out of previews &amp; MCP.</sub>
    </td>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/media/settings-voice.dark.webp">
        <source media="(prefers-color-scheme: light)" srcset="docs/media/settings-voice.light.webp">
        <img src="docs/media/settings-voice.dark.webp" alt="Local voice and model settings drawer" width="100%">
      </picture>
      <br>
      <strong>Clean local settings</strong><br>
      <sub>Pick models, hotkeys, themes, and planners with zero clutter.</sub>
    </td>
  </tr>
</table>

---

## Optional Automater Lite companion bridge (Usage Rings)

Mini never reads your AI login tokens and never polls vendor usage APIs. If you install free [**Automater Lite**](https://automater.ai/downloads/?ref=github&utm_source=github&utm_medium=referral&utm_campaign=wingsuit-readme&utm_content=lite-download&src=github-wingsuit-readme) alongside Mini, Lite writes a local-only usage snapshot that streams live quota rings and usage bars across six AI providers straight into your floating bar.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/monitor-usage.dark.webp">
    <source media="(prefers-color-scheme: light)" srcset="docs/media/monitor-usage.light.webp">
    <img src="docs/media/monitor-usage.dark.webp" alt="Live AI usage rings streamed locally from Automater Lite" width="560">
  </picture>
</p>

<p align="center">
  <a href="https://automater.ai/watch/lite/?ref=github&utm_source=github&utm_medium=referral&utm_campaign=wingsuit-readme&utm_content=lite-film&src=github-wingsuit-readme" title="Watch the 1:09 1080p Automater Lite companion tour">
    <img src="docs/media/lite-video-poster.webp" alt="Play 1080p film: Automater Lite Companion Tour (1:09)" width="840">
  </a>
  <br>
  <sub><em>▶ Tap or click for the standalone 1080p companion tour — or expand below to play inline on GitHub Web.</em></sub>
</p>

<details>
<summary>▶ Play inline right here on GitHub (Web — stays on GitHub)</summary>

https://github.com/user-attachments/assets/53912b8b-2b52-46bd-86c8-5c3d463afa75

</details>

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
| **Crash reporting / analytics / telemetry** | Never | None (zero Sentry, zero telemetry SDKs, zero analytics in the app) |
| **Small orders & local models** | Never | Stays on your computer (`localhost` Ollama / LM Studio only) |
| **Local Search & Recall MCP** | Never | Local SQLite FTS5 index only |
| **Speech model downloads (Community build)** | Only when you enable local voice typing (once, SHA-256 verified) | Direct from `huggingface.co` and `github.com` (zero `automater.ai` requests) |
| **Speech model downloads (Official installer)** | Only when you enable local voice typing (once, SHA-256 verified) | `media.automater.ai` mirror, falling back to `huggingface.co` / `github.com` |
| **BYOK cloud planners** | Only while a Wingsuit job or Live session runs (after first-run consent) | Your chosen provider (`api.anthropic.com`, `api.openai.com`, `generativelanguage.googleapis.com`, `openrouter.ai`) |
| **Usage rings** | Never (read locally from Automater Lite’s shared cache) | Stays on your computer (zero provider API calls or token reads) |
| **Public AI news & model speeds** | Never in Community, local-only, or BYOK modes; only on explicit refresh when opted into Automater Fast in Official builds | `api.automater.ai` (anonymous read-only JSON) |
| **Automater Fast (opt-in)** | Only if you explicitly sign in from Settings | `api.automater.ai` (`Sec-GPC: 1`, accessibility tree & prompt only — no screenshots) |
| **Auto-updater** | Disabled in community builds | None |

---

## Local disk & OS access (what stays on your machine)

For full transparency when auditing the source:

- **Foreground window awareness:** Mini checks the active window title/process name once per second in memory so paste formatting and Wingsuit context match the focused app. It is never logged to disk or sent over the network.
- **Local AI chat index:** Mini indexes local transcripts from `~/.claude/projects`, `~/.codex`, `~/.gemini/tmp`, and `~/.grok/sessions` into `~/.automater-recall/index.db` (SQLite FTS5) with 16 built-in secret-masking rules. Nothing leaves your computer.
- **Loopback-only local IPC:** Mini binds strictly to `127.0.0.1` for local `automater-mini hook` permission prompts and optional local **Automater Lite** companion presence checks.
- **BYOK environment variable fallback:** When you explicitly select a BYOK cloud provider without a saved keyring entry, Mini checks the standard provider env var (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`). Keys are never sent anywhere except that provider.
- **No silent CLI daemon spawns:** `codex app-server` is only pre-warmed if Codex CLI is explicitly selected as your active Wingsuit provider.
- **Optional TypeSafe Jev router:** Disabled by default (`jev_enabled: false`) and makes zero connections unless explicitly opted in.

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
  <a href="https://automater.ai/leaderboard/?ref=github&utm_source=github&utm_medium=referral&utm_campaign=wingsuit-readme&utm_content=leaderboard-badge&src=github-wingsuit-readme">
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
