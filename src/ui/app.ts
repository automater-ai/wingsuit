// SPDX-License-Identifier: MPL-2.0
// Horizon Drift Floating Bar (384×48px Standard / 352×32px Minimal) +
// Detached Floating Mist-Blue Cards (12px open desktop air gap + 8px deck gap) +
// Standalone Settings Pop-up (520×440px).
// Concentric 2-button pill strip ([Mic] [Chevron]), single calm center line,
// live step always in top bar, strict user-collapse latch, and OSS Community guard.

import {
  askOf,
  currentWorkingStep,
  currentWorkingTitle,
  filterSearchHits,
  isWingsuitWorking,
  isWorkingCardOpen,
  resolveHorizonSteps,
} from '../bar-logic';
import {
  type AgentLine,
  type BarState,
  type DictionaryKind,
  type JevTestResult,
  type MiniBarLayout,
  type MiniSmartVoiceRouting,
  type MiniState,
  type PasteOutcome,
  type Take,
  type UnifiedSearchResult,
  type UsageProviderId,
  type WingsuitAgentDot,
  type WingsuitMode,
  type WingsuitPreviewFrame,
  type WingsuitState,
  type WingsuitStep,
} from '../contracts/ipc';
import { renderAgents } from './agents';
import { emptyChatsView, renderChats, type ChatsViewState } from './chats';
import { renderControlsHeader, renderControlsSheet, renderSettingsWindow } from './controls';
import { renderHistory } from './history';
import { renderPalette, type PaletteState } from './palette';
import {
  errorSentence,
  escapeHtml,
  formatElapsed,
  highlightMatches,
  icons,
  megabytes,
  pageControls,
  percent,
  productLine,
  relativeTime,
  renderAccessibilityOffer,
  shortcutRegistered,
} from './parts';
import {
  renderCatchPadHeader,
  renderCatchPadPopover,
  renderClipboardPopover,
  renderFlightRackPopover,
  renderReceiptsPopover,
  renderUsagePopover,
  renderWatchtowerPopover,
} from './popovers';
import { renderDictionary, renderSettings, type SettingsSection } from './settings';
import { renderLiteShowcase } from './showcase';
import { fullerWindow, stripUsage, USAGE_PROVIDERS, usageFooter } from './usage';
import {
  activeV13QuestionHasPreview,
  estimateV13CardHeight,
  isSuperAdminDevVisible,
  isV13SurfaceExpanded,
  renderSuperAdminDevDock,
  renderV13CenterSlot,
  renderV13ContextCard,
  renderV13Drawer,
  renderV13LeftSlot,
  renderV13RightControls,
  resolveV13StripTone,
  superAdminDevDockHeight,
} from './v13';
import { liveWords, renderVoice } from './voice';
import { renderWingsuit } from './wingsuit';

export type Tab = 'wingsuit' | 'voice' | 'chats' | 'history' | 'agents' | 'settings';

export type BarMode = 'ticker' | 'wingsuit' | 'wingsuit-input' | 'dictate' | 'search' | 'alert';

export type HorizonSearchFilter = 'all' | 'chats' | 'voice' | 'ais';
export type MiniThemePref = 'dark' | 'light' | 'auto';
export type V13DrawerTab = 'search' | 'control' | 'dictate' | 'alerts';
export type V13SettingsTab = 'general' | 'ai-voice' | 'apps' | 'dev';
export type V13AlertsFilter = 'all' | 'actions' | 'usage-speeds' | 'voice' | 'news';
export type V13AmbientSlideKind = 'jobs' | 'alerts' | 'usage' | 'news' | 'speeds' | 'hotkey' | 'last-ai';
export type V13SearchRecency = '7d' | 'all';
export type V13ContextCard =
  | null
  | { kind: 'usage-provider'; provider: UsageProviderId }
  | { kind: 'alert'; sessionId?: string }
  | { kind: 'news' };

export type BarPopover =
  | null
  | 'clipboard'
  | 'flight-rack'
  | 'watchtower'
  | 'usage'
  | 'catch-pad'
  | 'controls'
  | 'lite-showcase'
  | 'receipts';

export type ControlsTab = 'voice' | 'wingsuit' | 'tape' | 'mini' | 'lite';
export type ShowcaseTab = 'desk' | 'usage' | 'fleet' | 'voice';
export type TapeFilter = 'all' | 'takes' | 'spoken';

export interface SearchPeekMessage {
  role: 'user' | 'assistant';
  label: string;
  text: string;
  meta?: string;
  matched?: boolean;
}

export interface SearchChatPreview {
  sessionId: string;
  title: string;
  providerLabel: string;
  snippet: string;
  age?: string;
  messages?: SearchPeekMessage[];
}

export type SearchHit =
  | { kind: 'wingsuit'; id: string; title: string; subtitle: string; badge: string; query: string; age?: string }
  | { kind: 'ai'; id: string; title: string; subtitle: string; badge: string; sessionId: string; providerLabel?: string; age?: string }
  | { kind: 'chat'; id: string; title: string; subtitle: string; badge: string; sessionId: string; providerLabel?: string; age?: string }
  | { kind: 'take'; id: string; title: string; subtitle: string; badge: string; text: string; age?: string }
  | { kind: 'agent'; id: string; title: string; subtitle: string; badge: string; text: string; age?: string }
  | { kind: 'action'; id: string; title: string; subtitle: string; badge: string; actionId: string; age?: string };

export interface TickerSlide {
  id: 'news' | 'usage' | 'fleet' | 'take';
  label: string;
  bodyHtml: string;
  action?: string;
  value?: string;
  index?: number;
  trailingHtml?: string;
}

export interface AmbientFlashUsageBar {
  name: string;
  leftPct: number;
  tone: 'azure' | 'amber' | 'rose';
}

export interface AmbientFlashItem {
  kind: 'usage' | 'ai';
  label: string;
  text: string;
  bars?: AmbientFlashUsageBar[];
}

export interface View {
  state: MiniState;
  /** Newest first, from `mini_activity_recent`. */
  history: Take[];
  agents: AgentLine[];
  tab: Tab;
  /** Clock for relative times, injected so renders are deterministic. */
  now: number;
  /** The last failed command, shown as one line above the status box. */
  failure: string | null;
  capturingHotkey: boolean;
  page?: 'note' | 'dictionary';
  /** The open settings section. Unset shows the selected layout's main page. */
  settingsSection?: SettingsSection;
  confirmSettingsAction?: 'clear-activity' | 'take-over';
  quickOpen?: boolean;
  stripMenu?: boolean;
  noteDraft?: string;
  noteSaveState?: 'saved' | 'saving' | 'unsaved-limit' | 'unsaved-error';
  dictionaryDraft?: { id?: string; spoken: string; preferred: string; kind?: DictionaryKind };
  dictionaryBusy?: boolean;
  /** The footer ring whose popover is open (legacy drawer mode). */
  usagePopover?: UsageProviderId;
  /** Local Core-5 Chats tab state (loaded on demand via IPC). */
  chats?: ChatsViewState;
  /** Ctrl+K Search Everything modal state (drawer mode). */
  palette?: PaletteState;
  wingsuitDraft?: string;
  wingsuitBusy?: boolean;
  wingsuitOptionsOpen?: boolean;
  wingsuitHint?: string | null;
  wingsuitKeyVendor?: string;
  wingsuitKeyDraft?: string;
  /** Queued utterance waiting on explicit Wingsuit disclosure acceptance. */
  pendingWingsuitUtterance?: string | null;
  /** Queued Watchtower triage reply waiting on explicit Wingsuit disclosure acceptance. */
  pendingWatchtowerReply?: { sessionId: string; reply: string; title?: string } | null;
  /** Keyboard-selected session index in Watchtower triage popover. */
  watchtowerSelected?: number;
  watchtowerReplyDraft?: string;
  /** Live status of TypeSafe Jev key test (`mini_jev_test`). */
  jevTestBusy?: boolean;
  jevTestResult?: JevTestResult | null;
  /** Horizon Drift floating bar & standalone Settings pop-up state. */
  windowKind?: 'bar' | 'settings';
  settingsWindowOpen?: boolean;
  barMode?: BarMode;
  barHovered?: boolean;
  barAnchoredBottom?: boolean;
  barPopover?: BarPopover;
  controlsTab?: ControlsTab;
  controlsDictKind?: DictionaryKind;
  controlsDictSpoken?: string;
  controlsDictPreferred?: string;
  controlsDictEditId?: string;
  tapeFilter?: TapeFilter;
  flightKeyOpen?: boolean;
  showcaseTab?: ShowcaseTab;
  searchChatPreview?: SearchChatPreview | null;
  searchPeek?: SearchChatPreview | null;
  searchFilter?: HorizonSearchFilter;
  pttActive?: boolean;
  tickerManual?: boolean;
  tickerIndex?: number;
  newsIndex?: number;
  wingsuitTyping?: boolean;
  wingsuitReplyDismissedId?: string | null;
  copiedFeedback?: string | null;
  pasteFeedback?: { id: string; outcome: PasteOutcome } | null;
  barInlineError?: string | null;
  /** Active editor focus protection: keeps Catch Pad / Dictionary / Keys / Search mounted during routine agent captions. */
  editorProtectsSurface?: boolean;
  deferredAgentCaption?: BarState['agent'] | null;
  agentCaptionDismissedText?: string | null;
  searchQuery?: string;
  searchResults?: SearchHit[];
  searchSelected?: number;
  searchLoading?: boolean;
  /** True while Search's right-side Mic button is dictating directly into `#bar-search-input`. */
  searchVoiceActive?: boolean;
  /** Idle ambient flash item shown briefly on resting 3-pill bar (usage / last AI message). */
  ambientFlash?: AmbientFlashItem | null;
  /** Fade phase of idle ambient flash ('in' visible, 'out' fading back to 3 pills). */
  ambientFlashPhase?: 'in' | 'out';
  alertDismissedId?: string | null;
  /** Horizon Drift Auto-Expand + Strict User-Collapse Override state. */
  hdExpanded?: boolean;
  hdManualExpanded?: boolean;
  hdUserCollapsedRunId?: string | null;
  hdAutoOpenedRunId?: string | null;
  hdRunSteps?: WingsuitStep[];
  hdRunStartedAt?: number | null;
  hdActiveRunId?: string | null;
  hdActiveTaskTitle?: string | null;
  /** Local UI theme preference (Dark | Light | Auto) stored cleanly client-side. */
  themePref?: MiniThemePref;
  /** Transient horizontal width (CSS px) during active side-edge drag resize. */
  liveBarWidth?: number | null;
  /** Option A v13 — 4-Tab Drawer, Inline Drawer Settings, Direct Context Cards, Ambient Cycle & Spinning Caret state. */
  v13DrawerTab?: V13DrawerTab;
  v13SettingsOpen?: boolean;
  v13SettingsTab?: V13SettingsTab;
  v13SettingsReturnTab?: V13DrawerTab;
  v13KeyEditorOpen?: boolean;
  v13MonitorSlide?: number;
  /** True after resting ~7s without hover -> tucks 3 idle icons into single neutral 3-dots slot (• • •). */
  v13IdleTucked?: boolean;
  /** True after ~3.5s in an active mode without hover -> tucks 2 inactive sibling icons behind active pill. */
  v13SiblingsTucked?: boolean;
  devBarHidden?: boolean;
  v13AlertsFilter?: V13AlertsFilter;
  v13ContextCard?: V13ContextCard;
  v13AmbientIndex?: number;
  v13AlertIndex?: number;
  v13LastAiIndex?: number;
  v13DevExpanded?: boolean;
  v13AmbientSlideDismissed?: Partial<Record<V13AmbientSlideKind, boolean>>;
  v13AmbientProgress?: number;
  v13SearchRecency?: V13SearchRecency;
  v13SearchHistory?: { query: string; atMs: number }[];
  v13AlertReplyDraft?: string;
  /** The chat `v13AlertReplyDraft` is typed for, and the question it was started for. */
  v13ReplyDraftFor?: { sessionId: string; askId?: string } | null;
  /** The questions the person can press a button for, and since when each is on screen. */
  onScreenSince?: Record<string, number>;
  v13AlertsOpen?: boolean;
  /** Cumulative clockwise spin angle (+180deg on every open/close toggle). */
  caretSpinDeg?: number;
  /** True while mic open IPC is actively in flight (distinguishes Starting mic… from passive Speak mode selection). */
  dictationStarting?: boolean;
  /** True when user switched to Speak/Dictate mode from nav without auto-starting the microphone. */
  dictateReadyMode?: boolean;
  /** Picture of what Control works in, for the Control drawer. */
  v13ControlPreview?: WingsuitPreviewFrame | null;
  /** Why there is none, as a code. */
  v13ControlPreviewError?: string | null;
  /** Structured Q&A interactive state for Claude AskUserQuestion / Codex request_user_input / Gemini ask_user. */
  v13QaIndex?: number;
  v13QaAnswers?: Record<string, Record<string, string[]>>;
  v13QaCustom?: Record<string, Record<string, string>>;
  v13QaBusy?: boolean;
  v13QaNotice?: string | null;
  /** Shown on that AI's card only. */
  v13ReplyNotice?: ReplyNote | null;
}

/** A reply that did not reach its AI: why, and the typed words. */
export interface ReplyNote {
  sessionId: string;
  /** The question held open for Mini that it answered, which may be gone by now. */
  askId?: string;
  text: string;
  reply: string;
}

/** Single authoritative resolved surface for rendering, native sizing, and Escape handling. */
export type ResolvedBarSurface =
  | { kind: 'menu' }
  | { kind: 'agent' }
  | { kind: 'inline-error' }
  | { kind: 'dictate' }
  | { kind: 'working'; expanded: boolean }
  | { kind: 'wingsuit-voice' }
  | { kind: 'wingsuit-input' }
  | { kind: 'disclosure' }
  | { kind: 'popover'; popover: Exclude<BarPopover, null>; mode: BarMode }
  | { kind: 'search'; hasTray: boolean; preview: boolean }
  | { kind: 'setup'; banner: 'models' | 'hotkey' | 'owner' }
  | { kind: 'expanded-idle' }
  | { kind: 'alert' }
  | { kind: 'ticker' };

