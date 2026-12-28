//! Centralized async runtime facade inside `automater-std`, eliminating direct
//! `tokio` dependencies from all downstream workspace crates.

pub use tokio::{
    io, join, net, pin, process, runtime, select, spawn, sync, task, time,
};
