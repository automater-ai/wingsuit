// SPDX-License-Identifier: MIT
//! Minimal JSON-RPC 2.0 wire types and MCP protocol version negotiation for
//! newline-delimited stdio framing.

use automater_json::{json, Value};

pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;

/// Hard cap for one incoming JSON-RPC line (4 MiB). Larger lines are refused
/// with `-32600` without buffering unbounded data into memory.
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RpcMessage {
    pub id: Option<Value>,
    pub method: String,
    pub params: Option<Value>,
}

pub fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    if let Some(req) = requested {
        for supported in SUPPORTED_PROTOCOL_VERSIONS {
            if *supported == req {
                return supported;
            }
        }
    }
    DEFAULT_PROTOCOL_VERSION
}

pub fn parse_line(line: &str) -> Result<RpcMessage, (Option<Value>, i64, &'static str)> {
    let parsed: Value =
        automater_json::from_str(line).map_err(|_| (None, PARSE_ERROR, "Parse error"))?;
    let Some(obj) = parsed.as_object() else {
        return Err((None, INVALID_REQUEST, "Invalid Request"));
    };
    let id = match obj.get("id") {
        None | Some(Value::Null) => None,
        Some(v @ Value::String(_)) | Some(v @ Value::Number(_)) => Some(v.clone()),
        Some(_) => return Err((None, INVALID_REQUEST, "Invalid Request: bad id")),
    };
    let Some(method) = obj.get("method").and_then(|v| v.as_str()) else {
        return Err((id, INVALID_REQUEST, "Invalid Request: missing method"));
    };
    let params = obj.get("params").cloned();
    Ok(RpcMessage {
        id,
        method: method.to_string(),
        params,
    })
}

pub fn response_line(id: &Value, result: Value) -> String {
    let mut s = automater_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
    .unwrap_or_else(|_| {
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization error\"}}".to_string()
    });
    s.push('\n');
    s
}

pub fn error_line(id: Option<&Value>, code: i64, message: &str) -> String {
    let mut s = automater_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id.cloned().unwrap_or(Value::Null),
        "error": {
            "code": code,
            "message": message,
        }
    }))
    .unwrap_or_else(|_| {
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization error\"}}".to_string()
    });
    s.push('\n');
    s
}