export const BAR_STANDARD_SIZE = { width: 444, height: 52 } as const;
/** Windows 11 standard app titlebar height (32px DIP) single-line Minimal Mode. */
export const BAR_MINIMAL_SIZE = { width: 352, height: 32 } as const;
export const BAR_MIN_WIDTH = 280;
export const BAR_MIN_WIDTH_MINIMAL = 260;
export const BAR_MAX_WIDTH = 760;
export const BAR_STEALTH_SIZE = BAR_STANDARD_SIZE;
export const BAR_EXPANDED_SIZE = BAR_STANDARD_SIZE;
export const SETTINGS_WINDOW_SIZE = { width: 520, height: 440 } as const;
export const BAR_POPOVER_MAX_HEIGHT = 740;
export const HD_CARD_GAP = 12;

export function resolveStandardStripHeight(view: View): number {
  const density = view.state.settings.density ?? 'balanced';
  if (density === 'compact') return 48;
  if (density === 'airy') return 54;
  return BAR_STANDARD_SIZE.height;
}

export function isMinimalMode(view: View): boolean {
  return view.state.settings.minimalMode === true;
}

export function resolveBarLayout(view: View): MiniBarLayout {
  return view.state.settings.barLayout ?? 'ambient-dock';
}

/** True for the V18 Telescoping Pill (`ambient-dock`) and V17 Accordion Pill (`accordion-pill`) live designs. */
export function isV13ShellLayout(layout: MiniBarLayout): boolean {
  return layout === 'ambient-dock' || layout === 'accordion-pill';
}

export function resolveSmartVoiceRouting(view: View): MiniSmartVoiceRouting {
  return view.state.settings.smartVoiceRouting ?? 'wake-word';
}

/** Resolves the effective horizontal bar width (live drag -> persisted setting -> mode default). */
export function resolveBarWidth(view: View): number {
  const minimal = isMinimalMode(view);
  const minW = minimal ? BAR_MIN_WIDTH_MINIMAL : BAR_MIN_WIDTH;
  const fallback = minimal ? BAR_MINIMAL_SIZE.width : BAR_STANDARD_SIZE.width;
  const raw = view.liveBarWidth ?? view.state.settings.barWidth ?? null;
  if (typeof raw === 'number' && Number.isFinite(raw)) {
    return Math.round(Math.max(minW, Math.min(BAR_MAX_WIDTH, raw)));
  }
  return fallback;
}

export const TABS: { tab: Tab; label: string; icon: string }[] = [
  { tab: 'wingsuit', label: 'Wingsuit', icon: icons.wingsuit },
  { tab: 'voice', label: 'Voice', icon: icons.micTab },
  { tab: 'chats', label: 'Chats', icon: icons.chat },
  { tab: 'history', label: 'Activity', icon: icons.history },
  { tab: 'agents', label: 'Agents', icon: icons.speaker },
  { tab: 'settings', label: 'Settings', icon: icons.sliders },
];

const BAR_ICONS = {
  lockSmall: '<svg viewBox="0 0 24 24" width="10" height="10" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="5" y="11" width="14" height="9" rx="2"></rect><path d="M8 11V8a4 4 0 0 1 8 0v3"></path></svg>',
};

export type HorizonMode = 'guide' | 'background' | 'drive';

/** Map backend Wingsuit modes cleanly onto the 3-way Horizon Drift control (`Guide | Background | Drive`). */
export function normalizeHorizonMode(mode: WingsuitMode | string | undefined): HorizonMode {
  if (mode === 'drive') return 'drive';
  if (mode === 'background' || mode === 'quiet') return 'background';
  return 'guide';
}

export function horizonModeLabel(mode: WingsuitMode | string | undefined): string {
  switch (normalizeHorizonMode(mode)) {
    case 'drive': return 'Drive';
    case 'background': return 'Background';
    case 'guide':
    default:
      return 'Guide';
  }
}

/** Only Windows has a Background that acts inside the apps. Elsewhere its clicks are real. */
export function backgroundMouse(state: MiniState): string {
  return state.platform === 'windows' ? 'Your mouse stays free' : 'Clicks move your mouse';
}

export function horizonModeHelper(mode: WingsuitMode | string | undefined, state: MiniState): string {
  switch (normalizeHorizonMode(mode)) {
    case 'drive': return 'Uses your mouse and keyboard to complete the task.';
    case 'background': return `Works step by step in one app. ${backgroundMouse(state)}.`;
    case 'guide':
    default:
      return 'Shows you what to do. You make the clicks.';
  }
}

/** Highest-priority AI session needing human attention (blocked before waiting). */
export function bossAlertDot(ws?: WingsuitState): WingsuitAgentDot | undefined {
  if (!ws?.bossDots?.length) return undefined;
  return ws.bossDots.find((dot) => dot.state === 'blocked')
    ?? ws.bossDots.find((dot) => dot.state === 'waiting');
}

/** All AI sessions currently waiting or blocked, sorted blocked-first. */
export function attentionBossDots(ws?: WingsuitState): WingsuitAgentDot[] {
  if (!ws?.bossDots?.length) return [];
  return ws.bossDots
    .filter((dot) => dot.state === 'blocked' || dot.state === 'waiting')
    .sort((a, b) => (a.state === 'blocked' ? 0 : 1) - (b.state === 'blocked' ? 0 : 1));
}

/** Deterministic key for the active Boss Watchtower alert so dismissing it holds until a new alert arrives. */
export function bossAlertKey(ws?: WingsuitState): string | null {
  if (!ws || ws.attentionAgents <= 0) return null;
  const dot = bossAlertDot(ws);
  const askId = askOf(ws, dot?.sessionId)?.askId;
  return dot
    ? `${dot.sessionId}:${dot.state}:${dot.prompt ?? ''}${askId ? `:${askId}` : ''}`
    : `attention:${ws.attentionAgents}`;
}

/** Active spoken caption from either `state.agentSpeech` or `bar.agent`. */
export function activeAgentSpeech(view: View): { text: string; durationMs: number; kind: string } | null {
  const fromField = view.state.agentSpeech;
  const fromBar = view.state.bar?.content === 'agent' ? view.state.bar.agent : undefined;
  const src = fromField?.text?.trim() ? fromField : fromBar?.text?.trim() ? fromBar : null;
  if (!src) return null;
  const text = src.text.trim();
  if (view.agentCaptionDismissedText && view.agentCaptionDismissedText === text) return null;
  return {
    text,
    durationMs: src.durationMs ?? 3000,
    kind: src.kind ?? 'agent',
  };
}

/** Effective open popover, strictly enforcing Community neutrality for lite-showcase. */
export function activeBarPopover(view: View): BarPopover {
  const pop = view.barPopover ?? null;
  if (!pop) return null;
  if (pop === 'lite-showcase' && (!view.state.official || view.state.settings.hideLitePreview)) {
    return null;
  }
  return pop;
}

/** Priority 0.5 inline setup/recovery state when in idle mode. */
export function activeSetupBanner(view: View): 'models' | 'hotkey' | 'owner' | null {
  const { state } = view;
  if (!state.models.ready) return 'models';
  if (state.hotkeyState === 'refused') return 'hotkey';
  if (state.owner.owner === 'foreign' && state.owner.canTakeOver) return 'owner';
  return null;
}

/** Priority preemption stack for the floating bar. */
export function resolveBarMode(view: View): BarMode {
  const ws = view.state.wingsuit;
  if (ws?.pendingConfirm) return 'alert';
  if (view.state.bar?.content === 'take') return 'dictate';
  if (view.state.phase === 'listening' || view.state.phase === 'transcribing') return 'dictate';
  if (view.searchVoiceActive && view.barMode === 'search') return 'search';
  if (isWingsuitWorking(view) || ws?.voicePhase === 'listening' || ws?.voicePhase === 'transcribing') {
    return 'wingsuit';
  }
  if (
    view.barMode === 'search'
    || view.barMode === 'dictate'
    || view.barMode === 'wingsuit'
    || view.barMode === 'wingsuit-input'
  ) {
    return view.barMode;
  }
  if (activeBarPopover(view) !== null) return 'ticker';
  if (view.barMode === 'alert') return 'alert';
  if (ws && ws.attentionAgents > 0) {
    const key = bossAlertKey(ws);
    if (key && key !== view.alertDismissedId) return 'alert';
  }
  return 'ticker';
}

/** Returns a compact Wingsuit reply/hint/error notice when one should display inside Expanded Idle. */
export function activeWingsuitReply(view: View): { id: string; badge: string; tone: 'accent' | 'warn'; text: string; copyable: boolean } | null {
  const ws = view.state.wingsuit;
  if (!ws) return null;
  if (
    activeBarPopover(view) === 'flight-rack'
    || activeBarPopover(view) === 'controls'
    || activeBarPopover(view) === 'watchtower'
    || activeBarPopover(view) === 'receipts'
  ) {
    return null;
  }
  if (isWingsuitWorking(view) || ws.voicePhase === 'listening' || ws.voicePhase === 'transcribing') {
    return null;
  }
  if (view.failure) {
    const id = `failure:${view.failure}`;
    if (view.wingsuitReplyDismissedId === id) return null;
    return { id, badge: 'Notice', tone: 'warn', text: view.failure, copyable: false };
  }
  if (view.wingsuitHint) {
    const id = `hint:${view.wingsuitHint}`;
    if (view.wingsuitReplyDismissedId === id) return null;
    return { id, badge: 'Tip', tone: 'accent', text: view.wingsuitHint, copyable: false };
  }
  const latest = ws.recentTasks?.[0];
  const answer = latest?.answer?.trim();
  if (latest && answer && view.wingsuitReplyDismissedId !== latest.id) {
    const badge = latest.usedInstant ? 'Instant' : horizonModeLabel(latest.mode);
    return { id: latest.id, badge, tone: 'accent', text: answer, copyable: true };
  }
  return null;
}

const POPOVER_SIZES: Record<Exclude<BarPopover, null>, { estimate: number; max: number }> = {
  clipboard: { estimate: 184, max: 268 },
  'flight-rack': { estimate: 230, max: 490 },
  watchtower: { estimate: 244, max: 320 },
  usage: { estimate: 170, max: 380 },
  'catch-pad': { estimate: 214, max: 296 },
  controls: { estimate: 388, max: BAR_POPOVER_MAX_HEIGHT },
  'lite-showcase': { estimate: 368, max: BAR_POPOVER_MAX_HEIGHT },
  receipts: { estimate: 175, max: 240 },
};

/** Single authoritative surface resolver driving renderApp, computeBarSize, and Escape handling. */
export function resolveBarSurface(view: View): ResolvedBarSurface {
  if (view.stripMenu) return { kind: 'menu' };

  const speech = activeAgentSpeech(view);
  if (speech && !view.editorProtectsSurface) {
    return { kind: 'agent' };
  }

  const ws = view.state.wingsuit;
  const popover = activeBarPopover(view);

  // Active dictation (listening, transcribing, starting, or 3s Voice Done confirmation)
  if (
    view.state.bar?.content === 'take'
    || view.state.phase === 'listening'
    || view.state.phase === 'transcribing'
    || view.barMode === 'dictate'
  ) {
    if (popover === 'clipboard' && view.state.bar?.stage === 'done' && view.state.phase === 'result') {
      return { kind: 'popover', popover: 'clipboard', mode: 'dictate' };
    }
    return { kind: 'dictate' };
  }

  // Active Search bar voice dictation stays inside Search (fills #bar-search-input, never launches Wingsuit).
  if (view.searchVoiceActive && view.barMode === 'search') {
    const preview = Boolean(view.searchPeek ?? view.searchChatPreview);
    const hasQuery = (view.searchQuery ?? '').trim().length > 0;
    return { kind: 'search', hasTray: preview || hasQuery, preview };
  }

  // Active Wingsuit one-shot voice command
  if (ws && (ws.voicePhase === 'listening' || ws.voicePhase === 'transcribing')) {
    return { kind: 'wingsuit-voice' };
  }

  // Active Wingsuit working run (including pendingConfirm safety gate!)
  if (isWingsuitWorking(view)) {
    return { kind: 'working', expanded: isWorkingCardOpen(view) };
  }

  // Wingsuit privacy disclosure gate (when explicitly triggered before consent)
  if (
    ws
    && !ws.disclosureAccepted
    && ws.owner !== 'foreign'
    && (Boolean(view.pendingWingsuitUtterance) || Boolean(view.pendingWatchtowerReply) || view.barMode === 'wingsuit')
  ) {
    return { kind: 'disclosure' };
  }

  if (view.barInlineError && !popover) {
    return { kind: 'inline-error' };
  }

  if (popover) {
    const mode = view.barMode === 'wingsuit' ? 'wingsuit' : 'ticker';
    return { kind: 'popover', popover, mode };
  }

  if (view.barMode === 'search') {
    const preview = Boolean(view.searchPeek ?? view.searchChatPreview);
    const hasQuery = (view.searchQuery ?? '').trim().length > 0;
    return { kind: 'search', hasTray: preview || hasQuery, preview };
  }

  if (view.barMode === 'wingsuit-input') {
    return { kind: 'wingsuit-input' };
  }

  if (view.hdExpanded || view.barMode === 'wingsuit') {
    return { kind: 'expanded-idle' };
  }

  const banner = activeSetupBanner(view);
  if (banner) return { kind: 'setup', banner };

  if (ws && ws.attentionAgents > 0) {
    const key = bossAlertKey(ws);
    if (key && key !== view.alertDismissedId) return { kind: 'alert' };
  }
  if (view.barMode === 'alert') return { kind: 'alert' };

  return { kind: 'ticker' };
}

