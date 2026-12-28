// SPDX-License-Identifier: MPL-2.0
// Pure interaction state machines and guards for the 504px Pill-Native Instrument.
// Shared between main.ts and Vitest regression tests with zero DOM globals.

import type {
  ActiveAppContext,
  DictationOrigin,
  MiniState,
  PasteOutcome,
  QaQuestionAnswer,
  VoiceLens,
  WingsuitAgentDot,
  WingsuitAsk,
  WingsuitState,
  WingsuitStep,
  WingsuitTargetScope,
  WingsuitTaskItem,
} from './contracts/ipc';
import type {
  BarMode,
  BarPopover,
  HorizonSearchFilter,
  ReplyNote,
  SearchHit,
  V13AmbientSlideKind,
  V13DrawerTab,
  View,
} from './ui/app';

export const CATCH_PAD_MAX_BYTES = 65_536;
export const SNIPPET_MAX_BYTES = 4_096;
export const PTT_HOLD_MS = 250;
export const HD_AUTO_EXPAND_MS = 600;
export const HD_AUTO_COLLAPSE_MS = 3_500;

const utf8Encoder = new TextEncoder();

/** Exact UTF-8 byte length matching the Rust host's `str::len()` limits. */
export function utf8ByteLength(text: string): number {
  return utf8Encoder.encode(text).length;
}

export function isWithinCatchPadLimit(text: string): boolean {
  return utf8ByteLength(text) <= CATCH_PAD_MAX_BYTES;
}

export function isWithinSnippetLimit(text: string): boolean {
  return utf8ByteLength(text) <= SNIPPET_MAX_BYTES;
}

/** Honest user-facing feedback label for a resolved PasteOutcome. */
export function pasteOutcomeLabel(outcome: PasteOutcome): string {
  switch (outcome) {
    case 'pasted':
      return 'Pasted ✓';
    case 'copied':
      return 'Copied ✓';
    case 'blocked':
      return 'Blocked';
    case 'failed':
      return 'Failed';
  }
}

export function isPasteOutcomeWarning(outcome: PasteOutcome): boolean {
  return outcome === 'blocked' || outcome === 'failed';
}

/** #1 CRITICAL — Never allow cloud Live to fire while local-only brain is active. */
export function canStartWingsuitLive(
  ws: WingsuitState | undefined,
): { allowed: true } | { allowed: false; hint: string } {
  if (ws && ws.livePhase === 'off' && ws.localOnly) {
    return {
      allowed: false,
      hint: 'Switch Brain to Gemini to enable cloud Live',
    };
  }
  return { allowed: true };
}

/** #2 CRITICAL — App scope must bind to an observed external process, never privateApp: null. */
export function resolveWingsuitTargetArgs(
  state: MiniState,
  scope: WingsuitTargetScope,
): { ok: true; scope: WingsuitTargetScope; privateApp: string | null } | { ok: false; hint: string } {
  if (scope === 'private-app') {
    const proc = state.activeApp?.process?.trim() ?? '';
    if (!proc) {
      return { ok: false, hint: 'Focus another app first' };
    }
    return { ok: true, scope, privateApp: proc };
  }
  return { ok: true, scope, privateApp: null };
}

/** The consent question sits in the strip: fold whatever is open, or it stays unseen and the order is lost. */
function showConsentQuestion(view: View): void {
  view.wingsuitTyping = false;
  view.barPopover = null;
  view.hdExpanded = false;
  view.hdManualExpanded = false;
  view.v13ContextCard = null;
  view.v13AlertsOpen = false;
  view.barMode = 'wingsuit';
}

/** #16 HIGH — Enforce Wingsuit screen disclosure uniformly across every UI entry point. */
export function gateWingsuitUtterance(view: View, utterance: string): boolean {
  const ws = view.state.wingsuit;
  if (ws && !ws.disclosureAccepted && ws.owner !== 'foreign') {
    view.pendingWingsuitUtterance = utterance;
    view.pendingWatchtowerReply = null;
    showConsentQuestion(view);
    return false;
  }
  return true;
}

/** Enforce Wingsuit screen disclosure on Watchtower keyboard triage replies. */
export function gateWatchtowerReply(
  view: View,
  sessionId: string,
  reply: string,
  title?: string,
): boolean {
  const ws = view.state.wingsuit;
  if (ws && !ws.disclosureAccepted && ws.owner !== 'foreign') {
    view.pendingWatchtowerReply = { sessionId, reply, title };
    view.pendingWingsuitUtterance = null;
    showConsentQuestion(view);
    return false;
  }
  return true;
}

/** Show one waiting AI on its own card. */
export function openAlertCard(view: View, sessionId: string | undefined): void {
  view.v13SettingsOpen = false;
  view.v13AlertsOpen = false;
  view.hdExpanded = false;
  view.hdManualExpanded = false;
  view.barPopover = null;
  view.v13QaIndex = 0;
  view.v13ReplyNotice = null;
  dropDraft(view);
  view.v13ContextCard = { kind: 'alert', sessionId };
}

/** The older bars have no card for one AI. */
function hasAlertCard(view: View): boolean {
  const layout = view.state.settings.barLayout ?? 'ambient-dock';
  return layout === 'ambient-dock' || layout === 'accordion-pill';
}

function isButtonWord(reply: string | undefined): boolean {
  return /^(approve|deny)$/iu.test(reply ?? '');
}

/** Say where the AI is shown why a reply did not count. Typed words go back into its field, for the same question only. */
function showNote(view: View, note: ReplyNote): void {
  const { sessionId, askId } = note;
  const { text, reply } = noteBeside(askOf(view.state.wingsuit, sessionId), note);
  if (hasAlertCard(view)) {
    openAlertCard(view, sessionId);
    view.v13ReplyNotice = note;
  } else {
    // Their open bar shows the note above the waiting AIs.
    view.barPopover = null;
    view.hdExpanded = true;
    view.hdManualExpanded = true;
    view.wingsuitReplyDismissedId = null;
    view.wingsuitHint = text;
    if (!askId) return;
  }
  view.v13AlertReplyDraft = reply;
  view.v13ReplyDraftFor = { sessionId, askId };
}

/** A note next to what its AI asks by now. Words for a question that is gone do not answer the next one. */
export function noteBeside(ask: WingsuitAsk | undefined, note: ReplyNote): ReplyNote {
  if (note.askId === ask?.askId) return note;
  return { ...note, text: `${ask && note.askId ? 'The question before: ' : ''}${quoting(note.text, note.reply)}`, reply: '' };
}

function quoting(text: string, words: string): string {
  return words ? `${text} You wrote: ${words}` : text;
}

