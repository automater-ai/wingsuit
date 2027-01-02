// SPDX-License-Identifier: MPL-2.0
// The host <-> webview contract. Rust mirrors these shapes with serde
// camelCase (src-tauri/src/state.rs, settings.rs); every command returns
// Result<T, String>, and the host emits STATE_EVENT with a full MiniState
// after anything changes.

export type DictationPhase = 'idle' | 'listening' | 'transcribing' | 'result' | 'error';
export type HotkeyMode = 'toggle' | 'hold';
export type EngineProvider = 'auto' | 'cpu' | 'directml' | 'cuda';
export type UpdateChannel = 'stable' | 'beta';
/** The classic list, the overview, and the compact four-row menu. */
export const SETTINGS_VERSIONS = ['v1', 'v2', 'v3'] as const;
export type SettingsVersion = typeof SETTINGS_VERSIONS[number];
export const DEFAULT_SETTINGS_VERSION: SettingsVersion = 'v3';

export function isSettingsVersion(value: unknown): value is SettingsVersion {
  return SETTINGS_VERSIONS.some(version => version === value);
}

export type NavigationStyle = 'labels' | 'icons';
export type Platform = 'windows' | 'macos' | 'linux';
/** `armed`: Mini hears the hotkey. `shared`: it does, and another app has
 * registered the same keys, so both react (Windows). `refused`: the system
 * refused the saved combination and nothing listens. `standby`: not listening
 * for any other reason (another app owns dictation, or nothing tried yet). */
export type HotkeyState = 'armed' | 'shared' | 'refused' | 'standby';
export type VoiceLens = 'raw' | 'clean' | 'bullets' | 'email' | 'code';
export type DictionaryKind = 'spelling' | 'snippet';
export type LitePresence = 'running' | 'installed' | 'absent';
export interface CorePresenceSnapshot {
  state: LitePresence;
  pid?: number | null;
  port?: number | null;
  protocolVersion?: string | null;
  capabilitiesCount: number;
  hasComputerControl: boolean;
  hasArchive: boolean;
  hasUsage: boolean;
  hasVoiceEngine: boolean;
}
export interface WingsuitPreviewFrame {
  dataUrl: string;
  width: number;
  height: number;
  source: 'screen' | 'app';
  targetLabel: string;
}
export type LiteOpenTab = 'home' | 'usage' | 'search' | 'pro' | 'voice';
export type DictationOrigin = 'window' | 'pill' | 'pad';
export type PasteOutcome = 'pasted' | 'copied' | 'blocked' | 'failed';
export type SnippetWarning = 'clipboard_unavailable' | 'oversized' | 'private_mode';

export interface TakeLatency {
  micOpenMs: number;
  firstPartialMs?: number | null;
  transcribeMs: number;
  pasteMs: number;
  totalMs: number;
  coldModel?: boolean;
  hint?: string | null;
}

export interface JevDecision {
  seat: 'router' | 'veto' | 'watchtower';
  verdict: string;
  confidence: number;
  latencyMs: number;
  atMs: number;
}

export interface JevTestResult {
  ok: boolean;
  model: string | null;
  endpoint: string | null;
  latencyMs: number;
  error: string | null;
}

export interface WingsuitReceipt {
  id: string;
  summary: string;
  targetApp: string | null;
  atMs: number;
  reversible: boolean;
  route: 'local-fast' | 'jev-router' | 'planner' | 'fleet';
  jevLatencyMs?: number | null;
  jevVetoed?: boolean;
}

export interface ShortcutStatus {
  wingsuit: boolean;
  search: boolean;
  pad: boolean;
  clipboard: boolean;
}

export interface ActiveAppContext {
  process: string;
  label: string;
  suggestedLens: VoiceLens;
  quickAction: string;
  quickPrompt: string;
}

export interface Take {
  id: string;
  text: string;
  at: string;
  ts?: number;
  engine: string;
  model: string;
  inserted: boolean;
  durationMs?: number;
  kept?: boolean;
  rawText?: string | null;
  /** Immutable post-dictionary / post-snippet text, separate from raw STT and post-lens text. */
  dictionaryText?: string | null;
  snippetTriggered?: string | null;
  snippetWarning?: SnippetWarning | null;
  lens?: VoiceLens | null;
  /** Explicit delivery target recorded by the host. */
  routedToPad?: boolean;
}

export interface AgentLine {
  id: string;
  text: string;
  at: string;
  voice: string;
  durationMs: number;
  volume: number;
}

export interface RecentActivity {
  takes: Take[];
  agents: AgentLine[];
}

export interface OwnerState {
  owner: 'this' | 'foreign' | 'none' | 'ambiguous';
  ownerLabel: string | null;
  canTakeOver: boolean;
}