/** Exact Horizon Drift logical dimensions:
 *  - Collapsed standard: 384 × 48
 *  - Collapsed minimal: 352 × 32
 *  - Expanded (idle split deck, working Now card, conversation search, or popovers):
 *    width 384, height = stripH + 12 + cardsHeight (clamped cleanly to desktop work height).
 */
export function computeBarHeightCap(view: View, maxWorkHeight?: number): number {
  const minimal = isMinimalMode(view);
  const stripH = minimal ? BAR_MINIMAL_SIZE.height : resolveStandardStripHeight(view);
  const devExtraH = superAdminDevDockHeight(view);
  const desiredCap = BAR_POPOVER_MAX_HEIGHT + devExtraH;
  return maxWorkHeight && maxWorkHeight > stripH
    ? Math.min(desiredCap, Math.floor(maxWorkHeight))
    : desiredCap;
}

export function computeBarSize(
  view: View,
  measuredHeight?: number,
  maxWorkHeight?: number,
): { width: number; height: number } {
  const surface = resolveBarSurface(view);
  const minimal = isMinimalMode(view);
  const stripH = minimal ? BAR_MINIMAL_SIZE.height : resolveStandardStripHeight(view);
  const devExtraH = superAdminDevDockHeight(view);
  const hasCustomWidth = typeof (view.liveBarWidth ?? view.state.settings.barWidth) === 'number';
  const collapsedW = resolveBarWidth(view);
  const isV13 = isV13ShellLayout(resolveBarLayout(view));
  const previewQaWide = isV13 && activeV13QuestionHasPreview(view) ? 656 : 0;
  const expandedW = isV13
    ? Math.min(BAR_MAX_WIDTH, Math.max(collapsedW, BAR_STANDARD_SIZE.width, previewQaWide))
    : hasCustomWidth
      ? collapsedW
      : BAR_STANDARD_SIZE.width;
  const collapsed = { width: collapsedW, height: stripH + devExtraH };
  const cardGap = isV13 ? 0 : HD_CARD_GAP;
  const workCap = computeBarHeightCap(view, maxWorkHeight);

  const expandedResult = (estimatedCardsH: number, maxCap = workCap): { width: number; height: number } => {
    const estimatedTotal = stripH + cardGap + estimatedCardsH + devExtraH;
    const minMeasured = stripH + cardGap + 24 + devExtraH;
    const targetH = measuredHeight && measuredHeight >= minMeasured ? measuredHeight : estimatedTotal;
    const cap = Math.min(workCap, maxCap + devExtraH);
    return {
      width: expandedW,
      height: Math.min(cap, Math.max(stripH + cardGap + 36 + devExtraH, Math.ceil(targetH))),
    };
  };

  // Option A v18/v17: Direct Context Cards and the unified Tool Drawer can expand cleanly
  // from EVERY bar state (ticker, usage rings, news, speeds, alert, search, dictate, control, speaking, error).
  if (isV13ShellLayout(resolveBarLayout(view)) && surface.kind !== 'menu' && surface.kind !== 'popover') {
    if (
      view.v13SettingsOpen
      || view.v13ContextCard
      || view.hdExpanded
      || surface.kind === 'expanded-idle'
      || (surface.kind === 'working' && surface.expanded)
    ) {
      return expandedResult(estimateV13CardHeight(view));
    }
    if (surface.kind === 'search' && surface.hasTray) {
      return expandedResult(estimateV13CardHeight({ ...view, v13DrawerTab: 'search' }));
    }
  }

  switch (surface.kind) {
    case 'menu':
    case 'agent':
    case 'inline-error':
    case 'dictate':
    case 'wingsuit-voice':
    case 'wingsuit-input':
    case 'disclosure':
    case 'setup':
    case 'alert':
    case 'ticker':
      return { ...collapsed };
    case 'working': {
      if (!surface.expanded) return { ...collapsed };
      const steps = resolveHorizonSteps(view);
      const hasConfirm = Boolean(view.state.wingsuit?.pendingConfirm);
      const cardsH = 56 + Math.min(6, steps.length) * 28 + (hasConfirm ? 76 : 0);
      return expandedResult(cardsH);
    }
    case 'expanded-idle': {
      const attnCount = Math.min(2, attentionBossDots(view.state.wingsuit).length);
      const hasReply = Boolean(activeWingsuitReply(view));
      const hasRoutingRow = resolveBarLayout(view) === 'jev-omni';
      const card1H = 124 + (hasReply ? 40 : 0) + (hasRoutingRow ? 34 : 0);
      const card2H = attnCount > 0 ? 44 + attnCount * 38 : 38;
      return expandedResult(card1H + 8 + card2H);
    }
    case 'search': {
      if (!surface.hasTray) return { ...collapsed };
      if (surface.preview) {
        return expandedResult(266);
      }
      const filtered = filterSearchHits(view.searchResults ?? [], view.searchFilter);
      const rows = Math.max(1, Math.min(4, filtered.length));
      const searchCardH = 74 + rows * 52;
      const askDeckH = 44;
      return expandedResult(searchCardH + 8 + askDeckH);
    }
    case 'popover': {
      const spec = POPOVER_SIZES[surface.popover];
      const account = view.state.wingsuit?.hosted && view.state.wingsuit.providerSpec === 'automater:fast';
      const extra = surface.popover === 'flight-rack'
        ? (view.flightKeyOpen || view.wingsuitHint ? 42 : 0) + (account ? 172 : 0) : 0;
      const estCardsH = Math.max(80, spec.estimate - BAR_STANDARD_SIZE.height + extra);
      // A whole command needs more room than the list of AIs.
      const asks = surface.popover === 'watchtower' && Boolean(view.state.wingsuit?.asks?.length);
      return expandedResult(estCardsH, asks ? BAR_POPOVER_MAX_HEIGHT : spec.max);
    }
  }
}

/** Compact relative timestamp matching Section 02 (`18m`, `2h`, `Yesterday`, etc.). */
function shortAge(at: string | null | undefined, now: number): string {
  if (!at) return '';
  const then = Date.parse(at);
  if (Number.isNaN(then)) return '';
  const minutes = Math.max(0, Math.floor((now - then) / 60_000));
  if (minutes < 1) return 'now';
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  const startOfToday = new Date(now).setHours(0, 0, 0, 0);
  if (then >= startOfToday - 86_400_000) return 'Yesterday';
  return new Date(then).toLocaleDateString([], { month: 'short', day: 'numeric' });
}

/** Builds conversation search hits across Chats, Voice Takes, Agent Speech, and AIs.
 *  Wingsuit command execution lives in its own detached Shift+Enter card so typing never triggers Wingsuit accidentally. */
export function buildBarSearchHits(
  query: string,
  result: UnifiedSearchResult | null,
  view: View,
): SearchHit[] {
  const trimmed = query.trim();
  if (!trimmed) return [];
  const terms = trimmed.toLowerCase().split(/\s+/).filter(Boolean);
  const matchesTerms = (text: string) => terms.every((term) => text.toLowerCase().includes(term));

  const hits: SearchHit[] = [];

  // 1. Local Chats (highest signal for conversation search)
  if (result) {
    for (const chat of result.chats) {
      if (hits.length >= 6) break;
      const snippet = chat.evidence?.matchText || chat.ask || '';
      hits.push({
        kind: 'chat',
        id: `chat:${chat.sessionId}`,
        badge: 'Chat',
        title: chat.title,
        subtitle: snippet ? `${chat.providerLabel} · ${snippet}` : chat.providerLabel,
        sessionId: chat.sessionId,
        providerLabel: chat.providerLabel,
        age: shortAge(chat.lastAt, view.now),
      });
    }
  }

  // 2. Active AI sessions (Watchtower)
  const ws = view.state.wingsuit;
  if (ws?.bossDots?.length) {
    for (const dot of ws.bossDots) {
      if (hits.length >= 8) break;
      if (matchesTerms(`${dot.title} ${dot.provider} ${dot.prompt ?? ''} ${dot.workspace ?? ''} ${dot.state}`)) {
        hits.push({
          kind: 'ai',
          id: `ai:${dot.sessionId}`,
          badge: 'AI',
          title: dot.title,
          subtitle: `${dot.provider} · ${dot.prompt || dot.state}`,
          sessionId: dot.sessionId,
          providerLabel: dot.provider,
          age: dot.updatedAtMs ? shortAge(new Date(dot.updatedAtMs).toISOString(), view.now) : '',
        });
      }
    }
  }

  // 3. Voice takes & agent lines
  if (result) {
    for (const take of result.takes) {
      if (hits.length >= 10) break;
      hits.push({
        kind: 'take',
        id: `take:${take.id}`,
        badge: 'Voice',
        title: `"${take.text}"`,
        subtitle: take.inserted ? 'Voice take · Pasted' : 'Voice take · Local transcript',
        text: take.text,
        age: shortAge(take.at, view.now),
      });
    }
    for (const agent of result.agents) {
      if (hits.length >= 12) break;
      hits.push({
        kind: 'agent',
        id: `agent:${agent.id}`,
        badge: 'Voice',
        title: agent.text,
        subtitle: `Spoken summary · ${agent.voice}`,
        text: agent.text,
        age: shortAge(agent.at, view.now),
      });
    }
  }

  return hits;
}

/** Kept for legacy callers/tests that inspect ambient data projections. */
export function tickerSlides(view: View): TickerSlide[] {
  const { state } = view;
  const ws = state.wingsuit;
  const headlines = state.newsHeadlines ?? [];
  const newsIdx = headlines.length > 0 ? ((view.newsIndex ?? 0) % headlines.length + headlines.length) % headlines.length : 0;
  const headline = headlines[newsIdx];
  const newsSlide: TickerSlide = headline
    ? {
      id: 'news',
      label: `AI News · ${headline.source}${headline.ageLabel ? ` · ${headline.ageLabel}` : ''}`,
      bodyHtml: `<span class="bar-ticker-text">${escapeHtml(headline.title)}</span>`,
      action: headline.url ? 'bar-ticker-news' : 'bar-ticker-next',
      index: newsIdx,
    }
    : {
      id: 'news',
      label: 'Wingsuit Ready',
      bodyHtml: `<span class="bar-ticker-text">${escapeHtml(ws?.providerLabel ?? 'Wingsuit')}</span>`,
      action: 'hd-toggle-expand',
    };
  const usageSlide: TickerSlide = {
    id: 'usage',
    label: 'Usage Headroom',
    bodyHtml: `<div class="strip-usage bar-ticker-usage">${stripUsage(state)}</div>`,
  };
  const dots = ws?.bossDots ?? [];
  const topDot = bossAlertDot(ws) ?? dots[0];
  const fleetSlide: TickerSlide = {
    id: 'fleet',
    label: `AI Fleet · ${dots.length} ${dots.length === 1 ? 'AI' : 'AIs'}`,
    bodyHtml: `<span class="bar-ticker-text">${escapeHtml(topDot ? `${topDot.provider} · ${topDot.title}` : 'Fleet quiet')}</span>`,
    action: 'hd-toggle-expand',
  };
  const newestTake = state.lastResult ?? state.recentTakes?.[0] ?? view.history[0];
  const takeSlide: TickerSlide = {
    id: 'take',
    label: newestTake ? `Last Take · ${relativeTime(newestTake.at, view.now)}` : 'Dictation Ready',
    bodyHtml: `<span class="bar-ticker-text">${escapeHtml(newestTake?.text ?? 'Ask or search…')}</span>`,
    action: 'copy-last-take',
  };
  return [newsSlide, usageSlide, fleetSlide, takeSlide];
}

function mark(official: boolean): string {
  return official
    ? '<img class="logo-mark" src="/automater-mark.png" alt="" draggable="false" data-tauri-drag-region />'
    : '<div class="logo" aria-hidden="true" data-tauri-drag-region></div>';
}

type HdLeftSlotMode = 'logo' | 'search' | 'dictate' | 'wingsuit';

/** Resolves what occupies the left 30×30 morph slot:
 *  - 'search': bare blue magnifying glass while in Search mode
 *  - 'dictate': bare microphone while in Dictate mode (red when actively listening)
 *  - 'wingsuit': bare emerald Wingsuit delta while in Wingsuit voice, prompt, or active operating mode
 *  - 'logo': Automater mark anchored calmly on the left across all other states
 */
function resolveLeftSlotMode(surface: ResolvedBarSurface): HdLeftSlotMode {
  if (surface.kind === 'search') return 'search';
  if (surface.kind === 'dictate') return 'dictate';
  if (surface.kind === 'wingsuit-voice' || surface.kind === 'wingsuit-input' || surface.kind === 'working') {
    return 'wingsuit';
  }
  return 'logo';
}

function hdMark(
  official: boolean,
  mode: HdLeftSlotMode = 'logo',
  logoBossInteractive = false,
): string {
  const modeClass = mode === 'search'
    ? ' is-search'
    : mode === 'dictate'
      ? ' is-dictate'
      : mode === 'wingsuit'
        ? ' is-wingsuit'
        : ' is-logo-mode';
  const bossClass = mode === 'logo' && logoBossInteractive ? ' is-logo-boss' : '';
  const dragAttr = mode === 'logo' && logoBossInteractive ? '' : ' data-tauri-drag-region';
  const title = mode === 'search'
    ? 'Search mode · Drag to move Mini'
    : mode === 'dictate'
      ? 'Dictation mode · Press Esc to cancel'
      : mode === 'wingsuit'
        ? 'Wingsuit mode · Press Esc to exit'
        : logoBossInteractive
          ? 'Tap for Wingsuit · Hold (>250ms) for Wingsuit voice · Drag to move'
          : 'Drag to move Mini';
  const logoFaceInner = mode === 'logo' && logoBossInteractive
    ? `<button type="button" class="hd-logo-boss-btn" data-action="bar-mode-wingsuit-input" title="${escapeHtml(title)}" aria-label="Ask Wingsuit or hold for Wingsuit voice">${mark(official)}<span class="hd-logo-boss-pip" aria-hidden="true">${icons.wingsuit}</span></button>`
    : mark(official);
  return `<div class="hd-brand${modeClass}${bossClass}"${dragAttr} data-render-key="hd-brand" title="${escapeHtml(title)}">
    <span class="hd-brand-face is-logo" data-render-key="hd-brand-logo" aria-hidden="${mode !== 'logo'}">${logoFaceInner}</span>
    <span class="hd-brand-face is-search-ico" data-render-key="hd-brand-search" aria-hidden="${mode !== 'search'}">${icons.searchLarge}</span>
    <span class="hd-brand-face is-mic-ico" data-render-key="hd-brand-mic" aria-hidden="${mode !== 'dictate'}">${icons.micLarge}</span>
    <span class="hd-brand-face is-wingsuit-ico" data-render-key="hd-brand-wingsuit" aria-hidden="${mode !== 'wingsuit'}">${icons.wingsuitLarge}</span>
  </div>`;
}