/**
 * A reply that did not reach its AI: say so where that AI still waits, and give typed
 * words back. False when it was delivered, or when Mini asks before it sends.
 */
export function showUndeliveredReply(
  view: View,
  sessionId: string,
  reply: string,
  item: WingsuitTaskItem | undefined,
): boolean {
  if (!item || item.completed || item.awaitingConfirm) return false;
  const text = item.answer ?? '';
  const words = isButtonWord(reply) ? '' : reply;
  // A question for Mini came up while the reply was on its way: the note is about that one.
  const askId = askOf(view.state.wingsuit, sessionId)?.askId;
  showNote(view, askId ? { sessionId, askId, text: quoting(text, words), reply: '' } : { sessionId, text, reply: words });
  return true;
}

/** The question an AI holds open for Mini in this chat, the oldest if there are several. */
export function askOf(ws: WingsuitState | undefined, sessionId: string | undefined): WingsuitAsk | undefined {
  return ws?.asks?.find((ask) => ask.sessionId === sessionId);
}

/** Open one waiting AI where its question can be read as a whole: its card, or the older bars' list. */
export function openAsk(view: View, sessionId: string | undefined): void {
  if (hasAlertCard(view)) {
    openAlertCard(view, sessionId);
    return;
  }
  const listed = sortWatchtowerDots(view.state.wingsuit?.bossDots ?? []).slice(0, 5);
  view.hdExpanded = false;
  view.hdManualExpanded = false;
  view.barPopover = 'watchtower';
  view.watchtowerSelected = Math.max(0, listed.findIndex((dot) => dot.sessionId === sessionId));
}

/** Stay at the same AI in the older bars' list when the list is sorted anew. */
export function followSelectedAi(view: View, before: WingsuitState | undefined): void {
  const listed = (ws: WingsuitState | undefined): WingsuitAgentDot[] => sortWatchtowerDots(ws?.bossDots ?? []).slice(0, 5);
  const was = listed(before);
  const selected = was[clampWatchtowerIndex(view.watchtowerSelected, was.length)];
  const at = listed(view.state.wingsuit).findIndex((dot) => dot.sessionId === selected?.sessionId);
  if (at >= 0) view.watchtowerSelected = at;
}

/** A press this soon after a question came up was meant for what stood there before. */
const ASK_SETTLE_MS = 700;

/** What Control itself asks. It has no number, so its words stand for it. */
export function controlAsk(view: View): string {
  return `control:${view.state.wingsuit?.pendingConfirm ?? ''}`;
}

/** Tell after each drawing which questions the buttons on screen answer. */
export function noteOnScreen(view: View, root: ParentNode, now: number): void {
  const asks = Array.from(root.querySelectorAll<HTMLElement>('[data-ask]'), (one) => one.dataset.ask ?? '');
  if (root.querySelector('[data-action="wingsuit-confirm"]')) asks.push(controlAsk(view));
  view.onScreenSince = Object.fromEntries(asks.map((ask) => [ask, view.onScreenSince?.[ask] ?? now]));
}

export function isTooSoon(view: View, ask: string, now: number): boolean {
  return now - (view.onScreenSince?.[ask] ?? -Infinity) < ASK_SETTLE_MS;
}

/** What is typed for this chat. */
export function replyDraft(view: View, sessionId: string): string {
  const to = view.v13ReplyDraftFor;
  return to && to.sessionId !== sessionId ? '' : view.v13AlertReplyDraft ?? '';
}

/** Keep what is typed. The words stay with the question they were started for, even if another came up since. */
export function typeReply(view: View, sessionId: string, askId: string | undefined, text: string): void {
  if (!replyDraft(view, sessionId)) view.v13ReplyDraftFor = { sessionId, askId };
  view.v13AlertReplyDraft = text;
  if (view.v13ReplyNotice && view.v13ReplyNotice.askId === askId) view.v13ReplyNotice.reply = '';
}

/** The question the typed words answer: the one they were started for, though another came up since, and '' if that was none. */
export function replyAsk(view: View, sessionId: string, onScreen: string | undefined): string | undefined {
  if (!replyDraft(view, sessionId)) return onScreen;
  return view.v13ReplyDraftFor?.askId ?? (onScreen ? '' : undefined);
}

/** Forget what is typed for this chat. */
export function forgetWords(view: View, sessionId: string): void {
  if (replyDraft(view, sessionId)) dropDraft(view);
}

function dropDraft(view: View): void {
  view.v13AlertReplyDraft = '';
  view.v13ReplyDraftFor = null;
}

/** A long question scrolls with the arrow keys while it is in use. */
export function inAskText(target: EventTarget | null): boolean {
  return Boolean((target as Partial<Element> | null)?.closest?.('.ask-text'));
}

/** An answer to one question: a button's word or typed words, or what was picked in the question card. */
export interface AskAnswer {
  sessionId: string;
  askId: string;
  reply?: string;
  picked?: QaQuestionAnswer[];
}

/** What answering needs from the page. */
export interface AskWire {
  /** Hands the answer over and says what became of it, which takes until its AI knows. */
  send(answer: AskAnswer): Promise<{ delivered: boolean; text: string }>;
  draw(): void;
  /** Puts what is left of the words into the chat's field: drawing leaves a field in use alone. */
  fill(sessionId: string, words: string): void;
  failure(error: unknown): string;
  now(): number;
}

/**
 * Answer one question. Until its AI knows, no other button works. The card closes only when
 * the AI goes by the answer; otherwise it says why not and gives typed words back.
 */
export async function answerAsk(view: View, answer: AskAnswer, wire: AskWire): Promise<boolean> {
  if (view.v13QaBusy || isTooSoon(view, answer.askId, wire.now())) return false;
  const card = view.v13ContextCard;
  view.v13QaBusy = true;
  view.v13QaNotice = null;
  view.v13ReplyNotice = null;
  const sent = wire.send(answer);
  wire.draw();
  const { delivered, text } = await sent.catch((error: unknown) => ({ delivered: false, text: wire.failure(error) }));
  view.v13QaBusy = false;
  const { sessionId, askId } = answer;
  if (delivered) {
    forgetWords(view, sessionId);
    if (view.v13ContextCard === card) view.v13ContextCard = null;
  } else {
    const own = answer.picked?.map((one) => one.customText?.trim()).filter(Boolean).join(' ');
    const inField = view.v13ReplyDraftFor?.askId === askId ? replyDraft(view, sessionId) : '';
    const words = own ?? (isButtonWord(answer.reply) ? inField : answer.reply ?? '');
    const at = view.v13QaIndex;
    showNote(view, { sessionId, askId, text, reply: words });
    view.v13QaIndex = at;
  }
  wire.draw();
  wire.fill(sessionId, replyDraft(view, sessionId));
  return delivered;
}

