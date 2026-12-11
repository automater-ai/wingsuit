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

export interface Take {
  id: string;
  text: string;
  at: string;
  engine: string;
  model: string;
  inserted: boolean;
  durationMs?: number;
  kept?: boolean;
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
}

export type Destination = 'desktop' | 'lite' | 'mobile' | 'account' | 'website' | 'downloads';

/** Mini's own accent colour; Mint is the default. */
export type MiniAccent = 'mint' | 'blue' | 'purple' | 'orange' | 'pink' | 'steel';

export interface Settings {
  /** Which layout the settings window shows; saved by the host. */
  settingsVersion: SettingsVersion;
  navigationStyle: NavigationStyle;
  hotkey: string;
  hotkeyMode: HotkeyMode;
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
  /** Changed by `mini_talkback_set_enabled` only. */
  talkBackEnabled: boolean;
  /** One of `talkBack.voices`; changed by `mini_talkback_set_voice` only. */
  talkBackVoice: string;
  /** Project folders with Mini's Claude Code hooks; changed by the hook commands only. */
  talkBackProjects: string[];
  /** Up to two providers whose plan usage Mini shows. Empty until the user picks. */
  usageProviders: UsageProviderId[];
}

/** What `mini_set_settings` may change: everything but the talk-back keys. */
export type SettingsPatch = Partial<Omit<Settings, 'talkBackEnabled' | 'talkBackVoice' | 'talkBackProjects'>>;

export interface TalkBackState {
  enabled: boolean;
  voice: string;
  voices: string[];
  endpoint: { listening: boolean; address: string | null };
  projects: { path: string; name: string; hooksInstalled: number }[];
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

export type UsageProviderId = 'claude' | 'codex' | 'kimi' | 'zai';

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
  mini_open_destination: [{ destination: Destination }, void];
  mini_dictionary_upsert: [{ entry: { id?: string; spoken: string; preferred: string } }, MiniState];
  mini_dictionary_remove: [{ id: string }, MiniState];
  mini_hotkey_recording: [{ active: boolean }, void];
  mini_window_hide: [undefined, void];
  mini_dictation_start: [undefined, void];
  mini_dictation_stop: [undefined, void];
  mini_dictation_cancel: [undefined, void];
  mini_owner_take_over: [undefined, void];
  mini_models_download_start: [undefined, void];
  mini_models_download_pause: [undefined, void];
  mini_talkback_set_enabled: [{ enabled: boolean }, void];
  mini_talkback_set_voice: [{ voice: string }, void];
  mini_talkback_test: [undefined, void];
  mini_hooks_add_project: [undefined, void];
  mini_hooks_remove_project: [{ path: string }, void];
  /** Settings "Change": a folder picker, saved as `settings.modelsDir`. */
  mini_models_dir_pick: [undefined, MiniState];
  /** Pointer and key activity while the window is the bar. */
  mini_bar_activity: [{ kind: BarActivity }, void];
  /** Measured CSS height. The mode prevents a late resize from changing the other surface. */
  mini_bar_size: [{ height: number; drawer?: boolean }, void];
  /** Re-read Lite's snapshot or check the picked providers. */
  mini_usage_refresh: [undefined, MiniState];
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
}

export type CommandName = keyof Commands;