export interface ModelFileState {
  id: string;
  name: string;
  purpose: string;
  totalBytes: number;
  doneBytes: number;
  state: 'missing' | 'downloading' | 'paused' | 'ready' | 'error';
}

export interface ModelsState {
  ready: boolean;
  modelsDir: string;
  totalBytes: number;
  doneBytes: number;
  paused: boolean;
  files: ModelFileState[];
}

export interface DictionaryEntry {
  id: string;
  spoken: string;
  preferred: string;
  learned: boolean;
  kind?: DictionaryKind;
}

export type Destination =
  | 'desktop'
  | 'lite'
  | 'mobile'
  | 'account'
  | 'website'
  | 'downloads'
  | 'mini-confirm'
  | 'mini-info'
  | 'lite-info'
  | 'desktop-info'
  | 'mobile-info';

/** Where spoken agent & Wingsuit summaries are played when multiple Automater apps run. */
export type SummaryReceiver = 'auto' | 'mini' | 'lite' | 'desktop';

/** Mini's own accent colour; Mint is the default. */
export type MiniAccent = 'mint' | 'blue' | 'purple' | 'orange' | 'pink' | 'steel';

/** Horizon Drift surface & accent palette preset (`satin-mist` default | `matte-charcoal` | `lite-blue` | `deep-navy`). */
export type MiniColorStyle = 'satin-mist' | 'matte-charcoal' | 'lite-blue' | 'deep-navy';

/** Floating strip & card corner roundness (`subtle` 15px vs `pronounced` 24px pill). */
export type MiniCornerStyle = 'subtle' | 'pronounced';

/** Frameless top sub-navigation style inside the expanded drawer (`soft-wash` default | `underline` | `minimal-dot`). */
export type MiniSubnavStyle = 'soft-wash' | 'underline' | 'minimal-dot';

/** Resting top-left pill style when no specific mode is active (`small-icons` default | `color-bars`). */
export type MiniIdlePillStyle = 'small-icons' | 'color-bars';

/** Overall vertical & typography spacing density (`compact` | `balanced` | `airy` default). */
export type MiniDensityStyle = 'compact' | 'balanced' | 'airy';

/** Secondary dropdown text size scale (`small` 1.0x | `medium` 1.1x default | `large` 1.2x). */
export type MiniFontSizeStyle = 'small' | 'medium' | 'large';

/** Floating bar navigation layout preset selectable in Settings -> General. */
export type MiniBarLayout =
  | 'ambient-dock'
  | 'accordion-pill'
  | 'tri-icon'
  | 'dual-capsule'
  | 'jev-omni'
  | 'command-pills'
  | 'logo-boss'
  | 'hybrid';

/** Which mode the master global hotkey launches when pressed. */
export type DefaultHotkeyAction = 'search' | 'control' | 'dictate';

/** How dictation voice takes decide whether to paste text or dispatch Wingsuit. */
export type MiniSmartVoiceRouting = 'off' | 'wake-word' | 'auto-jev';