/** Close the card of an AI that goes on because it was answered in its own app. */
export function closeAnsweredCard(view: View): boolean {
  const ws = view.state.wingsuit;
  if (
    view.v13ContextCard?.kind !== 'alert'
    || view.v13QaBusy
    || view.v13ReplyNotice?.askId
    || ws?.pendingConfirm
    || ws?.bossDots.some((dot) => dot.state === 'blocked' || dot.state === 'waiting')
  ) return false;
  view.v13ContextCard = null;
  view.v13ReplyNotice = null;
  view.v13QaNotice = null;
  return true;
}

/** Pack B — Opt-in BYOK TypeSafe Jev is strictly gated behind a saved key AND non-local brain. */
export function canEnableJev(
  ws: WingsuitState | undefined,
): { allowed: true } | { allowed: false; reason: string } {
  if (!ws || !ws.hasJevKey || ws.localOnly) {
    return {
      allowed: false,
      reason: 'Requires TypeSafe key & non-local brain',
    };
  }
  return { allowed: true };
}

export function isJevEffectivelyEnabled(state: MiniState): boolean {
  const ws = state.wingsuit;
  if (!ws || !ws.hasJevKey || ws.localOnly) return false;
  return Boolean(ws.jevEnabled ?? state.settings.jevEnabled);
}

const KNOWN_APP_LABELS: Record<string, string> = {
  code: 'VS Code',
  cursor: 'Cursor',
  slack: 'Slack',
  discord: 'Discord',
  teams: 'Teams',
  chrome: 'Chrome',
  msedge: 'Edge',
  firefox: 'Firefox',
  arc: 'Arc',
  windowsterminal: 'Terminal',
  wt: 'Terminal',
  alacritty: 'Alacritty',
  kitty: 'Kitty',
  outlook: 'Outlook',
  thunderbird: 'Thunderbird',
  notion: 'Notion',
  obsidian: 'Obsidian',
};

/** Normalize a foreground process name to a lowercase stem (e.g. "Code.exe" -> "code"). */
export function normalizeAppProcessStem(process: string | null | undefined): string {
  const raw = (process ?? '').trim();
  if (!raw) return '';
  const leaf = raw.replace(/^.*[/\\]/u, '');
  return leaf.replace(/\.exe$/iu, '').toLowerCase();
}

/** Resolve any explicitly saved per-app Voice Format Lens for the current foreground app. */
export function resolvePinnedAppLens(
  state: MiniState,
): { key: string; stem: string; lens: VoiceLens } | null {
  const proc = state.activeApp?.process?.trim();
  const profiles = state.settings.appVoiceProfiles;
  if (!proc || !profiles) return null;
  const stem = normalizeAppProcessStem(proc);
  const lower = proc.toLowerCase();
  if (Object.hasOwn(profiles, stem) && profiles[stem]) {
    return { key: stem, stem, lens: profiles[stem] };
  }
  if (Object.hasOwn(profiles, lower) && profiles[lower]) {
    return { key: lower, stem, lens: profiles[lower] };
  }
  if (Object.hasOwn(profiles, proc) && profiles[proc]) {
    return { key: proc, stem, lens: profiles[proc] };
  }
  return null;
}

/** Resolve the active effective Voice Format Lens (host effectiveLens -> pinned app profile -> global lens). */
export function resolveEffectiveLens(state: MiniState): VoiceLens {
  if (state.effectiveLens) return state.effectiveLens;
  const pinned = resolvePinnedAppLens(state);
  if (pinned) return pinned.lens;
  return state.settings.voiceLens ?? 'raw';
}

/** Human-friendly display name for a saved per-app voice profile stem. */
export function appProfileDisplayName(processKey: string, activeApp?: ActiveAppContext | null): string {
  const stem = normalizeAppProcessStem(processKey);
  if (activeApp && normalizeAppProcessStem(activeApp.process) === stem) {
    return activeApp.label;
  }
  if (Object.hasOwn(KNOWN_APP_LABELS, stem)) {
    return KNOWN_APP_LABELS[stem];
  }
  if (!stem) return processKey;
  return stem.charAt(0).toUpperCase() + stem.slice(1);
}

const WATCHTOWER_PRIORITY: Record<WingsuitAgentDot['state'], number> = {
  blocked: 0,
  waiting: 1,
  working: 2,
  unread: 3,
  done: 4,
};

/** Sort Watchtower sessions: blocked first (oldest waiting first), then waiting (oldest first), then working. */
export function sortWatchtowerDots(dots: readonly WingsuitAgentDot[]): WingsuitAgentDot[] {
  return [...dots].sort((a, b) => {
    const prio = WATCHTOWER_PRIORITY[a.state] - WATCHTOWER_PRIORITY[b.state];
    if (prio !== 0) return prio;
    if (a.state === 'blocked' || a.state === 'waiting') {
      if (a.updatedAtMs !== b.updatedAtMs) return a.updatedAtMs - b.updatedAtMs;
    } else if (a.updatedAtMs !== b.updatedAtMs) {
      return b.updatedAtMs - a.updatedAtMs;
    }
    return a.sessionId.localeCompare(b.sessionId);
  });
}

export function clampWatchtowerIndex(selected: number | undefined, count: number): number {
  if (count <= 0) return 0;
  return Math.max(0, Math.min(selected ?? 0, count - 1));
}

export function stepWatchtowerSelection(
  current: number | undefined,
  key: 'ArrowDown' | 'ArrowUp',
  count: number,
): number {
  if (count <= 0) return 0;
  const idx = clampWatchtowerIndex(current, count);
  return key === 'ArrowDown' ? (idx + 1) % count : (idx - 1 + count) % count;
}

/** Advance Watchtower triage selection to the next blocked (else waiting) agent after replying. */
export function nextWatchtowerIndexAfterReply(
  sortedDots: readonly WingsuitAgentDot[],
  repliedSessionId: string,
): number {
  if (sortedDots.length === 0) return 0;
  const nextBlocked = sortedDots.findIndex(
    (dot) => dot.sessionId !== repliedSessionId && dot.state === 'blocked',
  );
  if (nextBlocked >= 0) return nextBlocked;
  const nextWaiting = sortedDots.findIndex(
    (dot) => dot.sessionId !== repliedSessionId && dot.state === 'waiting',
  );
  if (nextWaiting >= 0) return nextWaiting;
  const currentIdx = sortedDots.findIndex((dot) => dot.sessionId === repliedSessionId);
  if (currentIdx >= 0 && sortedDots.length > 1) {
    return (currentIdx + 1) % sortedDots.length;
  }
  return 0;
}

