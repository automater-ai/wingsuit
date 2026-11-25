# Automater™ Mini

Mini is a free, open-source app for on-device dictation. Press a hotkey, speak
and paste into the app you’re using. Review recent takes and save your preferred
spellings. Optional Talk Back reads Claude Code notifications aloud. Windows has
a floating dictation pill option. Hotkey paste on macOS needs
Accessibility permission. Linux automatic paste uses X11 with `xdotool` and
`xclip`. Copy remains available in the Mini window.

Mini has no account or telemetry. Speech runs locally. Mini downloads its speech
models on first use.

[Find official downloads on automater.ai](https://automater.ai/downloads/?app=mini&src=mini-github)
or [read the Mini changelog](https://automater.ai/changelog/?app=mini).

For a searchable local library of your AI sessions, see [Automater Lite](https://automater.ai/?src=mini-github).
For the full workspace, see [Automater Desktop](https://automater.ai/desktop/?src=mini-github).

## Build and test the community edition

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

Run `pnpm tauri dev` to open the app during development. To use dictation or
talk-back, build a matching [automater-voice](https://github.com/automater-ai/automater-voice)
worker and set `AUTOMATER_MINI_VOICE_WORKER` to the executable's absolute path.
Mini also finds the worker beside its executable or in the app's resource
directory. See the worker project's instructions for its native library
requirements.

This source export builds **Mini (community build)** with a neutral icon.
See [licensing and dependency notices](THIRD-PARTY-NOTICES.md),
[trademark policy](TRADEMARKS.md), and the [contribution guide](CONTRIBUTING.md).