export interface Settings {
  /** Which layout the settings window shows; saved by the host. */
  settingsVersion: SettingsVersion;
  navigationStyle: NavigationStyle;
  hotkey: string;
  hotkeyMode: HotkeyMode;
  /** When true, Mini always takes precedence for dictation & Wingsuit shortcuts over Automater Lite across restarts. Default false. */
  alwaysOwnShortcut?: boolean;
  micDeviceId: string | null;
  modelsDir: string | null;
  engineProvider: EngineProvider;
  hudEnabled: boolean;
  autostart: boolean;
  updateChannel: UpdateChannel;
  note: string;
  correctionLearning: boolean;
  /** Follow the computer-owned Automater look: the shared report Core saves
   * overrides what Mini displays, never what it saved. The host saves this,
   * so it survives a restart and a layout switch. */
  followCoreLook: boolean;
  /** Stamped on <html> as `data-mini-accent`; following the computer's look overrides it. */
  accent: MiniAccent;
  /** Horizon Drift surface palette (`satin-mist` | `matte-charcoal` | `lite-blue` | `deep-navy`). Default 'satin-mist'. */
  colorStyle?: MiniColorStyle;
  /** Floating strip & card corner rounding (`subtle` | `pronounced`). Default 'subtle'. */
  cornerStyle?: MiniCornerStyle;
  /** Frameless expanded drawer header nav style (`soft-wash` | `underline` | `minimal-dot`). Default 'soft-wash'. */
  subnavStyle?: MiniSubnavStyle;
  /** Resting top-left pill style when no specific mode is active (`small-icons` | `color-bars`). Default 'small-icons'. */
  idlePillStyle?: MiniIdlePillStyle;
  /** Vertical & typography spacing density (`compact` | `balanced` | `airy`). Default 'airy'. */
  density?: MiniDensityStyle;
  /** Secondary dropdown text size scale (`small` | `medium` default | `large`). */
  fontSize?: MiniFontSizeStyle;
  /** Floating bar navigation layout (`ambient-dock` | `tri-icon` | `dual-capsule` | `jev-omni` | `command-pills` | `logo-boss` | `hybrid`). Default 'ambient-dock'. */
  barLayout?: MiniBarLayout;
  /** Which mode the master global hotkey launches (`search` | `control` | `dictate`). Default 'dictate'. */
  defaultHotkeyAction?: DefaultHotkeyAction;
  /** How spoken dictation routes between pasting text and dispatching Wingsuit (`off` | `wake-word` | `auto-jev`). Default 'wake-word'. */
  smartVoiceRouting?: MiniSmartVoiceRouting;
  /** User-saved horizontal bar width in CSS px (null/undefined = default 384 standard / 352 minimal). */
  barWidth?: number | null;
  /** Optional stealth look: removes the bar border and fades the idle pill until hovered. Default off. */
  lessProminent?: boolean;
  /** Compact 32px Windows 11 titlebar height with single-line scrolling alerts & readouts. Default off. */
  minimalMode?: boolean;
  /** Hide the standalone Automater Lite showcase portal chip on the bar. Default off. */
  hideLitePreview?: boolean;
  /** Active local Voice Format Lens applied to spoken takes. Default 'raw'. */
  voiceLens?: VoiceLens;
  /** Passively adapt the pill chip & suggested lens from the foreground app process name. Default on. */
  appContextEnabled?: boolean;
  /** Explicitly saved per-application Voice Format Lens overrides (lowercase process stem -> lens). */
  appVoiceProfiles?: Record<string, VoiceLens>;
  /** Opt-in BYOK TypeSafe Jev (jev-1.16.0) decision router, Control veto gate, and Watchtower filter. Default off. */
  jevEnabled?: boolean;
  /** Changed by `mini_talkback_set_enabled` only. */
  talkBackEnabled: boolean;
  /** One of `talkBack.voices`; changed by `mini_talkback_set_voice` only. */
  talkBackVoice: string;
  /** Project folders with Mini's Claude Code hooks; changed by the hook commands only. */
  talkBackProjects: string[];
  /** Up to six providers whose plan usage Mini shows. Empty until the user picks. */
  usageProviders: UsageProviderId[];
  /** Last user-dragged desktop position (physical px), restored on restart/wake. */
  windowPosition?: { x: number; y: number; width?: number; height?: number } | null;
  /** Subtle audio alert chimes for dictation start/done and attention gates. Default true. */
  audioAlerts?: boolean;
  /** Automatically open the detached Now card 0.6s after Wingsuit starts working. Default true. */
  autoExpandWorking?: boolean;
  /** Which Automater app speaks agent/Wingsuit summaries when multiple are running. Default 'auto'. */
  summaryReceiver?: SummaryReceiver;
}

/** What `mini_set_settings` may change: everything but the talk-back keys. */
export type SettingsPatch = Partial<Omit<Settings, 'talkBackEnabled' | 'talkBackVoice' | 'talkBackProjects'>>;

export interface TalkBackState {
  enabled: boolean;
  voice: string;
  voices: string[];
  endpoint: { listening: boolean; address: string | null };
  /** `answersOn`: Claude's questions there wait for Mini too. */
  projects: { path: string; name: string; hooksInstalled: number; answersOn: boolean }[];
  /** Whether Codex's questions do; `null` when Codex is not on this computer. */
  codexAnswers: boolean | null;
  /** Kokoro, read from disk, with the progress of Mini's own download. */
  voiceModel: { state: ModelFileState['state']; totalBytes: number; doneBytes: number };
}

/** One native window. Home, the current take and local speech share its strip. */
export interface BarState {
  content: 'home' | 'take' | 'agent';
  agent?: Pick<AgentLine, 'text' | 'durationMs'> & { kind?: 'agent' | 'message' | 'needs-you' | 'status' | 'news' };
  stage: 'press' | 'done';
  /** The countdown before it fades, while it runs; null once the pointer stopped it. */
  countdown: { leftMs: number; totalMs: number } | null;
  /** Fading out; the window hides when the fade ends. */
  fading: boolean;
}

/** Hover and pointer activity can hold a temporary result. Leave folds a visible
 * drawer without activating the window. Compact is an explicit request. */
export type BarActivity = 'hover' | 'pointer' | 'open' | 'compact' | 'menu' | 'leave';

export interface TickerNewsItem {
  title: string;
  source: string;
  url?: string | null;
  ageLabel?: string | null;
}