/** #12 HIGH — Clear all in-memory activity projections immediately on activity-clear / history-purge. */
export function clearActivityProjections(view: View, clearWingsuitTasks = false): void {
  view.confirmSettingsAction = undefined;
  view.history = [];
  view.agents = [];
  view.copiedFeedback = null;
  view.pasteFeedback = null;
  view.searchResults = [];
  const latestWsId = view.state.wingsuit?.recentTasks?.[0]?.id ?? null;
  view.wingsuitReplyDismissedId = latestWsId ?? '__cleared__';
  view.state = {
    ...view.state,
    lastResult: null,
    lastTakePreview: null,
    lastTakeId: null,
    lastTakeAt: null,
    recentTakes: [],
    ...(clearWingsuitTasks && view.state.wingsuit
      ? { wingsuit: { ...view.state.wingsuit, recentTasks: [] } }
      : {}),
  };
}

/** #15 HIGH — Monotonic search sequence guard preventing stale replies or empty-input execution. */
export interface SearchSequenceGuard {
  invalidate(): number;
  beginRequest(): number;
  shouldAccept(seq: number, query: string, currentBarMode: BarMode | undefined, currentQuery: string | undefined): boolean;
  canExecuteEnter(currentQuery: string | undefined, hitsCount: number, trayVisible: boolean): boolean;
  currentSeq(): number;
}

export function createSearchSequenceGuard(): SearchSequenceGuard {
  let searchSeq = 0;
  return {
    invalidate(): number {
      return ++searchSeq;
    },
    beginRequest(): number {
      return ++searchSeq;
    },
    shouldAccept(seq, query, currentBarMode, currentQuery): boolean {
      const trimmedCurrent = (currentQuery ?? '').trim();
      const trimmedReq = query.trim();
      return (
        seq === searchSeq
        && currentBarMode === 'search'
        && trimmedCurrent.length > 0
        && trimmedCurrent === trimmedReq
      );
    },
    canExecuteEnter(currentQuery, hitsCount, trayVisible): boolean {
      return (currentQuery ?? '').trim().length > 0 && hitsCount > 0 && trayVisible;
    },
    currentSeq(): number {
      return searchSeq;
    },
  };
}

/** #31 MEDIUM — Scoped tablist arrow navigation & IME/select Escape guards. */
export function resolveTablistKey(key: string, currentIndex: number, count: number): number | null {
  if (currentIndex < 0 || count <= 0) return null;
  switch (key) {
    case 'ArrowLeft':
      return (currentIndex + count - 1) % count;
    case 'ArrowRight':
      return (currentIndex + 1) % count;
    case 'Home':
      return 0;
    case 'End':
      return count - 1;
    default:
      return null;
  }
}

export function shouldIgnoreEscape(isComposing: boolean, targetTagName: string | undefined): boolean {
  if (isComposing) return true;
  return (targetTagName ?? '').toUpperCase() === 'SELECT';
}

/** What a press on the strip at `start` has become by this pointer move. Once the button is up it is over and
 *  has to be forgotten: a window drag that begins later takes the next click for itself. */
export function stripPress(
  start: { x: number; y: number },
  move: { clientX: number; clientY: number; buttons: number },
): 'held' | 'drag' | 'over' {
  if (!(move.buttons & 1)) return 'over';
  return Math.hypot(move.clientX - start.x, move.clientY - start.y) > 4 ? 'drag' : 'held';
}

/** #6, #7, #8 HIGH — Bulletproof Walkie-Talkie PTT, startup failure recovery, and clean cancel. */
export interface MicControllerHost {
  getView(): View;
  startIpc(origin: DictationOrigin): Promise<void>;
  stopIpc(): void;
  cancelIpc(): void;
  formatError(error: unknown): string | null;
  render(): void;
  setTimer(cb: () => void, ms: number): unknown;
  clearTimer(handle: unknown): void;
  onStartPrepared?(): void;
}

export interface MicController {
  pointerDown(pointerId: number): number | null;
  pointerUp(pointerId: number): void;
  abortGesture(reason: 'pointercancel' | 'lostpointercapture' | 'blur' | 'visibilitychange', pointerId?: number): void;
  consumeClickSuppression(): boolean;
  startDictation(ptt: boolean, origin: DictationOrigin, gestureId?: number): Promise<void>;
  stopDictation(): void;
  cancelDictation(): void;
  isStarting(): boolean;
  activePointerId(): number | null;
  activeGestureId(): number | null;
}

