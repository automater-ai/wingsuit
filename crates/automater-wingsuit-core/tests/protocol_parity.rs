// SPDX-License-Identifier: Apache-2.0
//! Verifies lockstep parity between `protocol/wingsuit.v1.json` and the Rust
//! types in `automater-wingsuit-core`.

use automater_wingsuit_core::{
    AgentDotState, ExecutionMode, SafetyTier, TargetKind, PROTOCOL_VERSION,
};
use automater_json::Value;
use std::path::Path;

#[test]
fn protocol_schema_matches_rust_enums_and_version() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let schema_path = manifest_dir.join("../../protocol/wingsuit.v1.json");
    let raw = std::fs::read_to_string(&schema_path)
        .unwrap_or_else(|e| panic!("failed reading {}: {e}", schema_path.display()));
    let json: Value = automater_json::from_str(&raw).expect("valid wingsuit.v1.json");

    assert_eq!(json["properties"]["version"]["const"].as_str(), Some(PROTOCOL_VERSION));

    let modes: Vec<&str> = json["x-modes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for mode in [
        ExecutionMode::DryRun,
        ExecutionMode::Background,
        ExecutionMode::Drive,
        ExecutionMode::Guide,
    ] {
        let s = automater_json::to_value(mode).unwrap();
        assert!(modes.contains(&s.as_str().unwrap()), "missing mode {s}");
    }

    let targets: Vec<&str> = json["x-target-kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for kind in [
        TargetKind::LocalDesktop,
        TargetKind::AiFleet,
        TargetKind::CloudComputer,
        TargetKind::AutomaterSurface,
    ] {
        let s = automater_json::to_value(kind).unwrap();
        assert!(targets.contains(&s.as_str().unwrap()), "missing target kind {s}");
    }

    let dots: Vec<&str> = json["x-agent-dot-states"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for dot in [
        AgentDotState::Working,
        AgentDotState::Waiting,
        AgentDotState::Blocked,
        AgentDotState::Done,
        AgentDotState::Unread,
    ] {
        let s = automater_json::to_value(dot).unwrap();
        assert!(dots.contains(&s.as_str().unwrap()), "missing dot state {s}");
    }

    let tiers: Vec<&str> = json["x-safety-tiers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for tier in [
        SafetyTier::Tier0Guard,
        SafetyTier::Tier1HardDeny,
        SafetyTier::Tier2AlwaysConfirm,
        SafetyTier::Tier3SemanticFastPath,
        SafetyTier::Tier4DeciderRisk,
    ] {
        let s = automater_json::to_value(tier).unwrap();
        assert!(tiers.contains(&s.as_str().unwrap()), "missing safety tier {s}");
    }
}
