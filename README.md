# Automater™ Mini

Dictate locally, hear your agents speak, search past coding sessions and track up to two AI usage limits from a floating strip.

MPL-2.0 · Windows · macOS · Linux · No account · Runs locally on your hardware

[Download for Windows](https://automater.ai/downloads/?app=mini&src=mini-github)
· [Changelog](https://automater.ai/changelog/?app=mini)
· [Standalone Recall MCP](https://github.com/automater-ai/recall)

## What it does

**Hotkey dictation.** Hold or toggle. Key chords or modifiers only, like
Ctrl+Win. Works next to apps that use the same keys.

**Floating strip.** Drag the circular mark, grip or text to move Mini.
Click Menu for Voice, Chats, Activity, Agents or Settings. The menu stays
above each section as the window adjusts to its contents. Previous and Next
page through sections taller than your screen. Long conversations scroll in Chats.
Move the pointer away to fold the window, or choose Back.
Typing, keyboard navigation and folder pickers keep it open. The strip shows
live dictation, the last pasted or copyable words, and captions while agents
speak. Local agent messages can flag a status change or request your attention.
After five seconds a finished caption returns to the idle strip. When Mini is
in the tray, a temporary strip leaves keyboard focus in your editor.

**Local Chats (Core 5).** Browse, filter, and read your local AI coding
conversations across **Claude Code**, **OpenAI Codex**, **Gemini CLI**,
**Grok CLI**, and **Grok Bot**. Indexed locally with SQLite FTS5; 16 secret
rules mask credentials before anything is written to disk, and thinking/tool
payloads stay excluded.

**`Ctrl+K` Search Everything.** One keyboard shortcut searches across your
Core 5 conversations, dictation history, spoken agent lines, and quick actions
in a single unified palette.

**Built-in Recall MCP.** Open **Agents → Copy MCP config** and merge the
`automater-recall` entry into your AI client's MCP settings. Reconnect the
client. It starts the installed Mini executable with the argument `mcp` over
stdio, without opening a window. Copy the config again if you move the app.
No npm package or Automater account is required.

| Tool | What the client can read |
| --- | --- |
| `automater_recall_search` | Matches from your local coding sessions |
| `automater_recall_get` | A masked excerpt or paginated transcript |
| `automater_status` | Index location, counts and scan progress |
| `automater_usage` | Cached limits for your selected usage rings, with check and reset times when available |

Mini shares its index with [standalone Recall](https://github.com/automater-ai/recall)
at `~/.automater-recall/index.db` (`%LOCALAPPDATA%\automater-recall\index.db` on Windows).
Only Mini offers the usage tool. Register one server per client to avoid duplicate tools.
Connect only clients you trust. A client may send tool results to its AI provider.

**Voice activity.** Every take is kept with Copy. Agent replies are kept with
Play.

**Agents talk back.** One click adds Claude Code hooks, so finished tasks are
read aloud.

**Learns your spelling.** A dictionary, plus corrections you make after a paste
(Windows).

**AI usage at a glance.** Choose up to two providers under **Settings → Appearance →
Usage on the strip**. Claude Code, Codex and Kimi Code support direct checks.
Z.ai requires Automater Lite, as do some Claude sign-ins. Mini prefers a recent
Lite reading for each selected provider. The rings show the fullest plan window.

`automater_usage` takes no arguments. It reads the selected rings from a local
cache and never contacts a provider or reads sign-in files. Open Mini to refresh
missing readings or values older than 15 minutes. Clearing your selection stops
usage sharing immediately.

## Screenshots

| Voice activity | Voice, with usage rings | Settings, Usage |
| --- | --- | --- |
| ![Voice activity: each take with its length, Pasted, and Copy](docs/media/voice-activity.webp) | ![Voice tab with the last takes and Claude and Codex usage rings in the footer](docs/media/voice-usage-rings.webp) | ![Settings, Usage: pick up to two providers for the footer](docs/media/settings-usage.webp) |

Expanded views from an earlier Windows 11 build. The usage numbers are sample values.

## What touches the network

| What | When | Goes to |
| --- | --- | --- |
| Speech models | First run, once | The model host |
| Updates | None (no automatic production updater in community build) | — |
| Usage rings | When selected, normally every 10 minutes if a fresh Lite reading is unavailable | The selected provider |
| Local chats & Recall index | Never | Stays on your computer |
| Your voice, your text | Never | Stays on your computer |

## Need more chat sources or cross-device sync?

Automater Lite offers broader provider support, session digests, notes
and optional PRO cross-device sync. Mini yields dictation to Lite when it runs.

<p align="center">
  <img src="docs/media/usage-pop.webp" alt="A usage ring opened: Claude's weekly and 5-hour limits, from Automater Lite" width="320">
</p>

[Get Automater Lite](https://automater.ai/?src=mini-github)
· [Standalone Recall MCP](https://github.com/automater-ai/recall)
· [Automater Desktop](https://automater.ai/desktop/?src=mini-github)

## Build from source

Install Rust, Node.js 22, pnpm 10.29.2, Python 3 and the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS.
On Debian or Ubuntu, also install `libasound2-dev` for microphone and audio output.
On Windows, use an MSVC Rust toolchain.

```sh
pnpm install --frozen-lockfile
pnpm typecheck
pnpm test
pnpm build
cargo test --locked --workspace
pnpm tauri build --no-bundle -- --locked
```

> **Note:** The pinned lockfiles pair `@tauri-apps/api` `2.12.5` / `@tauri-apps/cli` `2.12.6` with the `tauri` Rust crate `2.11.5`. If your Tauri CLI enforces matching minor versions, pass `--ignore-version-mismatches` before `--`.

Run `pnpm tauri dev` to open the app during development. Local chats, usage
rings and the MCP server work without a speech worker. Dictation and talk-back
require a separate `automater-voice` worker and its native libraries. This
repository does not include them. If you have a compatible worker, set
`AUTOMATER_MINI_VOICE_WORKER` to its absolute path or put it beside the Mini
executable or in the app's resource directory.

This source export builds **Mini (community build)** with a neutral icon.
Local session search uses the MIT-licensed `automater-local-index`
and `automater-recall-bin` crates shared with [Automater™ Recall](https://github.com/automater-ai/recall).
See [licensing and dependency notices](THIRD-PARTY-NOTICES.md),
[trademark policy](TRADEMARKS.md), and the [contribution guide](CONTRIBUTING.md).

MPL-2.0 for the Mini app code; Apache-2.0 for dictation/voice-model crates; MIT
for local-index and Recall crates. Automater and the Automater mark are
trademarks; see TRADEMARKS.md. Made by [AUTOMATER.ai](https://automater.ai/?src=mini-github).
