# Licensing and third-party notices

- Mini application code and the neutral assets are available under [MPL-2.0](LICENSE).
- The shared compression, image, dictation, hotkey, OS control, overlay, voice-model and Wingsuit crates are available under [Apache-2.0](LICENSE-APACHE).
- The shared JSON, JSON derive, standard utilities, SQLite, local chat-index and Recall crates are available under [MIT](LICENSE-MIT). Secret masking rules in `crates/automater-local-index/src/mask.rs` are adapted from `kenn-io/agentsview` (MIT License, Copyright (c) 2026 Kenn Software LLC).
- The voice activity detection in `src-tauri/src/wingsuit_voice.rs` is adapted from `walidboulanouar/freefall` (MIT License, Copyright (c) 2026 Freefall contributors).
- The bundled [Archivo](src/assets/ARCHIVO-LICENSE.txt), [Figtree](src/assets/FIGTREE-LICENSE.txt), [Inter](src/assets/INTER-LICENSE.txt) and [JetBrains Mono](src/assets/JETBRAINS-MONO-LICENSE.txt) fonts are distributed under the SIL Open Font License 1.1.

[Cargo.lock](Cargo.lock) and [pnpm-lock.yaml](pnpm-lock.yaml) record dependency versions
and integrity hashes. Rust crates carry their licence declarations and texts in
the corresponding crates.io packages. JavaScript packages carry them in their
registry tarballs. Build tools and runtime dependencies are both represented in
the locks. For the resolved inventory, run `cargo metadata --locked --format-version 1`
and `pnpm licenses list --json` after installing dependencies.

A community build contains no speech worker or model weights. Mini launches
a separately supplied `automater-voice`
worker. Consult that worker's notices before redistributing it. Its default binary
links native code including GPL-3.0 `espeak-ng`. The shared voice-model crate
catalogues the upstream locations and hashes of downloads (including NVIDIA
Parakeet TDT 0.6B v3 under CC BY 4.0, Streaming Zipformer, Silero VAD, and Kokoro 82M).
Each downloaded model has its own upstream terms.