export function createMicController(host: MicControllerHost): MicController {
  let micGestureSeq = 0;
  let activeMicGestureId: number | null = null;
  let pttTimer: unknown = undefined;
  let pttPointerId: number | null = null;
  let pttHeld = false;
  let micStarting = false;
  let micStartingGestureId: number | null = null;
  let micStartingPtt = false;
  let micPendingRelease = false;
  let micPendingCancel = false;
  let micStopSentForGestureId: number | null = null;
  let suppressedClickGestureId: number | null = null;
  let lastPointerDownMicGestureId: number | null = null;
  let priorBarMode: BarMode = 'ticker';
  let priorBarHovered = false;
  let priorBarPopover: BarPopover = null;

  function clearHoldTimer(): void {
    if (pttTimer !== undefined) {
      host.clearTimer(pttTimer);
      pttTimer = undefined;
    }
  }

  function restoreBeforeDictate(view: View): void {
    view.pttActive = false;
    view.barMode = priorBarMode === 'dictate' ? 'ticker' : priorBarMode;
    view.barHovered = priorBarHovered;
    view.barPopover = priorBarPopover;
  }

  function stopDictation(): void {
    const view = host.getView();
    view.pttActive = false;
    host.stopIpc();
  }

  function cancelDictation(): void {
    clearHoldTimer();
    pttPointerId = null;
    pttHeld = false;
    activeMicGestureId = null;
    micPendingRelease = false;
    const view = host.getView();
    if (micStarting) {
      micPendingCancel = true;
    }
    view.pttActive = false;
    view.barMode = 'ticker';
    view.barHovered = false;
    view.barInlineError = null;
    host.cancelIpc();
    host.render();
  }

  async function startDictation(ptt: boolean, origin: DictationOrigin, gestureId?: number): Promise<void> {
    const view = host.getView();
    const runGestureId = gestureId ?? ++micGestureSeq;
    if (view.barMode !== 'dictate') {
      priorBarMode = view.barMode ?? 'ticker';
      priorBarHovered = Boolean(view.barHovered);
      priorBarPopover = view.barPopover ?? null;
    }
    view.stripMenu = false;
    view.barPopover = null;
    view.wingsuitTyping = false;
    view.searchQuery = '';
    view.searchResults = [];
    view.searchChatPreview = null;
    view.barInlineError = null;
    view.pttActive = ptt;
    view.dictateReadyMode = false;
    view.dictationStarting = true;
    view.barMode = 'dictate';
    host.onStartPrepared?.();

    micStarting = true;
    micStartingGestureId = runGestureId;
    micStartingPtt = ptt;
    micPendingRelease = false;
    micPendingCancel = false;
    host.render();

    try {
      await host.startIpc(origin);
    } catch (error) {
      if (micStartingGestureId === runGestureId) {
        micStarting = false;
        view.dictationStarting = false;
        micStartingGestureId = null;
        micStartingPtt = false;
        micPendingRelease = false;
        micPendingCancel = false;
      }
      pttHeld = false;
      const msg = host.formatError(error) ?? 'Dictation could not start. Try again.';
      restoreBeforeDictate(view);
      view.barHovered = true;
      view.failure = msg;
      view.barInlineError = msg;
      host.render();
      return;
    }

    if (micStartingGestureId !== runGestureId) {
      return;
    }
    micStarting = false;
    view.dictationStarting = false;
    micStartingGestureId = null;
    micStartingPtt = false;

    if (micPendingCancel) {
      micPendingCancel = false;
      micPendingRelease = false;
      view.pttActive = false;
      host.cancelIpc();
      restoreBeforeDictate(view);
      host.render();
      return;
    }

    if (micPendingRelease) {
      micPendingRelease = false;
      if (micStopSentForGestureId !== runGestureId) {
        micStopSentForGestureId = runGestureId;
        stopDictation();
      }
    }
  }

  function pointerDown(pointerId: number): number | null {
    const view = host.getView();
    if (!view.state.bar) return null;
    if (view.state.phase === 'listening' || view.state.phase === 'transcribing' || micStarting) {
      return null;
    }
    clearHoldTimer();
    // Scope suppression strictly to one gesture: a new press NEVER inherits suppression from an earlier hold.
    suppressedClickGestureId = null;
    const gestureId = ++micGestureSeq;
    activeMicGestureId = gestureId;
    lastPointerDownMicGestureId = gestureId;
    pttPointerId = pointerId;
    pttHeld = false;
    pttTimer = host.setTimer(() => {
      pttTimer = undefined;
      if (activeMicGestureId === gestureId && pttPointerId === pointerId && host.getView().state.bar) {
        pttHeld = true;
        suppressedClickGestureId = gestureId;
        void startDictation(true, 'pill', gestureId);
      }
    }, PTT_HOLD_MS);
    return gestureId;
  }

  function pointerUp(pointerId: number): void {
    if (pttPointerId === null || pointerId !== pttPointerId) return;
    const gestureId = activeMicGestureId;
    const wasHeld = pttHeld;
    clearHoldTimer();
    pttPointerId = null;
    activeMicGestureId = null;
    pttHeld = false;
    if (!wasHeld || gestureId === null) return;

    if (micStarting && micStartingGestureId === gestureId) {
      micPendingRelease = true;
      return;
    }
    const view = host.getView();
    if (
      micStopSentForGestureId !== gestureId
      && view.state.bar
      && (view.state.phase === 'listening' || view.barMode === 'dictate')
    ) {
      micStopSentForGestureId = gestureId;
      stopDictation();
    }
  }

  function abortGesture(
    reason: 'pointercancel' | 'lostpointercapture' | 'blur' | 'visibilitychange',
    pointerId?: number,
  ): void {
    if (reason === 'pointercancel' || reason === 'lostpointercapture') {
      if (pttPointerId === null) return;
      if (pointerId !== undefined && pointerId !== pttPointerId) return;
    }
    if (micPendingRelease) {
      // User already cleanly released the PTT hold; let the pending stop deliver.
      return;
    }
    const hadActivePointer = pttPointerId !== null;
    const wasHeld = pttHeld;
    const holdingDuringStart = hadActivePointer && micStarting && micStartingPtt;
    clearHoldTimer();
    pttPointerId = null;
    activeMicGestureId = null;
    pttHeld = false;

    if (wasHeld || holdingDuringStart) {
      cancelDictation();
    } else if (hadActivePointer) {
      suppressedClickGestureId = null;
    }
  }

  function consumeClickSuppression(): boolean {
    const suppress = suppressedClickGestureId !== null && suppressedClickGestureId === lastPointerDownMicGestureId;
    suppressedClickGestureId = null;
    lastPointerDownMicGestureId = null;
    return suppress;
  }

  return {
    pointerDown,
    pointerUp,
    abortGesture,
    consumeClickSuppression,
    startDictation,
    stopDictation,
    cancelDictation,
    isStarting: () => micStarting,
    activePointerId: () => pttPointerId,
    activeGestureId: () => activeMicGestureId,
  };
}

export const applyActivityClearView = clearActivityProjections;
export const scopedTablistArrow = resolveTablistKey;

/* ==========================================================================
   Horizon Drift — Auto-Expand + User-Collapse Override & Live Step Helpers
   ========================================================================== */

/** Whether Wingsuit is currently executing a task, live flight, or awaiting safety confirmation. */
export function isWingsuitWorking(view: View): boolean {
  const ws = view.state.wingsuit;
  if (!ws) return false;
  if (ws.pendingConfirm) return true;
  if (ws.livePhase === 'connecting' || ws.livePhase === 'listening' || ws.livePhase === 'speaking' || ws.livePhase === 'acting') {
    return true;
  }
  if (ws.runStage && ws.runStage.trim().length > 0) return true;
  if (view.wingsuitBusy) return true;
  const steps = ws.steps ?? ws.timeline;
  if (steps && steps.some((s) => s.status === 'working' || s.status === 'gated')) return true;
  return false;
}

/** Stable identifier for the current active Wingsuit run so User-Collapse stays latched for the whole run. */
export function deriveActiveRunId(view: View): string | null {
  if (!isWingsuitWorking(view)) return null;
  const ws = view.state.wingsuit;
  const id = ws?.runId?.trim()
    || ws?.goal?.trim()
    || ws?.activeTask?.trim()
    || view.hdActiveRunId?.trim()
    || view.hdActiveTaskTitle?.trim()
    || 'active';
  return id;
}

