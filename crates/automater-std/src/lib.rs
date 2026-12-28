//! Zero-dependency Rust `std`-first utility primitives for the Automater workspace.
//!
//! Replaces external utility crates (`dunce`, `hex`, `base64`, `fs2`, `walkdir`,
//! `wait-timeout`, `anyhow`, `open`, `getrandom`, `zeroize`, `unicode-segmentation`,
//! `winreg`, `keyring`, `notify-rust`, `notify`, `quick-xml`, `object`, `chrono-tz`,
//! `sentry`, `zbus`, `indexmap`, `ryu`, `serde`/`serde_json`) and centralizes the
//! single `ring` + `rustls` + `webpki-roots` boundary.

#[cfg(feature = "http")]
pub mod async_rt;
pub mod runtime;
pub mod base64;
pub mod chrono;
#[cfg(feature = "crypto")]
pub mod crypto;
pub mod dbus;
pub mod err;
pub mod fs;
pub mod grapheme;
pub mod hex;
#[cfg(feature = "http")]
pub mod http;
pub use automater_json as json;
pub mod keyring;
pub mod macho;
pub mod notify;
pub mod open;
pub mod order_map;
pub mod path;
pub mod process;
pub mod qr;
pub mod rand;
pub mod ryu;
pub mod sentry;
pub mod sha256;
pub mod sha384;
pub mod time;
#[cfg(feature = "http")]
pub mod tls;
pub mod tz;
pub mod url;
pub mod walk;
pub mod watch;
pub mod winreg;
pub mod ws;
pub mod xml;
pub mod zeroize;