function grip(official: boolean): string {
  return `<div class="window-grip" data-tauri-drag-region title="Drag to move Mini">
    <span class="grip-dots" aria-hidden="true"></span>${mark(official)}
  </div>`;
}

function navigation(view: View, expanded: boolean): string {
  const labels = view.state.settings.navigationStyle !== 'icons';
  const tabs = TABS.map(({ tab, label, icon }) => {
    const selected = view.tab === tab;
    const role = expanded ? ` role="tab" aria-selected="${selected}" aria-controls="mini-panel" tabindex="${selected ? 0 : -1}"` : '';
    return `<button type="button" id="tab-${tab}" class="strip-nav-button"${role} title="${label}" aria-label="${label}" data-action="tab" data-tab="${tab}">
      ${icon}${labels ? `<span class="nav-label">${label}</span>` : ''}
    </button>`;
  }).join('');
  return `<nav class="strip-nav"${expanded ? ' role="tablist"' : ''} aria-label="Mini sections" data-tauri-drag-region>${tabs}</nav>
    <button type="button" class="strip-hide" title="Hide to tray" aria-label="Hide to tray" data-action="close">${icons.close}</button>`;
}

function footer(view: View): string {
  const words = view.history.reduce((total, take) => total + (take.text.match(/\S+/gu)?.length ?? 0), 0);
  const wordsHtml = `<span title="Words in retained dictation activity">${words.toLocaleString()} ${words === 1 ? 'word' : 'words'} dictated<span class="visually-hidden"> in retained dictation activity</span></span>`;
  return `<footer class="status quick-footer" aria-label="${escapeHtml(productLine(view.state))}">
    <button type="button" id="quick-toggle" class="chip-button quick-toggle" aria-label="Quick actions" aria-expanded="${Boolean(view.quickOpen)}" aria-controls="quick-actions" data-action="quick-toggle">+</button>
    <button type="button" id="search-toggle" class="footer-search" aria-label="Search everything (Ctrl+K)" title="Search everything (Ctrl+K)" data-action="palette-open">${icons.search}</button>
    ${usageFooter(view.state.usage, view.state.settings.usageProviders, wordsHtml, view.usagePopover, view.now, view.state.official)}
    <div class="quick-actions" id="quick-actions"${view.quickOpen ? '' : ' hidden'}>
      <button type="button" data-action="palette-open">Search everything (Ctrl+K)</button>
      <button type="button" data-action="note-open">Notepad</button>
      <button type="button" data-action="destination" data-value="website">Automater apps <span aria-hidden="true">↗</span></button>
      <button type="button" data-action="destination" data-value="account">Account <span aria-hidden="true">↗</span></button>
    </div>
  </footer>`;
}

function renderNote(view: View): string {
  return `<div class="note-editor">
    <div class="card-head">
      <h2 class="card-title">Notepad</h2>
      <button type="button" class="link-button" data-action="note-back">Back to Voice</button>
    </div>
    <div class="note-field"><textarea id="mini-note" aria-label="Note" spellcheck="true" maxlength="65536">
${escapeHtml(view.noteDraft ?? view.state.settings.note)}</textarea>
    <div class="note-measure" aria-hidden="true"><span></span><i></i><span></span></div></div>
    <div class="button-row">
      <button type="button" class="chip-button" data-action="note-copy">Copy</button>
      <button type="button" class="link-button" data-action="note-clear">Clear</button>
    </div>
  </div>`;
}

function body(view: View): string {
  if (view.page === 'note') return renderNote(view);
  if (view.page === 'dictionary') return renderDictionary(view);
  switch (view.tab) {
    case 'wingsuit':
      return renderWingsuit(
        view.state,
        view.wingsuitDraft ?? '',
        Boolean(view.wingsuitBusy),
        Boolean(view.wingsuitOptionsOpen),
        view.wingsuitHint ?? null,
        view.wingsuitKeyVendor ?? 'gemini',
        view.wingsuitKeyDraft ?? '',
      );
    case 'chats':
      return renderChats(view.chats ?? emptyChatsView(), view.state.chats, view.now);
    case 'history':
      return renderHistory(view);
    case 'agents':
      return renderAgents(view.state);
    case 'settings':
      return renderSettings(view);
    case 'voice':
      return renderVoice(view);
  }
}

/** Mist-Blue 4-bar animated voice waveform. */
function hdWave(level = 0.65): string {
  const clamped = Math.max(0.18, Math.min(1, Number.isFinite(level) ? level : 0.65));
  const weights = [0.55, 1.0, 0.78, 0.48];
  const bars = weights.map((w, i) => {
    const px = Math.max(4, Math.round(5 + clamped * w * 11));
    return `<i style="height:${px}px;animation-delay:-${i * 150}ms"></i>`;
  }).join('');
  return `<span class="hd-wave" aria-hidden="true">${bars}</span>`;
}

function hdSpinRing(): string {
  return '<span class="hd-spin-ring" aria-hidden="true"></span>';
}

export function renderPadArmedPill(state: MiniState): string {
  if (state.padCaptureArmed !== true) return '';
  return '<button type="button" class="hd-meta-pill is-pad" data-action="bar-popover-pad" title="Dictation routes to Catch Pad — click to open Catch Pad">Pad armed</button>';
}

export function renderPrivateModePill(state: MiniState): string {
  if (state.privateMode !== true) return '';
  return `<button type="button" class="hd-meta-pill is-private" data-action="toggle-private-mode" title="Private mode (Incognito) active — click to turn off" aria-label="Turn off Private mode">${BAR_ICONS.lockSmall}<span>Private</span></button>`;
}

/** Right strip controls adapted to each of the 6 selectable Bar Layouts. */
function renderRightControls(view: View, surface: ResolvedBarSurface): string {
  const { state } = view;
  const ws = state.wingsuit;
  const layout = resolveBarLayout(view);
  const routing = resolveSmartVoiceRouting(view);
  const isRecording = state.phase === 'listening' || state.phase === 'transcribing';
  const isWsVoice = ws?.voicePhase === 'listening' || ws?.voicePhase === 'transcribing';
  const isOpen = surface.kind === 'expanded-idle'
    || (surface.kind === 'working' && surface.expanded)
    || surface.kind === 'search'
    || surface.kind === 'popover';
  const hasQueuedAlert = !isOpen && (Boolean(ws?.pendingConfirm) || (ws?.attentionAgents ?? 0) > 0);
  const isResting = surface.kind === 'ticker' || surface.kind === 'expanded-idle' || surface.kind === 'popover';

  const micTitle = isRecording
    ? 'Stop dictation (Esc to cancel)'
    : routing === 'auto-jev'
      ? 'Click to speak (Auto Jev routes dictation vs Wingsuit) · Hold (>250ms) for Push-to-Talk'
      : routing === 'wake-word'
        ? 'Click to dictate (say “Wingsuit, …” for commands) · Hold (>250ms) for Push-to-Talk'
        : 'Click to dictate · Hold (>250ms) for Push-to-Talk';
  const wsTitle = 'Tap to ask Wingsuit · Hold (>250ms) for Wingsuit voice';
  const chevronTitle = isOpen ? 'Collapse card (Esc)' : 'Expand Wingsuit & status';

  const chevronBtn = `<button type="button" class="hd-circle-btn is-chevron${isOpen ? ' is-open' : ''}" aria-expanded="${isOpen}" data-action="hd-toggle-expand" title="${escapeHtml(chevronTitle)}" aria-label="${isOpen ? 'Collapse card' : 'Expand card'}"><span class="hd-chevron-svg" aria-hidden="true">${icons.chevronDown}</span>${hasQueuedAlert ? '<span class="hd-amber-pip" aria-hidden="true"></span>' : ''}</button>`;

  if (surface.kind === 'search') {
    const searchListening = Boolean(view.searchVoiceActive);
    const searchMicBtn = `<button type="button" class="hd-act-btn is-mic${searchListening ? ' is-live' : ''}" aria-pressed="${searchListening}" data-action="search-voice-toggle" title="${searchListening ? 'Stop voice search' : 'Speak into search box'}" aria-label="${searchListening ? 'Stop voice search' : 'Speak into search box'}">${icons.micSmall}</button>`;
    const closeBtn = `<button type="button" class="hd-act-btn is-close" data-action="bar-search-close" title="Close search (Esc)" aria-label="Close search">${icons.close}</button>`;
    return `<div class="hd-controls is-std" data-render-key="hd-controls" role="toolbar" aria-label="Search controls">${searchMicBtn}${closeBtn}${chevronBtn}</div>`;
  }

  if (surface.kind === 'dictate') {
    const isDone = state.bar?.stage === 'done' && Boolean(state.lastResult);
    const isErr = state.phase === 'error';
    if (!isDone && !isErr) {
      const transcribing = state.phase === 'transcribing';
      const stopBtn = `<button type="button" class="hd-act-btn is-stop" data-action="dictation-stop" title="Stop and paste dictation" aria-label="Stop dictation"${transcribing ? ' disabled' : ''}>${icons.stop}</button>`;
      const cancelBtn = `<button type="button" class="hd-act-btn is-close" data-action="dictation-cancel" title="Cancel dictation (Esc)" aria-label="Cancel dictation">${icons.close}</button>`;
      return `<div class="hd-controls is-std" data-render-key="hd-controls" role="toolbar" aria-label="Dictation controls">${stopBtn}${cancelBtn}${chevronBtn}</div>`;
    }
    if (isErr) {
      const closeBtn = `<button type="button" class="hd-act-btn is-close" data-action="bar-mode-exit" title="Close (Esc)" aria-label="Close">${icons.close}</button>`;
      return `<div class="hd-controls is-std" data-render-key="hd-controls" role="toolbar" aria-label="Dictation controls">${closeBtn}${chevronBtn}</div>`;
    }
  }

  if (surface.kind === 'wingsuit-voice') {
    const wsListening = ws?.voicePhase === 'listening';
    const wsMicBtn = `<button type="button" class="hd-act-btn is-mic is-live" aria-pressed="true" data-action="ws-voice-stop" title="${wsListening ? 'Tap to send command (or pause speaking)' : 'Transcribing command…'}" aria-label="Send Wingsuit voice command"${wsListening ? '' : ' disabled'}>${icons.micSmall}</button>`;
    const cancelBtn = `<button type="button" class="hd-act-btn is-close" data-action="ws-voice-cancel" title="Cancel Wingsuit voice (Esc)" aria-label="Cancel Wingsuit voice">${icons.close}</button>`;
    return `<div class="hd-controls is-std" data-render-key="hd-controls" role="toolbar" aria-label="Wingsuit voice controls">${wsMicBtn}${cancelBtn}${chevronBtn}</div>`;
  }

  if (surface.kind === 'wingsuit-input') {
    const wsMicBtn = `<button type="button" class="hd-act-btn is-mic${isWsVoice ? ' is-live' : ''}" aria-pressed="${isWsVoice}" data-action="ws-voice-start" title="Speak command to Wingsuit" aria-label="Speak command to Wingsuit">${icons.micSmall}</button>`;
    const closeBtn = `<button type="button" class="hd-act-btn is-close" data-action="bar-ws-input-close" title="Close Wingsuit prompt (Esc)" aria-label="Close Wingsuit prompt">${icons.close}</button>`;
    return `<div class="hd-controls is-std" data-render-key="hd-controls" role="toolbar" aria-label="Wingsuit controls">${wsMicBtn}${closeBtn}${chevronBtn}</div>`;
  }

  const bareMicBtn = `<button type="button" class="hd-circle-btn is-mic${isRecording ? ' is-recording' : ''}" aria-pressed="${isRecording}" data-action="dictation-toggle" title="${escapeHtml(micTitle)}" aria-label="${isRecording ? 'Stop dictation' : 'Dictate or hold for push-to-talk'}">${isRecording ? icons.stop : icons.micSmall}</button>`;

  if (!isResting) {
    if (surface.kind === 'working' && ws?.livePhase && ws.livePhase !== 'off') {
      return `<div class="hd-controls" data-render-key="hd-controls" role="toolbar" aria-label="Mini controls">${chevronBtn}</div>`;
    }
    return `<div class="hd-controls" data-render-key="hd-controls" role="toolbar" aria-label="Mini controls">${bareMicBtn}${chevronBtn}</div>`;
  }

  let layoutControlsHtml = '';
  switch (layout) {
    case 'tri-icon': {
      const wsIconBtn = `<button type="button" class="hd-circle-btn is-wingsuit" data-action="bar-mode-wingsuit-input" title="${escapeHtml(wsTitle)}" aria-label="Ask Wingsuit or hold for voice">${icons.wingsuit}</button>`;
      layoutControlsHtml = `${bareMicBtn}${wsIconBtn}`;
      break;
    }
    case 'dual-capsule': {
      layoutControlsHtml = `<div class="hd-dual-cap" role="group" aria-label="Dictation and Wingsuit voice">
        <button type="button" class="hd-dual-btn is-mic${isRecording ? ' is-recording' : ''}" aria-pressed="${isRecording}" data-action="dictation-toggle" title="${escapeHtml(micTitle)}" aria-label="${isRecording ? 'Stop dictation' : 'Dictate or hold for push-to-talk'}">${isRecording ? icons.stop : icons.micSmall}</button>
        <span class="hd-dual-sep" aria-hidden="true"></span>
        <button type="button" class="hd-dual-btn is-wingsuit" data-action="bar-mode-wingsuit-input" title="${escapeHtml(wsTitle)}" aria-label="Ask Wingsuit or hold for voice">${icons.wingsuit}</button>
      </div>`;
      break;
    }
    case 'jev-omni': {
      const hasJevKey = Boolean(ws?.hasJevKey || ws?.savedKeyVendors?.includes('typesafe'));
      const smartLabel = routing === 'auto-jev'
        ? (hasJevKey ? 'Auto JEV' : 'Auto')
        : routing === 'wake-word'
          ? 'Wake'
          : 'Voice';
      const smartTone = routing === 'auto-jev' ? 'is-jev' : routing === 'wake-word' ? 'is-wake' : 'is-plain';
      layoutControlsHtml = `<button type="button" class="hd-smart-mic ${smartTone}${isRecording ? ' is-recording' : ''}" aria-pressed="${isRecording}" data-action="dictation-toggle" title="${escapeHtml(micTitle)}" aria-label="${isRecording ? 'Stop voice capture' : `Smart voice (${smartLabel})`}">
        <span class="hd-smart-mic-ico" aria-hidden="true">${isRecording ? icons.stop : icons.micSmall}</span>
        <span class="hd-smart-mic-tag">${escapeHtml(smartLabel)}</span>
      </button>`;
      break;
    }
    case 'command-pills': {
      // All 3 command launcher pills live in the center; keep right edge crisp with only the chevron.
      layoutControlsHtml = '';
      break;
    }
    case 'logo-boss': {
      // Interactive left Automater logo invokes Wingsuit; right keeps calm bare Mic + Chevron.
      layoutControlsHtml = bareMicBtn;
      break;
    }
    case 'hybrid':
    default: {
      const wsPill = `<button type="button" class="hd-ws-pill" data-action="bar-mode-wingsuit-input" title="${escapeHtml(wsTitle)}" aria-label="Ask Wingsuit or hold for voice">
        <span class="hd-ws-pill-ico" aria-hidden="true">${icons.wingsuit}</span>
        <span class="hd-ws-pill-label">Wingsuit</span>
      </button>`;
      layoutControlsHtml = `${bareMicBtn}${wsPill}`;
      break;
    }
  }

  return `<div class="hd-controls" data-render-key="hd-controls" role="toolbar" aria-label="Mini controls">
    ${layoutControlsHtml}
    ${chevronBtn}
  </div>`;
}