export interface MiniState {
  version: string;
  official: boolean;
  phase: DictationPhase;
  liveText: string;
  /** The not-yet-final tail of the live words, drawn grey after `liveText`. */
  liveTentative: string;
  /** The running take will paste where the user was typing (a hotkey take on Windows). */
  willPaste: boolean;
  elapsedMs: number;
  lastResult: Take | null;
  /** The take's problem as a code: why it failed (`error`), that the final pass
   * could not load yet (`listening`, `transcribing`), or why `lastResult` holds
   * the live words instead of the final text (`result`). */
  errorMessage: string | null;
  owner: OwnerState;
  models: ModelsState;
  settings: Settings;
  talkBack: TalkBackState;
  mics: { id: string; label: string }[];
  platform: Platform;
  hotkeyState: HotkeyState;
  /** Set while the window is the bar; null for the normal window. */
  bar: BarState | null;
  activityRevision: number;
  dictionary: DictionaryEntry[];
  correctionLearningSupported: boolean;
  updatesAvailable?: boolean;
  usage: MiniUsage;
  chats?: ChatsSummary;
  wingsuit?: WingsuitState;
  lastTakePreview?: string | null;
  lastTakeId?: string | null;
  lastTakeAt?: string | null;
  recentTakes?: Take[];
  newsHeadlines?: TickerNewsItem[];
  /** Live public model throughput & first-token readings (official non-local-only builds). */
  modelSpeeds?: ModelSpeedRow[];
  litePresence?: LitePresence;
  desktopPresence?: LitePresence;
  /** Detected status of local Automater Core daemon (`daemon.json` + live PID & loopback port). */
  corePresence?: CorePresenceSnapshot;
  activeApp?: ActiveAppContext | null;
  /** Host-owned destination switch: when armed, hotkey and pill takes append to Catch Pad instead of pasting externally. */
  padCaptureArmed?: boolean;
  /** Ephemeral Private Dictation Mode (Incognito): disables history, correction learning, clipboard snippets, and Catch Pad persistence until turned off. */
  privateMode?: boolean;
  /** Effective Voice Format Lens for the current foreground app (per-app profile if saved, else global settings.voiceLens). */
  effectiveLens?: VoiceLens;
  /** Pure local timings for the most recent completed dictation take (zero telemetry). */
  lastLatency?: TakeLatency | null;
  /** Live agent/Wingsuit talk-back speech caption (mirrors or supplements bar.agent). */
  agentSpeech?: { text: string; durationMs?: number; kind?: 'agent' | 'message' | 'needs-you' | 'status' | 'news' } | null;
  /** Registration status for global summon shortcuts so Mini never advertises unowned chords. */
  shortcutStatus?: ShortcutStatus;
}

export interface OverlayShape {
  kind: 'circle' | 'box' | 'arrow' | 'highlight' | 'point';
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  label?: string | null;
  color?: string | null;
}

export interface OverlayPayload {
  visible: boolean;
  tone: 'guide' | 'drive' | 'confirm' | 'panic';
  statusLabel: string;
  cursor?: { x: number; y: number; click?: boolean } | null;
  caption?: string | null;
  shapes: OverlayShape[];
  autoClearMs?: number | null;
}

export type WingsuitMode = 'dry-run' | 'background' | 'drive' | 'guide';
export type WingsuitTargetScope = 'screen' | 'private-app' | 'ai-fleet';
export type WingsuitDotState = 'blocked' | 'waiting' | 'working' | 'unread' | 'done';

export type WingsuitPromptKind = 'approval' | 'question';

export interface WingsuitQuestionOption {
  label: string;
  description?: string | null;
  recommended?: boolean;
  /** Optional multi-line ASCII/markdown layout preview shown beside the choices (split-preview Q&A). */
  preview?: string | null;
}

export interface WingsuitQuestionItem {
  id: string;
  header?: string | null;
  question: string;
  multiSelect?: boolean;
  options: WingsuitQuestionOption[];
}

export interface WingsuitAgentDot {
  sessionId: string;
  provider: string;
  title: string;
  workspace: string | null;
  state: WingsuitDotState;
  prompt: string | null;
  promptKind?: WingsuitPromptKind | null;
  questions?: WingsuitQuestionItem[] | null;
  targetHost: string | null;
  updatedAtMs: number;
}

/** A question an AI holds open for Mini. An answer names `askId`, so no other question gets it. */
export interface WingsuitAsk {
  askId: string;
  /** The chat's id in `bossDots`. */
  sessionId: string;
  /** `claude` | `codex` */
  provider: string;
  kind: 'command' | 'plan' | 'question';
  tool: string;
  /** All the person has to read. */
  text: string;
  /** What the AI says it is for. */
  note: string | null;
  /** `text` is cut, so it cannot be approved here. */
  tooLong: boolean;
  /** A background helper of the chat asks. */
  helper: boolean;
  /** After this many seconds the AI asks the person itself. */
  givesUpSecs: number | null;
  askedAtMs: number;
}

