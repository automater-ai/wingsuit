// SPDX-License-Identifier: Apache-2.0
//! Canonical **Wingsuit MCP Tool Catalog & Dispatcher** shared by
//! `automater-mini mcp`, Automater Core, and `mcp-gateway`.

use automater_json::{json, JsonSerialize, Value};

use crate::{
    boss::AgentDotState,
    engine::WingsuitEngine,
    grammar::{CoordScale, LineParser},
    safety::SafetyContext,
    target::ExecutionMode,
};

#[derive(Clone, Debug, JsonSerialize)]
#[json(rename_all = "camelCase")]
pub struct McpToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}

pub fn wingsuit_mcp_tools() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec {
            name: "wingsuit_observe",
            description: "Read the current mode, recorded AI Fleet Boss dots, routines and undo depth.",
            input_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        McpToolSpec {
            name: "wingsuit_act",
            description: "Assess wingsuit.v1 command lines through the 5-tier Safety Gate. This tool does not dispatch to a live target.",
            input_schema: json!({
                "type": "object",
                "required": ["lines"],
                "properties": {
                    "lines": { "type": "array", "items": { "type": "string" } },
                    "mode": { "type": "string", "enum": ["dry-run", "background", "drive", "guide"] }
                }
            }),
        },
        McpToolSpec {
            name: "wingsuit_guide",
            description: "Assess non-mutating Guide annotations (box, circle, arrow, highlight, callout, answer). Rendering requires a live target.",
            input_schema: json!({
                "type": "object",
                "required": ["lines"],
                "properties": { "lines": { "type": "array", "items": { "type": "string" } } }
            }),
        },
        McpToolSpec {
            name: "wingsuit_boss_dots",
            description: "List live AI sessions (Claude, Codex, GrokBots, CLI sessions, Cloud agents) ordered by attention urgency.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "state": { "type": "string", "enum": ["blocked", "waiting", "working", "unread", "done"] }
                }
            }),
        },
        McpToolSpec {
            name: "wingsuit_boss_evaluate",
            description: "Evaluate a waiting/blocked AI session prompt against the active SupervisorPolicy and Safety Gate.",
            input_schema: json!({
                "type": "object",
                "required": ["sessionId"],
                "properties": { "sessionId": { "type": "string" } }
            }),
        },
        McpToolSpec {
            name: "wingsuit_set_mode",
            description: "Switch Wingsuit mode between dry-run, background, drive, and guide.",
            input_schema: json!({
                "type": "object",
                "required": ["mode"],
                "properties": { "mode": { "type": "string", "enum": ["dry-run", "background", "drive", "guide"] } }
            }),
        },
        McpToolSpec {
            name: "wingsuit_stop",
            description: "Reset local safety state and observations. Stopping an active task or releasing input requires its host target.",
            input_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
    ]
}

/// Pure synchronous/local dispatcher for deterministic MCP handling inside Mini & Core.
pub fn dispatch_wingsuit_mcp_tool(
    engine: &mut WingsuitEngine,
    current_mode: &mut ExecutionMode,
    tool_name: &str,
    args: &Value,
) -> Result<Value, String> {
    match tool_name {
        "wingsuit_observe" => Ok(json!({
            "protocol": crate::PROTOCOL_VERSION,
            "mode": *current_mode,
            "attentionAgents": engine.watchtower.attention_count(),
            "agents": engine.watchtower.list(None),
            "routines": engine.routines.iter().map(|r| &r.name).collect::<Vec<_>>(),
            "undoDepth": engine.undo.len(),
        })),
        "wingsuit_boss_dots" => {
            let filter = args
                .get("state")
                .and_then(|v| automater_json::from_value::<AgentDotState>(v.clone()).ok());
            Ok(json!({
                "attentionCount": engine.watchtower.attention_count(),
                "dots": engine.watchtower.list(filter),
            }))
        }
        "wingsuit_boss_evaluate" => {
            let sid = args
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing sessionId".to_string())?;
            Ok(json!({
                "sessionId": sid,
                "policy": engine.watchtower.evaluate_waiting_prompt(sid),
            }))
        }
        "wingsuit_set_mode" => {
            let mode: ExecutionMode = automater_json::from_value(
                args.get("mode").cloned().ok_or_else(|| "missing mode".to_string())?,
            )
            .map_err(|e| format!("invalid mode: {e}"))?;
            *current_mode = mode;
            Ok(json!({ "ok": true, "mode": mode }))
        }
        "wingsuit_stop" => {
            engine.safety.stop_and_reset();
            Ok(json!({ "ok": true, "safetyReset": true, "stopped": false, "verified": false }))
        }
        "wingsuit_act" | "wingsuit_guide" => {
            let mode = if tool_name == "wingsuit_guide" {
                ExecutionMode::Guide
            } else {
                args.get("mode")
                    .and_then(|v| automater_json::from_value::<ExecutionMode>(v.clone()).ok())
                    .unwrap_or(*current_mode)
            };
            let lines = args
                .get("lines")
                .and_then(Value::as_array)
                .ok_or_else(|| "missing lines array".to_string())?;
            let mut results = Vec::new();
            let sctx = SafetyContext { mode, ..Default::default() };
            for raw in lines {
                let line = raw.as_str().unwrap_or("");
                match LineParser::parse_line(line, CoordScale::default()) {
                    Ok(cmd) => {
                        let decision = engine.safety.assess(&cmd, &sctx);
                        results.push(json!({ "line": line, "command": cmd, "decision": decision }));
                    }
                    Err(err) => {
                        results.push(json!({ "line": line, "error": err.to_string() }));
                    }
                }
            }
            Ok(json!({ "mode": mode, "assessmentOnly": true, "executed": false, "verified": false, "results": results }))
        }
        other => Err(format!("unknown wingsuit MCP tool `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boss::AgentSessionDot;

    #[test]
    fn mcp_catalog_and_dispatch_work_cleanly() {
        assert_eq!(wingsuit_mcp_tools().len(), 7);
        let mut engine = WingsuitEngine::default();
        engine.watchtower.upsert_dot(AgentSessionDot {
            session_id: "claude-7".into(),
            provider: "claude".into(),
            title: "api".into(),
            workspace: None,
            state: AgentDotState::Waiting,
            prompt: Some("Allow tests?".into()),
            prompt_kind: None,
            questions: None,
            target_host: None,
            updated_at_ms: 1,
        });
        let mut mode = ExecutionMode::Background;
        let obs = dispatch_wingsuit_mcp_tool(&mut engine, &mut mode, "wingsuit_observe", &json!({}))
            .unwrap();
        assert_eq!(obs["attentionAgents"], 1);

        let guide = dispatch_wingsuit_mcp_tool(
            &mut engine,
            &mut mode,
            "wingsuit_guide",
            &json!({"lines": ["circle 100 100 20 \"Look here\"", "press ctrl+s"]}),
        )
        .unwrap();
        assert_eq!(guide["assessmentOnly"], true);
        assert_eq!(guide["executed"], false);
        assert_eq!(guide["verified"], false);
        assert_eq!(guide["results"][0]["decision"]["verdict"], "allow");
        assert_eq!(guide["results"][1]["decision"]["verdict"], "deny");

        let stop = dispatch_wingsuit_mcp_tool(&mut engine, &mut mode, "wingsuit_stop", &json!({}))
            .unwrap();
        assert_eq!(stop["safetyReset"], true);
        assert_eq!(stop["stopped"], false);
        assert_eq!(stop["verified"], false);
    }
}