/** Builds the idle ambient flash items (Provider Usage + Last AI Message) shown briefly on resting 3-pill bar. */
export function buildAmbientFlashItems(view: View): AmbientFlashItem[] {
  const { state } = view;
  const items: AmbientFlashItem[] = [];

  // 1. Provider usage headroom (full names, never CL/CX)
  const picks = state.settings.usageProviders;
  const effectiveIds: UsageProviderId[] = picks.length > 0
    ? picks.slice(0, 2)
    : state.usage.readings.filter((r) => r.state === 'ok').slice(0, 2).map((r) => r.provider);
  const bars: AmbientFlashUsageBar[] = [];
  for (const id of effectiveIds) {
    const reading = state.usage.readings.find((r) => r.provider === id);
    const win = reading && (reading.state === 'ok' || reading.state === 'error')
      ? fullerWindow(reading.windows)
      : undefined;
    if (!win) continue;
    const leftPct = Math.max(0, Math.min(100, 100 - Math.round(win.usedPercent)));
    bars.push({
      name: providerFullName(id, reading?.label),
      leftPct,
      tone: usageLeftTone(leftPct),
    });
  }
  if (bars.length > 0) {
    items.push({
      kind: 'usage',
      label: 'Usage',
      text: bars.map((b) => `${b.name} ${b.leftPct}% left`).join(' · '),
      bars,
    });
  }

  // 2. Last AI message (newest among spoken agent summaries, Wingsuit replies, and Watchtower dot prompts)
  const candidates: { atMs: number; label: string; text: string }[] = [];
  const newestAgent = view.agents[0];
  if (newestAgent?.text?.trim()) {
    const parsed = Date.parse(newestAgent.at);
    candidates.push({
      atMs: Number.isNaN(parsed) ? 2 : parsed,
      label: 'AI',
      text: newestAgent.text.replace(/\s+/gu, ' ').trim(),
    });
  }
  const latestWsTask = state.wingsuit?.recentTasks?.find((t) => Boolean(t.answer?.trim()));
  if (latestWsTask?.answer?.trim()) {
    candidates.push({
      atMs: latestWsTask.createdAtMs ?? 1,
      label: 'Wingsuit',
      text: latestWsTask.answer.replace(/\s+/gu, ' ').trim(),
    });
  }
  if (state.agentSpeech?.text?.trim()) {
    candidates.push({
      atMs: view.now,
      label: 'AI',
      text: state.agentSpeech.text.replace(/\s+/gu, ' ').trim(),
    });
  }
  const latestDot = state.wingsuit?.bossDots?.find((d) => Boolean(d.prompt?.trim()));
  if (latestDot?.prompt?.trim()) {
    candidates.push({
      atMs: latestDot.updatedAtMs ?? 0,
      label: latestDot.provider || latestDot.title || 'AI',
      text: `${latestDot.title}: ${latestDot.prompt.replace(/\s+/gu, ' ').trim()}`,
    });
  }
  candidates.sort((a, b) => b.atMs - a.atMs);
  if (candidates.length > 0) {
    items.push({
      kind: 'ai',
      label: candidates[0].label,
      text: candidates[0].text,
    });
  }

  return items;
}

/** Resting center content adapted cleanly to the active BarLayout. */
function renderRestingCenter(view: View): { html: string; key: string } {
  const { state } = view;
  const layout = resolveBarLayout(view);
  const isRecording = state.phase === 'listening' || state.phase === 'transcribing';

  if (layout === 'command-pills') {
    const flash = !view.hdExpanded && view.barMode !== 'wingsuit' ? view.ambientFlash : null;
    if (flash) {
      const fadeClass = view.ambientFlashPhase === 'out' ? ' is-fading-out' : '';
      const bodyHtml = flash.kind === 'usage' && flash.bars?.length
        ? `<span class="hd-ambient-dot" aria-hidden="true"></span><span class="hd-ambient-usage">${flash.bars.map((b) => `<span class="hd-ambient-uitem"><strong>${escapeHtml(b.name)}</strong><span>${b.leftPct}% left</span><i class="hd-ambient-ubar" aria-hidden="true"><b class="is-${b.tone}" style="width:${b.leftPct}%"></b></i></span>`).join('<span class="hd-ambient-sep" aria-hidden="true">·</span>')}</span>`
        : `<span class="hd-ambient-ico" aria-hidden="true">${icons.aiSpark}</span><span class="hd-ambient-msg">${escapeHtml(flash.text)}</span>`;
      return {
        key: `hd-ambient-${flash.kind}`,
        html: `<div class="hd-center is-cmd-launcher is-ambient" data-tauri-drag-region>
          <button type="button" class="hd-ambient-flash is-${flash.kind}${fadeClass}" data-action="bar-ambient-dismiss" title="${escapeHtml(flash.text)}">${bodyHtml}</button>
        </div>`,
      };
    }
    return {
      key: 'hd-idle-command-pills',
      html: `<div class="hd-center is-cmd-launcher" data-tauri-drag-region>
        <div class="hd-cmd-launcher" role="group" aria-label="Quick launchers">
          <button type="button" class="hd-cmd-chip is-search" data-action="bar-mode-search" title="Search conversations, voice takes &amp; AIs (Ctrl+K)" aria-label="Search">
            <span class="hd-cmd-ico" aria-hidden="true">${icons.search}</span>
            <span class="hd-cmd-label">Search</span>
          </button>
          <button type="button" class="hd-cmd-chip is-wingsuit" data-action="ws-voice-start" title="Speak a command to Wingsuit" aria-label="Wingsuit">
            <span class="hd-cmd-ico" aria-hidden="true">${icons.wingsuit}</span>
            <span class="hd-cmd-label">Wingsuit</span>
          </button>
          <button type="button" class="hd-cmd-chip is-dictate${isRecording ? ' is-recording' : ''}" aria-pressed="${isRecording}" data-action="dictation-toggle" title="Dictate text · Hold (>250ms) for Push-to-Talk" aria-label="Dictate">
            <span class="hd-cmd-ico" aria-hidden="true">${isRecording ? icons.stop : icons.micSmall}</span>
            <span class="hd-cmd-label">Dictate</span>
          </button>
        </div>
        ${renderPrivateModePill(state)}${renderPadArmedPill(state)}
      </div>`,
    };
  }

  const placeholder = layout === 'dual-capsule'
    ? 'Search…'
    : layout === 'jev-omni'
      ? 'Ask Wingsuit, or search…'
      : 'Search or ask…';

  return {
    key: `hd-idle-${layout}`,
    html: `<div class="hd-center" data-tauri-drag-region>
      <button type="button" class="hd-idle-trigger" data-action="bar-mode-search" title="Click to search (Ctrl+K) · Drag to move">${escapeHtml(placeholder)}</button>
      ${renderPrivateModePill(state)}${renderPadArmedPill(state)}
    </div>`,
  };
}