export interface WingsuitTaskItem {
  id: string;
  utterance: string;
  mode: WingsuitMode;
  usedInstant: boolean;
  usedRoutine: string | null;
  stepCount: number;
  totalMs: number;
  answer: string | null;
  awaitingConfirm: string | null;
  completed: boolean;
  createdAtMs?: number;
  reversible?: boolean;
}

export interface WingsuitRoutine {
  name: string;
  targetApp: string;
  steps: unknown[];
}

export interface WingsuitApiProviderOption {
  spec: string;
  label: string;
}

export type WingsuitVoicePhase = 'idle' | 'listening' | 'transcribing';
export type WingsuitLiveVoiceMode = 'auto' | 'gemini-live' | 'gemini-duplex' | 'openai-realtime' | 'hands-free';

export interface WingsuitStep {
  id: string;
  label: string;
  status: 'done' | 'working' | 'pending' | 'gated';
  durationMs?: number | null;
}

export interface HostedRouteInfo {
  provider: string;
  model: string;
  protocol?: string | null;
  endpoint: string;
  credentialRef?: string | null;
  billingMode?: string | null;
  weight?: number | null;
  quarantined?: boolean;
}

export interface HostedAttemptTrace {
  attempt: number;
  legRole: string;
  provider: string;
  model: string;
  protocol?: string | null;
  endpoint: string;
  credentialRef?: string | null;
  billingMode?: string | null;
  spilledOverFrom?: string | null;
  status: string;
  durationMs: number;
  errorCode?: string | null;
}

export interface HostedApiTraceEntry {
  atMs: number;
  op: string;
  hostedEndpoint: string;
  requestedModel?: string | null;
  provider: string;
  model: string;
  protocol?: string | null;
  endpoint: string;
  credentialRef?: string | null;
  billingMode?: string | null;
  spilledOverFrom?: string | null;
  legRole?: string | null;
  attemptNo?: number | null;
  requestId?: string | null;
  providerRequestId?: string | null;
  policyVersion?: number | null;
  ttftMs?: number | null;
  durationMs?: number | null;
  inputTokens?: number | null;
  outputTokens?: number | null;
  upstreamCostMicrousd?: number | null;
  retailChargedMicrousd?: number | null;
  errorCode?: string | null;
  attempts?: HostedAttemptTrace[];
}

export interface WingsuitState {
  hosted?: {
    connected: boolean;
    codeSent: boolean;
    credits: number | null;
    included: number | null;
    includedLimit?: number | null;
    plannerModel?: string | null;
    ready: boolean;
    audioAllowed?: boolean;
    isSuperAdmin?: boolean;
    role?: string | null;
    lastProvider?: string | null;
    lastModel?: string | null;
    lastProtocol?: string | null;
    lastEndpoint?: string | null;
    lastCredentialRef?: string | null;
    lastBillingMode?: string | null;
    lastPolicyVersion?: number | null;
    lastRequestId?: string | null;
    lastModelMs: number | null;
    lastCost: number | null;
    firstAudioMs?: number | null;
    configuredFastRoutes?: HostedRouteInfo[];
    configuredVoiceRoute?: HostedRouteInfo | null;
    activeVoiceTrace?: HostedApiTraceEntry | null;
    recentTraces?: HostedApiTraceEntry[];
    error: string | null;
  };
  protocol: string;
  mode: WingsuitMode;
  targetScope: WingsuitTargetScope;
  privateApp: string | null;
  /** The name that people know `privateApp` by. */
  privateAppLabel?: string | null;
  /** Tells two windows of one program apart. */
  privateAppWindow?: number | null;
  /** Control works in the next window that the person uses. */
  choosingApp?: boolean;
  providerSpec: string;
  providerLabel: string;
  egressRecipient: string;
  localOnly: boolean;
  disclosureAccepted: boolean;
  speakReplies?: boolean;
  runId?: string | null;
  goal?: string | null;
  activeTask?: string | null;
  runStage?: string | null;
  steps?: WingsuitStep[];
  timeline?: WingsuitStep[];
  elapsedMs?: number | null;
  confirmSensitive?: boolean;
  voicePhase?: WingsuitVoicePhase;
  voiceTranscript?: string;
  voiceLevel?: number;
  voiceElapsedMs?: number;
  voiceError?: string | null;
  livePhase: 'off' | 'connecting' | 'listening' | 'speaking' | 'acting' | 'paused';
  liveVoiceMode?: WingsuitLiveVoiceMode;
  liveEffectiveLabel?: string;
  liveReadyVendors?: string[];
  liveProviderLabel?: string | null;
  liveError?: string | null;
  hasLiveKey?: boolean;
  savedKeyVendors?: string[];
  owner: 'this-app' | 'foreign' | 'none' | 'ambiguous';
  ownerLabel: string | null;
  canTakeOver: boolean;
  detectedClis: Record<string, boolean>;
  configuredApiProviders?: WingsuitApiProviderOption[];
  attentionAgents: number;
  bossDots: WingsuitAgentDot[];
  /** What AIs hold open for Mini, oldest first. */
  asks?: WingsuitAsk[];
  supervisorPolicy: 'notify-and-ask' | 'auto-approve-safe-tests' | 'guide-only';
  recentTasks: WingsuitTaskItem[];
  routines: WingsuitRoutine[];
  pendingConfirm?: string | null;
  /** Linux, while the question is about an app that shows Control no buttons: `false` offers to
   * turn accessibility on, `true` means the app has to start again. */
  accessibilityOn?: boolean | null;
  undoDepth: number;
  /** Last up to 3 concise Wingsuit action receipts (with target app, route, and undoability). */
  receipts?: WingsuitReceipt[];
  /** Opt-in BYOK TypeSafe Jev availability & last decision telemetry. */
  hasJevKey?: boolean;
  jevEnabled?: boolean;
  jevModel?: string;
  jevLastDecision?: JevDecision | null;
  ready: boolean;
  readinessProblems: string[];
}