/** Resolve ordered step timeline for the detached Working (`Now`) card. */
export function resolveHorizonSteps(view: View): WingsuitStep[] {
  const ws = view.state.wingsuit;
  const direct = ws?.steps?.length ? ws.steps : ws?.timeline?.length ? ws.timeline : null;
  if (direct && direct.length > 0) return direct;
  if (view.hdRunSteps && view.hdRunSteps.length > 0) {
    if (!ws?.pendingConfirm) return view.hdRunSteps;
    return [
      ...view.hdRunSteps.map((step) => (step.status === 'working' ? { ...step, status: 'done' as const } : step)),
      { id: 'confirm', label: ws.pendingConfirm, status: 'gated' },
    ];
  }

  const steps: WingsuitStep[] = [];
  const title = ws?.goal?.trim() || ws?.activeTask?.trim() || view.hdActiveTaskTitle?.trim();
  if (title) {
    steps.push({ id: 'heard', label: `Heard "${title}"`, status: 'done', durationMs: 600 });
  }
  if (ws?.runStage && ws.runStage.trim()) {
    steps.push({
      id: 'stage',
      label: ws.runStage.trim(),
      status: ws.pendingConfirm ? 'done' : 'working',
    });
  } else if (ws?.livePhase && ws.livePhase !== 'off') {
    const liveLabel = ws.livePhase === 'connecting'
      ? 'Connecting…'
      : ws.livePhase === 'speaking'
        ? 'Speaking…'
        : ws.livePhase === 'acting'
          ? 'Acting on screen…'
          : 'Listening live…';
    steps.push({ id: 'live', label: liveLabel, status: ws.pendingConfirm ? 'done' : 'working' });
  }
  if (ws?.pendingConfirm) {
    steps.push({ id: 'confirm', label: ws.pendingConfirm, status: 'gated' });
  }
  if (steps.length === 0) {
    steps.push({ id: 'working', label: 'Working…', status: 'working' });
  }
  return steps;
}

/** CRITICAL USER REQUIREMENT: Top bar ALWAYS displays the live current STEP — never the overall task title. */
export function currentWorkingStep(view: View): string {
  const ws = view.state.wingsuit;
  if (ws?.runStage && ws.runStage.trim().length > 0) {
    return ws.runStage.trim();
  }
  if (ws?.pendingConfirm) return ws.pendingConfirm;
  const steps = ws?.steps?.length ? ws.steps : ws?.timeline?.length ? ws.timeline : view.hdRunSteps;
  if (steps && steps.length > 0) {
    const active = steps.find((s) => s.status === 'working')
      ?? steps.find((s) => s.status === 'gated')
      ?? [...steps].reverse().find((s) => s.status === 'done');
    if (active?.label) return active.label;
  }
  if (ws?.livePhase === 'connecting') return 'Connecting…';
  if (ws?.livePhase === 'speaking') return 'Speaking…';
  if (ws?.livePhase === 'acting') return 'Acting on screen…';
  if (ws?.livePhase === 'listening') return ws.voiceTranscript?.trim() || 'Listening live…';
  return 'Working…';
}

/** Bold overall task title rendered in the Working (`Now`) card header. */
export function currentWorkingTitle(view: View): string {
  const ws = view.state.wingsuit;
  return ws?.goal?.trim()
    || ws?.activeTask?.trim()
    || view.hdActiveTaskTitle?.trim()
    || ws?.recentTasks?.[0]?.utterance?.trim()
    || 'Working';
}

/** Whether the detached Working (`Now`) card is actively shown below/above the strip. */
export function isWorkingCardOpen(view: View): boolean {
  if (!isWingsuitWorking(view)) return false;
  const runId = deriveActiveRunId(view);
  if (runId && view.hdUserCollapsedRunId === runId) return false;
  return view.hdExpanded === true;
}

/** Explicit user collapse (chevron `⌃` or `Esc`). Latches closed for the entire active run ID. */
export function collapseHorizon(view: View): void {
  const runId = deriveActiveRunId(view);
  view.hdExpanded = false;
  view.hdManualExpanded = false;
  if (runId) {
    view.hdUserCollapsedRunId = runId;
  }
}

/** Toggle the Horizon Drift expand/collapse chevron cleanly with strict user-collapse latch. */
export function toggleHorizonExpand(view: View): void {
  const working = isWingsuitWorking(view);
  const runId = deriveActiveRunId(view);
  const currentlyOpen = working ? isWorkingCardOpen(view) : Boolean(view.hdExpanded);

  if (currentlyOpen) {
    collapseHorizon(view);
    return;
  }

  // Opening: clear any user-collapse latch for this run and mark manual expansion.
  if (runId && view.hdUserCollapsedRunId === runId) {
    view.hdUserCollapsedRunId = null;
  }
  view.hdExpanded = true;
  view.hdManualExpanded = true;
  view.barPopover = null;
  if (view.barMode === 'search') {
    view.barMode = 'ticker';
    view.searchQuery = '';
    view.searchResults = [];
    view.searchChatPreview = null;
    view.searchPeek = null;
  }
}

export interface HorizonExpandHost {
  getView(): View;
  isPointerInside(): boolean;
  render(): void;
  setTimer(cb: () => void, ms: number): unknown;
  clearTimer(handle: unknown): void;
}

export interface HorizonExpandController {
  sync(): void;
  onUserCollapse(): void;
  onUserExpand(): void;
  onPointerLeave(): void;
  dispose(): void;
}

/** Deterministic timer controller implementing:
 *  - Auto-expand 600ms after Wingsuit enters working (immediate on pendingConfirm)
 *  - Strict user-collapse latch (`hdUserCollapsedRunId === activeRunId` NEVER re-opens on updates)
 *  - Clean 3.5s auto-collapse after run finishes when auto-opened (paused while hovered)
 */
