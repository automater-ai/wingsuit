# Licensing and third-party notices

- Mini application code and the neutral assets are available under [MPL-2.0](LICENSE).
- The shared dictation and voice-model crates are available under [Apache-2.0](LICENSE-APACHE).
- The shared local chat-index and Recall crates (`crates/automater-local-index`, `crates/automater-recall-bin`) are available under MIT; secret masking rules in `crates/automater-local-index/src/mask.rs` are adapted from `kenn-io/agentsview` (MIT License, Copyright (c) 2026 Kenn Software LLC).
- The bundled Archivo font is distributed under the [SIL Open Font License 1.1](src/assets/ARCHIVO-LICENSE.txt).

[Cargo.lock](Cargo.lock) and [pnpm-lock.yaml](pnpm-lock.yaml) record dependency versions
and integrity hashes. Rust crates carry their licence declarations and texts in
the corresponding crates.io packages. JavaScript packages carry them in their
registry tarballs. Build tools and runtime dependencies are both represented in
the locks. For the resolved inventory, run `cargo metadata --locked --format-version 1`
and `pnpm licenses list --json` after installing dependencies.

A community build contains no speech worker or model weights. Mini launches
a separately supplied [automater-voice](https://github.com/automater-ai/automater-voice)
worker. Consult that worker's notices before redistributing it. Its default binary
links native code including GPL-3.0 espeak-ng. The shared voice-model crate
catalogues the upstream locations and hashes of downloads. Each downloaded
model has its own upstream terms.