/** Single calm center line for every Horizon Drift strip state. */
function renderCenterSlot(view: View, surface: ResolvedBarSurface): { html: string; key: string; extra?: string } {
  const { state } = view;
  const ws = state.wingsuit;
  const bar = state.bar;

  switch (surface.kind) {
    case 'agent': {
      const speech = activeAgentSpeech(view)!;
      return {
        key: 'hd-agent',
        html: `<div class="hd-center is-agent" data-tauri-drag-region>
          <span class="hd-speaker-icon" aria-hidden="true">${icons.speaker}</span>
          <span class="hd-center-text" title="${escapeHtml(speech.text)}">${escapeHtml(speech.text)}</span>
          <button type="button" class="hd-micro-x" data-action="bar-agent-dismiss" title="Dismiss spoken caption" aria-label="Dismiss spoken caption">×</button>
        </div>`,
      };
    }

    case 'inline-error': {
      const msg = view.barInlineError ?? 'Dictation could not start. Try again.';
      return {
        key: 'hd-error',
        html: `<div class="hd-center is-warn" role="alert" data-tauri-drag-region>
          <span class="hd-amber-dot" aria-hidden="true"></span>
          <span class="hd-center-text" title="${escapeHtml(msg)}">${escapeHtml(msg)}</span>
          <button type="button" class="hd-micro-x" data-action="bar-error-dismiss" title="Dismiss error (Esc)" aria-label="Dismiss error">×</button>
        </div>`,
      };
    }

    case 'dictate': {
      if (state.phase === 'listening' || state.phase === 'transcribing') {
        const recording = state.phase === 'listening';
        const spoken = liveWords(state);
        const fallback = state.errorMessage
          ? escapeHtml(errorSentence(state.errorMessage))
          : recording
            ? `Listening… <span class="hd-tabular">${formatElapsed(state.elapsedMs)}</span>`
            : 'Finishing take…';
        const lineHtml = spoken
          ? `<span class="hd-center-text follows-speech">${spoken}</span>`
          : `<span class="hd-center-text is-listening">${fallback}</span>`;
        return {
          key: `hd-dictate-${state.phase}`,
          html: `<div class="hd-center is-dictate" data-tauri-drag-region>
            ${recording ? hdWave(0.65) : hdSpinRing()}
            ${lineHtml}
            ${renderPrivateModePill(state)}
            ${renderPadArmedPill(state)}
          </div>`,
        };
      }
      if (state.phase === 'error') {
        const err = errorSentence(state.errorMessage ?? 'take_failed');
        return {
          key: 'hd-dictate-error',
          html: `<div class="hd-center is-warn" role="alert" data-tauri-drag-region>
            <span class="hd-amber-dot" aria-hidden="true"></span>
            <span class="hd-center-text" title="${escapeHtml(err)}">${escapeHtml(err)}</span>
          </div>`,
        };
      }
      const take = state.lastResult;
      if (bar?.stage === 'done' && take) {
        const wordCount = take.text.trim() ? (take.text.trim().match(/\S+/gu)?.length ?? 0) : 0;
        const doneLabel = state.errorMessage === 'transcript_not_saved'
          ? 'Unsaved · copy now'
          : take.routedToPad
            ? 'Saved to Pad'
            : take.inserted
              ? `Pasted ${wordCount} ${wordCount === 1 ? 'word' : 'words'}`
              : take.kept
                ? 'Live words kept'
                : 'Ready to copy';
        const copied = view.copiedFeedback === take.id || view.copiedFeedback === 'copy-last-take';
        const undoBtn = take.snippetTriggered
          ? '<button type="button" class="hd-pill-btn is-amber" data-action="undo-snippet" title="Revert snippet expansion">Undo</button>'
          : '';
        const runWsBtn = (resolveSmartVoiceRouting(view) !== 'off' || resolveBarLayout(view) === 'jev-omni')
          ? '<button type="button" class="hd-pill-btn is-azure-ghost" data-action="run-last-take-in-wingsuit" title="Run this spoken take in Wingsuit instead">Wingsuit ↗</button>'
          : '';
        const rail = bar.countdown && bar.countdown.totalMs > 0
          ? `<span class="hd-drain-rail" aria-hidden="true"><i style="animation-duration:${bar.countdown.totalMs}ms;animation-delay:-${Math.max(0, bar.countdown.totalMs - bar.countdown.leftMs)}ms"></i></span>`
          : '';
        return {
          key: 'hd-dictate-done',
          html: `<div class="hd-center is-done" data-tauri-drag-region>
            <span class="hd-done-check" aria-hidden="true">${icons.check}</span>
            <span class="hd-center-text is-strong" title="${escapeHtml(take.text)}">${escapeHtml(doneLabel)}</span>
            ${undoBtn}
            ${runWsBtn}
            <button type="button" class="hd-pill-btn${copied ? ' is-copied' : ''}" data-action="copy-last-take" data-take="${escapeHtml(take.id)}">${copied ? 'Copied ✓' : 'Copy'}</button>
          </div>`,
          extra: rail,
        };
      }
      return {
        key: 'hd-dictate-starting',
        html: `<div class="hd-center is-dictate" data-tauri-drag-region>
          ${hdSpinRing()}
          <span class="hd-center-text">Starting mic…</span>
        </div>`,
      };
    }

    case 'wingsuit-voice': {
      const listening = ws?.voicePhase === 'listening';
      const heard = ws?.voiceTranscript?.trim();
      const text = heard ? `“${heard}”` : listening ? 'Listening…' : 'Transcribing…';
      return {
        key: 'hd-ws-voice',
        html: `<div class="hd-center is-dictate" data-tauri-drag-region>
          ${listening ? hdWave(ws?.voiceLevel ?? 0.65) : hdSpinRing()}
          <span class="hd-center-text" title="${escapeHtml(text)}">${escapeHtml(text)}</span>
        </div>`,
      };
    }

    case 'working': {
      // User-collapsed with a pending safety gate: allow instant inline Allow / × right in the strip.
      if (!surface.expanded && ws?.pendingConfirm) {
        const promptText = `Allow ${ws.pendingConfirm}?`;
        return {
          key: 'hd-working-confirm-collapsed',
          html: `<div class="hd-center is-warn" data-tauri-drag-region>
            <span class="hd-amber-dot" aria-hidden="true"></span>
            <span class="hd-center-text is-strong" title="${escapeHtml(promptText)}">${escapeHtml(promptText)}</span>
            <button type="button" class="hd-pill-btn is-gold" data-action="wingsuit-confirm">Allow</button>
            <button type="button" class="hd-micro-x" data-action="wingsuit-reject" title="Cancel action" aria-label="Cancel action">×</button>
          </div>`,
        };
      }
      // Active Duplex Live Mode: show unmistakable LIVE pulse + waveform + live status + 1-click End Live.
      if (ws && ws.livePhase && ws.livePhase !== 'off') {
        const liveStep = currentWorkingStep(view);
        const providerChip = ws.liveProviderLabel
          ? ws.liveProviderLabel.replace(/^Live · /u, '')
          : 'Live';
        const showWave = ws.livePhase === 'listening' || ws.livePhase === 'speaking';
        const endLiveBtn = !surface.expanded
          ? '<button type="button" class="hd-stop-pill is-live-end" data-action="wingsuit-stop" title="End Live Mode (Esc ×2)"><span class="hd-stop-sq" aria-hidden="true"></span><span>End Live</span></button>'
          : '';
        return {
          key: `hd-live-${ws.livePhase}`,
          html: `<div class="hd-center is-live" data-tauri-drag-region>
            ${showWave ? hdWave(ws.livePhase === 'speaking' ? 0.85 : 0.6) : hdSpinRing()}
            <span class="hd-live-tag" title="${escapeHtml(ws.liveProviderLabel ?? 'Live Mode')}"><i class="hd-live-dot" aria-hidden="true"></i>${escapeHtml(providerChip)}</span>
            <span class="hd-center-text is-strong" title="${escapeHtml(liveStep)}">${escapeHtml(liveStep)}</span>
            ${endLiveBtn}
          </div>`,
        };
      }
      // CRITICAL USER REQUIREMENT: Always show the live current STEP in the top bar (NEVER the task title).
      const liveStep = currentWorkingStep(view);
      const stopPill = !surface.expanded
        ? '<button type="button" class="hd-stop-pill" data-action="wingsuit-stop" title="Stop Wingsuit (Esc)"><span class="hd-stop-sq" aria-hidden="true"></span><span>Stop</span></button>'
        : '';
      return {
        key: 'hd-working-step',
        html: `<div class="hd-center is-working" data-tauri-drag-region>
          ${hdSpinRing()}
          <span class="hd-center-text is-strong" title="${escapeHtml(liveStep)}">${escapeHtml(liveStep)}</span>
          ${stopPill}
        </div>`,
      };
    }

    case 'disclosure': {
      const pending = view.pendingWingsuitUtterance?.trim() || view.pendingWatchtowerReply?.reply?.trim();
      const label = view.state.wingsuit?.providerSpec === 'automater:fast'
        ? 'Share text and visible labels with Automater using credits?'
        : pending ? `Allow Wingsuit for “${pending}”?` : 'Wingsuit sees screen when active';
      return {
        key: 'hd-disclosure',
        html: `<div class="hd-center" data-tauri-drag-region>
          <span class="hd-center-text" title="${escapeHtml(label)}">${escapeHtml(label)}</span>
          <button type="button" class="hd-pill-btn is-azure" data-action="ws-accept-disclosure">Allow</button>
          <button type="button" class="hd-pill-btn" data-action="wingsuit-try-demo">Demo</button>
        </div>`,
      };
    }

    case 'wingsuit-input': {
      return {
        key: 'hd-ws-input',
        html: `<div class="hd-search-inline is-wingsuit-inline" data-render-key="hd-ws-inline">
          <input id="bar-ws-input" class="hd-search-input" type="text" placeholder="Ask Wingsuit to do something…" aria-label="Ask Wingsuit to do something" value="${escapeHtml(view.wingsuitDraft ?? '')}" autocomplete="off" />
        </div>`,
      };
    }

    case 'search': {
      const voiceListening = Boolean(view.searchVoiceActive);
      const placeholder = voiceListening ? 'Listening for search…' : 'Search or ask Wingsuit…';
      return {
        key: 'hd-search',
        html: `<div class="hd-search-inline${voiceListening ? ' is-voice-active' : ''}" data-render-key="hd-search-inline">
          ${voiceListening ? hdWave(ws?.voiceLevel ?? 0.65) : ''}
          <input id="bar-search-input" class="hd-search-input" type="search" placeholder="${placeholder}" aria-label="Search conversations, voice takes, AIs, or ask Wingsuit" value="${escapeHtml(view.searchQuery ?? '')}" autocomplete="off" />
        </div>`,
      };
    }

    case 'setup': {
      if (surface.banner === 'models') {
        const downloading = state.models.files.some((f) => f.state === 'downloading');
        const pct = percent(state.models.doneBytes, state.models.totalBytes);
        const totalMb = megabytes(state.models.totalBytes);
        if (downloading) {
          return {
            key: 'hd-setup-dl',
            html: `<div class="hd-center" data-tauri-drag-region>
              ${hdSpinRing()}
              <span class="hd-center-text">Downloading models · ${pct}%${totalMb ? ` (${totalMb} MB)` : ''}</span>
              <button type="button" class="hd-pill-btn" data-action="models-pause">Pause</button>
            </div>`,
          };
        }
        const label = state.models.paused ? `Models paused · ${pct}%` : 'Download local speech models';
        return {
          key: 'hd-setup-models',
          html: `<div class="hd-center" data-tauri-drag-region>
            <span class="hd-center-text">${escapeHtml(label)}</span>
            <button type="button" class="hd-pill-btn is-azure" data-action="download-start">${state.models.paused ? 'Resume' : 'Download'}</button>
          </div>`,
        };
      }
      if (surface.banner === 'hotkey') {
        return {
          key: 'hd-setup-hotkey',
          html: `<div class="hd-center is-warn" data-tauri-drag-region>
            <span class="hd-amber-dot" aria-hidden="true"></span>
            <span class="hd-center-text" title="${escapeHtml(`${state.settings.hotkey} is claimed by another app`)}">Hotkey refused · ${escapeHtml(state.settings.hotkey)}</span>
            <button type="button" class="hd-pill-btn is-amber" data-action="bar-rebind-hotkey">Rebind</button>
          </div>`,
        };
      }
      const holder = state.owner.ownerLabel ?? 'another app';
      return {
        key: 'hd-setup-owner',
        html: `<div class="hd-center is-warn" data-tauri-drag-region>
          <span class="hd-amber-dot" aria-hidden="true"></span>
          <span class="hd-center-text">Dictation held by ${escapeHtml(holder)}</span>
          <button type="button" class="hd-pill-btn is-amber" data-action="owner-takeover">Take over</button>
        </div>`,
      };
    }

    case 'popover': {
      if (surface.popover === 'catch-pad') {
        return { key: 'hd-pop-pad', html: renderCatchPadHeader(view) };
      }
      return {
        key: `hd-pop-${surface.popover}`,
        html: `<button type="button" class="hd-idle-trigger" data-action="bar-mode-search" title="Search conversations (Ctrl+K)">Ask or search…</button>`,
      };
    }

    case 'alert': {
      const dot = bossAlertDot(ws);
      const title = dot ? dot.title : 'AI session waiting';
      const prompt = dot?.prompt?.trim() ?? '';
      const detail = prompt ? `${title} · ${prompt}` : title;
      const isApprove = /\b(allow|approve|confirm|run|test|deploy|send)\b|\?/iu.test(prompt);
      const actionBtn = dot
        ? askOf(ws, dot.sessionId)
          ? `<button type="button" class="hd-pill-btn is-gold" data-action="v13-open-alert-card" data-session="${escapeHtml(dot.sessionId)}">Answer</button>`
          : (isApprove
          ? `<button type="button" class="hd-pill-btn is-gold" data-action="watchtower-quick-reply" data-session="${escapeHtml(dot.sessionId)}" data-value="Approve">Approve</button>`
          : `<button type="button" class="hd-pill-btn is-gold" data-action="bar-alert-check" data-value="${escapeHtml(dot.sessionId)}">Check</button>`)
        : '';
      return {
        key: 'hd-alert',
        html: `<div class="hd-center is-warn" data-tauri-drag-region>
          <span class="hd-amber-dot" aria-hidden="true"></span>
          <button type="button" class="hd-center-hit is-strong" data-action="hd-toggle-expand" title="${escapeHtml(`${detail} — click for details`)}">${escapeHtml(detail)}</button>
          ${actionBtn}
        </div>`,
      };
    }

    case 'expanded-idle': {
      const dot = bossAlertDot(ws);
      if (dot && (ws?.attentionAgents ?? 0) > 0) {
        const detail = dot.prompt ? `${dot.title} · ${dot.prompt}` : dot.title;
        return {
          key: 'hd-idle-attn',
          html: `<div class="hd-center is-warn" data-tauri-drag-region>
            <span class="hd-amber-dot" aria-hidden="true"></span>
            <button type="button" class="hd-center-hit" data-action="bar-mode-search" title="${escapeHtml(detail)}"><strong>${escapeHtml(dot.title)}</strong>${dot.prompt ? ` · ${escapeHtml(dot.prompt)}` : ''}</button>
          </div>`,
        };
      }
      return renderRestingCenter(view);
    }

    case 'ticker':
    default: {
      return renderRestingCenter(view);
    }
  }
}

/** Detached Working (`Now`) Card — 20px radius, 12px open desktop air gap from strip. */
function renderWorkingCard(view: View): string {
  const ws = view.state.wingsuit;
  const isLive = Boolean(ws && ws.livePhase && ws.livePhase !== 'off');
  const title = isLive ? (ws?.liveProviderLabel || 'Live Mode') : currentWorkingTitle(view);
  const modeLabel = isLive ? 'LIVE' : horizonModeLabel(ws?.mode);
  const elapsedMs = typeof ws?.elapsedMs === 'number' && Number.isFinite(ws.elapsedMs)
    ? ws.elapsedMs
    : view.hdRunStartedAt
      ? Math.max(0, view.now - view.hdRunStartedAt)
      : 4_000;
  const steps = resolveHorizonSteps(view);

  const stepsHtml = steps.map((step) => {
    const iconHtml = step.status === 'done'
      ? `<span class="hd-step-node is-done" aria-hidden="true">${icons.check}</span>`
      : step.status === 'working'
        ? '<span class="hd-step-node is-working" aria-hidden="true"></span>'
        : step.status === 'gated'
          ? '<span class="hd-step-node is-gated" aria-hidden="true"></span>'
          : '<span class="hd-step-node is-pending" aria-hidden="true"></span>';

    const metaHtml = step.status === 'done' && typeof step.durationMs === 'number'
      ? `<span class="hd-step-meta is-time">${(step.durationMs / 1000).toFixed(1)} s</span>`
      : step.status === 'working'
        ? '<span class="hd-step-meta is-working">working</span>'
        : step.status === 'gated'
          ? '<span class="hd-step-meta is-gated">gated</span>'
          : '';

    return `<li class="hd-step is-${step.status}">
      ${iconHtml}
      <span class="hd-step-label">${escapeHtml(step.label)}</span>
      ${metaHtml}
    </li>`;
  }).join('');

  const safetyGateHtml = ws?.pendingConfirm
    ? `<div class="hd-safety-gate" role="alert">
        <div class="hd-safety-copy">
          <strong class="hd-safety-title">Confirm before continuing?</strong>
          <span class="hd-safety-desc">${escapeHtml(ws.pendingConfirm)}</span>
        </div>
        <div class="hd-safety-actions">
          <button type="button" class="hd-pill-btn is-ghost" data-action="wingsuit-reject">Cancel</button>
          <button type="button" class="hd-pill-btn is-gold-solid" data-action="wingsuit-confirm">Allow</button>
        </div>
      </div>${renderAccessibilityOffer(ws)}`
    : '';

  return `<section class="hd-card is-working" aria-label="Working task" data-render-key="hd-now-card">
    <div class="hd-now-head">
      <div class="hd-now-title-wrap">
        <strong class="hd-now-title" title="${escapeHtml(title)}">${escapeHtml(title)}</strong>
        <span class="hd-mode-badge">${escapeHtml(modeLabel)}</span>
      </div>
      <div class="hd-now-right">
        <span class="hd-now-timer">${formatElapsed(elapsedMs)}</span>
        <button type="button" class="hd-stop-pill" data-action="wingsuit-stop" title="${isLive ? 'End Live Mode (Esc ×2)' : 'Stop task (Esc)'}"><span class="hd-stop-sq" aria-hidden="true"></span><span>${isLive ? 'End Live' : 'Stop'}</span></button>
      </div>
    </div>
    <ol class="hd-steps">${stepsHtml}</ol>
    ${safetyGateHtml}
  </section>`;
}