export function createHorizonExpandController(host: HorizonExpandHost): HorizonExpandController {
  let expandTimer: unknown = undefined;
  let collapseTimer: unknown = undefined;
  let wasWorking = false;
  let scheduledExpandRunId: string | null = null;
  let pendingPostRunCollapse = false;

  function clearExpandTimer(): void {
    if (expandTimer !== undefined) {
      host.clearTimer(expandTimer);
      expandTimer = undefined;
    }
    scheduledExpandRunId = null;
  }

  function clearCollapseTimer(): void {
    if (collapseTimer !== undefined) {
      host.clearTimer(collapseTimer);
      collapseTimer = undefined;
    }
  }

  function schedulePostRunCollapse(): void {
    clearCollapseTimer();
    const view = host.getView();
    if (!view.hdExpanded || view.hdManualExpanded) {
      pendingPostRunCollapse = false;
      return;
    }
    if (host.isPointerInside()) {
      pendingPostRunCollapse = true;
      return;
    }
    pendingPostRunCollapse = false;
    collapseTimer = host.setTimer(() => {
      collapseTimer = undefined;
      const v = host.getView();
      if (!isWingsuitWorking(v) && v.hdExpanded && !v.hdManualExpanded && !host.isPointerInside()) {
        v.hdExpanded = false;
        v.hdAutoOpenedRunId = null;
        host.render();
      } else if (host.isPointerInside() && v.hdExpanded && !v.hdManualExpanded) {
        pendingPostRunCollapse = true;
      }
    }, HD_AUTO_COLLAPSE_MS);
  }

  function sync(): void {
    const view = host.getView();
    const working = isWingsuitWorking(view);
    const runId = deriveActiveRunId(view);

    if (working && runId) {
      wasWorking = true;
      pendingPostRunCollapse = false;
      clearCollapseTimer();

      // If user explicitly collapsed THIS run, NEVER re-open regardless of stage or pendingConfirm updates!
      if (view.hdUserCollapsedRunId === runId) {
        clearExpandTimer();
        if (view.hdExpanded) view.hdExpanded = false;
        return;
      }

      const autoEnabled = view.state.settings.autoExpandWorking !== false;
      if (!autoEnabled) {
        clearExpandTimer();
        return;
      }

      if (view.hdExpanded) {
        clearExpandTimer();
        return;
      }

      // Immediate auto-expand on safety confirmation gate when not user-collapsed.
      if (view.state.wingsuit?.pendingConfirm) {
        clearExpandTimer();
        view.hdExpanded = true;
        view.hdAutoOpenedRunId = runId;
        view.barPopover = null;
        host.render();
        return;
      }

      // Schedule 600ms auto-expand once per run.
      if (scheduledExpandRunId !== runId && view.hdAutoOpenedRunId !== runId) {
        clearExpandTimer();
        scheduledExpandRunId = runId;
        expandTimer = host.setTimer(() => {
          expandTimer = undefined;
          scheduledExpandRunId = null;
          const v = host.getView();
          const currentId = deriveActiveRunId(v);
          if (
            isWingsuitWorking(v)
            && currentId === runId
            && v.hdUserCollapsedRunId !== runId
            && v.state.settings.autoExpandWorking !== false
            && !v.hdExpanded
          ) {
            v.hdExpanded = true;
            v.hdAutoOpenedRunId = runId;
            v.barPopover = null;
            host.render();
          }
        }, HD_AUTO_EXPAND_MS);
      }
      return;
    }

    // Not working
    clearExpandTimer();
    if (wasWorking) {
      wasWorking = false;
      view.hdUserCollapsedRunId = null;
      view.hdActiveRunId = null;
      if (view.hdExpanded && !view.hdManualExpanded) {
        schedulePostRunCollapse();
      } else {
        view.hdAutoOpenedRunId = null;
      }
    }
  }

  function onUserCollapse(): void {
    clearExpandTimer();
    clearCollapseTimer();
    pendingPostRunCollapse = false;
    collapseHorizon(host.getView());
  }

  function onUserExpand(): void {
    clearExpandTimer();
    clearCollapseTimer();
    pendingPostRunCollapse = false;
    const view = host.getView();
    const runId = deriveActiveRunId(view);
    if (runId && view.hdUserCollapsedRunId === runId) {
      view.hdUserCollapsedRunId = null;
    }
    view.hdExpanded = true;
    view.hdManualExpanded = true;
  }

  function onPointerLeave(): void {
    if (pendingPostRunCollapse) {
      schedulePostRunCollapse();
    }
  }

  function dispose(): void {
    clearExpandTimer();
    clearCollapseTimer();
  }

  return {
    sync,
    onUserCollapse,
    onUserExpand,
    onPointerLeave,
    dispose,
  };
}

const SEARCH_FILTER_ORDER: readonly HorizonSearchFilter[] = ['all', 'chats', 'voice', 'ais'];

export function cycleSearchFilter(current: HorizonSearchFilter | undefined): HorizonSearchFilter {
  const idx = SEARCH_FILTER_ORDER.indexOf(current ?? 'all');
  return SEARCH_FILTER_ORDER[(idx + 1) % SEARCH_FILTER_ORDER.length];
}

export function filterSearchHits(hits: readonly SearchHit[], filter: HorizonSearchFilter | undefined): SearchHit[] {
  const f = filter ?? 'all';
  // Exclude wingsuit fallback from the conversation match list because it lives in its own detached Shift+Enter card.
  const conversationHits = hits.filter((h) => h.kind !== 'wingsuit');
  if (f === 'all') return conversationHits;
  if (f === 'chats') return conversationHits.filter((h) => h.kind === 'chat');
  if (f === 'voice') return conversationHits.filter((h) => h.kind === 'take' || h.kind === 'agent');
  if (f === 'ais') return conversationHits.filter((h) => h.kind === 'ai');
  return conversationHits;
}

/* ==========================================================================
   V18 Telescoping Pill (3-Pillar) & V17 Accordion Pill (4-Pillar) Mode Cycler
   ========================================================================== */

export const V18_COLLAPSED_CYCLE = ['idle', 'control', 'search', 'alerts'] as const;
export const V17_COLLAPSED_CYCLE = ['idle', 'control', 'search', 'dictate', 'alerts'] as const;
export const V13_COLLAPSED_CYCLE = V17_COLLAPSED_CYCLE;
export type V13CollapsedMode = typeof V17_COLLAPSED_CYCLE[number];

export const V18_DRAWER_CYCLE: readonly V13DrawerTab[] = ['control', 'search', 'alerts'];
export const V17_DRAWER_CYCLE: readonly V13DrawerTab[] = ['control', 'search', 'dictate', 'alerts'];
export const V13_DRAWER_CYCLE: readonly V13DrawerTab[] = V17_DRAWER_CYCLE;

/** True when the active floating bar layout exposes the 4th Speak pill/tab (V17 Accordion Pill). */
export function barLayoutIncludesSpeakPill(view: View): boolean {
  return (view.state.settings.barLayout ?? 'ambient-dock') === 'accordion-pill';
}

export function nextV13CollapsedMode(current: V13CollapsedMode, includeSpeak = false): V13CollapsedMode {
  const cycle: readonly V13CollapsedMode[] = includeSpeak ? V17_COLLAPSED_CYCLE : V18_COLLAPSED_CYCLE;
  const idx = cycle.indexOf(current);
  if (idx < 0) return cycle[1] ?? 'idle';
  return cycle[(idx + 1) % cycle.length];
}

export function nextV13DrawerTab(current: V13DrawerTab | undefined, includeSpeak = false): V13DrawerTab {
  const cycle = includeSpeak ? V17_DRAWER_CYCLE : V18_DRAWER_CYCLE;
  const idx = cycle.indexOf(current ?? cycle[0]);
  if (idx < 0) return cycle[0];
  return cycle[(idx + 1) % cycle.length];
}

