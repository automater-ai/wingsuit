// SPDX-License-Identifier: MIT
//! Library entrypoint for `automater-recall`, exposing both the standalone MCP
//! stdio server (also callable from Automater Mini via `automater-mini mcp`)
//! and the human/scriptable CLI (`search`, `get`, `index`, `status`, `serve`).

pub mod mcp;
pub mod protocol;
pub mod render;

use crate::mcp::{run_stdio_with_io, SERVER_NAME, SERVER_VERSION};
use crate::render::{render_get_result, render_search_result, render_status};
use automater_local_index::{
    load_config, GetArgs, GetLevel, IndexEnv, LocalIndex, ProviderId, SearchArgs, DEFAULT_LIMIT,
    MAX_LIMIT,
};
use std::io::{self, BufReader};

/// Open the default shared Recall index and run the MCP stdio server until EOF.
pub fn run_mcp_stdio() -> Result<(), String> {
    run_mcp_with_snapshot(None)
}

/// Share the same index and framing with a host that supplies one local snapshot.
pub fn run_mcp_with_snapshot(snapshot: Option<&mcp::SnapshotTool>) -> Result<(), String> {
    let mut index = LocalIndex::open_default().map_err(|e| e.to_string())?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    mcp::run_stdio_with_snapshot(&mut index, BufReader::new(stdin.lock()), stdout.lock(), snapshot)
        .map_err(|e| e.to_string())
}

/// Run the MCP stdio server with a custom `IndexEnv` (useful for tests).
pub fn run_mcp_stdio_with_env(env: IndexEnv) -> Result<(), String> {
    let index_path = env.default_index_path().map_err(|e| e.to_string())?;
    let config_path = env.default_config_path().map_err(|e| e.to_string())?;
    let config = load_config(&config_path);
    let mut index = LocalIndex::open_with(&index_path, Some(&config_path), env, config)
        .map_err(|e| e.to_string())?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    run_stdio_with_io(&mut index, BufReader::new(stdin.lock()), stdout.lock())
        .map_err(|e| e.to_string())
}

/// Dispatch CLI arguments (excluding argv[0]) and return a process exit code.
pub fn run_cli(args: &[String]) -> i32 {
    match run_cli_inner(args) {
        Ok(()) => 0,
        Err(msg) => {
            eprintln!("[{SERVER_NAME}] {msg}");
            1
        }
    }
}

fn run_cli_inner(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return run_mcp_stdio();
    }
    match args[0].as_str() {
        "serve" | "mcp" => run_mcp_stdio(),
        "-V" | "--version" | "version" => {
            println!("{SERVER_NAME} {SERVER_VERSION}");
            Ok(())
        }
        "-h" | "--help" | "help" => {
            print_help();
            Ok(())
        }
        "index" => cmd_index(&args[1..]),
        "status" => cmd_status(&args[1..]),
        "search" => cmd_search(&args[1..]),
        "get" => cmd_get(&args[1..]),
        other => Err(format!(
            "Unknown subcommand '{other}'. Run '{SERVER_NAME} --help' for usage."
        )),
    }
}

fn print_help() {
    println!(
        "{SERVER_NAME} {SERVER_VERSION} — local-only AI session search & MCP server\n\
\n\
USAGE:\n\
  {SERVER_NAME}                       Run MCP server over stdio (default)\n\
  {SERVER_NAME} serve                 Run MCP server over stdio\n\
  {SERVER_NAME} index [--budget-ms N] [--json]\n\
  {SERVER_NAME} status [--refresh] [--json]\n\
  {SERVER_NAME} search [QUERY] [--provider P] [--project NAME] [--from ISO] [--to ISO] [--limit N] [--cursor N] [--no-refresh] [--json]\n\
  {SERVER_NAME} get <SESSION_ID> [--full | --excerpt] [--around N] [--before N] [--after N] [--cursor N] [--max-tokens N] [--json]\n\
\n\
PROVIDERS:\n\
  claude-code, codex, gemini, grok, grok-bot\n\
\n\
ENVIRONMENT:\n\
  AUTOMATER_RECALL_DIR    Override index directory (default: ~/.automater-recall or %LOCALAPPDATA%\\automater-recall)\n\
  AUTOMATER_RECALL_HOME   Override home directory scanned for session transcripts"
    );
}

fn next_flag_val<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i)
        .map(|s| s.as_str())
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn parse_usize(val: &str, flag: &str) -> Result<usize, String> {
    val.parse::<usize>()
        .map_err(|_| format!("{flag} expects a non-negative integer, got '{val}'"))
}

fn parse_u32(val: &str, flag: &str) -> Result<u32, String> {
    val.parse::<u32>()
        .map_err(|_| format!("{flag} expects a non-negative integer, got '{val}'"))
}

fn cmd_index(args: &[String]) -> Result<(), String> {
    let mut budget_ms: Option<u64> = None;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--budget-ms" => {
                let raw = next_flag_val(args, &mut i, "--budget-ms")?;
                budget_ms = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("--budget-ms expects milliseconds, got '{raw}'"))?,
                );
            }
            "--json" => as_json = true,
            other => return Err(format!("Unknown flag for index: {other}")),
        }
        i += 1;
    }

    let mut index = LocalIndex::open_default().map_err(|e| e.to_string())?;
    let report = index.refresh(budget_ms).map_err(|e| e.to_string())?;
    if as_json {
        println!(
            "{}",
            automater_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "indexed={} skipped={} removed={} incomplete={} discovery_incomplete={}",
            report.indexed,
            report.skipped,
            report.removed,
            report.incomplete.len(),
            report.discovery_incomplete
        );
    }
    Ok(())
}