export type ChatProviderId = 'claude-code' | 'codex' | 'gemini' | 'grok' | 'grok-bot';

export interface ChatsSummary {
  ready: boolean;
  indexing: boolean;
  totalSessions: number;
  byProvider: Record<string, number>;
  lastRefreshedAt: string | null;
  incompleteCount: number;
}

export interface ChatSearchEvidence {
  ordinal: number;
  matchText: string;
  reply: string | null;
}

export interface ChatSearchHit {
  sessionId: string;
  provider: ChatProviderId;
  providerLabel: string;
  project: string | null;
  projectRaw: string | null;
  title: string;
  lastAt: string | null;
  turns: number;
  isSubagent: boolean;
  ask: string;
  evidence: ChatSearchEvidence | null;
}

export interface ChatSearchResult {
  hits: ChatSearchHit[];
  returnedHits: number;
  consideredHits: number;
  relaxed: 'none' | 'identifiers' | 'or';
  truncated: boolean;
  nextCursor: number | null;
  incomplete: string[];
  discoveryIncomplete: boolean;
}

export interface ChatMessage {
  ordinal: number;
  role: 'user' | 'assistant';
  text: string;
  at: string | null;
}

export interface ChatSessionDetail {
  sessionId: string;
  provider: ChatProviderId;
  providerLabel: string;
  project: string | null;
  projectRaw: string | null;
  title: string;
  startedAt: string | null;
  lastAt: string | null;
  turns: number;
  isSubagent: boolean;
  level: 'excerpt' | 'full';
  messages: ChatMessage[];
  firstOrdinal: number;
  lastOrdinal: number;
  truncatedBefore: boolean;
  truncatedAfter: boolean;
  nextCursor: number | null;
}

export type SearchScope = 'all' | 'chats' | 'takes' | 'agents' | 'actions';

export interface PaletteAction {
  id: string;
  label: string;
  hint: string;
  keywords: string;
}

export interface UnifiedSearchResult {
  query: string;
  chats: ChatSearchHit[];
  takes: Take[];
  agents: AgentLine[];
  actions: PaletteAction[];
  indexing: boolean;
}

export type UsageProviderId =
  | 'claude'
  | 'codex'
  | 'kimi'
  | 'zai'
  | 'grok'
  | 'grok-bot'
  | 'antigravity';

export interface ModelSpeedPoint {
  atMs: number;
  tokensPerSecond: number;
}

export interface ModelSpeedRow {
  provider: string;
  usageProviderId?: UsageProviderId | null;
  model: string;
  firstTokenMs: number | null;
  tokensPerSecond: number | null;
  measuredAtMs: number;
  samples: number;
  source?: string | null;
  history?: ModelSpeedPoint[];
}

export interface UsageWindow {
  id: string;
  label: string;
  usedPercent: number;
  resetsAt: string | null;
}

export interface UsageReading {
  provider: UsageProviderId;
  label: string;
  source: 'mini' | 'lite';
  state: 'ok' | 'signin' | 'needs-lite' | 'unavailable' | 'error' | 'checking';
  windows: UsageWindow[];
  checkedAt: string | null;
  plan?: string | null;
  emailMasked?: string | null;
}

export interface MiniUsage {
  available: { provider: UsageProviderId; label: string; signedIn: boolean; needsLite: boolean }[];
  readings: UsageReading[];
  liteRunning: boolean;
}

/** One bounded read of the report Core saves beside the shared discovery
 * files. `report` is raw JSON: the shared parser (`shared-look.ts`) decides
 * whether it carries a look. It is the LAST look Core saved on this
 * computer — never proof a Core is running or installed. */
export type SharedLookFileRead =
  | { status: 'missing' }
  | { status: 'invalid' }
  | { status: 'report'; report: unknown };