/** Advance cumulative clockwise caret spin (+180deg every open/close toggle). */
export function advanceCaretSpin(view: View): number {
  const next = (view.caretSpinDeg ?? 0) + 180;
  view.caretSpinDeg = next;
  return next;
}

/** Always-expandable V18/V17 caret toggle with "Expand What You're Looking At" routing. */
export function toggleV13Expand(
  view: View,
  opts: {
    currentAmbientSlide: V13AmbientSlideKind;
    surfaceKind: string;
    alertSessionId?: string;
    isOpen: boolean;
  },
): 'opened' | 'closed' {
  if (opts.isOpen) {
    view.v13SettingsOpen = false;
    view.v13ContextCard = null;
    view.barPopover = null;
    view.v13AlertsOpen = false;
    collapseHorizon(view);
    if (opts.surfaceKind === 'search' || view.barMode === 'search') {
      view.barMode = 'ticker';
      view.searchQuery = '';
      view.searchResults = [];
      view.searchPeek = null;
      view.searchChatPreview = null;
      view.searchVoiceActive = false;
    } else if (
      view.barMode === 'wingsuit'
      || view.barMode === 'wingsuit-input'
      || (view.barMode === 'dictate' && view.state.phase !== 'listening' && view.state.phase !== 'transcribing')
    ) {
      view.barMode = 'ticker';
    }
    advanceCaretSpin(view);
    return 'closed';
  }

  // Opening: clear any user-collapse latch for the active working run and ALWAYS expand cleanly!
  const runId = deriveActiveRunId(view);
  if (runId && view.hdUserCollapsedRunId === runId) {
    view.hdUserCollapsedRunId = null;
  }
  view.barPopover = null;
  view.barInlineError = null;
  view.stripMenu = false;

  // Direct Context Expansions ("Expand What You're Looking At")
  if ((opts.surfaceKind === 'alert' || Boolean(view.state.wingsuit?.pendingConfirm)) && !view.v13AlertsOpen) {
    view.v13ReplyNotice = null;
    dropDraft(view);
    view.v13ContextCard = { kind: 'alert', sessionId: opts.alertSessionId };
    view.hdExpanded = false;
    view.hdManualExpanded = false;
    advanceCaretSpin(view);
    return 'opened';
  }
  if (opts.surfaceKind === 'ticker' && !view.v13AlertsOpen && opts.currentAmbientSlide === 'news') {
    view.v13ContextCard = { kind: 'news' };
    view.hdExpanded = false;
    view.hdManualExpanded = false;
    advanceCaretSpin(view);
    return 'opened';
  }

  // Otherwise open the unified Tool Drawer on the matching context tab
  view.v13ContextCard = null;
  view.hdExpanded = true;
  view.hdManualExpanded = true;
  const includeSpeak = barLayoutIncludesSpeakPill(view);

  if (opts.surfaceKind === 'search') {
    view.v13DrawerTab = 'search';
  } else if (
    opts.surfaceKind === 'working'
    || opts.surfaceKind === 'wingsuit-voice'
    || opts.surfaceKind === 'wingsuit-input'
    || view.barMode === 'wingsuit'
  ) {
    view.v13DrawerTab = 'control';
  } else if (opts.surfaceKind === 'dictate') {
    if (includeSpeak) {
      view.v13DrawerTab = 'dictate';
    } else {
      // V18 removes the Speak pill: dictation & incoming/outgoing voice history live under Monitor -> Voice.
      view.v13DrawerTab = 'alerts';
      view.v13AlertsFilter = 'voice';
    }
  } else if (opts.surfaceKind === 'agent' || view.v13AlertsOpen) {
    view.v13DrawerTab = 'alerts';
  } else if (opts.surfaceKind === 'ticker' && (opts.currentAmbientSlide === 'usage' || opts.currentAmbientSlide === 'speeds')) {
    view.v13DrawerTab = 'alerts';
    view.v13AlertsFilter = 'usage-speeds';
  } else {
    const fallback = view.v13DrawerTab && (includeSpeak || view.v13DrawerTab !== 'dictate')
      ? view.v13DrawerTab
      : 'control';
    view.v13DrawerTab = fallback;
  }

  advanceCaretSpin(view);
  return 'opened';
}

/** Logo click & Tab mode cycler:
 *  - V18 Telescoping Pill (3-pillar): Control -> Search -> Monitor (Speak removed from menu)
 *  - V17 Accordion Pill (4-pillar): Control -> Search -> Speak -> Monitor
 */
export function cycleV13Mode(
  view: View,
  currentActiveMode: V13DrawerTab | null,
  dismissAlertKey?: string | null,
): { target: V13CollapsedMode; expanded: boolean } {
  const includeSpeak = barLayoutIncludesSpeakPill(view);
  view.v13SettingsOpen = false;
  if (view.hdExpanded && !view.v13ContextCard) {
    const next = nextV13DrawerTab(view.v13DrawerTab, includeSpeak);
    view.v13DrawerTab = next;
    view.barPopover = null;
    if (next === 'search') {
      view.barMode = 'search';
      view.v13AlertsOpen = false;
    } else if (next === 'control') {
      view.barMode = 'wingsuit';
      view.v13AlertsOpen = false;
    } else if (next === 'dictate') {
      view.dictateReadyMode = true;
      view.barMode = 'dictate';
      view.v13AlertsOpen = false;
    } else {
      view.barMode = 'ticker';
      view.v13AlertsOpen = true;
    }
    return { target: next, expanded: true };
  }

  if (view.v13ContextCard) {
    view.v13ContextCard = null;
    advanceCaretSpin(view);
  }
  view.barPopover = null;
  const cur: V13CollapsedMode = currentActiveMode ?? 'idle';
  const next = nextV13CollapsedMode(cur, includeSpeak);
  if (next === 'idle') {
    view.barMode = 'ticker';
    view.v13AlertsOpen = false;
    if (dismissAlertKey) view.alertDismissedId = dismissAlertKey;
  } else if (next === 'search') {
    view.barMode = 'search';
    view.v13AlertsOpen = false;
  } else if (next === 'control') {
    view.barMode = 'wingsuit-input';
    view.v13AlertsOpen = false;
  } else if (next === 'dictate') {
    view.dictateReadyMode = true;
    view.barMode = 'dictate';
    view.v13AlertsOpen = false;
  } else {
    view.barMode = 'ticker';
    view.v13AlertsOpen = true;
  }
  return { target: next, expanded: false };
}