fn cmd_status(args: &[String]) -> Result<(), String> {
    let mut refresh = false;
    let mut as_json = false;
    for arg in args {
        match arg.as_str() {
            "--refresh" => refresh = true,
            "--json" => as_json = true,
            other => return Err(format!("Unknown flag for status: {other}")),
        }
    }

    let mut index = LocalIndex::open_default().map_err(|e| e.to_string())?;
    if refresh {
        let _ = index
            .refresh(Some(crate::mcp::status_refresh_budget_ms()))
            .map_err(|e| e.to_string())?;
    }
    let status = index.status().map_err(|e| e.to_string())?;
    if as_json {
        println!(
            "{}",
            automater_json::to_string_pretty(&status).map_err(|e| e.to_string())?
        );
    } else {
        println!("{}", render_status(&status));
    }
    Ok(())
}

fn cmd_search(args: &[String]) -> Result<(), String> {
    let mut query_parts: Vec<String> = Vec::new();
    let mut providers: Vec<ProviderId> = Vec::new();
    let mut project: Option<String> = None;
    let mut from: Option<String> = None;
    let mut to: Option<String> = None;
    let mut limit: usize = DEFAULT_LIMIT;
    let mut cursor: Option<usize> = None;
    let mut auto_refresh = true;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" | "-p" => {
                let raw = next_flag_val(args, &mut i, "--provider")?;
                providers.push(ProviderId::parse(raw).ok_or_else(|| {
                    format!(
                        "Unknown provider '{raw}'. Supported: claude-code, codex, gemini, grok, grok-bot."
                    )
                })?);
            }
            "--project" => {
                project = Some(next_flag_val(args, &mut i, "--project")?.to_string());
            }
            "--from" => {
                from = Some(next_flag_val(args, &mut i, "--from")?.to_string());
            }
            "--to" => {
                to = Some(next_flag_val(args, &mut i, "--to")?.to_string());
            }
            "--limit" | "-n" => {
                let v = parse_usize(next_flag_val(args, &mut i, "--limit")?, "--limit")?;
                if v < 1 || v > MAX_LIMIT {
                    return Err(format!("--limit must be between 1 and {MAX_LIMIT}"));
                }
                limit = v;
            }
            "--cursor" => {
                cursor = Some(parse_usize(
                    next_flag_val(args, &mut i, "--cursor")?,
                    "--cursor",
                )?);
            }
            "--no-refresh" => auto_refresh = false,
            "--json" => as_json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("Unknown flag for search: {flag}"));
            }
            term => query_parts.push(term.to_string()),
        }
        i += 1;
    }

    let query = if query_parts.is_empty() {
        None
    } else {
        Some(query_parts.join(" "))
    };
    let mut index = LocalIndex::open_default().map_err(|e| e.to_string())?;
    let res = index
        .search(&SearchArgs {
            query,
            providers,
            project,
            from,
            to,
            limit: Some(limit),
            cursor,
            auto_refresh,
        })
        .map_err(|e| e.to_string())?;

    if as_json {
        println!(
            "{}",
            automater_json::to_string_pretty(&res).map_err(|e| e.to_string())?
        );
    } else {
        println!("{}", render_search_result(&res));
    }
    Ok(())
}

fn cmd_get(args: &[String]) -> Result<(), String> {
    let mut session_id: Option<String> = None;
    let mut level = GetLevel::Excerpt;
    let mut around: Option<u32> = None;
    let mut before: Option<u32> = None;
    let mut after: Option<u32> = None;
    let mut cursor: Option<u32> = None;
    let mut max_tokens: Option<usize> = None;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--full" => level = GetLevel::Full,
            "--excerpt" => level = GetLevel::Excerpt,
            "--around" => {
                around = Some(parse_u32(
                    next_flag_val(args, &mut i, "--around")?,
                    "--around",
                )?);
            }
            "--before" => {
                before = Some(parse_u32(
                    next_flag_val(args, &mut i, "--before")?,
                    "--before",
                )?);
            }
            "--after" => {
                after = Some(parse_u32(
                    next_flag_val(args, &mut i, "--after")?,
                    "--after",
                )?);
            }
            "--cursor" => {
                cursor = Some(parse_u32(
                    next_flag_val(args, &mut i, "--cursor")?,
                    "--cursor",
                )?);
            }
            "--max-tokens" => {
                max_tokens = Some(parse_usize(
                    next_flag_val(args, &mut i, "--max-tokens")?,
                    "--max-tokens",
                )?);
            }
            "--json" => as_json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("Unknown flag for get: {flag}"));
            }
            positional => {
                if session_id.is_some() {
                    return Err(format!("Unexpected positional argument: {positional}"));
                }
                session_id = Some(positional.to_string());
            }
        }
        i += 1;
    }

    let session_id =
        session_id.ok_or_else(|| "get requires a <SESSION_ID> argument".to_string())?;
    let index = LocalIndex::open_default().map_err(|e| e.to_string())?;
    let res = index
        .get(&GetArgs {
            session_id,
            level,
            around,
            before,
            after,
            cursor,
            max_tokens,
        })
        .map_err(|e| e.to_string())?;

    if as_json {
        println!(
            "{}",
            automater_json::to_string_pretty(&res).map_err(|e| e.to_string())?
        );
    } else {
        println!("{}", render_get_result(&res));
    }
    Ok(())
}
