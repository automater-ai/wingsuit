// SPDX-License-Identifier: Apache-2.0
//! Core Rust engine for **Automater Wingsuit**.
//!
//! Shared cleanly between standalone **Automater Mini** (`MPL-2.0`) and
//! **Automater Core / Automater Lite / Automater Desktop** with zero Python
//! and zero closed Core dependencies.

pub mod app_intel;
pub mod bench;
pub mod boss;
mod chat_files;
pub mod cloud;
pub mod codex_app_server;
pub mod engine;
pub mod grammar;
mod held;
pub mod instant;
pub mod live;
pub mod mcp;
pub mod providers;
pub mod routines;
pub mod safety;
pub mod seat;
pub mod session;
pub mod surface;
pub mod target;
pub mod tray_projector;

pub const PROTOCOL_VERSION: &str = "wingsuit.v1";

/// Boxed `Send` future returned by object-safe async traits (replaces `async-trait`).
pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

pub use app_intel::{builtin_count, lookup_cheatsheet};
pub use boss::{
    parse_question_items, poll_local_ai_sessions, resolve_claude_desktop_sessions_root,
    scan_local_ai_sessions, scan_local_ai_sessions_in, scan_local_ai_sessions_with_roots,
    AgentDotState, AgentPromptKind, AgentQuestionItem, AgentQuestionOption, AgentSessionDot,
    BossActionPolicy, SupervisorPolicy, Watchtower,
};
pub use cloud::{CloudComputerTarget, CloudRemoteConfig, CloudTransport, HttpCloudTransport};
pub use codex_app_server::{
    run_codex_app_server_turn, shutdown_codex_app_server, warm_codex_app_server,
    warm_codex_app_server_for_mode,
};
pub use engine::{StepOutcome, TaskReport, UndoCheckpoint, UndoJournal, WingsuitEngine};
pub use grammar::{
    BossVerb, Command, CoordScale, DomVerb, DrawCommand, DrawShape, LineParser, MouseButton,
    StreamGuard, SurfaceVerb,
};
pub use instant::{HostPlatform, InstantContext, InstantEngine, InstantMatch};
pub use live::{
    build_gemini_interactions_create_json, build_gemini_live_setup_json,
    build_openai_realtime_session_json, gemini_live_fallback_models,
    openai_realtime_fallback_models, parse_gemini_interactions_events, parse_gemini_live_events,
    parse_gemini_live_message, parse_openai_realtime_message, resolve_at_target_command,
    upsample_16k_to_24k_pcm16, FoundTarget, GeminiInteractionsParserState, LiveClientMessage,
    LivePhase, LiveProvider, LiveServerEvent, LiveSessionState, LiveStreamHandle,
    DEFAULT_GEMINI_DUPLEX_MODEL, DEFAULT_GEMINI_LIVE_MODEL, DEFAULT_OPENAI_REALTIME_MODEL,
    MAX_GROUNDING_SNAP_PX, OPENAI_REALTIME_KEEP_IMAGES,
};
pub use mcp::{dispatch_wingsuit_mcp_tool, wingsuit_mcp_tools, McpToolSpec};
pub use providers::{
    build_planner, build_planner_with_key, detect_configured_api_providers, detect_installed_clis,
    resolve_env_api_key, CliBridgePlanner, DeciderAnswer, DeciderBackend, DeciderQuestion,
    DemoPlanner, HttpPlanner, LocalHeuristicDecider, PlanRequest, PlannerBackend,
    ProviderQuotaEntry, ProviderSpec, QuotaAwareRouter,
};
pub use routines::{AppNote, AppNotesStore, Routine, RoutineStep, SixClocks, TelemetrySummary};
pub use safety::{
    AuditEntry, ObservationLedger, SafetyConfig, SafetyContext, SafetyDecision, SafetyGate,
    SafetyTier, SafetyVerdict,
};
pub use seat::{
    mini_is_preferred_shortcut_owner, read_shortcut_owner_preference,
    write_shortcut_owner_preference, WingsuitOwner, WingsuitOwnerLock, WingsuitSeatArbiter,
    SHORTCUT_OWNER_PREF_FILE, WINGSUIT_OWNER_LOCK_FILE,
};
pub use surface::{AutomaterSurfaceTarget, SurfacePanel, SurfaceSceneState, SurfaceStickyNote};
pub use target::{
    ActionResult, ActionVerification, CaptureScope, ControlOwner, ExecutionMode, FakeTarget,
    FrameEnvelope, ObservationId, Rect, SemanticElement, SemanticTree, TargetCapabilities,
    TargetKind, VerificationState, VerifiedCommand, WingsuitTarget,
};
