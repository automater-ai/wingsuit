// SPDX-License-Identifier: MPL-2.0
// Prevents an extra console window on Windows in every build profile.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

fn main() {
    // `automater-mini hook` is what a project's Claude Code hooks run: it
    // must answer before any window or single-instance start-up.
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "hook") {
        std::process::exit(automater_mini_lib::run_hook());
    }
    // `automater-mini mcp` runs the standalone Recall MCP server over stdio
    // against the shared local index without opening a window.
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "mcp") {
        std::process::exit(automater_mini_lib::run_mcp());
    }
    automater_mini_lib::run()
}