function usageLeftTone(leftPct: number): 'azure' | 'amber' | 'rose' {
  if (leftPct <= 15) return 'rose';
  if (leftPct <= 30) return 'amber';
  return 'azure';
}

function providerFullName(id: UsageProviderId, fallback?: string): string {
  return USAGE_PROVIDERS.find((row) => row.id === id)?.label ?? (fallback || id);
}

/** Full-label usage items (`Claude 58% left [▬▬▬░] · Codex 22% left [▬░░░]`) — NEVER CL/CX abbreviations. */
function renderDeckUsageRow(view: View): string {
  const { state } = view;
  const picks = state.settings.usageProviders;
  const effectiveIds: UsageProviderId[] = picks.length > 0
    ? picks
    : state.usage.readings.filter((r) => r.state === 'ok').slice(0, 2).map((r) => r.provider);

  const items = effectiveIds.map((id) => {
    const reading = state.usage.readings.find((r) => r.provider === id);
    const name = providerFullName(id, reading?.label);
    const win = reading && (reading.state === 'ok' || reading.state === 'error')
      ? fullerWindow(reading.windows)
      : undefined;
    if (win) {
      const leftPct = Math.max(0, Math.min(100, 100 - Math.round(win.usedPercent)));
      const tone = usageLeftTone(leftPct);
      return `<button type="button" class="hd-usage-item" data-action="bar-popover-usage" title="${escapeHtml(`${name} · ${leftPct}% remaining (${win.label})`)}">
        <span class="hd-usage-name">${escapeHtml(name)}</span>
        <span class="hd-usage-pct">${leftPct}% left</span>
        <span class="hd-usage-bar" aria-hidden="true"><i class="is-${tone}" style="width:${leftPct}%"></i></span>
      </button>`;
    }
    return `<button type="button" class="hd-usage-item" data-action="bar-popover-usage" title="${escapeHtml(`${name} plan usage`)}">
      <span class="hd-usage-name">${escapeHtml(name)}</span>
      <span class="hd-usage-pct">—</span>
    </button>`;
  });

  const usageHtml = items.length > 0
    ? items.join('<span class="hd-usage-sep" aria-hidden="true">·</span>')
    : '<button type="button" class="hd-usage-empty" data-action="bar-popover-controls" data-tab="mini">Local · Ready</button>';

  const liteLink = state.official && !state.settings.hideLitePreview
    ? '<button type="button" class="hd-lite-link" data-action="bar-lite-portal" title="Open Automater Lite">Lite ↗</button>'
    : '';

  return `<div class="hd-deck-usage">
    <div class="hd-deck-usage-items">${usageHtml}</div>
    ${liteLink}
  </div>`;
}

/** Expanded Idle Split Floating Deck:
 *  Card 1 (20px radius): Wingsuit prompt pill + 3-way Mode control (`Guide | Background | Drive`)
 *  8px transparent air gap
 *  Card 2 (16px radius): Adaptive Fleet attention rows + Full-label Usage & Official-only Lite link.
 */
function renderExpandedIdleDeck(view: View): string {
  const { state } = view;
  const ws = state.wingsuit;
  const activeMode = normalizeHorizonMode(ws?.mode);
  const modeOptions: readonly { id: HorizonMode; label: string }[] = [
    { id: 'guide', label: 'Guide' },
    { id: 'background', label: 'Background' },
    { id: 'drive', label: 'Drive' },
  ];
  const modeButtons = modeOptions.map(({ id, label }) => {
    const active = activeMode === id;
    return `<button type="button" class="hd-mode-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="wingsuit-mode" data-value="${id}">${label}</button>`;
  }).join('');

  const reply = activeWingsuitReply(view);
  const replyCopied = reply ? view.copiedFeedback === `ws-reply:${reply.id}` : false;
  const replyHtml = reply
    ? `<div class="hd-inline-reply${reply.tone === 'warn' ? ' is-warn' : ''}" role="status">
        <span class="hd-inline-reply-text" title="${escapeHtml(reply.text)}">${escapeHtml(reply.text)}</span>
        <div class="hd-inline-reply-actions">
          ${reply.copyable ? `<button type="button" class="hd-pill-btn${replyCopied ? ' is-copied' : ''}" data-action="bar-wingsuit-reply-copy" data-value="${escapeHtml(reply.id)}">${replyCopied ? 'Copied ✓' : 'Copy'}</button>` : ''}
          <button type="button" class="hd-micro-x" data-action="bar-wingsuit-reply-dismiss" data-value="${escapeHtml(reply.id)}" aria-label="Dismiss reply">×</button>
        </div>
      </div>`
    : '';

  const attnDots = attentionBossDots(ws).slice(0, 2);
  const attnRows = attnDots.map((dot) => {
    const prompt = dot.prompt?.trim() || `${dot.provider} waiting`;
    const isApprove = /\b(allow|approve|confirm|run|test|deploy|send)\b|\?/iu.test(prompt);
    const btnHtml = askOf(ws, dot.sessionId)
      ? `<button type="button" class="hd-pill-btn is-amber" data-action="v13-open-alert-card" data-session="${escapeHtml(dot.sessionId)}">Answer</button>`
      : isApprove
      ? `<button type="button" class="hd-pill-btn is-amber" data-action="watchtower-quick-reply" data-session="${escapeHtml(dot.sessionId)}" data-value="Approve">Approve</button>`
      : `<button type="button" class="hd-pill-btn is-amber" data-action="bar-alert-check" data-value="${escapeHtml(dot.sessionId)}">Check</button>`;
    return `<div class="hd-fleet-row">
      <span class="hd-amber-dot" aria-hidden="true"></span>
      <span class="hd-fleet-name">${escapeHtml(dot.title)}</span>
      <span class="hd-fleet-prompt" title="${escapeHtml(prompt)}">${escapeHtml(prompt)}</span>
      ${btnHtml}
    </div>`;
  }).join('');

  const deckCompact = attnDots.length === 0;
  const searchHint = shortcutRegistered(state, 'search') ? 'Ctrl+K to search' : 'Search';
  const soundOn = state.settings.audioAlerts !== false;
  const speakerTitle = soundOn
    ? 'Audio alert chimes on — click to mute'
    : 'Audio alert chimes muted — click to unmute';
  const activeRouting = resolveSmartVoiceRouting(view);
  const routingStrip = resolveBarLayout(view) === 'jev-omni'
    ? `<div class="hd-routing-row">
        <span class="hd-routing-label">Voice routing</span>
        <div class="hd-routing-seg" role="group" aria-label="Smart voice routing">
          <button type="button" class="hd-routing-btn${activeRouting === 'off' ? ' is-active' : ''}" aria-pressed="${activeRouting === 'off'}" data-action="set-smart-voice-routing" data-value="off">Off</button>
          <button type="button" class="hd-routing-btn${activeRouting === 'wake-word' ? ' is-active' : ''}" aria-pressed="${activeRouting === 'wake-word'}" data-action="set-smart-voice-routing" data-value="wake-word">Wake-word</button>
          <button type="button" class="hd-routing-btn${activeRouting === 'auto-jev' ? ' is-active' : ''}" aria-pressed="${activeRouting === 'auto-jev'}" data-action="set-smart-voice-routing" data-value="auto-jev">Auto Jev</button>
        </div>
      </div>`
    : '';

  const isHostedFast = Boolean(ws?.hosted && ws.providerSpec === 'automater:fast');
  const hostedDirectReady = Boolean(
    isHostedFast
    && ws?.hosted?.connected
    && ws.hosted.audioAllowed
    && (ws.hosted.credits ?? 0) >= 20,
  );
  const liveHeaderBtn = (() => {
    if (!ws) return '';
    if (ws.localOnly) {
      return '<button type="button" class="hd-live-btn is-muted" data-action="wingsuit-toggle-live" title="Switch Brain from Local-only in Settings to enable Live"><span class="hd-live-dot" aria-hidden="true"></span><span>Live</span></button>';
    }
    if (isHostedFast && !ws.hosted?.connected) {
      return '<button type="button" class="hd-live-btn is-hosted" data-action="bar-popover-controls" data-tab="wingsuit" title="Sign in with email code for included Automater Fast credits"><span>Free credits</span></button>';
    }
    const action = hostedDirectReady ? 'mini-hosted-direct' : 'wingsuit-toggle-live';
    const liveTip = hostedDirectReady
      ? `Start Direct Live Voice (Automater Fast · ${Math.floor(ws.hosted?.credits ?? 0)} credits)`
      : `Start Live Mode · ${ws.liveEffectiveLabel || (ws.hasLiveKey ? 'Realtime voice + screen' : 'Hands-Free')}`;
    const pillLabel = ws.hasLiveKey || hostedDirectReady ? 'Go Live' : 'Live';
    return `<button type="button" class="hd-live-btn${ws.hasLiveKey || hostedDirectReady ? ' is-ready' : ''}" data-action="${action}" title="${escapeHtml(liveTip)}"><span class="hd-live-dot" aria-hidden="true"></span><span>${pillLabel}</span></button>`;
  })();

  const liveErrorHtml = ws?.liveError
    ? `<div class="hd-inline-reply is-warn" role="status"><span class="hd-inline-reply-text" title="${escapeHtml(errorSentence(ws.liveError))}">${escapeHtml(errorSentence(ws.liveError))}</span></div>`
    : '';

  return `<div class="hd-cards-stack" data-render-key="hd-idle-stack">
    <section class="hd-card is-wingsuit-deck" aria-label="Wingsuit command deck" data-render-key="hd-ws-card">
      <div class="hd-card-head">
        <span class="hd-card-title-wrap">${mark(state.official)}<strong class="hd-card-title">Wingsuit</strong>${liveHeaderBtn}</span>
        <div class="hd-card-head-right">
          <button type="button" class="hd-subtle-link" data-action="bar-mode-search">${escapeHtml(searchHint)}</button>
          <button type="button" class="hd-gear-btn is-speaker${soundOn ? '' : ' is-muted'}" aria-pressed="${!soundOn}" data-action="toggle-audio-alerts" title="${escapeHtml(speakerTitle)}" aria-label="${soundOn ? 'Mute audio alerts' : 'Unmute audio alerts'}">${soundOn ? icons.speakerOn : icons.speakerOff}</button>
          <button type="button" class="hd-gear-btn${view.settingsWindowOpen ? ' is-active' : ''}" data-action="bar-popover-controls" title="Open Mini Settings" aria-label="Open Mini Settings">${icons.gear}</button>
        </div>
      </div>
      <div class="hd-mode-seg" role="group" aria-label="Wingsuit execution mode">${modeButtons}</div>
      <p class="hd-mode-helper">${escapeHtml(horizonModeHelper(activeMode, state))}</p>
      ${routingStrip}
      ${liveErrorHtml}
      ${replyHtml}
    </section>
    <section class="hd-deck${deckCompact ? ' is-compact' : ''}" aria-label="AI Fleet and Usage" data-render-key="hd-fleet-deck">
      ${attnRows ? `<div class="hd-fleet-rows">${attnRows}</div>` : ''}
      ${renderDeckUsageRow(view)}
    </section>
  </div>`;
}

/** Conversation Quick Peek Card (`→` or peek click). */
function renderSearchPeekCard(view: View, peek: SearchChatPreview): string {
  const query = (view.searchQuery ?? '').trim();
  const copied = view.copiedFeedback === `chat-preview:${peek.sessionId}`;
  const copiedThread = view.copiedFeedback === `chat-thread:${peek.sessionId}`;

  const messages: SearchPeekMessage[] = peek.messages && peek.messages.length > 0
    ? peek.messages
    : [
      {
        role: 'assistant',
        label: peek.providerLabel || 'Chat',
        text: peek.snippet,
        meta: 'Matched snippet',
        matched: true,
      },
    ];

  const bubblesHtml = messages.map((msg) => `<div class="hd-peek-msg is-${msg.role}${msg.matched ? ' is-matched' : ''}">
      <div class="hd-peek-msg-head">
        <span class="hd-peek-role">${escapeHtml(msg.label)}</span>
        ${msg.meta ? `<span class="hd-peek-meta">${escapeHtml(msg.meta)}</span>` : ''}
      </div>
      <p class="hd-peek-text">${highlightMatches(msg.text, query)}</p>
    </div>`).join('');

  const primaryAction = view.state.official
    ? `<button type="button" class="hd-pill-btn is-azure-solid" data-action="bar-search-open-lite" data-session="${escapeHtml(peek.sessionId)}">Open in Lite ↗</button>`
    : `<button type="button" class="hd-pill-btn is-azure-solid${copiedThread ? ' is-copied' : ''}" data-action="bar-search-copy-thread" data-session="${escapeHtml(peek.sessionId)}">${copiedThread ? 'Copied thread ✓' : 'Copy full thread'}</button>`;

  return `<section class="hd-search-card is-peek" role="region" aria-label="Conversation Quick Peek" data-render-key="hd-search-peek">
    <div class="hd-peek-head">
      <button type="button" class="hd-peek-back" data-action="bar-search-preview-back">‹ Back</button>
      <strong class="hd-peek-title" title="${escapeHtml(peek.title)}">${escapeHtml(peek.title)}</strong>
      ${peek.age ? `<span class="hd-peek-age">${escapeHtml(peek.age)}</span>` : ''}
    </div>
    <div class="hd-peek-body">${bubblesHtml}</div>
    <div class="hd-peek-foot">
      <button type="button" class="hd-pill-btn${copied ? ' is-copied' : ''}" data-action="bar-search-preview-copy">${icons.copy}<span>${copied ? 'Copied ✓' : 'Copy reply'}</span></button>
      ${primaryAction}
    </div>
  </section>`;
}