export const STATE_EVENT = 'mini://state';
export const SETTINGS_WINDOW_EVENT = 'mini://settings-window';
export const SETTINGS_TAB_EVENT = 'mini://settings-tab';
export const HOTKEY_ACTION_EVENT = 'mini://hotkey-action';

export interface QaQuestionAnswer {
  questionId: string;
  questionText: string;
  selectedOptions: string[];
  customText?: string | null;
}

export interface QaAnswerDeliveryResult {
  delivered: boolean;
  /** 'hook' | 'windows-uia' | 'focused-window' | 'unavailable' */
  method: string;
  message: string;
  answeredCount: number;
}

export interface SettingsWindowState {
  open: boolean;
  tab?: string | null;
}

/** Command name -> [argument object, result]. A closed folder picker answers `folder_not_chosen`. */
export interface Commands {
  mini_get_state: [undefined, MiniState];
  mini_set_settings: [{ patch: SettingsPatch }, MiniState];
  mini_shared_look_read: [undefined, SharedLookFileRead];
  mini_history_recent: [{ limit: number }, Take[]];
  mini_history_purge: [undefined, void];
  mini_activity_recent: [{ limit: number }, RecentActivity];
  mini_activity_clear: [undefined, void];
  mini_activity_replay: [{ id: string }, void];
  mini_open_destination: [{ destination: Destination; menu?: 'usage' | 'usage-popover' | 'preview' | 'more-apps' }, void];
  mini_open_news_item: [{ index: number }, void];
  mini_dictionary_upsert: [{ entry: { id?: string; spoken: string; preferred: string; kind?: DictionaryKind } }, MiniState];
  mini_dictionary_remove: [{ id: string }, MiniState];
  mini_hotkey_recording: [{ active: boolean }, void];
  mini_window_hide: [undefined, void];
  mini_dictation_start: [{ origin?: DictationOrigin | null } | undefined, void];
  mini_dictation_stop: [undefined, void];
  mini_dictation_cancel: [undefined, void];
  mini_owner_take_over: [undefined, void];
  mini_models_download_start: [undefined, void];
  mini_models_download_pause: [undefined, void];
  mini_talkback_set_enabled: [{ enabled: boolean }, void];
  mini_talkback_set_voice: [{ voice: string }, void];
  mini_talkback_test: [undefined, void];
  /** Immediately silence active talkback audio and clear the speaking alert caption. */
  mini_talkback_stop: [undefined, MiniState];
  /** Refresh public live Model Speeds (official non-local-only builds). */
  mini_model_speeds_refresh: [undefined, MiniState];
  /** Refresh AI news headlines feed (official non-local-only builds + Lite cache). */
  mini_news_refresh: [undefined, MiniState];
  mini_hooks_add_project: [undefined, void];
  mini_hooks_remove_project: [{ path: string }, void];
  mini_answers_turn_on: [{ path: string }, void];
  /** Settings "Change": a folder picker, saved as `settings.modelsDir`. */
  mini_models_dir_pick: [undefined, MiniState];
  /** Pointer and key activity while the window is the bar. */
  mini_bar_activity: [{ kind: BarActivity }, void];
  /** Measured CSS size. Compact bar supports width + height; drawer resizes height only. */
  mini_bar_size: [{ width?: number; height: number; drawer?: boolean }, void];
  /** The monitor the bar is on (physical px). Ask here, not Tauri: see `monitors.rs`. */
  mini_bar_monitor: [undefined, {
    workArea: { position: { x: number; y: number }; size: { width: number; height: number } };
    scaleFactor: number;
  } | null];
  /** Edge-anchored live horizontal drag-resize (`anchorEdge`: 'left' pins left edge, 'right' pins right edge). */
  mini_bar_horizontal_resize: [{ width: number; height: number; anchorEdge: 'left' | 'right'; commit: boolean }, MiniState | null];
  /** Re-read Lite's snapshot or check the picked providers. */
  mini_usage_refresh: [undefined, MiniState];
  /** Local stdio configuration for the running Mini executable. */
  mini_mcp_config: [undefined, string];
  /** Query or list local Core-5 chat sessions from the shared SQLite FTS5 index. */
  mini_chats_list: [{ query?: string | null; provider?: string | null; project?: string | null; limit?: number | null; cursor?: number | null }, ChatSearchResult];
  /** Read one masked chat session (bounded full transcript or excerpt). */
  mini_chats_get: [{ sessionId: string; level?: 'excerpt' | 'full' | null; around?: number | null; cursor?: number | null; maxTokens?: number | null }, ChatSessionDetail];
  /** Refresh the shared Core-5 chat index and emit state. */
  mini_chats_refresh: [undefined, MiniState];
  /** Unified Ctrl+K search across Core-5 chats, dictation takes, agent speech and quick actions. */
  mini_search_everything: [{ query: string; scope?: SearchScope | null; limit?: number | null }, UnifiedSearchResult];
  /** Open a chat session's local project directory in the OS file manager. */
  mini_chats_open_folder: [{ sessionId: string }, void];
  mini_wingsuit_run: [{ utterance: string }, WingsuitTaskItem];
  mini_wingsuit_voice_start: [{ forSearch?: boolean } | undefined, void];
  mini_wingsuit_voice_stop: [undefined, void];
  mini_wingsuit_voice_cancel: [undefined, void];
  mini_wingsuit_set_speak_replies: [{ enabled: boolean }, MiniState];
  mini_wingsuit_set_mode: [{ mode: WingsuitMode }, MiniState];
  mini_wingsuit_preview_frame: [undefined, WingsuitPreviewFrame];
  mini_wingsuit_set_target: [{ scope: WingsuitTargetScope; privateApp?: string | null }, MiniState];
  mini_wingsuit_choose_app: [{ on: boolean }, MiniState];
  mini_wingsuit_set_provider: [{ spec: string }, MiniState];
  mini_wingsuit_set_live_voice_mode: [{ mode: WingsuitLiveVoiceMode }, MiniState];
  mini_wingsuit_accept_disclosure: [undefined, MiniState];
  mini_wingsuit_set_api_key: [{ vendor: string; apiKey: string }, MiniState];
  mini_wingsuit_toggle_live: [{ direct?: boolean } | undefined, MiniState];
  mini_wingsuit_account: [{ action: 'send' | 'verify' | 'refresh' | 'billing' | 'disconnect' | 'cancel'; input: string }, MiniState];
  mini_wingsuit_undo: [undefined, MiniState];
  mini_wingsuit_stop: [undefined, MiniState];
  mini_wingsuit_confirm: [undefined, MiniState];
  mini_wingsuit_reject: [undefined, MiniState];
  mini_wingsuit_turn_on_accessibility: [undefined, MiniState];
  mini_wingsuit_refresh_watchtower: [undefined, MiniState];
  mini_wingsuit_preview_overlay: [undefined, void];
  mini_wingsuit_overlay_ready: [undefined, OverlayPayload | null];
  mini_wingsuit_overlay_hide: [undefined, void];
  mini_wingsuit_add_note: [{ appName: string; text: string }, MiniState];
  mini_wingsuit_take_over: [undefined, MiniState];
  /** Focus or launch Automater Lite onto an allowlisted tab and fold Mini to compact. */
  mini_open_lite: [{ tab?: LiteOpenTab | null; sessionId?: string | null }, void];
  /** Focus or launch installed Automater Desktop and fold Mini to compact. */
  mini_open_desktop: [undefined, void];
  /** Paste a take or Catch Pad snippet into the last active foreground window; returns typed delivery outcome. */
  mini_paste_take: [{ text: string }, PasteOutcome];
  /** Copy text directly to the OS clipboard without touching external focus or pasting. */
  mini_copy_text: [{ text: string }, boolean];
  /** Toggle host-owned Dictate -> Pad destination routing (suppresses external paste while armed). */
  mini_set_pad_capture: [{ armed: boolean }, MiniState];
  /** Retroactively reformat the latest take with a local Voice Format Lens (preview-first). */
  mini_reformat_last_take: [{ lens: VoiceLens; repaste?: boolean }, MiniState];
  /** Revert the latest spoken snippet expansion back to the raw spoken words (preview-first). */
  mini_undo_snippet: [{ repaste?: boolean }, MiniState];
  /** Save or clear an explicit per-application Voice Format Lens override. */
  mini_set_app_voice_profile: [{ process: string; lens: VoiceLens | null }, MiniState];
  /** Toggle ephemeral Private Dictation Mode (Incognito). */
  mini_set_private_mode: [{ enabled: boolean }, MiniState];
  /** Send a direct 1-line triage reply/approval to a specific Watchtower AI session. */
  mini_wingsuit_triage_reply: [{ sessionId: string; reply: string; askId?: string }, WingsuitTaskItem];
  /** Deliver structured Q&A answers to the live desktop agent window (Claude / Codex / Gemini). */
  mini_wingsuit_answer_questions: [{ sessionId: string; answers: QaQuestionAnswer[]; askId?: string }, QaAnswerDeliveryResult];
  /** Test the saved TypeSafe Jev (or OpenRouter sk-or-) BYOK key against /v1/systemone. */
  mini_jev_test: [undefined, JevTestResult];
  /** Open, focus, switch tab on, or toggle closed the standalone Settings pop-up window. */
  mini_settings_open: [{ tab?: string | null; toggle?: boolean }, boolean];
  /** Hide the standalone Settings pop-up window cleanly. */
  mini_settings_close: [undefined, void];
  /** Clear Mini's remembered desktop position and re-center at top-center. */
  mini_reset_window_position: [undefined, MiniState];
}

export type CommandName = keyof Commands;