/** Conversation Search Card + Detached `Ask Wingsuit about "<query>" [Shift ↵]` Pill. */
function renderSearchCards(view: View): string {
  const peek = view.searchPeek ?? view.searchChatPreview;
  if (peek) {
    return renderSearchPeekCard(view, peek);
  }
  const query = (view.searchQuery ?? '').trim();
  if (!query) return '';

  const activeFilter: HorizonSearchFilter = view.searchFilter ?? 'all';
  const filters: readonly { id: HorizonSearchFilter; label: string }[] = [
    { id: 'all', label: 'All' },
    { id: 'chats', label: 'Chats' },
    { id: 'voice', label: 'Voice' },
    { id: 'ais', label: 'AIs' },
  ];
  const filterPills = filters.map(({ id, label }) => {
    const active = activeFilter === id;
    return `<button type="button" class="hd-filter-pill${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="bar-search-filter" data-value="${id}">${label}</button>`;
  }).join('');

  const filtered = filterSearchHits(view.searchResults ?? [], activeFilter);
  const visible = filtered.slice(0, 4);
  const countLabel = activeFilter === 'chats'
    ? `${filtered.length} ${filtered.length === 1 ? 'chat' : 'chats'}`
    : `${filtered.length} ${filtered.length === 1 ? 'match' : 'matches'}`;

  const selected = Math.max(0, Math.min(view.searchSelected ?? 0, Math.max(0, visible.length - 1)));
  const rowsHtml = visible.length > 0
    ? visible.map((hit, idx) => {
      const active = idx === selected;
      const iconKind = hit.kind === 'chat' ? 'chat' : hit.kind === 'ai' ? 'ai' : 'voice';
      const iconSvg = iconKind === 'chat' ? icons.chat : iconKind === 'ai' ? icons.aiSpark : icons.micSmall;
      const age = hit.age ? `<span class="hd-search-age">${escapeHtml(hit.age)}</span>` : '';
      return `<button type="button" role="option" class="hd-search-row${active ? ' is-active' : ''}" aria-selected="${active}" data-action="bar-search-select" data-index="${idx}">
        <span class="hd-search-ico is-${iconKind}" aria-hidden="true">${iconSvg}</span>
        <span class="hd-search-copy">
          <span class="hd-search-title-row">
            <span class="hd-search-title">${highlightMatches(hit.title, query)}</span>
            ${age}
          </span>
          <span class="hd-search-sub">${highlightMatches(hit.subtitle, query)}</span>
        </span>
        ${active ? '<span class="hd-search-enter" aria-hidden="true">↵</span>' : ''}
      </button>`;
    }).join('')
    : `<div class="hd-search-empty">No ${activeFilter === 'all' ? 'matching conversations' : activeFilter} for “${escapeHtml(query)}”</div>`;

  const jevOmniTopCta = resolveBarLayout(view) === 'jev-omni'
    ? `<button type="button" class="hd-search-ws-top" data-action="bar-search-wingsuit" title="Run directly in Wingsuit (Shift+Enter)">
        <span class="hd-ask-left"><span class="hd-ask-ico" aria-hidden="true">${icons.wingsuit}</span><span class="hd-ask-text">Ask Wingsuit: <strong>“${escapeHtml(query)}”</strong></span></span>
        <span class="hd-keycap" aria-hidden="true">Shift ↵</span>
      </button>`
    : '';
  const bottomAskDeck = resolveBarLayout(view) === 'jev-omni'
    ? ''
    : `<button type="button" class="hd-ask-deck" data-action="bar-search-wingsuit" title="Send query directly to Wingsuit (Shift+Enter)">
      <span class="hd-ask-left"><span class="hd-ask-ico" aria-hidden="true">${icons.wingsuit}</span><span class="hd-ask-text">Ask Wingsuit about <strong>“${escapeHtml(query)}”</strong></span></span>
      <span class="hd-keycap" aria-hidden="true">Shift ↵</span>
    </button>`;

  return `<div class="hd-cards-stack" data-render-key="hd-search-stack">
    <section class="hd-search-card" aria-label="Conversation search results" data-render-key="hd-search-card">
      <div class="hd-search-head">
        <div class="hd-search-filters" role="group" aria-label="Search filter">${filterPills}</div>
        <span class="hd-search-count">${escapeHtml(countLabel)}</span>
      </div>
      ${jevOmniTopCta}
      <div class="hd-search-list" role="listbox" aria-label="Search matches">${rowsHtml}</div>
      <div class="hd-search-foot">
        <span>↑↓ move · ↵ open · → peek</span>
        <span>Tab filter</span>
      </div>
    </section>
    ${bottomAskDeck}
  </div>`;
}

function stripHeader(view: View): string {
  const bar = view.state.bar;
  // Expanded legacy preview drawer header or explicit strip menu navigation.
  if (!bar || view.stripMenu) {
    return `<header class="strip" data-tauri-drag-region>
      ${grip(view.state.official)}
      <div id="strip-content" class="strip-slot" data-render-key="strip-menu" data-tauri-drag-region>
        ${navigation(view, !bar)}
      </div>
      <button type="button" id="strip-menu" class="strip-toggle" aria-expanded="true" aria-controls="${bar ? 'strip-content' : 'mini-drawer'}"${bar ? '' : ' aria-label="Back to strip"'} data-action="${bar ? 'strip-menu' : 'strip-home'}">Back</button>
    </header>`;
  }

  const surface = resolveBarSurface(view);

  // Non-host browser fallback when barPopover === 'controls' is rendered directly in the bar.
  if (surface.kind === 'popover' && surface.popover === 'controls') {
    return `<header class="strip hd-strip is-controls" data-bar-mode="controls" data-tauri-drag-region>
      ${hdMark(view.state.official, 'logo', false)}
      <div id="strip-content" class="strip-slot" data-render-key="strip-controls" data-tauri-drag-region>
        ${renderControlsHeader(view)}
      </div>
    </header>`;
  }

  const minimal = isMinimalMode(view);
  const layout = resolveBarLayout(view);

  if (isV13ShellLayout(layout)) {
    const leftHtml = renderV13LeftSlot(view, surface);
    const center = renderV13CenterSlot(view, surface);
    const controlsHtml = renderV13RightControls(view, surface);
    const v13Tone = resolveV13StripTone(view, surface);
    const modeAttr = isV13SurfaceExpanded(view, surface) ? 'expanded' : surface.kind;
    return `<header class="strip hd-strip is-v13 ${v13Tone}${minimal ? ' is-minimal' : ''}" data-bar-mode="${modeAttr}" data-bar-layout="${layout}" data-tauri-drag-region>
      <div class="hd-resize-handle is-left" data-resize-edge="left" data-render-key="hd-resize-left" title="Drag to resize width · Double-click to reset" aria-hidden="true"></div>
      ${leftHtml}
      <div id="strip-content" class="strip-slot hd-slot" data-render-key="${center.key}" data-tauri-drag-region>
        ${center.html}
      </div>
      ${controlsHtml}
      ${center.extra ?? ''}
      <div class="hd-resize-handle is-right" data-resize-edge="right" data-render-key="hd-resize-right" title="Drag to resize width · Double-click to reset" aria-hidden="true"></div>
    </header>`;
  }

  const leftMode = resolveLeftSlotMode(surface);
  const isResting = surface.kind === 'ticker' || surface.kind === 'expanded-idle' || surface.kind === 'popover';
  const logoBossInteractive = layout === 'logo-boss' && isResting;
  const center = renderCenterSlot(view, surface);
  const controlsHtml = renderRightControls(view, surface);

  const isDictateDone = view.state.bar?.stage === 'done' && Boolean(view.state.lastResult);
  const isDictateListening = surface.kind === 'dictate' && !isDictateDone && view.state.phase !== 'error';
  const isWorkingConfirm = surface.kind === 'working' && !surface.expanded && Boolean(view.state.wingsuit?.pendingConfirm);

  const toneClass = surface.kind === 'search'
    ? 'is-search'
    : surface.kind === 'wingsuit-input'
      ? 'is-wingsuit-prompt'
      : surface.kind === 'wingsuit-voice'
        ? 'is-wingsuit-voice'
        : surface.kind === 'dictate'
          ? (isDictateListening ? 'is-dictate is-listening' : 'is-dictate')
          : surface.kind === 'working'
            ? (isWorkingConfirm ? 'is-working is-confirm' : 'is-working')
            : surface.kind === 'alert' || surface.kind === 'inline-error' || (surface.kind === 'setup' && surface.banner !== 'models')
              ? 'is-alert'
              : surface.kind === 'agent'
                ? 'is-agent'
                : 'is-idle';

  const modeAttr = surface.kind === 'expanded-idle' ? 'expanded' : surface.kind;

  return `<header class="strip hd-strip ${toneClass}${minimal ? ' is-minimal' : ''}" data-bar-mode="${modeAttr}" data-bar-layout="${layout}" data-tauri-drag-region>
    <div class="hd-resize-handle is-left" data-resize-edge="left" data-render-key="hd-resize-left" title="Drag to resize width · Double-click to reset" aria-hidden="true"></div>
    ${hdMark(view.state.official, leftMode, logoBossInteractive)}
    <div id="strip-content" class="strip-slot hd-slot" data-render-key="${center.key}" data-tauri-drag-region>
      ${center.html}
    </div>
    ${controlsHtml}
    ${center.extra ?? ''}
    <div class="hd-resize-handle is-right" data-resize-edge="right" data-render-key="hd-resize-right" title="Drag to resize width · Double-click to reset" aria-hidden="true"></div>
  </header>`;
}

function renderBarTray(view: View): string {
  const surface = resolveBarSurface(view);
  if (surface.kind === 'menu') return '';
  if (surface.kind === 'popover') {
    switch (surface.popover) {
      case 'controls': return renderControlsSheet(view);
      case 'catch-pad': return renderCatchPadPopover(view);
      case 'lite-showcase': return renderLiteShowcase(view);
      case 'clipboard': return renderClipboardPopover(view);
      case 'flight-rack': return renderFlightRackPopover(view);
      case 'watchtower': return renderWatchtowerPopover(view);
      case 'usage': return renderUsagePopover(view);
      case 'receipts': return renderReceiptsPopover(view);
    }
  }
  if (isV13ShellLayout(resolveBarLayout(view))) {
    if (view.v13SettingsOpen) {
      return renderV13Drawer(view);
    }
    if (view.v13ContextCard) {
      return renderV13ContextCard(view);
    }
    if (view.hdExpanded || surface.kind === 'expanded-idle' || (surface.kind === 'working' && surface.expanded)) {
      return renderV13Drawer(view);
    }
    if (surface.kind === 'search' && surface.hasTray) {
      return renderV13Drawer({ ...view, v13DrawerTab: 'search' });
    }
    return '';
  }
  if (surface.kind === 'working' && surface.expanded) {
    return renderWorkingCard(view);
  }
  if (surface.kind === 'expanded-idle') {
    return renderExpandedIdleDeck(view);
  }
  if (surface.kind === 'search' && surface.hasTray) {
    return renderSearchCards(view);
  }
  return '';
}

/** Cut at measured row boundaries when possible. A single very long passage
 * repeats one line at the break so every line is readable on one of the pages. */
export function drawerPages(contentHeight: number, capacity: number, boundaries: number[]): { top: number; height: number }[] {
  const pages: { top: number; height: number }[] = [];
  const room = Math.max(1, Math.floor(capacity));
  let top = 0;
  let index = 0;
  while (contentHeight - top > room) {
    const bottom = top + room;
    let cut = top;
    while (index < boundaries.length && boundaries[index] <= bottom) cut = boundaries[index++];
    const atRow = cut > top + room / 2;
    pages.push({ top, height: atRow ? cut - top : room });
    top = atRow ? cut : bottom - Math.min(28, Math.floor(room / 4));
  }
  pages.push({ top, height: contentHeight - top });
  return pages;
}

export function renderApp(view: View): string {
  const devDock = isSuperAdminDevVisible(view) ? renderSuperAdminDevDock(view) : '';
  // Standalone Tauri Settings Pop-up Window (520 × 440 px).
  if (view.windowKind === 'settings') {
    const settingsHtml = renderSettingsWindow(view);
    if (!devDock) return settingsHtml;
    return settingsHtml.replace(/<\/div>\s*$/u, `${devDock}</div>`);
  }
  const failure = view.failure
    ? `<div class="status failure" role="alert">${escapeHtml(view.failure)}</div>`
    : '';
  const header = stripHeader(view);
  if (view.state.bar) {
    const tray = renderBarTray(view);
    const content = view.barAnchoredBottom ? `${tray}${header}` : `${header}${tray}`;
    return `<div class="mini is-bar${view.state.bar.fading ? ' is-fading' : ''}${view.barAnchoredBottom ? ' is-bottom-anchored' : ''}${devDock ? ' has-dev-dock' : ''}">${content}${devDock}</div>`;
  }
  const panelClass = view.tab === 'chats' && !view.page ? 'main-panel is-chat' : 'main-panel';
  const paged = panelClass === 'main-panel';
  const drawer = `<div id="mini-drawer" class="drawer">
    ${paged ? pageControls('mini-panel') : ''}
    <main id="mini-panel" class="${panelClass}" role="tabpanel" aria-labelledby="tab-${view.tab}" tabindex="-1">${paged ? `<div class="page-content">${body(view)}</div>` : body(view)}</main>
    ${failure}${footer(view)}
    ${view.palette ? renderPalette(view.palette, view.now) : ''}
  </div>`;
  return `<div class="mini is-drawer">${header}${drawer}${devDock}</div>`;
}
