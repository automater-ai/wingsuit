// SPDX-License-Identifier: MPL-2.0
// Boot: fetch the state, follow the host's state event, render, wire the
// controls. Without the Tauri bridge (a plain browser on the Vite dev server)
// it renders the fixture named by `?board=` instead. As the bar it measures
// itself for the host and reports pointer and key activity.

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import {
  DEFAULT_SETTINGS_VERSION,
  HOTKEY_ACTION_EVENT,
  isSettingsVersion,
  SETTINGS_TAB_EVENT,
  SETTINGS_WINDOW_EVENT,
  STATE_EVENT,
  type BarActivity,
  type ChatProviderId,
  type CommandName,
  type Commands,
  type DefaultHotkeyAction,
  type Destination,
  type DictationOrigin,
  type DictionaryKind,
  type LiteOpenTab,
  type MiniBarLayout,
  type MiniSmartVoiceRouting,
  type MiniState,
  type PasteOutcome,
  type SearchScope,
  type SettingsPatch,
  type SettingsWindowState,
  type Take,
  type UsageProviderId,
  type VoiceLens,
  type WingsuitAgentDot,
  type WingsuitPreviewFrame,
} from './contracts/ipc';
import {
  advanceCaretSpin,
  answerAsk,
  askOf,
  canEnableJev,
  canStartWingsuitLive,
  controlAsk,
  clampWatchtowerIndex,
  clearActivityProjections,
  closeAnsweredCard,
  createHorizonExpandController,
  createMicController,
  createSearchSequenceGuard,
  cycleSearchFilter,
  cycleV13Mode,
  deriveActiveRunId,
  filterSearchHits,
  followSelectedAi,
  forgetWords,
  gateWatchtowerReply,
  gateWingsuitUtterance,
  isJevEffectivelyEnabled,
  isWingsuitWorking,
  isWithinCatchPadLimit,
  isTooSoon,
  isWithinSnippetLimit,
  isWorkingCardOpen,
  nextWatchtowerIndexAfterReply,
  normalizeAppProcessStem,
  inAskText,
  noteOnScreen,
  openAsk,
  replyAsk,
  replyDraft,
  resolveEffectiveLens,
  resolvePinnedAppLens,
  resolveTablistKey,
  resolveWingsuitTargetArgs,
  shouldIgnoreEscape,
  showUndeliveredReply,
  SNIPPET_MAX_BYTES,
  sortWatchtowerDots,
  stepWatchtowerSelection,
  stripPress,
  toggleV13Expand,
  typeReply,
  utf8ByteLength,
  type AskAnswer,
} from './bar-logic';
import { markCutText, matches, renderKey, updateChildren } from './dom-patch';
import {
  BOARDS,
  FIXTURE_NOW,
  isBoardName,
  previewSettingsLayout,
  SAMPLE_V13_NEWS,
  SAMPLE_V13_SPEEDS,
  SAMPLE_V13_USAGE,
  SAMPLE_V13_WINGSUIT,
  type Board,
} from './fixtures';
import { shortcutRecorder, type ShortcutCapture } from './shortcut';
import {
  activeAgentSpeech,
  activeBarPopover,
  activeWingsuitReply,
  attentionBossDots,
  BAR_MAX_WIDTH,
  BAR_MIN_WIDTH,
  BAR_MIN_WIDTH_MINIMAL,
  bossAlertDot,
  bossAlertKey,
  buildAmbientFlashItems,
  buildBarSearchHits,
  computeBarHeightCap,
  computeBarSize,
  drawerPages,
  isV13ShellLayout,
  renderApp,
  resolveBarLayout,
  resolveBarMode,
  resolveBarSurface,
  resolveBarWidth,
  type BarMode,
  type BarPopover,
  type ControlsTab,
  type HorizonSearchFilter,
  type MiniThemePref,
  type SearchChatPreview,
  type SearchHit,
  type ShowcaseTab,
  type Tab,
  type TapeFilter,
  type V13AlertsFilter,
  type V13DrawerTab,
  type V13SettingsTab,
  type View,
} from './ui/app';
import {
  availableV13AmbientSlides,
  buildQaAnswerPayload,
  collectAiSummaries,
  currentV13AmbientSlide,
  formatQaSubmission,
  isQuestionDot,
  isV13SurfaceExpanded,
  resolveV13ActiveMode,
  resolveV13DrawerTab,
  splitOptionPreviewText,
} from './ui/v13';
import { isSuperAdminEligible } from './ui/inline-settings';
import { backToChats, beginChatDetail, emptyChatsView, type ChatProviderFilter } from './ui/chats';
import { emptyPaletteState, flattenPaletteItems, localSearchFallback, type PaletteItem } from './ui/palette';
import { catchPadStatusInfo } from './ui/popovers';
import { isSettingsSection, settingsParent } from './ui/settings';
import { errorSentence } from './ui/parts';
import { toggleUsagePick } from './ui/usage';
import { installSharedLook, refreshSharedLook, stampSharedLook } from './shared-look';
import { stateGate } from './state-gate';
import { controlPicture } from './control-picture';

const HISTORY_LIMIT = 200;
/** A command's state reply never overwrites a newer state event. */
const replies = stateGate();
const hasHost = '__TAURI_INTERNALS__' in window;
const isSettingsWindow = new URLSearchParams(location.search).get('window') === 'settings';
const root = document.getElementById('app') as HTMLElement;
/** The fixtures' relative times are measured from their own clock. */
const clock = hasHost ? () => Date.now() : () => FIXTURE_NOW;

let view: View;
/** The Settings hotkey recorder, new for each capture. */
let recorder = shortcutRecorder('windows');
/** CSS size for the last reported strip or drawer. */
let reportedSize = '';
let nextSize: { width?: number; height: number; drawer: boolean } | undefined;
let sendingSize = false;
let workHeight = 0;
let pageBody: HTMLElement | null = null;
let pageIndex = 0;
let pageLayoutKey = '';
let pages: ReturnType<typeof drawerPages> = [];
const sizeObserver = new ResizeObserver(sizeWindow);
let focusAfterResize: string | undefined;
let pointerInside = false;
let leftShell = false;
let keyboardNavigation = false;
let folderPickers = 0;
let returnTimer: number | undefined;
const RETURN_DELAY_MS = 700;
let hoverEnterTimer: number | undefined;
let hoverLeaveTimer: number | undefined;
let tickerTimer: number | undefined;
const TICKER_CYCLE_MS = 6_000;
const V13_AMBIENT_CYCLE_MS = 7_500;
const V13_IDLE_TUCK_MS = 7_000;
const V13_SIBLING_TUCK_MS = 3_500;
let v13PillTuckTimer: number | undefined;
let pillPointerInside = false;
const SEARCH_HISTORY_KEY = 'mini_v13_search_history';
let lastV13ExpandedState: boolean | null = null;
let ambientIdleTimer: number | undefined;
let ambientFadeTimer: number | undefined;
let ambientClearTimer: number | undefined;
let ambientCycleIndex = 0;
const AMBIENT_IDLE_DELAY_MS = 10_000;
const AMBIENT_VISIBLE_MS = 4_200;
const AMBIENT_FADE_OUT_MS = 380;
let copiedTimer: number | undefined;
let pasteTimer: number | undefined;
const COPIED_FLASH_MS = 1_600;
const searchGuard = createSearchSequenceGuard();
let barSearchDebounce: number | undefined;
let activityRequest = 0;
let chatsRequest = 0;
let chatsDebounce: number | undefined;
let paletteRequest = 0;
let paletteDebounce: number | undefined;
let noteSaving = false;
/** Element currently holding pointer capture for a Walkie-Talkie PTT gesture. */
let pttCaptureEl: HTMLElement | null = null;
/** >4px drag-guard on strip so dragging the pill never accidentally focuses Search. */
let stripDragStart: { x: number; y: number; canMove: boolean } | null = null;
let stripDragMoved = false;
/** >260ms hold gesture on any Wingsuit trigger starts Wingsuit voice directly. */
let wsHoldTimer: number | undefined;
let wsHoldPointerId: number | null = null;
let wsHoldTriggered = false;
let wsHoldStart: { x: number; y: number } | null = null;
/** Active side-edge horizontal drag resize session on `.hd-resize-handle`. */
interface HorizontalResizeSession {
  edge: 'left' | 'right';
  pointerId: number;
  handleEl: HTMLElement;
  startScreenX: number;
  startWidth: number;
  currentWidth: number;
  currentHeight: number;
}
let horizontalResize: HorizontalResizeSession | null = null;
let horizontalResizeSending = false;
let horizontalResizeQueued: { width: number; height: number; anchorEdge: 'left' | 'right'; commit: boolean } | null = null;
const THEME_STORAGE_KEY = 'mini_theme_mode';
let lastRecordedRunStage: string | null = null;
let lastStageChangedAt = 0;

function readSavedThemePref(): MiniThemePref {
  try {
    const raw = window.localStorage.getItem(THEME_STORAGE_KEY);
    if (raw === 'dark' || raw === 'light' || raw === 'auto') return raw;
  } catch {
    // Ignore storage restriction.
  }
  return 'dark';
}

function readV13SearchHistory(): { query: string; atMs: number }[] {
  try {
    const raw = window.localStorage.getItem(SEARCH_HISTORY_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter((x): x is { query: string; atMs: number } =>
        Boolean(x && typeof x.query === 'string' && x.query.trim() && typeof x.atMs === 'number'),
      )
      .slice(0, 6);
  } catch {
    return [];
  }
}

function recordV13SearchHistory(query: string): void {
  const trimmed = query.trim();
  if (!trimmed || !view) return;
  const existing = (view.v13SearchHistory ?? []).filter(
    (item) => item.query.toLowerCase() !== trimmed.toLowerCase(),
  );
  const next = [{ query: trimmed, atMs: clock() }, ...existing].slice(0, 6);
  view.v13SearchHistory = next;
  try {
    window.localStorage.setItem(SEARCH_HISTORY_KEY, JSON.stringify(next));
  } catch {
    // Ignore storage restriction.
  }
}

function applyLocalTheme(pref: MiniThemePref, followCore: boolean): void {
  if (followCore) return;
  const resolved = pref === 'auto'
    ? (window.matchMedia?.('(prefers-color-scheme: light)').matches ? 'light' : 'dark')
    : pref;
  document.documentElement.dataset.miniMode = resolved;
}

const hdExpandController = createHorizonExpandController({
  getView: () => view,
  isPointerInside: () => pointerInside,
  render: () => render(),
  setTimer: (cb, ms) => window.setTimeout(cb, ms),
  clearTimer: (h) => window.clearTimeout(h as number),
});

function isProtectedEditorActive(): boolean {
  const active = document.activeElement;
  if (!(active instanceof HTMLElement) || !root.contains(active)) return false;
  return active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement;
}

function ensureLiveV13BarState(state: MiniState, layoutOverride?: MiniBarLayout): MiniState {
  if (!hasHost || isSettingsWindow) return state;
  const layout = layoutOverride ?? state.settings.barLayout ?? 'ambient-dock';
  if (!isV13ShellLayout(layout) || state.bar) return state;
  return {
    ...state,
    bar: {
      content: state.phase === 'listening' || state.phase === 'transcribing' ? 'take' : 'home',
      stage: 'press',
      countdown: null,
      fading: false,
    },
  };
}

function render(): void {
  if (hasHost && view.windowKind !== 'settings' && isV13ShellLayout(resolveBarLayout(view)) && !view.state.bar) {
    view.state = ensureLiveV13BarState(view.state, resolveBarLayout(view));
    view.stripMenu = false;
  }
  view.now = clock();
  followControl();
  document.title = view.windowKind === 'settings'
    ? (view.state.official ? 'Automater Mini Settings' : 'Mini Settings')
    : (view.state.official ? 'Automater Mini' : 'Mini (community build)');
  if (view.windowKind === 'settings') {
    document.documentElement.dataset.miniWindow = 'settings';
  } else {
    delete document.documentElement.dataset.miniWindow;
  }
  // Mini's own accent, palette & corner geometry; a followed Core look still wins over accent.
  document.documentElement.dataset.miniAccent = view.state.settings.accent ?? 'mint';
  document.documentElement.dataset.miniColorStyle = view.state.settings.colorStyle ?? 'deep-navy';
  document.documentElement.dataset.miniCorners = view.state.settings.cornerStyle ?? 'subtle';
  document.documentElement.dataset.miniSubnavStyle = view.state.settings.subnavStyle ?? 'soft-wash';
  document.documentElement.dataset.miniIdlePillStyle = view.state.settings.idlePillStyle ?? 'small-icons';
  document.documentElement.dataset.miniDensity = view.state.settings.density ?? 'balanced';
  document.documentElement.dataset.miniFontSize = view.state.settings.fontSize ?? 'medium';
  document.documentElement.dataset.miniBarLayout = view.state.settings.barLayout ?? 'ambient-dock';
  // Keep cumulative clockwise caret spin strictly synchronized with V18/V17 open/close transitions.
  if (view.state.bar && isV13ShellLayout(resolveBarLayout(view))) {
    const nowOpen = isV13SurfaceExpanded(view, resolveBarSurface(view));
    if (lastV13ExpandedState !== null && nowOpen !== lastV13ExpandedState) {
      const parity = Math.round((view.caretSpinDeg ?? 0) / 180) % 2;
      if ((parity === 1) !== nowOpen) {
        advanceCaretSpin(view);
      }
    } else if (lastV13ExpandedState === null && view.caretSpinDeg === undefined) {
      view.caretSpinDeg = nowOpen ? 180 : 0;
    }
    lastV13ExpandedState = nowOpen;
  } else {
    lastV13ExpandedState = null;
  }
  if (resolveBarWidth(view) < 340 && view.windowKind !== 'settings') {
    document.documentElement.dataset.miniNarrow = 'true';
  } else {
    delete document.documentElement.dataset.miniNarrow;
  }
  if (view.state.settings.lessProminent === true) {
    document.documentElement.dataset.miniSubtle = 'true';
  } else {
    delete document.documentElement.dataset.miniSubtle;
  }
  if (view.state.settings.minimalMode === true && view.windowKind !== 'settings') {
    document.documentElement.dataset.miniMinimal = 'true';
  } else {
    delete document.documentElement.dataset.miniMinimal;
  }
  applyLocalTheme(view.themePref ?? 'dark', view.state.settings.followCoreLook === true);
  const editing = isProtectedEditorActive();
  if (view.state.bar?.content === 'agent' && view.state.bar.agent && editing) {
    view.editorProtectsSurface = true;
    view.deferredAgentCaption = view.state.bar.agent;
  } else if (!editing || view.state.bar?.content !== 'agent') {
    view.editorProtectsSurface = false;
    view.deferredAgentCaption = null;
  }
  const html = renderApp(view);
  const template = document.createElement('template');
  template.innerHTML = html;
  const focused = document.activeElement;
  const inside = focused instanceof HTMLElement && root.contains(focused);
  updateChildren(root, template.content);
  noteOnScreen(view, root, performance.now());
  if (focusAfterResize && document.getElementById(focusAfterResize)) {
    focus(focusAfterResize);
    focusAfterResize = undefined;
  } else if (inside && focused !== document.activeElement) {
    const key = renderKey(focused);
    const replacement = key && Array.from(root.querySelectorAll<HTMLElement>('[id], [data-action]'))
      .find((candidate) => matches(candidate, focused));
    if (replacement) replacement.focus({ preventScroll: true });
  }
  if (view.state.bar) delete root.dataset.folding;
  sizeWindow();
}

function setWorkHeight(height: number): void {
  const available = Math.floor(height);
  if (!Number.isFinite(available) || available <= 0 || available === workHeight) return;
  workHeight = available;
  root.style.setProperty('--work-height', `${available}px`);
  sizeWindow();
}

function watchWorkArea(): void {
  if (!hasHost) {
    const update = () => setWorkHeight(window.innerHeight);
    update();
    window.addEventListener('resize', update);
    return;
  }
  setWorkHeight(window.screen.availHeight);
  let refreshTimer: number | undefined;
  let revision = 0;
  const refresh = async () => {
    const request = ++revision;
    const windowHandle = getCurrentWindow();
    const [monitor, pos, size] = await Promise.all([
      call('mini_bar_monitor').catch(() => null),
      windowHandle.outerPosition().catch(() => null),
      windowHandle.outerSize().catch(() => null),
    ]);
    if (request !== revision) return;
    setWorkHeight(monitor?.workArea ? monitor.workArea.size.height / monitor.scaleFactor : window.screen.availHeight);
    if (monitor?.workArea && pos && size && view) {
      const barMidY = pos.y + size.height / 2;
      const areaMidY = monitor.workArea.position.y + monitor.workArea.size.height / 2;
      const anchoredBottom = barMidY >= areaMidY;
      if (view.barAnchoredBottom !== anchoredBottom) {
        view.barAnchoredBottom = anchoredBottom;
        const barMode = resolveBarMode(view);
        if (view.state.bar && (barMode === 'search' || barMode === 'wingsuit' || activeBarPopover(view) !== null)) render();
      }
    }
  };
  const moved = () => {
    window.clearTimeout(refreshTimer);
    refreshTimer = window.setTimeout(() => void refresh(), 80);
  };
  const windowHandle = getCurrentWindow();
  void windowHandle.onMoved(moved).catch(() => undefined);
  void windowHandle.onScaleChanged(moved).catch(() => undefined);
  window.addEventListener('focus', moved);
  void refresh();
}

/** Use the monitor height for page breaks, even if the last page is short. */
function fitPages(shell: HTMLElement): void {
  const region = shell.querySelector<HTMLElement>('.palette-results') ?? shell.querySelector<HTMLElement>('.main-panel:not(.is-chat)');
  const body = region?.querySelector<HTMLElement>(':scope > .page-content') ?? null;
  if (body !== pageBody) {
    if (pageBody) sizeObserver.unobserve(pageBody);
    if (body) sizeObserver.observe(body);
    pageBody = body;
    pageLayoutKey = '';
    pageIndex = 0;
  }
  const controls = region?.previousElementSibling;
  if (!region || !body || !(controls instanceof HTMLElement) || !workHeight) {
    root.removeAttribute('data-paged');
    pages = [];
    return;
  }

  const chromeHeight = () => shell.getBoundingClientRect().height - region.getBoundingClientRect().height;
  const rowGap = parseFloat(getComputedStyle(controls.parentElement!).rowGap) || 0;
  const pagerHeight = controls.offsetHeight ? controls.offsetHeight + rowGap : 0;
  const natural = Math.ceil(body.getBoundingClientRect().height);
  const needsPages = natural > Math.ceil(workHeight - chromeHeight() + pagerHeight);
  root.toggleAttribute('data-paged', needsPages);
  if (!needsPages) {
    pages = [];
    pageIndex = 0;
    pageLayoutKey = '';
    return;
  }
  const capacity = Math.max(1, Math.floor(workHeight - chromeHeight()));
  const key = `${body.offsetWidth}-${natural}-${capacity}`;
  if (key !== pageLayoutKey) {
    const origin = body.getBoundingClientRect().top;
    const rows = body.querySelectorAll('article, section, .card, .setting-row, .setting-tile, .project-row, .palette-item, [data-action="settings-section"]');
    const edges = Array.from(rows, row => Math.floor(row.getBoundingClientRect().top - origin)).sort((a, b) => a - b);
    pages = drawerPages(natural, capacity, edges);
    pageLayoutKey = key;
  }
  pageIndex = Math.min(pageIndex, pages.length - 1);
  const page = pages[pageIndex];
  root.style.setProperty('--page-height', `${page.height}px`);
  root.style.setProperty('--page-offset', `${-page.top}px`);
  const count = controls.querySelector<HTMLElement>('.page-count')!;
  const label = `${pageIndex + 1} / ${pages.length}`;
  if (count.textContent !== label) count.textContent = label;
  controls.querySelector('[data-action="page-previous"]')!.setAttribute('aria-disabled', String(pageIndex === 0));
  controls.querySelector('[data-action="page-next"]')!.setAttribute('aria-disabled', String(pageIndex === pages.length - 1));
}

function changePage(index: number): void {
  if (index < 0 || index >= pages.length || index === pageIndex) return;
  pageIndex = index;
  sizeWindow();
}

function turnPage(direction: number): void {
  const previous = pageIndex;
  changePage(pageIndex + direction);
  if (previous === pageIndex || !view.palette?.open || !pageBody) return;
  const area = pageBody.parentElement!.getBoundingClientRect();
  const options = Array.from(pageBody.querySelectorAll<HTMLElement>('.palette-item')).filter(option => {
    const row = option.getBoundingClientRect();
    return row.top >= area.top - 1 && row.bottom <= area.bottom + 1;
  });
  if (options.length && !options.some(option => option.classList.contains('is-active'))) {
    view.palette.activeIndex = Number(options[0].dataset.index);
    render();
  }
}

function revealOnPage(element: Element | null): void {
  if (!element || !pageBody?.contains(element) || !pages.length) return;
  const top = element.getBoundingClientRect().top - pageBody.getBoundingClientRect().top;
  const current = pages[pageIndex];
  if (top >= current.top - 1 && top + Math.min(element.getBoundingClientRect().height, 28) <= current.top + current.height + 1) return;
  const next = pages.findIndex(page => page.top > top + 1);
  changePage(next < 0 ? pages.length - 1 : Math.max(0, next - 1));
}

/** Serialize native requests so a slow resize cannot win after a newer tab selection. */
async function sendSize(): Promise<void> {
  if (sendingSize) return;
  sendingSize = true;
  try {
    while (nextSize) {
      const size = nextSize;
      nextSize = undefined;
      try { await call('mini_bar_size', size); }
      catch { reportedSize = ''; }
    }
  } finally { sendingSize = false; }
}

/** A matching text box gives the native editor its natural height and exposes
 * the caret line for paging, including while an IME has uncommitted text. */
function measureNote(note: HTMLTextAreaElement): void {
  const parts = note.nextElementSibling?.children;
  if (!parts || parts.length !== 3) return;
  const caret = note.selectionDirection === 'backward' ? note.selectionStart : note.selectionEnd;
  const before = note.value.slice(0, caret);
  const after = note.value.slice(caret);
  if (parts[0].textContent !== before) parts[0].textContent = before;
  if (parts[2].textContent !== after) parts[2].textContent = after;
}

function followNoteCaret(): void {
  const note = document.activeElement;
  if (!(note instanceof HTMLTextAreaElement) || note.id !== 'mini-note') return;
  sizeWindow();
  revealOnPage(note.nextElementSibling?.children[1] ?? null);
}

function sizeWindow(): void {
  const shell = root.firstElementChild;
  if (!view || view.windowKind === 'settings' || !(shell instanceof HTMLElement)) return;
  if (horizontalResize) return;
  markCutText(shell);
  const note = shell.querySelector<HTMLTextAreaElement>('#mini-note');
  if (note) measureNote(note);
  const live = root.querySelector('.follows-speech');
  if (live) live.scrollLeft = live.scrollWidth;
  const drawer = !view.state.bar;
  if (drawer) {
    root.style.setProperty('--bar-width', '504px');
    fitPages(shell);
    const height = Math.ceil(shell.getBoundingClientRect().height);
    const key = `drawer-${height}`;
    if (!hasHost || !height || reportedSize === key) return;
    reportedSize = key;
    nextSize = { height, drawer: true };
    void sendSize();
    return;
  }
  root.removeAttribute('data-paged');
  pages = [];
  const maxWork = workHeight > 50 ? workHeight - 24 : undefined;
  root.style.setProperty('--bar-max-cap', `${computeBarHeightCap(view, maxWork)}px`);
  const measured = Math.ceil(shell.getBoundingClientRect().height);
  const target = computeBarSize(view, measured, maxWork);
  root.style.setProperty('--bar-width', `${target.width}px`);
  const key = `bar-${target.width}x${target.height}`;
  if (!hasHost || reportedSize === key) return;
  reportedSize = key;
  nextSize = { width: target.width, height: target.height, drawer: false };
  void sendSize();
}

function resetTickerTimer(): void {
  window.clearInterval(tickerTimer);
  if (isSettingsWindow) return;
  const intervalMs = view && isV13ShellLayout(resolveBarLayout(view)) ? V13_AMBIENT_CYCLE_MS : TICKER_CYCLE_MS;
  tickerTimer = window.setInterval(() => {
    if (!view?.state.bar) return;
    if (activeBarPopover(view) !== null) return;
    const active = document.activeElement;
    if (active instanceof HTMLElement && root.contains(active) && active.matches('input, textarea, select')) return;

    if (isV13ShellLayout(resolveBarLayout(view))) {
      if (pointerInside) return;
      const surface = resolveBarSurface(view);
      if (isV13SurfaceExpanded(view, surface)) return;
      const activeMode = resolveV13ActiveMode(view, surface);
      if (activeMode === 'alerts' && view.v13AlertsOpen) {
        if (view.state.usage.readings.length > 0) {
          view.v13MonitorSlide = ((view.v13MonitorSlide ?? 0) + 1) % 2;
          render();
        }
        return;
      }
      if (activeMode !== null) return;
      if (surface.kind !== 'ticker') return;
      const slides = availableV13AmbientSlides(view);
      if (slides.length <= 1) return;
      view.v13AmbientIndex = ((view.v13AmbientIndex ?? 0) + 1) % slides.length;
      render();
      return;
    }

    if (resolveBarMode(view) !== 'ticker') return;
    const next = ((view.tickerIndex ?? 0) + 1) % 4;
    view.tickerIndex = next;
    view.tickerManual = true;
    if (next === 0 && (view.state.newsHeadlines?.length ?? 0) > 1) {
      view.newsIndex = ((view.newsIndex ?? 0) + 1) % view.state.newsHeadlines!.length;
    }
    render();
  }, intervalMs);
}

function flashCopied(id: string): void {
  window.clearTimeout(copiedTimer);
  view.copiedFeedback = id;
  render();
  copiedTimer = window.setTimeout(() => {
    if (view && view.copiedFeedback === id) {
      view.copiedFeedback = null;
      render();
    }
  }, COPIED_FLASH_MS);
}

function flashPasteOutcome(id: string, outcome: PasteOutcome): void {
  window.clearTimeout(pasteTimer);
  view.pasteFeedback = { id, outcome };
  render();
  pasteTimer = window.setTimeout(() => {
    if (view && view.pasteFeedback?.id === id) {
      view.pasteFeedback = null;
      render();
    }
  }, COPIED_FLASH_MS);
}

function holdOpen(): boolean {
  const editing = document.activeElement?.matches('input, textarea, select, [contenteditable="true"]');
  const ws = view.state.wingsuit;
  const wsLive = Boolean(ws?.livePhase && ws.livePhase !== 'off');
  const wsDriving = ws?.mode === 'drive' && Boolean(view.wingsuitBusy || ws?.runStage || wsLive);
  const wsActive = Boolean(
    !wsDriving
    && (view.wingsuitBusy
      || ws?.runStage
      || wsLive
      || ws?.voicePhase === 'listening'
      || ws?.voicePhase === 'transcribing'),
  );
  return Boolean(folderPickers || view.capturingHotkey || view.confirmSettingsAction || view.dictionaryBusy
    || activeBarPopover(view) !== null || wsActive || (document.hasFocus() && (keyboardNavigation || editing)));
}

function cancelReturn(): void {
  window.clearTimeout(returnTimer);
  if (root.dataset.folding === 'auto') delete root.dataset.folding;
}

function clearAmbientTimers(): void {
  window.clearTimeout(ambientIdleTimer);
  window.clearTimeout(ambientFadeTimer);
  window.clearTimeout(ambientClearTimer);
  ambientIdleTimer = undefined;
  ambientFadeTimer = undefined;
  ambientClearTimer = undefined;
}

function clearAmbientFlash(reRender = false): void {
  clearAmbientTimers();
  if (!view?.ambientFlash && !view?.ambientFlashPhase) return;
  view.ambientFlash = null;
  view.ambientFlashPhase = undefined;
  if (reRender) render();
}

function canShowAmbientFlash(): boolean {
  if (isSettingsWindow || !view?.state.bar) return false;
  if (pointerInside) return false;
  if (resolveBarLayout(view) !== 'command-pills') return false;
  if (resolveBarSurface(view).kind !== 'ticker') return false;
  if (isProtectedEditorActive()) return false;
  return true;
}

function scheduleAmbientFlash(): void {
  if (isSettingsWindow || !view) return;
  window.clearTimeout(ambientIdleTimer);
  ambientIdleTimer = undefined;
  if (!canShowAmbientFlash() || view.ambientFlash) return;
  ambientIdleTimer = window.setTimeout(() => {
    ambientIdleTimer = undefined;
    if (!canShowAmbientFlash()) return;
    const items = buildAmbientFlashItems(view);
    if (items.length === 0) {
      scheduleAmbientFlash();
      return;
    }
    const item = items[ambientCycleIndex % items.length];
    ambientCycleIndex = (ambientCycleIndex + 1) % items.length;
    view.ambientFlash = item;
    view.ambientFlashPhase = 'in';
    render();
    ambientFadeTimer = window.setTimeout(() => {
      ambientFadeTimer = undefined;
      if (!view?.ambientFlash) return;
      view.ambientFlashPhase = 'out';
      render();
      ambientClearTimer = window.setTimeout(() => {
        ambientClearTimer = undefined;
        if (!view?.ambientFlash) return;
        view.ambientFlash = null;
        view.ambientFlashPhase = undefined;
        render();
        scheduleAmbientFlash();
      }, AMBIENT_FADE_OUT_MS);
    }, AMBIENT_VISIBLE_MS);
  }, AMBIENT_IDLE_DELAY_MS);
}

function clearV13PillTuck(): void {
  window.clearTimeout(v13PillTuckTimer);
  v13PillTuckTimer = undefined;
}

function scheduleV13PillTuck(resetVisible = false): void {
  clearV13PillTuck();
  if (!view?.state.bar || view.windowKind === 'settings') return;
  if (!isV13ShellLayout(resolveBarLayout(view))) return;
  if (resetVisible) {
    view.v13IdleTucked = false;
    view.v13SiblingsTucked = false;
  }
  if (pillPointerInside) return;
  const surface = resolveBarSurface(view);
  const activeMode = resolveV13ActiveMode(view, surface);
  const isExpanded = isV13SurfaceExpanded(view, surface);
  if (activeMode === null && !isExpanded) {
    if (view.v13IdleTucked) return;
    v13PillTuckTimer = window.setTimeout(() => {
      v13PillTuckTimer = undefined;
      if (!view?.state.bar || pillPointerInside) return;
      const curSurf = resolveBarSurface(view);
      if (resolveV13ActiveMode(view, curSurf) === null && !isV13SurfaceExpanded(view, curSurf)) {
        view.v13IdleTucked = true;
        render();
      }
    }, V13_IDLE_TUCK_MS);
  } else if (activeMode !== null) {
    if (view.v13SiblingsTucked) return;
    v13PillTuckTimer = window.setTimeout(() => {
      v13PillTuckTimer = undefined;
      if (!view?.state.bar || pillPointerInside) return;
      const curSurf = resolveBarSurface(view);
      if (resolveV13ActiveMode(view, curSurf) !== null) {
        view.v13SiblingsTucked = true;
        render();
      }
    }, V13_SIBLING_TUCK_MS);
  }
}

function enterShell(): void {
  window.clearTimeout(hoverLeaveTimer);
  window.clearTimeout(hoverEnterTimer);
  hoverEnterTimer = undefined;
  if (view?.ambientFlash) clearAmbientFlash(true);
  else clearAmbientTimers();
  if (pointerInside) return;
  pointerInside = true;
  leftShell = false;
  cancelReturn();
  barActivity('hover');
}

function leaveShell(event: PointerEvent): void {
  pointerInside = false;
  pillPointerInside = false;
  window.clearTimeout(hoverEnterTimer);
  window.clearTimeout(hoverLeaveTimer);
  hoverEnterTimer = undefined;
  hdExpandController.onPointerLeave();
  scheduleAmbientFlash();
  scheduleV13PillTuck(false);
  if (leftShell || event.pointerType === 'touch' || event.buttons) return;
  leftShell = true;
  scheduleReturn();
}

function scheduleReturn(): void {
  cancelReturn();
  if (leftShell && view && (!view.state.bar || view.stripMenu) && !holdOpen()) {
    returnTimer = window.setTimeout(() => void returnToStrip(true), RETURN_DELAY_MS);
  }
}

/** `keyboard`: the strip takes it, so that it can be used without a mouse. */
async function returnToStrip(automatic: boolean, keyboard = !automatic): Promise<void> {
  if ((automatic && (!leftShell || holdOpen())) || root.dataset.folding) return;
  if (!view.state.bar) {
    const intent = automatic ? 'auto' : 'manual';
    root.dataset.folding = intent;
    const fold = root.querySelector('.is-drawer')?.getAnimations().find(
      animation => 'animationName' in animation && animation.animationName === 'drawer-close',
    );
    try { await fold?.finished; } catch { return; } // A pointer return reverses the fold.
    if (root.dataset.folding !== intent) return;
    if (automatic && (!leftShell || holdOpen())) {
      delete root.dataset.folding;
      return;
    }
  }
  if (view.chats) view.chats.detailRequest = null;
  view.stripMenu = false;
  view.quickOpen = false;
  view.usagePopover = undefined;
  if (view.palette) view.palette.open = false;
  setCapture(false);
  if (view.state.bar) {
    render();
    if (keyboard) focus('strip-menu');
  } else {
    barActivity(keyboard ? 'compact' : 'leave', keyboard ? 'strip-menu' : undefined);
  }
}

/** Pointer or key activity, told only while the window is the bar (and
 * pointer activity only while the countdown runs). */
function barActivity(kind: BarActivity, focusId?: string): void {
  const bar = view?.state.bar;
  if (!view || (!bar && kind !== 'compact' && kind !== 'leave')) return;
  if (kind === 'open' && isV13ShellLayout(resolveBarLayout(view))) return;
  if ((kind === 'hover' || kind === 'pointer') && (!bar?.countdown || bar.content !== 'take')) return;
  if (focusId) focusAfterResize = focusId;
  if (hasHost) {
    void call('mini_bar_activity', { kind }).catch(() => {
      focusAfterResize = undefined;
      delete root.dataset.folding;
    });
  } else if (kind === 'open' || kind === 'compact' || kind === 'leave') {
    view.state = { ...view.state, bar: kind === 'open' ? null : {
      content: ['listening', 'transcribing'].includes(view.state.phase) ? 'take' : 'home',
      stage: 'press', countdown: null, fading: false,
    } };
    render();
  }
}

async function call<C extends CommandName>(command: C, args?: Commands[C][0]): Promise<Commands[C][1]> {
  if (!hasHost) throw 'no_host';
  return invoke<Commands[C][1]>(command, args ?? {});
}

/** A silent failure, such as a closed folder picker, clears the status line. */
function commandFailure(error: unknown): string | null {
  return errorSentence(error instanceof Error ? error.message : String(error)) || null;
}

async function run<C extends CommandName>(command: C, args?: Commands[C][0]): Promise<Commands[C][1] | undefined> {
  const picker = command === 'mini_models_dir_pick' || command === 'mini_hooks_add_project';
  if (picker) folderPickers++;
  try {
    const result = await call(command, args);
    if (view.failure) {
      view.failure = null;
      render();
    }
    return result;
  } catch (error) {
    view.failure = commandFailure(error);
    render();
    return undefined;
  } finally {
    if (picker) {
      folderPickers--;
      scheduleReturn();
    }
  }
}

async function refreshHistory(): Promise<void> {
  const request = ++activityRequest;
  const recent = await run('mini_activity_recent', { limit: HISTORY_LIMIT });
  if (!recent || request !== activityRequest) return;
  view.history = recent.takes;
  view.agents = recent.agents;
  render();
}

async function setSettings(patch: SettingsPatch): Promise<void> {
  if (!hasHost) {
    if (patch.settingsVersion) {
      const url = new URL(location.href);
      url.searchParams.set('layout', patch.settingsVersion);
      window.history.replaceState(window.history.state, '', url);
    }
    view.state = { ...view.state, settings: { ...view.state.settings, ...patch } };
    view.failure = null;
    render();
    return;
  }
  const mark = replies.mark();
  const state = await run('mini_set_settings', { patch });
  if (state && replies.fresh(mark)) {
    view.state = state;
    render();
  }
}

function takeText(id: string): string | undefined {
  const fromHistory = [view.state.lastResult, ...view.history].find((take): take is Take => take?.id === id)?.text;
  if (fromHistory !== undefined) return fromHistory;
  if (view.state.lastTakeId === id && view.state.lastTakePreview) return view.state.lastTakePreview;
  return undefined;
}

/** The copy command, for a document without the focus (the bar), where
 * the clipboard API refuses. */
function copyByCommand(text: string): boolean {
  const put = (event: ClipboardEvent) => {
    event.clipboardData?.setData('text/plain', text);
    event.preventDefault();
  };
  document.addEventListener('copy', put);
  try {
    return document.execCommand('copy');
  } finally {
    document.removeEventListener('copy', put);
  }
}

async function copy(text: string): Promise<boolean> {
  if (hasHost) {
    try {
      const ok = await call('mini_copy_text', { text });
      if (ok) return true;
    } catch {
      // Fall back to webview clipboard below if host copy command is unavailable.
    }
  }
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (error) {
    if (copyByCommand(text)) return true;
    view.failure = errorSentence(error instanceof Error ? error.message : String(error));
    render();
    return false;
  }
}

function focus(id: string): void {
  document.getElementById(id)?.focus();
}

function closeQuickMenu(): void {
  if (!view.quickOpen) return;
  view.quickOpen = false;
  render();
  focus('quick-toggle');
}

function setCapture(active: boolean): void {
  if (view.capturingHotkey === active) return;
  view.capturingHotkey = active;
  if (hasHost) void run('mini_hotkey_recording', { active });
}

function chatsState() {
  return (view.chats ??= emptyChatsView());
}

function paletteState() {
  return (view.palette ??= emptyPaletteState());
}

function isChatProviderFilter(value: string | undefined): value is ChatProviderFilter {
  return value === 'all' || value === 'claude-code' || value === 'codex' || value === 'gemini' || value === 'grok' || value === 'grok-bot';
}

function isSearchScope(value: string | undefined): value is SearchScope {
  return value === 'all' || value === 'chats' || value === 'takes' || value === 'agents' || value === 'actions';
}

async function loadChatsList(append = false, cursor: number | null = null): Promise<void> {
  const chats = chatsState();
  if (!hasHost) {
    render();
    return;
  }
  const req = ++chatsRequest;
  chats.loading = true;
  render();
  const res = await run('mini_chats_list', {
    query: chats.query.trim() || null,
    provider: chats.provider === 'all' ? null : (chats.provider satisfies ChatProviderId),
    project: null,
    limit: 20,
    cursor: append ? cursor : null,
  });
  if (req !== chatsRequest) return;
  chats.loading = false;
  if (res) {
    chats.hits = append ? [...chats.hits, ...res.hits] : res.hits;
    chats.nextCursor = res.nextCursor;
  }
  render();
}

async function openChatSession(sessionId: string, append = false, cursor: number | null = null): Promise<void> {
  const chats = chatsState();
  selectTab('chats');
  view.page = undefined;
  view.settingsSection = undefined;
  if (!hasHost) {
    render();
    return;
  }
  const finish = beginChatDetail(chats, append);
  render();
  try {
    const result = await call('mini_chats_get', {
      sessionId,
      level: 'full',
      around: null,
      cursor: append ? cursor : null,
      maxTokens: null,
    });
    if (!finish(result)) return;
    view.failure = null;
  } catch (error) {
    if (!finish()) return;
    view.failure = commandFailure(error);
  }
  render();
}

async function refreshChatsIndex(): Promise<void> {
  const chats = chatsState();
  if (!hasHost) return;
  chats.loading = true;
  render();
  const mark = replies.mark();
  const state = await run('mini_chats_refresh');
  if (state && replies.fresh(mark)) view.state = state;
  await loadChatsList(false, null);
}

async function runPaletteSearch(): Promise<void> {
  const palette = paletteState();
  if (!hasHost) {
    palette.result = localSearchFallback(palette.query, palette.scope, chatsState().hits, view.history, view.agents);
    palette.activeIndex = 0;
    palette.loading = false;
    render();
    return;
  }
  const req = ++paletteRequest;
  palette.loading = true;
  render();
  const res = await run('mini_search_everything', {
    query: palette.query,
    scope: palette.scope,
    limit: 8,
  });
  if (req !== paletteRequest) return;
  palette.loading = false;
  if (res) {
    palette.result = res;
    const total = flattenPaletteItems(res).length;
    palette.activeIndex = total > 0 ? Math.min(palette.activeIndex, total - 1) : 0;
  }
  render();
}

function openPalette(): void {
  if (view.windowKind !== 'settings' && isV13ShellLayout(resolveBarLayout(view))) {
    openBarSearch(false);
    return;
  }
  if (view.state.bar) {
    view.stripMenu = true;
    barActivity('open', 'palette-input');
  }
  setCapture(false);
  closeQuickMenu();
  view.usagePopover = undefined;
  const palette = paletteState();
  palette.open = true;
  palette.activeIndex = 0;
  render();
  const input = root.querySelector<HTMLInputElement>('#palette-input');
  if (input) {
    input.focus();
    input.select();
  }
  void runPaletteSearch();
}

function closePalette(): void {
  const palette = paletteState();
  if (!palette.open) return;
  palette.open = false;
  render();
}

function openWingsuitBar(toggle = false): void {
  const ws = view.state.wingsuit;
  const wsBusy = Boolean(ws && (
    ws.livePhase !== 'off'
    || ws.voicePhase === 'listening'
    || ws.voicePhase === 'transcribing'
    || Boolean(ws.runStage)
    || Boolean(view.wingsuitBusy)
  ));
  if (toggle && (view.hdExpanded || resolveBarMode(view) === 'wingsuit') && !wsBusy) {
    hdExpandController.onUserCollapse();
    view.barMode = 'ticker';
    view.barPopover = null;
    view.flightKeyOpen = false;
    view.wingsuitTyping = false;
    render();
    return;
  }
  window.clearTimeout(barSearchDebounce);
  searchGuard.invalidate();
  view.stripMenu = false;
  view.barPopover = null;
  view.flightKeyOpen = false;
  view.wingsuitHint = null;
  view.wingsuitTyping = false;
  view.barInlineError = null;
  view.searchQuery = '';
  view.searchResults = [];
  view.searchChatPreview = null;
  view.searchPeek = null;
  view.barMode = 'ticker';
  hdExpandController.onUserExpand();
  render();
}

function previewStopDictation(): void {
  const isPrivate = view.state.privateMode === true;
  const routedToPad = !isPrivate && view.state.padCaptureArmed === true;
  const spokenText = view.state.liveText || 'Ship the cohesive 504px pill redesign.';
  const newTake: Take = {
    id: `take-preview-${Date.now()}`,
    text: spokenText,
    at: new Date(clock()).toISOString(),
    engine: 'local',
    model: 'parakeet-tdt-0.6b-v3',
    inserted: !routedToPad,
    routedToPad,
    lens: resolveEffectiveLens(view.state),
  };
  let nextNote = view.state.settings.note;
  if (routedToPad) {
    const existing = nextNote.trimEnd();
    const candidate = existing ? `${existing}\n• ${spokenText.trim()}` : `• ${spokenText.trim()}`;
    if (isWithinCatchPadLimit(candidate)) nextNote = candidate;
  }
  if (!isPrivate) {
    view.history = [newTake, ...view.history];
  }
  view.state = {
    ...view.state,
    phase: 'result',
    lastResult: newTake,
    recentTakes: isPrivate ? (view.state.recentTakes ?? []) : [newTake, ...(view.state.recentTakes ?? [])].slice(0, 5),
    settings: { ...view.state.settings, note: nextNote },
    bar: { content: 'take', stage: 'done', countdown: { leftMs: 5000, totalMs: 5000 }, fading: false },
  };
  render();
}

const micController = createMicController({
  getView: () => view,
  startIpc: async (origin: DictationOrigin) => {
    if (!hasHost) {
      view.state = {
        ...view.state,
        phase: 'listening',
        elapsedMs: 1200,
        liveText: view.pttActive ? 'Hold to speak and release to paste' : 'Dictating directly inside Mini bar',
        liveTentative: '…',
        bar: { content: 'take', stage: 'press', countdown: null, fading: false },
      };
      render();
      return;
    }
    await call('mini_dictation_start', { origin });
  },
  stopIpc: () => {
    if (!hasHost) {
      previewStopDictation();
      return;
    }
    void run('mini_dictation_stop');
  },
  cancelIpc: () => {
    if (!hasHost) {
      view.state = {
        ...view.state,
        phase: 'idle',
        liveText: '',
        liveTentative: '',
        bar: { content: 'home', stage: 'press', countdown: null, fading: false },
      };
      return;
    }
    void run('mini_dictation_cancel');
  },
  formatError: commandFailure,
  render,
  setTimer: (cb, ms) => window.setTimeout(cb, ms),
  clearTimer: (handle) => window.clearTimeout(handle as number),
  onStartPrepared: () => {
    window.clearTimeout(barSearchDebounce);
    searchGuard.invalidate();
  },
});

function startBarDictation(ptt = false, origin: DictationOrigin = 'pill'): void {
  void micController.startDictation(ptt, origin);
}

function stopBarDictation(): void {
  micController.stopDictation();
}

function applySearchVoiceText(text: string, immediateRemote = true): void {
  window.clearTimeout(barSearchDebounce);
  searchGuard.invalidate();
  view.barMode = 'search';
  view.v13AlertsOpen = false;
  view.searchQuery = text;
  view.searchSelected = 0;
  view.searchChatPreview = null;
  view.searchPeek = null;
  const trimmed = text.trim();
  if (!trimmed) {
    view.searchResults = [];
    view.searchLoading = false;
    render();
  } else {
    if (immediateRemote && isV13ShellLayout(resolveBarLayout(view))) {
      view.v13ContextCard = null;
      view.hdExpanded = true;
      view.hdManualExpanded = true;
      view.v13DrawerTab = 'search';
    }
    const localRes = localSearchFallback(trimmed, 'all', chatsState().hits, view.history, view.agents);
    view.searchResults = buildBarSearchHits(trimmed, localRes, view);
    render();
    if (immediateRemote) {
      void runBarSearch();
    } else {
      barSearchDebounce = window.setTimeout(() => void runBarSearch(), 120);
    }
  }
  const input = root.querySelector<HTMLInputElement>('#bar-search-input');
  if (input && input.value !== text) {
    input.value = text;
  }
  const drawerInput = root.querySelector<HTMLInputElement>('#drawer-search-input');
  if (drawerInput && drawerInput.value !== text) {
    drawerInput.value = text;
  }
  if (immediateRemote) {
    input?.focus();
  }
}

function ensureRecentChatsLoaded(force = false): void {
  if (!hasHost) return;
  const chats = chatsState();
  if (chats.loading) return;
  if (!force && chats.hits.length > 0) return;
  void loadChatsList(false, null);
}

function sampleControlPreviewSvg(mode: 'screen' | 'app', appLabel: string): string {
  const safeLabel = appLabel.replace(/[<>&"']/gu, '');
  const svg = mode === 'app'
    ? `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 240">
        <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#0b1220"/><stop offset="100%" stop-color="#111b2e"/></linearGradient></defs>
        <rect width="640" height="240" fill="url(#bg)"/>
        <rect x="0" y="0" width="640" height="26" fill="#0f172a"/>
        <circle cx="16" cy="13" r="4.5" fill="#fb7185"/><circle cx="30" cy="13" r="4.5" fill="#fbbf24"/><circle cx="44" cy="13" r="4.5" fill="#34d399"/>
        <text x="64" y="17" fill="#94a3b8" font-family="ui-monospace,Consolas,monospace" font-size="11">${safeLabel} — wingsuit_live.rs</text>
        <rect x="0" y="26" width="124" height="214" fill="#09101d"/>
        <rect x="14" y="42" width="76" height="8" rx="4" fill="#334155"/><rect x="22" y="60" width="84" height="7" rx="3.5" fill="#34d399" opacity="0.75"/>
        <rect x="22" y="76" width="68" height="7" rx="3.5" fill="#475569"/><rect x="22" y="92" width="78" height="7" rx="3.5" fill="#475569"/>
        <rect x="22" y="108" width="60" height="7" rx="3.5" fill="#475569"/><rect x="14" y="132" width="72" height="8" rx="4" fill="#334155"/>
        <rect x="22" y="150" width="82" height="7" rx="3.5" fill="#38bdf8" opacity="0.6"/>
        <rect x="144" y="44" width="142" height="9" rx="4" fill="#60a5fa" opacity="0.85"/>
        <rect x="296" y="44" width="110" height="9" rx="4" fill="#34d399" opacity="0.75"/>
        <rect x="160" y="66" width="212" height="8" rx="4" fill="#cbd5e1" opacity="0.55"/>
        <rect x="160" y="84" width="290" height="8" rx="4" fill="#94a3b8" opacity="0.45"/>
        <rect x="176" y="102" width="184" height="8" rx="4" fill="#a78bfa" opacity="0.72"/>
        <rect x="176" y="120" width="256" height="8" rx="4" fill="#cbd5e1" opacity="0.48"/>
        <rect x="160" y="142" width="198" height="8" rx="4" fill="#34d399" opacity="0.65"/>
        <rect x="144" y="164" width="380" height="58" rx="8" fill="#070d18" stroke="#1e293b"/>
        <text x="158" y="185" fill="#34d399" font-family="ui-monospace,Consolas,monospace" font-size="11">✓ cargo test wingsuit_live — 8 passed, 0 failed</text>
        <text x="158" y="205" fill="#64748b" font-family="ui-monospace,Consolas,monospace" font-size="10.5">automater-core.exe · PID 103316 · 48 live capabilities</text>
      </svg>`
    : `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 240">
        <defs><linearGradient id="desk" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#091326"/><stop offset="55%" stop-color="#11223d"/><stop offset="100%" stop-color="#0c1a2e"/></linearGradient></defs>
        <rect width="640" height="240" fill="url(#desk)"/>
        <rect x="26" y="24" width="356" height="172" rx="10" fill="#0c1526" stroke="#334155" stroke-width="1.2"/>
        <rect x="26" y="24" width="356" height="22" rx="10" fill="#16233b"/>
        <circle cx="40" cy="35" r="3.5" fill="#fb7185"/><circle cx="52" cy="35" r="3.5" fill="#fbbf24"/><circle cx="64" cy="35" r="3.5" fill="#34d399"/>
        <rect x="44" y="60" width="146" height="8" rx="4" fill="#60a5fa" opacity="0.8"/>
        <rect x="44" y="78" width="268" height="7" rx="3.5" fill="#94a3b8" opacity="0.5"/>
        <rect x="44" y="94" width="224" height="7" rx="3.5" fill="#34d399" opacity="0.65"/>
        <rect x="44" y="114" width="312" height="62" rx="7" fill="#08101d"/>
        <rect x="398" y="34" width="216" height="156" rx="10" fill="#0f172a" stroke="#38bdf8" stroke-opacity="0.35" stroke-width="1.2"/>
        <rect x="414" y="54" width="96" height="8" rx="4" fill="#38bdf8" opacity="0.8"/>
        <rect x="414" y="72" width="166" height="7" rx="3.5" fill="#cbd5e1" opacity="0.45"/>
        <rect x="414" y="88" width="142" height="7" rx="3.5" fill="#cbd5e1" opacity="0.35"/>
        <rect x="414" y="112" width="180" height="58" rx="7" fill="#132238"/>
        <rect x="180" y="212" width="280" height="18" rx="9" fill="#0b1322" stroke="#334155" stroke-opacity="0.6"/>
        <circle cx="290" cy="221" r="4" fill="#34d399"/><circle cx="310" cy="221" r="4" fill="#60a5fa"/><circle cx="330" cy="221" r="4" fill="#a78bfa"/><circle cx="350" cy="221" r="4" fill="#fbbf24"/>
      </svg>`;
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

const drawerPicture = controlPicture(async (): Promise<WingsuitPreviewFrame> => {
  if (!hasHost) {
    const { targetScope, privateApp } = view.state.wingsuit!;
    const source = targetScope === 'private-app' ? 'app' : 'screen';
    const targetLabel = privateApp ?? 'Primary display';
    return { dataUrl: sampleControlPreviewSvg(source, targetLabel), width: 640, height: 240, source, targetLabel };
  }
  const frame = await call('mini_wingsuit_preview_frame');
  return frame.source === 'app' ? { ...frame, dataUrl: await windowAlone(frame.dataUrl) } : frame;
}, (frame, why) => {
  // Without a new one the last one stays, but not if Control cannot reach the app any more.
  if (frame || why !== 'wingsuit_preview_unavailable') view.v13ControlPreview = frame;
  view.v13ControlPreviewError = why;
  render();
});

/** The drawer shows what Control works in. A picture of anything else has to go at once. */
function followControl(): void {
  const ws = view.windowKind !== 'settings' && view.hdExpanded && view.v13DrawerTab === 'control' ? view.state.wingsuit : null;
  if (!drawerPicture.follow(ws ? `${ws.targetScope} ${ws.privateApp} ${ws.privateAppWindow}` : null)) return;
  view.v13ControlPreview = null;
  view.v13ControlPreviewError = null;
}

/** The picture of one app has black around the window. This is the window alone. */
// ponytail: a window that is black up to its edge is cut a little tighter.
async function windowAlone(dataUrl: string): Promise<string> {
  const image = new Image();
  image.src = dataUrl;
  await image.decode();
  const canvas = document.createElement('canvas');
  const [width, height] = [canvas.width, canvas.height] = [image.naturalWidth, image.naturalHeight];
  const pen = canvas.getContext('2d');
  if (!pen) return dataUrl;
  pen.drawImage(image, 0, 0);
  const dots = pen.getImageData(0, 0, width, height).data;
  let [left, top, right, bottom] = [width, height, 0, 0];
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const at = (y * width + x) * 4;
      if (dots[at] + dots[at + 1] + dots[at + 2] < 72) continue;
      [left, top, right, bottom] = [Math.min(left, x), Math.min(top, y), Math.max(right, x + 1), Math.max(bottom, y + 1)];
    }
  }
  if (right <= left) return dataUrl;
  [canvas.width, canvas.height] = [right - left, bottom - top];
  pen.drawImage(image, -left, -top);
  return canvas.toDataURL('image/png');
}

function openBarSearch(toggle = false): void {
  if (toggle && resolveBarMode(view) === 'search') {
    closeBarSearch();
    return;
  }
  clearAmbientFlash(false);
  window.clearTimeout(barSearchDebounce);
  searchGuard.invalidate();
  view.stripMenu = false;
  view.barPopover = null;
  view.hdExpanded = false;
  view.hdManualExpanded = false;
  view.wingsuitTyping = false;
  view.barInlineError = null;
  view.barMode = 'search';
  view.searchVoiceActive = false;
  view.searchQuery = '';
  view.searchResults = [];
  view.searchChatPreview = null;
  view.searchPeek = null;
  view.searchFilter = 'all';
  view.searchSelected = 0;
  view.searchLoading = false;
  ensureRecentChatsLoaded();
  focusAfterResize = 'bar-search-input';
  render();
  const focusSearch = () => {
    const input = root.querySelector<HTMLInputElement>('#bar-search-input');
    if (input) {
      input.focus();
      input.select();
    }
  };
  focusSearch();
  window.requestAnimationFrame(focusSearch);
}

function closeBarSearch(): void {
  window.clearTimeout(barSearchDebounce);
  window.clearTimeout(hoverEnterTimer);
  hoverEnterTimer = undefined;
  searchGuard.invalidate();
  const wasVoice = Boolean(view.searchVoiceActive);
  view.searchVoiceActive = false;
  if (wasVoice) {
    if (!hasHost) {
      if (view.state.wingsuit) {
        view.state = {
          ...view.state,
          wingsuit: { ...view.state.wingsuit, voicePhase: 'idle', voiceTranscript: '', voiceLevel: 0, voiceElapsedMs: 0, voiceError: null },
        };
      }
    } else {
      void run('mini_wingsuit_voice_cancel');
    }
  }
  view.barMode = 'ticker';
  view.barHovered = false;
  view.searchQuery = '';
  view.searchResults = [];
  view.searchChatPreview = null;
  view.searchPeek = null;
  view.searchFilter = 'all';
  view.searchSelected = 0;
  view.searchLoading = false;
  render();
  scheduleAmbientFlash();
}

function openBarWingsuitInput(toggle = false): void {
  if (toggle && resolveBarMode(view) === 'wingsuit-input') {
    closeBarWingsuitInput();
    return;
  }
  window.clearTimeout(barSearchDebounce);
  searchGuard.invalidate();
  view.stripMenu = false;
  view.barPopover = null;
  view.hdExpanded = false;
  view.hdManualExpanded = false;
  view.barInlineError = null;
  view.searchQuery = '';
  view.searchResults = [];
  view.searchChatPreview = null;
  view.searchPeek = null;
  view.barMode = 'wingsuit-input';
  view.wingsuitDraft = view.wingsuitDraft ?? '';
  focusAfterResize = 'bar-ws-input';
  render();
  const focusWs = () => {
    const input = root.querySelector<HTMLInputElement>('#bar-ws-input');
    if (input) {
      input.focus();
      input.select();
    }
  };
  focusWs();
  window.requestAnimationFrame(focusWs);
}

function closeBarWingsuitInput(): void {
  view.barMode = 'ticker';
  view.wingsuitDraft = '';
  view.wingsuitTyping = false;
  render();
}

function triggerWingsuitVoiceStart(): void {
  clearAmbientFlash(false);
  view.searchVoiceActive = false;
  const listening = view.state.wingsuit?.voicePhase === 'listening';
  view.wingsuitHint = null;
  view.failure = null;
  if (!hasHost) {
    if (listening) {
      previewPatchWingsuit({ voicePhase: 'idle', voiceTranscript: '', voiceLevel: 0, voiceElapsedMs: 0 });
      submitWingsuitUtterance('Briefly describe what is on my screen right now.');
    } else {
      previewPatchWingsuit({
        voicePhase: 'listening',
        voiceTranscript: 'What is on my screen right now',
        voiceLevel: 0.65,
        voiceElapsedMs: 1800,
        voiceError: null,
      });
    }
  } else if (listening) {
    void run('mini_wingsuit_voice_stop');
  } else {
    void run('mini_wingsuit_voice_start', { forSearch: false });
  }
}

function cancelWingsuitHold(): void {
  window.clearTimeout(wsHoldTimer);
  wsHoldTimer = undefined;
  wsHoldPointerId = null;
  wsHoldStart = null;
}

function normalizeControlsTab(value: string | undefined): ControlsTab | undefined {
  if (value === 'activity') return 'tape';
  if (value === 'apps') return 'lite';
  if (value === 'voice' || value === 'wingsuit' || value === 'tape' || value === 'mini' || value === 'lite') {
    return value;
  }
  return undefined;
}

function isControlsTab(value: string | undefined): value is ControlsTab {
  return value === 'voice' || value === 'wingsuit' || value === 'tape' || value === 'mini' || value === 'lite';
}

function isHorizonSearchFilter(value: string | undefined): value is HorizonSearchFilter {
  return value === 'all' || value === 'chats' || value === 'voice' || value === 'ais';
}

function isShowcaseTab(value: string | undefined): value is ShowcaseTab {
  return value === 'desk' || value === 'usage' || value === 'fleet' || value === 'voice';
}

function isVoiceLens(value: string | undefined): value is VoiceLens {
  return value === 'raw' || value === 'clean' || value === 'bullets' || value === 'email' || value === 'code';
}

function isLiteOpenTab(value: string | undefined): value is LiteOpenTab {
  return value === 'home' || value === 'usage' || value === 'search' || value === 'pro' || value === 'voice';
}

function isTapeFilter(value: string | undefined): value is TapeFilter {
  return value === 'all' || value === 'takes' || value === 'spoken';
}

function closeBarPopover(foldToStealth = false): void {
  setCapture(false);
  view.barPopover = null;
  view.flightKeyOpen = false;
  view.confirmSettingsAction = undefined;
  if (foldToStealth) {
    window.clearTimeout(hoverEnterTimer);
    hoverEnterTimer = undefined;
    view.barMode = 'ticker';
    view.barHovered = false;
    view.tickerManual = false;
  }
  render();
}

function mapControlsToInlineSettingsTab(tab?: ControlsTab): V13SettingsTab {
  if (tab === 'wingsuit' || tab === 'voice') return 'ai-voice';
  if (tab === 'lite') return 'apps';
  return 'general';
}

function openControlsPopover(tab?: ControlsTab, toggle = false): void {
  // Cohesive V18/V17 top-hat shell: Settings stays inline inside the 388px drawer
  // (swapping the secondary drawer view in-place instead of spawning a separate popup window).
  if (view.windowKind !== 'settings' && isV13ShellLayout(resolveBarLayout(view))) {
    if (hasHost && !view.state.bar) {
      view.state = ensureLiveV13BarState(view.state, resolveBarLayout(view));
    }
    const mapped = mapControlsToInlineSettingsTab(tab);
    if (toggle && view.v13SettingsOpen && (!tab || view.v13SettingsTab === mapped)) {
      view.v13SettingsOpen = false;
      view.v13KeyEditorOpen = false;
      render();
      return;
    }
    setCapture(false);
    cancelV13ClosingAnimation();
    if (!view.v13SettingsOpen) {
      view.v13SettingsReturnTab = resolveV13DrawerTab(view);
    }
    view.v13ContextCard = null;
    view.barPopover = null;
    view.barInlineError = null;
    view.v13SettingsOpen = true;
    view.v13SettingsTab = mapped;
    view.hdExpanded = true;
    view.hdManualExpanded = true;
    hdExpandController.onUserExpand();
    render();
    if (mapped === 'general') refreshSharedLook();
    return;
  }
  // Legacy non-V13 bar layouts still use the standalone 520 × 440 Settings pop-up window when native host is active.
  if (hasHost && view.windowKind !== 'settings') {
    setCapture(false);
    void call('mini_settings_open', { tab: tab ?? null, toggle })
      .then((isOpen) => {
        view.settingsWindowOpen = isOpen;
        if (isOpen) {
          // Collapse the always-on-top bar drawer/context card so it does not
          // occlude the centered standalone Settings window on desktop.
          view.v13ContextCard = null;
          hdExpandController.onUserCollapse();
          view.v13AlertsOpen = false;
          view.barPopover = null;
          view.searchChatPreview = null;
          if (view.barMode === 'search' || view.barMode === 'wingsuit' || view.barMode === 'wingsuit-input') {
            view.barMode = 'ticker';
          }
        }
        render();
      })
      .catch(() => {
        // Fallback if window creation fails unexpectedly
        view.barPopover = 'controls';
        view.controlsTab = tab ?? view.controlsTab ?? 'mini';
        render();
      });
    return;
  }
  if (view.windowKind === 'settings') {
    if (tab) {
      view.controlsTab = tab;
      render();
      if (tab === 'mini') refreshSharedLook();
      if (tab === 'tape' && hasHost) void refreshHistory();
    }
    return;
  }
  if (toggle && view.barPopover === 'controls' && (!tab || view.controlsTab === tab)) {
    closeBarPopover(false);
    return;
  }
  setCapture(false);
  view.stripMenu = false;
  view.confirmSettingsAction = undefined;
  view.searchChatPreview = null;
  view.barMode = 'ticker';
  view.barHovered = true;
  view.barPopover = 'controls';
  view.controlsTab = tab ?? view.controlsTab ?? 'mini';
  render();
  if (view.controlsTab === 'mini') refreshSharedLook();
  if (view.controlsTab === 'tape' && hasHost) void refreshHistory();
}

function openCatchPadPopover(toggle = false): void {
  if (toggle && view.barPopover === 'catch-pad') {
    closeBarPopover(false);
    return;
  }
  setCapture(false);
  view.stripMenu = false;
  view.barMode = 'ticker';
  view.barHovered = true;
  view.barPopover = 'catch-pad';
  focusAfterResize = 'bar-catch-pad';
  render();
  window.requestAnimationFrame(() => focus('bar-catch-pad'));
}

function openClipboardPopover(toggle = false): void {
  if (toggle && view.barPopover === 'clipboard') {
    closeBarPopover(false);
    return;
  }
  view.stripMenu = false;
  view.barHovered = true;
  view.barPopover = 'clipboard';
  render();
}

function openWatchtowerPopover(toggle = false): void {
  if (toggle && view.barPopover === 'watchtower') {
    closeBarPopover(false);
    return;
  }
  view.stripMenu = false;
  view.barHovered = true;
  view.barPopover = 'watchtower';
  view.watchtowerSelected = 0;
  view.watchtowerReplyDraft = '';
  const hasDots = (view.state.wingsuit?.bossDots?.length ?? 0) > 0;
  if (hasDots) focusAfterResize = 'wt-reply-input';
  render();
  if (hasDots) window.requestAnimationFrame(() => focus('wt-reply-input'));
  if (hasHost) void run('mini_wingsuit_refresh_watchtower');
}

function openUsagePopover(toggle = false): void {
  if (toggle && view.barPopover === 'usage') {
    closeBarPopover(false);
    return;
  }
  view.stripMenu = false;
  view.barMode = 'ticker';
  view.barHovered = true;
  view.barPopover = 'usage';
  render();
  if (hasHost) {
    const mark = replies.mark();
    void run('mini_usage_refresh').then((state) => {
      if (state && replies.fresh(mark)) {
        view.state = state;
        render();
      }
    });
  }
}

function openLiteShowcase(tab?: LiteOpenTab | null, toggle = false): void {
  if (!view.state.official || view.state.settings.hideLitePreview) return;
  if (toggle && view.barPopover === 'lite-showcase') {
    closeBarPopover(false);
    return;
  }
  view.stripMenu = false;
  view.barMode = 'ticker';
  view.barHovered = true;
  view.barPopover = 'lite-showcase';
  if (tab === 'usage') view.showcaseTab = 'usage';
  else if (tab === 'voice') view.showcaseTab = 'voice';
  else if (!view.showcaseTab) view.showcaseTab = 'desk';
  render();
}

function handleLitePortal(tab?: LiteOpenTab | null, sessionId?: string | null): void {
  if (!view.state.official) return;
  const presence = view.state.litePresence;
  if (presence === 'running' || presence === 'installed') {
    if (!hasHost) {
      closeBarPopover(true);
      return;
    }
    void call('mini_open_lite', { tab: tab ?? 'home', sessionId: sessionId ?? null })
      .then(() => {
        closeBarPopover(true);
      })
      .catch(() => {
        if (!view.state.settings.hideLitePreview) {
          openLiteShowcase(tab, false);
        }
      });
    return;
  }
  openLiteShowcase(tab, true);
}

function pasteTakeText(text: string, feedbackId?: string, onResolved?: (outcome: PasteOutcome) => void): void {
  if (!text.trim()) return;
  if (!hasHost) {
    void copy(text).then((ok) => {
      const outcome: PasteOutcome = ok ? 'copied' : 'failed';
      if (feedbackId) flashPasteOutcome(feedbackId, outcome);
      onResolved?.(outcome);
    });
    return;
  }
  void call('mini_paste_take', { text })
    .then((outcome: PasteOutcome) => {
      if (feedbackId) flashPasteOutcome(feedbackId, outcome);
      onResolved?.(outcome);
    })
    .catch((error) => {
      view.failure = commandFailure(error);
      if (feedbackId) flashPasteOutcome(feedbackId, 'failed');
      else render();
      onResolved?.('failed');
    });
}

function applyVoiceLens(lens: VoiceLens): void {
  if (!hasHost) {
    const latest = view.state.lastResult ?? view.state.recentTakes?.[0] ?? view.history[0];
    let updatedLast = view.state.lastResult;
    if (latest) {
      const sourceText = latest.dictionaryText ?? latest.rawText ?? latest.text;
      const formatted = lens === 'bullets'
        ? sourceText.split(/[,;.]+/u).map((s) => s.trim()).filter(Boolean).map((s) => `• ${s}`).join('\n') || sourceText
        : lens === 'code'
          ? `\`${sourceText.trim()}\``
          : lens === 'email'
            ? `Hi,\n\n${sourceText.trim()}\n\nThanks,`
            : lens === 'clean'
              ? sourceText.trim().replace(/^([a-z])/u, (m) => m.toUpperCase()).replace(/[^.!?]$/u, (m) => `${m}.`)
              : sourceText;
      updatedLast = { ...latest, text: formatted, dictionaryText: sourceText, rawText: latest.rawText ?? sourceText, lens };
      view.history = view.history.map((t) => (t.id === latest.id ? updatedLast! : t));
    }
    view.state = {
      ...view.state,
      lastResult: updatedLast,
      recentTakes: (view.state.recentTakes ?? []).map((t) => (updatedLast && t.id === updatedLast.id ? updatedLast : t)),
      effectiveLens: lens,
      settings: { ...view.state.settings, voiceLens: lens },
    };
    render();
    return;
  }
  const mark = replies.mark();
  void run('mini_reformat_last_take', { lens, repaste: false }).then((state) => {
    if (state && replies.fresh(mark)) {
      view.state = state;
      render();
    }
  });
}

function setAppVoiceProfile(process: string, lens: VoiceLens | null): void {
  const procKey = process.trim();
  if (!procKey) return;
  if (!hasHost) {
    const nextProfiles: Record<string, VoiceLens> = { ...(view.state.settings.appVoiceProfiles ?? {}) };
    const stem = normalizeAppProcessStem(procKey);
    if (lens === null) {
      delete nextProfiles[procKey];
      delete nextProfiles[stem];
      delete nextProfiles[procKey.toLowerCase()];
    } else if (stem) {
      nextProfiles[stem] = lens;
    }
    const nextSettings = { ...view.state.settings, appVoiceProfiles: nextProfiles };
    const nextEffective = resolveEffectiveLens({ ...view.state, effectiveLens: undefined, settings: nextSettings });
    view.state = {
      ...view.state,
      effectiveLens: nextEffective,
      settings: nextSettings,
    };
    render();
    return;
  }
  const mark = replies.mark();
  void run('mini_set_app_voice_profile', { process: procKey, lens }).then((state) => {
    if (state && replies.fresh(mark)) {
      view.state = state;
      render();
    }
  });
}

function togglePrivateMode(): void {
  const enabled = !(view.state.privateMode === true);
  if (!hasHost) {
    view.state = { ...view.state, privateMode: enabled };
    render();
    return;
  }
  const mark = replies.mark();
  void run('mini_set_private_mode', { enabled }).then((state) => {
    if (state && replies.fresh(mark)) {
      view.state = state;
      render();
    }
  });
}

function submitWatchtowerReply(sessionId: string, reply: string, title?: string): void {
  const trimmed = reply.trim();
  if (!sessionId || !trimmed) return;
  if (!gateWatchtowerReply(view, sessionId, trimmed, title)) {
    render();
    return;
  }
  const visibleDots = sortWatchtowerDots(view.state.wingsuit?.bossDots ?? []).slice(0, 5);
  view.watchtowerReplyDraft = '';
  const inputEl = root.querySelector<HTMLInputElement>('#wt-reply-input');
  if (inputEl) inputEl.value = '';
  view.watchtowerSelected = nextWatchtowerIndexAfterReply(visibleDots, sessionId);

  if (!hasHost) {
    const ws = view.state.wingsuit;
    if (!ws) return;
    const updatedDots = ws.bossDots.map((dot) =>
      dot.sessionId === sessionId
        ? { ...dot, state: 'working' as const, prompt: `Sent: ${trimmed}`, updatedAtMs: clock() }
        : dot,
    );
    const attentionAgents = updatedDots.filter((d) => d.state === 'blocked' || d.state === 'waiting').length;
    const nextSorted = sortWatchtowerDots(updatedDots).slice(0, 5);
    view.watchtowerSelected = nextWatchtowerIndexAfterReply(nextSorted, sessionId);
    previewPatchWingsuit({ bossDots: updatedDots, attentionAgents });
    if (view.barPopover === 'watchtower') focus('wt-reply-input');
    return;
  }

  render();
  void run('mini_wingsuit_triage_reply', { sessionId, reply: trimmed }).then((item) => {
    if (showUndeliveredReply(view, sessionId, trimmed, item)) {
      cancelV13ClosingAnimation();
      resetTickerTimer();
      render();
      fillReplyField(sessionId, replyDraft(view, sessionId));
      return;
    }
    // A refresh that works clears the error line, so keep it for replies that worked.
    if (item) void run('mini_wingsuit_refresh_watchtower');
    if (view.barPopover === 'watchtower') focus('wt-reply-input');
  });
}

/** The patcher leaves a focused field alone, so what is left of sent words is put there by hand. */
function fillReplyField(sessionId: string, words: string): void {
  for (const field of root.querySelectorAll<HTMLInputElement>('#v13-alert-reply-input, #wt-reply-input[data-ask]')) {
    if (field.dataset.session === sessionId) field.value = words;
  }
}

/** Answers a question that an AI holds open for Mini. */
function submitAskAnswer(answer: AskAnswer): void {
  void answerAsk(view, answer, {
    send: ({ sessionId, askId, reply, picked }) => (picked
      ? call('mini_wingsuit_answer_questions', { sessionId, askId, answers: picked }).then((res) => ({ delivered: res.delivered, text: res.message }))
      : call('mini_wingsuit_triage_reply', { sessionId, askId, reply: reply ?? '' }).then((item) => ({ delivered: item.completed, text: item.answer ?? '' }))),
    draw: () => {
      cancelV13ClosingAnimation();
      resetTickerTimer();
      render();
    },
    fill: fillReplyField,
    failure: (error) => commandFailure(error) ?? 'Mini could not send your answer.',
    now: () => performance.now(),
  }).then((delivered) => {
    if (delivered) clearQaDraftForSession(answer.sessionId);
  });
}

function clearQaDraftForSession(sessionId: string): void {
  if (view.v13QaAnswers) {
    const nextAnswers = { ...view.v13QaAnswers };
    delete nextAnswers[sessionId];
    view.v13QaAnswers = nextAnswers;
  }
  if (view.v13QaCustom) {
    const nextCustom = { ...view.v13QaCustom };
    delete nextCustom[sessionId];
    view.v13QaCustom = nextCustom;
  }
  view.v13QaIndex = 0;
  forgetWords(view, sessionId);
}

function submitStructuredQaAnswers(dot: WingsuitAgentDot): void {
  if (view.v13QaBusy) return;
  const qs = dot.questions ?? [];
  if (qs.length === 0) {
    const reply = formatQaSubmission(view, dot).trim();
    if (!reply) return;
    if (!hasHost) {
      clearQaDraftForSession(dot.sessionId);
      view.v13ContextCard = null;
      view.v13QaNotice = null;
      submitWatchtowerReply(dot.sessionId, reply, dot.title);
      return;
    }
    view.v13QaBusy = true;
    view.v13QaNotice = null;
    render();
    void call('mini_wingsuit_answer_questions', {
      sessionId: dot.sessionId,
      answers: [
        {
          questionId: 'reply',
          questionText: dot.prompt ?? '',
          selectedOptions: [],
          customText: reply,
        },
      ],
    })
      .then((res) => {
        view.v13QaBusy = false;
        if (res.delivered) {
          clearQaDraftForSession(dot.sessionId);
          view.v13QaNotice = null;
          view.v13ContextCard = null;
          resetTickerTimer();
        } else {
          view.v13QaNotice = res.message || 'Focused your AI app — press Enter there to send.';
        }
        render();
      })
      .catch((error) => {
        view.v13QaBusy = false;
        view.v13QaNotice = commandFailure(error) || 'Could not reach desktop app — answer directly in your AI app.';
        render();
      });
    return;
  }

  const answers = buildQaAnswerPayload(view, dot);
  if (answers.length === 0) return;
  const ask = askOf(view.state.wingsuit, dot.sessionId);
  if (ask) {
    submitAskAnswer({ sessionId: dot.sessionId, askId: ask.askId, picked: answers });
    return;
  }

  if (!hasHost) {
    const reply = formatQaSubmission(view, dot).trim();
    clearQaDraftForSession(dot.sessionId);
    view.v13ContextCard = null;
    view.v13QaNotice = null;
    submitWatchtowerReply(dot.sessionId, reply || 'Answered', dot.title);
    return;
  }

  view.v13QaBusy = true;
  view.v13QaNotice = null;
  render();

  void call('mini_wingsuit_answer_questions', { sessionId: dot.sessionId, answers })
    .then((res) => {
      view.v13QaBusy = false;
      if (res.delivered) {
        clearQaDraftForSession(dot.sessionId);
        view.v13QaNotice = null;
        view.v13ContextCard = null;
        resetTickerTimer();
        render();
      } else {
        // Honest fallback: keep the Q&A card open with all user selections preserved.
        view.v13QaNotice = res.message || 'Could not submit automatically — finish in your AI app.';
        render();
      }
    })
    .catch((error) => {
      view.v13QaBusy = false;
      view.v13QaNotice = commandFailure(error) || 'Could not reach desktop app — answer directly in your AI app.';
      render();
    });
}

function runJevTest(): void {
  if (view.jevTestBusy) return;
  const ws = view.state.wingsuit;
  if (!ws || (!ws.hasJevKey && !(ws.savedKeyVendors ?? []).includes('typesafe'))) return;
  view.jevTestBusy = true;
  view.jevTestResult = null;
  render();
  if (!hasHost) {
    view.jevTestBusy = false;
    view.jevTestResult = {
      ok: true,
      model: ws.jevModel ?? 'jev-1.16.0',
      endpoint: 'console.typesafe.ai',
      latencyMs: 98,
      error: null,
    };
    render();
    return;
  }
  void call('mini_jev_test')
    .then((result) => {
      view.jevTestBusy = false;
      view.jevTestResult = result;
      render();
    })
    .catch((error) => {
      view.jevTestBusy = false;
      view.jevTestResult = {
        ok: false,
        model: null,
        endpoint: null,
        latencyMs: 0,
        error: commandFailure(error) ?? 'Jev test failed.',
      };
      render();
    });
}

function undoLatestSnippet(): void {
  if (!hasHost) {
    const latest = view.state.lastResult;
    if (latest?.rawText) {
      const reverted: Take = { ...latest, text: latest.rawText, snippetTriggered: null };
      view.state = {
        ...view.state,
        lastResult: reverted,
        recentTakes: (view.state.recentTakes ?? []).map((t) => (t.id === reverted.id ? reverted : t)),
      };
      render();
    }
    return;
  }
  const mark = replies.mark();
  void run('mini_undo_snippet', { repaste: false }).then((state) => {
    if (state && replies.fresh(mark)) {
      view.state = state;
      render();
    }
  });
}

async function submitControlsDictEntry(): Promise<void> {
  if (view.dictionaryBusy) return;
  const spokenInput = root.querySelector<HTMLInputElement>('#ctrl-dict-spoken');
  const prefInput = root.querySelector<HTMLInputElement | HTMLTextAreaElement>('#ctrl-dict-preferred');
  const spoken = (spokenInput?.value ?? view.controlsDictSpoken ?? '').trim();
  const rawPreferred = prefInput?.value ?? view.controlsDictPreferred ?? '';
  const preferred = rawPreferred.trim();
  const kind: DictionaryKind = view.controlsDictKind ?? 'spelling';
  const id = view.controlsDictEditId;
  if (!preferred || (kind === 'snippet' && !spoken)) {
    view.failure = errorSentence('invalid_dictionary_entry');
    render();
    focus(!spoken && kind === 'snippet' ? 'ctrl-dict-spoken' : 'ctrl-dict-preferred');
    return;
  }
  if (kind === 'snippet' && !isWithinSnippetLimit(preferred)) {
    view.failure = errorSentence('snippet_too_large');
    render();
    focus('ctrl-dict-preferred');
    return;
  }
  if (!hasHost) {
    const existingIdx = id ? view.state.dictionary.findIndex((e) => e.id === id) : -1;
    const entry = { id: id ?? `dict-${Date.now()}`, spoken, preferred, learned: false, kind };
    const nextDict = existingIdx >= 0
      ? view.state.dictionary.map((e, i) => (i === existingIdx ? entry : e))
      : [entry, ...view.state.dictionary];
    view.state = { ...view.state, dictionary: nextDict };
    view.controlsDictEditId = undefined;
    view.controlsDictSpoken = '';
    view.controlsDictPreferred = '';
    view.failure = null;
    if (spokenInput) spokenInput.value = '';
    if (prefInput) prefInput.value = '';
    render();
    return;
  }
  view.dictionaryBusy = true;
  const state = await run('mini_dictionary_upsert', { entry: { id, spoken, preferred, kind } });
  view.dictionaryBusy = false;
  if (state) {
    view.state = state;
    view.controlsDictEditId = undefined;
    view.controlsDictSpoken = '';
    view.controlsDictPreferred = '';
    if (spokenInput) spokenInput.value = '';
    if (prefInput) prefInput.value = '';
  }
  render();
}

function handleUiAction(payload: unknown): void {
  const action = typeof payload === 'string'
    ? payload
    : (payload && typeof payload === 'object' && 'action' in payload && typeof (payload as { action?: unknown }).action === 'string')
      ? (payload as { action: string }).action
      : null;
  if (!action || !view) return;
  switch (action) {
    case 'open-controls':
      openControlsPopover('voice', false);
      break;
    case 'open-wingsuit':
      openWingsuitBar();
      break;
    case 'open-pad':
      openCatchPadPopover(false);
      break;
    case 'open-clipboard':
      openClipboardPopover(false);
      break;
    case 'open-lite-showcase':
      openLiteShowcase(null, false);
      break;
  }
}

function releaseMicPointerCapture(pointerId: number): void {
  if (!pttCaptureEl) return;
  try {
    if (pttCaptureEl.hasPointerCapture?.(pointerId)) {
      pttCaptureEl.releasePointerCapture?.(pointerId);
    }
  } catch {
    // Ignore detached or synthetic pointer errors.
  }
  pttCaptureEl = null;
}

async function flushHorizontalResize(): Promise<void> {
  if (horizontalResizeSending) return;
  horizontalResizeSending = true;
  try {
    while (horizontalResizeQueued) {
      const payload = horizontalResizeQueued;
      horizontalResizeQueued = null;
      if (!hasHost) {
        if (payload.commit && view) {
          view.liveBarWidth = null;
          view.state = {
            ...view.state,
            settings: { ...view.state.settings, barWidth: Math.round(payload.width) },
          };
          render();
        }
        continue;
      }
      try {
        const nextState = await call('mini_bar_horizontal_resize', payload);
        if (payload.commit && nextState && view) {
          view.liveBarWidth = null;
          view.state = nextState;
          reportedSize = `bar-${Math.round(payload.width)}x${Math.round(payload.height)}`;
          render();
        }
      } catch {
        if (payload.commit && view) {
          view.liveBarWidth = null;
          render();
        }
      }
    }
  } finally {
    horizontalResizeSending = false;
  }
}

function finishHorizontalResize(pointerId: number, commit: boolean): void {
  if (!horizontalResize || horizontalResize.pointerId !== pointerId) return;
  const session = horizontalResize;
  horizontalResize = null;
  session.handleEl.classList.remove('is-resizing');
  document.documentElement.classList.remove('is-hd-resizing');
  try {
    if (session.handleEl.hasPointerCapture?.(pointerId)) {
      session.handleEl.releasePointerCapture?.(pointerId);
    }
  } catch {
    // Ignore detached capture release errors.
  }
  const anchorEdge: 'left' | 'right' = session.edge === 'right' ? 'left' : 'right';
  const finalWidth = Math.round(session.currentWidth);
  if (commit) {
    horizontalResizeQueued = {
      width: finalWidth,
      height: session.currentHeight,
      anchorEdge,
      commit: true,
    };
    void flushHorizontalResize();
  } else if (view) {
    view.liveBarWidth = null;
    render();
  }
}

function onRootPointerDown(event: PointerEvent): void {
  window.clearTimeout(hoverEnterTimer);
  hoverEnterTimer = undefined;
  clearAmbientFlash(false);
  keyboardNavigation = false;
  cancelReturn();
  barActivity('pointer');

  // Horizontal side-edge resize handles on the floating strip.
  if (
    event.button === 0
    && event.target instanceof Element
    && view?.state.bar
    && view.windowKind !== 'settings'
  ) {
    const resizeHandle = event.target.closest<HTMLElement>('.hd-resize-handle[data-resize-edge]');
    if (resizeHandle) {
      const edge = resizeHandle.dataset.resizeEdge === 'left' ? 'left' : 'right';
      const shell = root.firstElementChild;
      const measuredH = shell instanceof HTMLElement ? Math.ceil(shell.getBoundingClientRect().height) : 48;
      const targetSize = computeBarSize(view, measuredH, workHeight > 50 ? workHeight - 16 : undefined);
      const startWidth = resolveBarWidth(view);
      event.preventDefault();
      event.stopPropagation();
      horizontalResize = {
        edge,
        pointerId: event.pointerId,
        handleEl: resizeHandle,
        startScreenX: event.screenX,
        startWidth,
        currentWidth: startWidth,
        currentHeight: targetSize.height,
      };
      resizeHandle.classList.add('is-resizing');
      document.documentElement.classList.add('is-hd-resizing');
      try {
        resizeHandle.setPointerCapture?.(event.pointerId);
      } catch {
        // Ignore synthetic/unsupported pointer capture.
      }
      return;
    }
  }

  // Track >4px strip drag distance so dragging the pill moves Mini natively and never focuses Search on pointer release.
  if (event.button === 0 && event.target instanceof Element && event.target.closest('.strip')) {
    const blocked = Boolean(event.target.closest('.hd-brand-mic, .hd-circle-btn, .hd-act-btn, .hd-dual-btn, .hd-smart-mic, .hd-cmd-chip, .hd-ambient-flash, .hd-ws-pill, .hd-pill-btn, .hd-stop-pill, .hd-micro-x, .hd-esc-cap, .hd-resize-handle, .v13-brand, .v13-tri-c, .v13-chev, .v13-tray-hide, .v13-hover-cog, .v13-input-mic, .v13-top-live, .v13-lite-ring, .v13-timed-x, .v13-bare-arrow, .v13-hk-opt, .v13-hk-keys, .v13-gold-pill, .v13-mini-pill, .v13-info-btn, input, textarea, select'));
    stripDragStart = { x: event.clientX, y: event.clientY, canMove: !blocked };
    stripDragMoved = false;
  } else {
    stripDragStart = null;
    stripDragMoved = false;
  }

  // Hold (>260ms) on legacy Wingsuit input trigger starts Wingsuit voice directly; V18/V17 Control pill auto-speaks on click.
  if (event.button === 0 && event.target instanceof Element && view?.state.bar) {
    const wsBtn = event.target.closest<HTMLElement>('[data-action="bar-mode-wingsuit-input"]');
    if (wsBtn) {
      cancelWingsuitHold();
      wsHoldTriggered = false;
      wsHoldPointerId = event.pointerId;
      wsHoldStart = { x: event.clientX, y: event.clientY };
      wsHoldTimer = window.setTimeout(() => {
        wsHoldTimer = undefined;
        if (stripDragMoved || wsHoldPointerId !== event.pointerId) return;
        wsHoldTriggered = true;
        triggerWingsuitVoiceStart();
      }, 260);
      return;
    }
  }

  // Tactile Walkie-Talkie Hold-to-Talk (>250ms) on the bar Mic / V13 Dictate circle button.
  if (event.button !== 0 || !(event.target instanceof Element)) return;
  const micBtn = event.target.closest<HTMLElement>('[data-action="dictation-toggle"], [data-action="bar-mode-dictate"], [data-action="v13-nav-mode"][data-value="dictate"]:not(.is-active)');
  if (!micBtn || !view?.state.bar) return;
  const gestureId = micController.pointerDown(event.pointerId);
  if (gestureId !== null) {
    pttCaptureEl = micBtn;
    try {
      micBtn.setPointerCapture?.(event.pointerId);
    } catch {
      // Ignore synthetic/unsupported pointer capture.
    }
  }
}

function onGlobalPointerUp(event: PointerEvent): void {
  if (wsHoldPointerId === event.pointerId) {
    cancelWingsuitHold();
  }
  if (horizontalResize && horizontalResize.pointerId === event.pointerId) {
    finishHorizontalResize(event.pointerId, true);
    return;
  }
  if (micController.activePointerId() !== event.pointerId) return;
  releaseMicPointerCapture(event.pointerId);
  micController.pointerUp(event.pointerId);
}

function onGlobalPointerCancel(event: PointerEvent): void {
  if (wsHoldPointerId === event.pointerId) {
    cancelWingsuitHold();
    wsHoldTriggered = false;
  }
  if (horizontalResize && horizontalResize.pointerId === event.pointerId) {
    finishHorizontalResize(event.pointerId, false);
    return;
  }
  if (micController.activePointerId() !== event.pointerId) return;
  releaseMicPointerCapture(event.pointerId);
  micController.abortGesture('pointercancel', event.pointerId);
}

function onLostPointerCapture(event: PointerEvent): void {
  if (micController.activePointerId() !== event.pointerId) return;
  pttCaptureEl = null;
  micController.abortGesture('lostpointercapture', event.pointerId);
}

async function runBarSearch(): Promise<void> {
  const query = (view.searchQuery ?? '').trim();
  if (!query) {
    searchGuard.invalidate();
    view.searchResults = [];
    view.searchSelected = 0;
    view.searchLoading = false;
    render();
    return;
  }
  const localRes = localSearchFallback(query, 'all', chatsState().hits, view.history, view.agents);
  if (!hasHost) {
    view.searchResults = buildBarSearchHits(query, localRes, view);
    view.searchSelected = Math.min(view.searchSelected ?? 0, Math.max(0, view.searchResults.length - 1));
    view.searchLoading = false;
    render();
    return;
  }
  const seq = searchGuard.beginRequest();
  view.searchLoading = true;
  const res = await run('mini_search_everything', {
    query,
    scope: 'all',
    limit: 6,
  });
  if (!searchGuard.shouldAccept(seq, query, view.barMode, view.searchQuery)) return;
  view.searchLoading = false;
  view.searchResults = buildBarSearchHits(query, res ?? localRes, view);
  view.searchSelected = Math.min(view.searchSelected ?? 0, Math.max(0, view.searchResults.length - 1));
  render();
}

function openInlineChatPreview(hit: Extract<SearchHit, { kind: 'chat' }>): void {
  const initialPeek: SearchChatPreview = {
    sessionId: hit.sessionId,
    title: hit.title,
    providerLabel: hit.providerLabel ?? 'Chat',
    snippet: hit.subtitle || 'Loading excerpt…',
    age: hit.age,
    messages: [
      {
        role: 'assistant',
        label: hit.providerLabel ?? 'Chat',
        text: hit.subtitle || 'Loading excerpt…',
        meta: 'Matched snippet',
        matched: true,
      },
    ],
  };
  view.searchChatPreview = initialPeek;
  view.searchPeek = initialPeek;
  render();
  if (hasHost) {
    const targetId = hit.sessionId;
    void call('mini_chats_get', {
      sessionId: targetId,
      level: 'excerpt',
      around: null,
      cursor: null,
      maxTokens: 280,
    }).then((detail) => {
      if ((view.searchPeek ?? view.searchChatPreview)?.sessionId !== targetId) return;
      const snippet = detail.messages
        .slice(0, 3)
        .map((m) => `${m.role === 'user' ? 'You' : detail.providerLabel}: ${m.text}`)
        .join('\n\n') || hit.subtitle;
      const messages = detail.messages.slice(-3).map((m, idx, arr) => ({
        role: m.role,
        label: m.role === 'user' ? 'You' : detail.providerLabel,
        text: m.text,
        meta: idx === arr.length - 1 ? 'Matched snippet' : undefined,
        matched: idx === arr.length - 1,
      }));
      const nextPeek: SearchChatPreview = {
        sessionId: targetId,
        title: detail.title,
        providerLabel: detail.providerLabel,
        snippet,
        age: hit.age,
        messages,
      };
      view.searchChatPreview = nextPeek;
      view.searchPeek = nextPeek;
      render();
    }).catch(() => undefined);
  }
}

function openSearchHitPeek(hit: SearchHit): void {
  if (hit.kind === 'chat') {
    openInlineChatPreview(hit);
    return;
  }
  if (hit.kind === 'take' || hit.kind === 'agent') {
    const peek: SearchChatPreview = {
      sessionId: hit.id,
      title: hit.kind === 'take' ? 'Voice take' : 'Spoken summary',
      providerLabel: hit.badge,
      snippet: hit.text,
      age: hit.age,
      messages: [
        {
          role: hit.kind === 'take' ? 'user' : 'assistant',
          label: hit.kind === 'take' ? 'You' : hit.badge,
          text: hit.text,
          meta: hit.age || 'Matched snippet',
          matched: true,
        },
      ],
    };
    view.searchChatPreview = peek;
    view.searchPeek = peek;
    render();
    return;
  }
  if (hit.kind === 'ai') {
    const peek: SearchChatPreview = {
      sessionId: hit.sessionId,
      title: hit.title,
      providerLabel: hit.providerLabel ?? 'AI',
      snippet: hit.subtitle,
      age: hit.age,
      messages: [
        {
          role: 'assistant',
          label: hit.providerLabel ?? 'AI',
          text: hit.subtitle,
          meta: hit.age || 'Active session',
          matched: true,
        },
      ],
    };
    view.searchChatPreview = peek;
    view.searchPeek = peek;
    render();
  }
}

function executeBarSearchHit(hit: SearchHit): void {
  window.clearTimeout(barSearchDebounce);
  const seq = searchGuard.invalidate();
  if (hit.kind === 'chat') {
    if (view.state.official && view.state.litePresence && view.state.litePresence !== 'absent') {
      if (!hasHost) {
        view.searchQuery = '';
        view.searchResults = [];
        view.searchChatPreview = null;
        handleLitePortal('search', hit.sessionId);
        return;
      }
      // Preserve search / inline preview until Lite launch succeeds; fall back to inline 504px preview on rejection.
      void call('mini_open_lite', { tab: 'search', sessionId: hit.sessionId })
        .then(() => {
          if (seq !== searchGuard.currentSeq()) return;
          view.searchQuery = '';
          view.searchResults = [];
          view.searchChatPreview = null;
          view.searchSelected = 0;
          view.searchLoading = false;
          closeBarPopover(true);
        })
        .catch(() => {
          if (seq !== searchGuard.currentSeq()) return;
          openInlineChatPreview(hit);
        });
      return;
    }
    // Inline 504px excerpt preview inside the search tray — NEVER jump to legacy drawer.
    openInlineChatPreview(hit);
    return;
  }

  view.searchQuery = '';
  view.searchResults = [];
  view.searchChatPreview = null;
  view.searchSelected = 0;
  view.searchLoading = false;
  switch (hit.kind) {
    case 'wingsuit':
      view.barMode = 'wingsuit';
      view.wingsuitTyping = false;
      submitWingsuitUtterance(hit.query);
      break;
    case 'ai':
      view.barMode = 'wingsuit';
      view.wingsuitTyping = false;
      submitWingsuitUtterance(`check ${hit.sessionId}`);
      break;
    case 'take':
      view.barMode = 'ticker';
      view.barHovered = false;
      render();
      pasteTakeText(hit.text);
      break;
    case 'agent':
      view.barMode = 'ticker';
      view.barHovered = false;
      render();
      void copy(hit.text);
      break;
    case 'action':
      if (hit.actionId === 'tab-wingsuit') {
        openWingsuitBar();
      } else if (hit.actionId === 'wingsuit-guide') {
        openWingsuitBar();
        if (!hasHost) previewPatchWingsuit({ mode: 'guide' });
        else void run('mini_wingsuit_set_mode', { mode: 'guide' });
      } else if (hit.actionId === 'start-dictation') {
        startBarDictation(false);
      } else if (hit.actionId === 'catch-pad' || hit.actionId === 'note-open') {
        openCatchPadPopover(false);
      } else if (hit.actionId === 'voice-clipboard') {
        openClipboardPopover(false);
      } else if (hit.actionId === 'dictionary-open') {
        openControlsPopover('voice', false);
        focusAfterResize = 'ctrl-dict-preferred';
      } else if (hit.actionId === 'tab-history' || hit.actionId === 'tab-agents') {
        openControlsPopover('tape', false);
      } else if (hit.actionId === 'settings-usage') {
        openUsagePopover(false);
      } else if (hit.actionId === 'tab-settings') {
        openControlsPopover('voice', false);
      } else {
        view.barMode = 'ticker';
        openControlsPopover('voice', false);
      }
      break;
  }
}

function executePaletteItem(item: PaletteItem): void {
  closePalette();
  switch (item.kind) {
    case 'chat':
      void openChatSession(item.hit.sessionId);
      break;
    case 'take':
      void copy(item.take.text);
      activateTab('history');
      break;
    case 'agent':
      void copy(item.agent.text);
      activateTab('history');
      break;
    case 'action':
      switch (item.action.id) {
        case 'tab-wingsuit':
          activateTab('wingsuit');
          break;
        case 'wingsuit-guide':
          activateTab('wingsuit');
          void run('mini_wingsuit_set_mode', { mode: 'guide' });
          break;
        case 'start-dictation':
          activateTab('voice');
          void run('mini_dictation_start', { origin: 'window' });
          break;
        case 'tab-chats':
          activateTab('chats');
          break;
        case 'refresh-chats':
          activateTab('chats');
          void refreshChatsIndex();
          break;
        case 'note-open':
          selectTab('voice');
          view.page = 'note';
          render();
          break;
        case 'dictionary-open':
          activateTab('settings');
          if ((view.state.settings.settingsVersion ?? DEFAULT_SETTINGS_VERSION) === 'v3') view.settingsSection = 'dictation';
          view.page = 'dictionary';
          render();
          focus('dictionary-preferred');
          break;
        case 'tab-history':
          activateTab('history');
          break;
        case 'tab-agents':
          activateTab('agents');
          break;
        case 'settings-usage':
          openUsageSettings();
          break;
        case 'tab-settings':
          activateTab('settings');
          break;
      }
      break;
  }
}

function selectTab(tab: Tab): void {
  cancelReturn();
  delete root.dataset.folding;
  if (view.chats) view.chats.detailRequest = null;
  view.tab = tab;
}

function activateTab(tab: Tab, moveFocus = false): void {
  view.stripMenu = Boolean(view.state.bar);
  if (view.palette) view.palette.open = false;
  setCapture(false);
  selectTab(tab);
  view.confirmSettingsAction = undefined;
  view.page = undefined;
  view.settingsSection = undefined;
  view.usagePopover = undefined;
  render();
  if (tab === 'chats' && hasHost && !chatsState().detail) void loadChatsList(false, null);
  if (moveFocus) focus(`tab-${tab}`);
  if (view.state.bar) barActivity('open', `tab-${tab}`);
}

function updatePadFooterDom(text: string): void {
  const words = text.trim() ? (text.trim().match(/\S+/gu)?.length ?? 0) : 0;
  const armed = view.state.padCaptureArmed === true;
  const meta = root.querySelector<HTMLElement>('#pad-word-meta');
  if (meta) meta.textContent = `${words} ${words === 1 ? 'word' : 'words'}${armed ? ' · Auto-appending takes' : ''}`;
  const statusEl = root.querySelector<HTMLElement>('#pad-save-status');
  if (statusEl) {
    const info = catchPadStatusInfo(text, view.noteSaveState, view.state.privateMode === true);
    statusEl.textContent = info.label;
    statusEl.classList.toggle('is-warn', info.warn);
  }
}

function changeNote(text: string): void {
  view.noteDraft = text;
  if (!isWithinCatchPadLimit(text)) {
    view.noteSaveState = 'unsaved-limit';
    updatePadFooterDom(text);
    return;
  }
  if (view.state.privateMode === true) {
    updatePadFooterDom(text);
    return;
  }
  if (!hasHost) {
    view.state = { ...view.state, settings: { ...view.state.settings, note: text } };
    view.noteSaveState = 'saved';
    updatePadFooterDom(text);
    return;
  }
  view.noteSaveState = 'saving';
  updatePadFooterDom(text);
  if (noteSaving) return;
  void saveNote();
}

async function saveNote(): Promise<void> {
  noteSaving = true;
  try {
    while (view.noteDraft !== undefined) {
      const note = view.noteDraft;
      if (!isWithinCatchPadLimit(note)) {
        view.noteSaveState = 'unsaved-limit';
        updatePadFooterDom(note);
        break;
      }
      view.noteSaveState = 'saving';
      updatePadFooterDom(note);
      const state = await run('mini_set_settings', { patch: { note } });
      if (view.noteDraft !== note) continue;
      if (state && state.settings.note === note) {
        view.noteDraft = undefined;
        view.noteSaveState = 'saved';
      } else {
        view.noteSaveState = 'unsaved-error';
      }
      updatePadFooterDom(note);
      break;
    }
  } finally {
    noteSaving = false;
  }
}

function setDictionaryFields(): void {
  const preferred = root.querySelector<HTMLInputElement | HTMLTextAreaElement>('#dictionary-preferred');
  const spoken = root.querySelector<HTMLInputElement>('#dictionary-spoken');
  if (preferred && spoken) {
    preferred.value = view.dictionaryDraft?.preferred ?? '';
    spoken.value = view.dictionaryDraft?.spoken ?? '';
    preferred.focus();
  }
}

function onInput(event: Event): void {
  const target = event.target;
  if (target instanceof HTMLTextAreaElement && target.id === 'mini-note') {
    if (!(event instanceof InputEvent && event.isComposing)) changeNote(target.value);
    followNoteCaret();
  } else if (target instanceof HTMLTextAreaElement && target.id === 'bar-catch-pad') {
    if (!(event instanceof InputEvent && event.isComposing)) {
      changeNote(target.value);
      const hasText = Boolean(target.value.trim());
      for (const action of ['pad-paste-all', 'pad-send-wingsuit', 'pad-clear']) {
        const btn = root.querySelector<HTMLButtonElement>(`[data-action="${action}"]`);
        if (btn) btn.disabled = !hasText;
      }
      updatePadFooterDom(target.value);
    }
  } else if (target instanceof HTMLInputElement && target.id === 'ctrl-dict-spoken') {
    view.controlsDictSpoken = target.value;
  } else if ((target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) && target.id === 'ctrl-dict-preferred') {
    view.controlsDictPreferred = target.value;
    if (view.controlsDictKind === 'snippet') {
      const bytes = utf8ByteLength(target.value);
      const over = bytes > SNIPPET_MAX_BYTES;
      const counter = root.querySelector<HTMLElement>('#ctrl-dict-bytes');
      if (counter) {
        counter.textContent = `${bytes} / ${SNIPPET_MAX_BYTES} B`;
        counter.classList.toggle('is-warn', over);
      }
      const addBtn = root.querySelector<HTMLButtonElement>('[data-action="controls-dict-add"]');
      if (addBtn) addBtn.disabled = over;
    }
  } else if ((target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) && target.form?.id === 'dictionary-form') {
    const draft = view.dictionaryDraft ??= { spoken: '', preferred: '' };
    if (target.name === 'preferred') {
      draft.preferred = target.value;
      if (draft.kind === 'snippet') {
        const counter = root.querySelector<HTMLElement>('#dictionary-snippet-bytes');
        if (counter) counter.textContent = `${utf8ByteLength(target.value)} / ${SNIPPET_MAX_BYTES} B`;
      }
    }
    if (target.name === 'spoken') draft.spoken = target.value;
  } else if (target instanceof HTMLInputElement && target.id === 'chats-query') {
    backToChats(chatsState());
    chatsState().query = target.value;
    window.clearTimeout(chatsDebounce);
    chatsDebounce = window.setTimeout(() => void loadChatsList(false, null), 140);
  } else if (target instanceof HTMLInputElement && (target.id === 'wingsuit-input' || target.id === 'bar-wingsuit-input' || target.id === 'bar-ws-input' || target.id === 'v13-control-input')) {
    view.wingsuitDraft = target.value;
    if (view.wingsuitHint) {
      view.wingsuitHint = null;
      const hintEl = root.querySelector('.ws-hint');
      hintEl?.remove();
    }
  } else if (target instanceof HTMLInputElement && (target.id === 'bar-search-input' || target.id === 'drawer-search-input')) {
    // Synchronously invalidate any in-flight search request on every input change or clear.
    window.clearTimeout(barSearchDebounce);
    searchGuard.invalidate();
    view.searchQuery = target.value;
    view.searchSelected = 0;
    view.searchChatPreview = null;
    view.searchPeek = null;
    if (target.id === 'drawer-search-input') {
      view.barMode = 'search';
      view.v13DrawerTab = 'search';
      const topInput = root.querySelector<HTMLInputElement>('#bar-search-input');
      if (topInput && topInput.value !== target.value) topInput.value = target.value;
    } else {
      const drawerInput = root.querySelector<HTMLInputElement>('#drawer-search-input');
      if (drawerInput && drawerInput.value !== target.value) drawerInput.value = target.value;
    }
    const trimmed = target.value.trim();
    if (!trimmed) {
      view.searchResults = [];
      view.searchLoading = false;
      render();
    } else {
      const localRes = localSearchFallback(trimmed, 'all', chatsState().hits, view.history, view.agents);
      view.searchResults = buildBarSearchHits(trimmed, localRes, view);
      render();
      barSearchDebounce = window.setTimeout(() => void runBarSearch(), 90);
    }
  } else if (target instanceof HTMLInputElement && (target.id === 'wingsuit-key-input' || target.id === 'flight-key-input' || target.id === 'ctrl-ws-key-input')) {
    view.wingsuitKeyDraft = target.value;
  } else if (target instanceof HTMLInputElement && target.id === 'wt-reply-input' && !target.dataset.ask) {
    view.watchtowerReplyDraft = target.value;
  } else if (target instanceof HTMLInputElement && (target.id === 'v13-alert-reply-input' || target.id === 'wt-reply-input')) {
    typeReply(view, target.dataset.session ?? '', target.dataset.ask, target.value);
  } else if (target instanceof HTMLInputElement && target.id === 'v13-qa-other-input') {
    const sid = target.dataset.session ?? '';
    const qid = target.dataset.qid ?? '';
    if (sid && qid) {
      view.v13QaNotice = null;
      view.v13QaCustom = {
        ...(view.v13QaCustom ?? {}),
        [sid]: { ...(view.v13QaCustom?.[sid] ?? {}), [qid]: target.value },
      };
      const dot = view.state.wingsuit?.bossDots?.find((d) => d.sessionId === sid);
      const q = dot?.questions?.find((item) => item.id === qid);
      if (target.value.trim() && q && !q.multiSelect) {
        view.v13QaAnswers = {
          ...(view.v13QaAnswers ?? {}),
          [sid]: { ...(view.v13QaAnswers?.[sid] ?? {}), [qid]: [] },
        };
      }
      render();
      const el = root.querySelector<HTMLInputElement>('#v13-qa-other-input');
      if (el) {
        el.focus();
        el.setSelectionRange(el.value.length, el.value.length);
      }
    }
  } else if (target instanceof HTMLInputElement && target.id === 'palette-input') {
    const palette = paletteState();
    paletteRequest++;
    palette.query = target.value;
    palette.activeIndex = 0;
    window.clearTimeout(paletteDebounce);
    paletteDebounce = window.setTimeout(() => void runPaletteSearch(), 90);
  }
}

async function onDictionarySubmit(event: SubmitEvent): Promise<void> {
  if (!(event.target instanceof HTMLFormElement) || event.target.id !== 'dictionary-form') return;
  event.preventDefault();
  if (view.dictionaryBusy) return;
  const form = new FormData(event.target);
  const kind = view.dictionaryDraft?.kind;
  const entry = {
    id: view.dictionaryDraft?.id,
    preferred: String(form.get('preferred') ?? '').trim(),
    spoken: String(form.get('spoken') ?? '').trim(),
    ...(kind ? { kind } : {}),
  };
  if (!entry.preferred || (kind === 'snippet' && !entry.spoken)) {
    view.failure = errorSentence('invalid_dictionary_entry');
    render();
    focus('dictionary-preferred');
    return;
  }
  if (kind === 'snippet' && !isWithinSnippetLimit(entry.preferred)) {
    view.failure = errorSentence('snippet_too_large');
    render();
    focus('dictionary-preferred');
    return;
  }
  view.dictionaryBusy = true;
  const state = await run('mini_dictionary_upsert', { entry });
  if (state) {
    view.state = state;
    view.dictionaryDraft = undefined;
  }
  view.dictionaryBusy = false;
  render();
  if (state) setDictionaryFields();
}

function isUsageProvider(value: string | undefined): value is UsageProviderId {
  return (
    value === 'claude'
    || value === 'codex'
    || value === 'kimi'
    || value === 'zai'
    || value === 'grok'
    || value === 'grok-bot'
    || value === 'antigravity'
  );
}

function isV13DrawerTab(value: string | undefined): value is V13DrawerTab {
  return value === 'search' || value === 'control' || value === 'dictate' || value === 'alerts';
}

function isV13AlertsFilter(value: string | undefined): value is V13AlertsFilter {
  return value === 'all' || value === 'actions' || value === 'usage-speeds' || value === 'voice' || value === 'news';
}

function stopTalkbackNow(): void {
  const speech = activeAgentSpeech(view);
  if (speech) view.agentCaptionDismissedText = speech.text;
  if (!hasHost) {
    view.state = {
      ...view.state,
      agentSpeech: null,
      bar: view.state.bar?.content === 'agent'
        ? { content: 'home', stage: 'press', countdown: null, fading: false }
        : view.state.bar,
    };
    render();
    return;
  }
  const mark = replies.mark();
  void run('mini_talkback_stop').then((state) => {
    if (state && replies.fresh(mark)) {
      view.state = state;
      render();
    }
  });
}

function runV13ModeCycle(): void {
  const surface = resolveBarSurface(view);
  const activeMode = resolveV13ActiveMode(view, surface);
  if (view.state.phase === 'listening' || view.state.phase === 'transcribing') {
    micController.cancelDictation();
  }
  const outcome = cycleV13Mode(view, activeMode, bossAlertKey(view.state.wingsuit));
  resetTickerTimer();
  render();
  scheduleV13PillTuck(true);
  if (outcome.target === 'search') {
    window.requestAnimationFrame(() => focus('bar-search-input'));
  } else if (outcome.target === 'control' && !outcome.expanded) {
    window.requestAnimationFrame(() => focus('bar-ws-input'));
  }
}

let v13ClosingTimer: number | null = null;
function cancelV13ClosingAnimation(): void {
  if (v13ClosingTimer !== null) {
    window.clearTimeout(v13ClosingTimer);
    v13ClosingTimer = null;
  }
  root.querySelector('.v13-card.is-closing')?.classList.remove('is-closing');
}

function animateV13Collapse(finish: () => void): void {
  cancelV13ClosingAnimation();
  const card = root.querySelector<HTMLElement>('.mini.is-bar > .v13-card');
  const reduced = typeof window !== 'undefined' && window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
  if (!card || reduced) {
    finish();
    return;
  }
  // Spin the caret immediately so the top hat feels responsive while the drawer glides smoothly tucked away.
  const chevSvg = root.querySelector<HTMLElement>('.v13-chev-svg');
  if (chevSvg) {
    const nextDeg = (view.caretSpinDeg ?? 180) + 180;
    chevSvg.style.transform = `rotate(${nextDeg}deg)`;
  }
  card.classList.add('is-closing');
  v13ClosingTimer = window.setTimeout(() => {
    v13ClosingTimer = null;
    finish();
  }, 160);
}

function openUsageSettings(): void {
  if (view.windowKind !== 'settings' && isV13ShellLayout(resolveBarLayout(view))) {
    setCapture(false);
    cancelV13ClosingAnimation();
    view.v13SettingsOpen = false;
    view.v13ContextCard = null;
    view.barPopover = null;
    view.v13DrawerTab = 'alerts';
    view.v13AlertsFilter = 'usage-speeds';
    view.v13AlertsOpen = true;
    view.hdExpanded = true;
    view.hdManualExpanded = true;
    hdExpandController.onUserExpand();
    render();
    if (!hasHost) return;
    const mark = replies.mark();
    void run('mini_usage_refresh').then((state) => {
      if (state && replies.fresh(mark)) {
        view.state = ensureLiveV13BarState(state);
        render();
      }
    });
    return;
  }
  setCapture(false);
  selectTab('settings');
  view.page = undefined;
  view.settingsSection = 'usage';
  view.confirmSettingsAction = undefined;
  view.usagePopover = undefined;
  if (view.state.bar) barActivity('open', 'mini-settings-heading');
  render();
  focus('mini-settings-heading');
  if (!hasHost) return;
  const mark = replies.mark();
  void run('mini_usage_refresh').then((state) => {
    if (state && replies.fresh(mark)) {
      view.state = state;
      render();
    }
  });
}

function toggleUsageProvider(id: UsageProviderId): void {
  const picks = view.state.settings.usageProviders;
  const next = toggleUsagePick(picks, id);
  if (next.length === picks.length) return;
  void setSettings({ usageProviders: next });
}

function submitWingsuitUtterance(override?: string): void {
  const input = root.querySelector<HTMLInputElement>('#bar-ws-input')
    ?? root.querySelector<HTMLInputElement>('#bar-wingsuit-input')
    ?? root.querySelector<HTMLInputElement>('#wingsuit-input');
  const utterance = (override ?? input?.value ?? view.wingsuitDraft ?? '').trim();
  if (!utterance) {
    view.wingsuitHint = 'Click the mic, type what you want here, or try an example.';
    render();
    focus(input?.id ?? 'bar-ws-input');
    return;
  }
  view.wingsuitDraft = '';
  view.wingsuitHint = null;
  view.wingsuitReplyDismissedId = null;
  if (input) input.value = '';
  // Enforce screen disclosure across EVERY UI entry point (Catch Pad, App-Aware chip, Search, bar typing).
  if (!gateWingsuitUtterance(view, utterance)) {
    render();
    return;
  }
  const nowMs = clock();
  view.hdActiveRunId = `run-${nowMs}`;
  view.hdActiveTaskTitle = utterance;
  view.hdRunStartedAt = nowMs;
  view.hdUserCollapsedRunId = null;
  lastRecordedRunStage = null;
  lastStageChangedAt = nowMs;
  view.hdRunSteps = [
    { id: 'heard', label: `Heard "${utterance}"`, status: 'done', durationMs: 300 },
    { id: 'working', label: 'Planning steps…', status: 'working' },
  ];
  if (!hasHost) {
    const ws = view.state.wingsuit;
    if (!ws) return;
    const instant = /^(scroll|back|forward|zoom|mute|copy|paste|undo|pause)/iu.test(utterance);
    const task = {
      id: `ws-preview-${Date.now()}`,
      utterance,
      mode: ws.mode,
      usedInstant: instant,
      usedRoutine: null,
      stepCount: 1,
      totalMs: instant ? 0.4 : 18,
      answer: ws.mode === 'guide'
        ? `Guide preview: would highlight the target for "${utterance}" without clicking.`
        : instant
          ? null
          : `Preview (${ws.mode}): planned "${utterance}" on ${ws.targetScope}.`,
      awaitingConfirm: null,
      completed: true,
      createdAtMs: clock(),
      reversible: ws.mode === 'drive',
    };
    view.hdRunSteps = undefined;
    view.hdRunStartedAt = null;
    view.hdActiveRunId = null;
    view.state = {
      ...view.state,
      wingsuit: {
        ...ws,
        recentTasks: [task, ...ws.recentTasks].slice(0, 10),
        undoDepth: task.reversible ? ws.undoDepth + 1 : ws.undoDepth,
      },
    };
    render();
    return;
  }
  view.wingsuitBusy = true;
  view.failure = null;
  hdExpandController.sync();
  render();
  if (view.state.wingsuit?.mode === 'drive' && !view.state.bar) {
    window.setTimeout(() => {
      if (view.wingsuitBusy && !view.state.bar && view.state.wingsuit?.mode === 'drive') {
        // What Control types belongs to the app behind.
        void returnToStrip(false, false);
      }
    }, 350);
  }
  void run('mini_wingsuit_run', { utterance }).finally(() => {
    view.wingsuitBusy = false;
    hdExpandController.sync();
    render();
  });
}

function saveWingsuitApiKey(clear = false, inputId = 'wingsuit-key-input'): void {
  const vendor = view.wingsuitKeyVendor ?? 'gemini';
  const input = root.querySelector<HTMLInputElement>(`#${inputId}`)
    ?? root.querySelector<HTMLInputElement>('#wingsuit-key-input');
  const apiKey = clear ? '' : (input?.value ?? view.wingsuitKeyDraft ?? '').trim();
  if (!clear && !apiKey) {
    view.wingsuitHint = 'Paste an API key first, or click Clear to remove a saved key.';
    render();
    focus(inputId);
    return;
  }
  view.wingsuitKeyDraft = '';
  if (vendor === 'typesafe') view.jevTestResult = null;
  if (input) input.value = '';
  if (!hasHost) {
    const existing = new Set(view.state.wingsuit?.savedKeyVendors ?? []);
    if (clear) existing.delete(vendor);
    else existing.add(vendor);
    const savedKeyVendors = Array.from(existing);
    const hasLiveKey = savedKeyVendors.includes('gemini') || savedKeyVendors.includes('openai');
    const hasJevKey = savedKeyVendors.includes('typesafe');
    const localOnly = Boolean(view.state.wingsuit?.localOnly);
    view.wingsuitHint = clear
      ? `Cleared saved ${vendor} key.${vendor === 'typesafe' ? ' Jev disabled.' : ''}`
      : vendor === 'typesafe'
        ? (localOnly
          ? 'Saved TypeSafe Jev key — Jev flag armed (switch to a non-local brain to activate).'
          : 'Saved TypeSafe Jev key — Jev auto-enabled! Click Test Jev to verify.')
        : hasLiveKey
          ? (localOnly
            ? `Saved ${vendor} key — switch Brain to Gemini to enable cloud Live.`
            : `Saved ${vendor} key — Live Realtime mode is unlocked.`)
          : `Saved ${vendor} key.`;
    if (vendor === 'typesafe') {
      view.state = {
        ...view.state,
        settings: { ...view.state.settings, jevEnabled: !clear },
      };
    }
    previewPatchWingsuit({
      savedKeyVendors,
      hasLiveKey,
      hasJevKey,
      ...(vendor === 'typesafe' ? { jevEnabled: !clear } : {}),
    });
    return;
  }
  void run('mini_wingsuit_set_api_key', { vendor, apiKey }).then((state) => {
    if (!state) return;
    view.state = state;
    const unlocked = Boolean(state.wingsuit?.hasLiveKey) && (vendor === 'gemini' || vendor === 'openai');
    const localOnly = Boolean(state.wingsuit?.localOnly);
    view.wingsuitHint = clear
      ? `Cleared saved ${vendor} key.${vendor === 'typesafe' ? ' Jev disabled.' : ''}`
      : vendor === 'typesafe'
        ? (localOnly
          ? 'Saved TypeSafe Jev key — Jev flag armed (switch to a non-local brain to activate).'
          : 'Saved TypeSafe Jev key — Jev auto-enabled! Click Test Jev to verify.')
        : unlocked
          ? (localOnly
            ? `Saved ${vendor} key — switch Brain to Gemini to enable cloud Live.`
            : `Saved ${vendor} key — Live Realtime mode is unlocked!`)
          : `Saved ${vendor} key.`;
    render();
  });
}

function previewPatchWingsuit(patch: Partial<NonNullable<MiniState['wingsuit']>>): void {
  if (!view.state.wingsuit) return;
  view.state = { ...view.state, wingsuit: { ...view.state.wingsuit, ...patch } };
  render();
}

function onClick(event: MouseEvent): void {
  if (!view || !(event.target instanceof Element)) return;
  const target = event.target.closest<HTMLElement>('[data-action]');
  if (!event.target.closest('.quick-footer')) closeQuickMenu();
  if (view.usagePopover && !event.target.closest('.usage-ring, .usage-pop')) {
    view.usagePopover = undefined;
    if (!target) {
      render();
      return;
    }
  }
  if (!target || target.tagName === 'SELECT') return;
  const { action, tab, key, value, take, path, line, session, ordinal, cursor, index } = target.dataset;
  if (target.tagName === 'A') event.preventDefault();
  switch (action) {
    case 'page-previous':
    case 'page-next':
      turnPage(action === 'page-next' ? 1 : -1);
      break;
    case 'strip-menu':
      view.stripMenu = !view.stripMenu;
      if (view.stripMenu) barActivity('menu');
      render();
      if (view.stripMenu) root.querySelector<HTMLElement>('.strip-nav-button')?.focus();
      else focus('strip-menu');
      break;
    case 'strip-home':
      void returnToStrip(false);
      break;
    case 'palette-open':
      openPalette();
      break;
    case 'palette-close':
      closePalette();
      break;
    case 'palette-stop':
      break;
    case 'palette-scope':
      if (isSearchScope(value)) {
        const palette = paletteState();
        palette.scope = value;
        palette.activeIndex = 0;
        void runPaletteSearch();
        focus('palette-input');
      }
      break;
    case 'recall-copy-mcp': {
      void run('mini_mcp_config').then((snippet) => {
        if (snippet) return copy(snippet);
      });
      break;
    }
    case 'palette-select': {
      const idx = Number(index);
      const item = flattenPaletteItems(paletteState().result)[idx];
      if (item) executePaletteItem(item);
      break;
    }
    case 'chats-provider':
      if (isChatProviderFilter(value)) {
        backToChats(chatsState());
        chatsState().provider = value;
        void loadChatsList(false, null);
      }
      break;
    case 'chats-refresh':
      void refreshChatsIndex();
      break;
    case 'chats-more':
      if (cursor !== undefined) void loadChatsList(true, Number(cursor));
      break;
    case 'chat-open':
      if (session) void openChatSession(session);
      break;
    case 'chat-back':
      backToChats(chatsState());
      render();
      break;
    case 'chat-load-more': {
      const detail = chatsState().detail;
      if (detail && cursor !== undefined) void openChatSession(detail.sessionId, true, Number(cursor));
      break;
    }
    case 'chat-copy-msg': {
      const msg = chatsState().detail?.messages.find((m) => String(m.ordinal) === ordinal);
      if (msg) void copy(msg.text);
      break;
    }
    case 'chat-copy-all': {
      const detail = chatsState().detail;
      if (detail) {
        const formatted = detail.messages
          .map((m) => `${m.role === 'user' ? 'You' : detail.providerLabel}:\n${m.text}`)
          .join('\n\n');
        void copy(formatted);
      }
      break;
    }
    case 'chat-open-folder':
      if (session) void run('mini_chats_open_folder', { sessionId: session });
      break;
    case 'tab':
      activateTab(tab as Tab, target.tagName === 'A');
      break;
    case 'wingsuit-open':
    case 'bar-mode-wingsuit':
      if (view.state.bar) {
        openWingsuitBar(action === 'bar-mode-wingsuit');
      } else {
        view.stripMenu = false;
        view.wingsuitHint = null;
        activateTab('wingsuit', true);
        focusAfterResize = 'wingsuit-input';
        focus('wingsuit-input');
      }
      break;
    case 'bar-expand': {
      // Legacy fallback: route cleanly into cohesive 504px Mini Controls instead of jumping to 400px drawer.
      const mappedTab: ControlsTab = tab === 'wingsuit' || resolveBarMode(view) === 'wingsuit'
        ? 'wingsuit'
        : tab === 'history' || tab === 'agents'
          ? 'tape'
          : 'voice';
      openControlsPopover(mappedTab, false);
      break;
    }
    case 'bar-popover-controls': {
      view.barInlineError = null;
      const targetTab = normalizeControlsTab(tab);
      openControlsPopover(targetTab, true);
      break;
    }
    case 'hd-toggle-expand': {
      if (isV13ShellLayout(resolveBarLayout(view))) {
        const surface = resolveBarSurface(view);
        const isOpen = isV13SurfaceExpanded(view, surface);
        const slide = currentV13AmbientSlide(view);
        const dot = bossAlertDot(view.state.wingsuit);
        const applyToggle = () => {
          const res = toggleV13Expand(view, {
            currentAmbientSlide: slide,
            surfaceKind: surface.kind,
            alertSessionId: dot?.sessionId,
            isOpen,
          });
          if (res === 'closed') {
            window.clearTimeout(barSearchDebounce);
            searchGuard.invalidate();
            hdExpandController.onUserCollapse();
          } else if (view.hdExpanded) {
            hdExpandController.onUserExpand();
          }
          resetTickerTimer();
          render();
          scheduleV13PillTuck(true);
          if (res === 'opened') {
            if (view.v13ContextCard?.kind === 'alert') {
              window.requestAnimationFrame(() => focus('v13-alert-reply-input'));
            } else if (view.hdExpanded && view.v13DrawerTab === 'search') {
              ensureRecentChatsLoaded();
              window.requestAnimationFrame(() => focus('bar-search-input'));
            }
          }
        };
        if (isOpen) {
          animateV13Collapse(applyToggle);
        } else {
          cancelV13ClosingAnimation();
          applyToggle();
        }
        break;
      }
      const working = isWingsuitWorking(view);
      const currentlyOpen = working ? isWorkingCardOpen(view) : Boolean(view.hdExpanded);
      if (currentlyOpen) {
        hdExpandController.onUserCollapse();
      } else {
        hdExpandController.onUserExpand();
        view.barPopover = null;
        view.barInlineError = null;
        if (view.barMode === 'search' || view.barMode === 'wingsuit-input') {
          window.clearTimeout(barSearchDebounce);
          searchGuard.invalidate();
          view.barMode = 'ticker';
          view.searchQuery = '';
          view.searchResults = [];
          view.searchChatPreview = null;
          view.searchPeek = null;
        }
      }
      render();
      break;
    }
    case 'v13-talkback-stop':
      stopTalkbackNow();
      break;
    case 'v13-mode-cycle':
      runV13ModeCycle();
      break;
    case 'v13-nav-mode': {
      if (!isV13DrawerTab(value)) break;
      if (value === 'control' && wsHoldTriggered) {
        wsHoldTriggered = false;
        break;
      }
      if (value === 'dictate' && micController.consumeClickSuppression()) {
        break;
      }
      const surface = resolveBarSurface(view);
      const activeMode = resolveV13ActiveMode(view, surface);
      if (activeMode === value) {
        // Clicking the currently active circle returns to Idle (or stops active dictation/control/speech).
        if (value === 'search') {
          animateV13Collapse(() => {
            view.v13ContextCard = null;
            hdExpandController.onUserCollapse();
            closeBarSearch();
            scheduleV13PillTuck(true);
          });
        } else if (value === 'control') {
          const ws = view.state.wingsuit;
          if (ws && (ws.voicePhase === 'listening' || ws.voicePhase === 'transcribing')) {
            if (!hasHost) previewPatchWingsuit({ voicePhase: 'idle', voiceTranscript: '', voiceLevel: 0, voiceElapsedMs: 0, voiceError: null });
            else void run('mini_wingsuit_voice_cancel');
          } else if (isWingsuitWorking(view)) {
            view.hdRunSteps = undefined;
            view.hdRunStartedAt = null;
            view.hdActiveRunId = null;
            view.hdActiveTaskTitle = null;
            view.hdUserCollapsedRunId = null;
            if (!hasHost) {
              previewPatchWingsuit({ livePhase: 'off', liveProviderLabel: null, runStage: null, pendingConfirm: null, steps: undefined, timeline: undefined });
              hdExpandController.sync();
            } else {
              void run('mini_wingsuit_stop');
            }
          } else {
            animateV13Collapse(() => {
              view.v13ContextCard = null;
              view.barMode = 'ticker';
              hdExpandController.onUserCollapse();
              render();
              scheduleV13PillTuck(true);
            });
          }
        } else if (value === 'dictate') {
          if (view.state.phase === 'listening' || view.state.phase === 'transcribing') {
            stopBarDictation();
          } else {
            animateV13Collapse(() => {
              view.v13ContextCard = null;
              view.barMode = 'ticker';
              hdExpandController.onUserCollapse();
              render();
              scheduleV13PillTuck(true);
            });
          }
        } else if (value === 'alerts') {
          if (activeAgentSpeech(view)) {
            stopTalkbackNow();
          } else {
            animateV13Collapse(() => {
              view.v13ContextCard = null;
              view.v13AlertsOpen = false;
              const alertKey = bossAlertKey(view.state.wingsuit);
              if (alertKey) view.alertDismissedId = alertKey;
              view.barMode = 'ticker';
              hdExpandController.onUserCollapse();
              render();
              scheduleV13PillTuck(true);
            });
          }
        }
        break;
      }

      // Clicking any inactive sibling jumps straight to that mode!
      cancelV13ClosingAnimation();
      const wasInSettings = Boolean(view.v13SettingsOpen);
      view.v13SettingsOpen = false;
      view.v13KeyEditorOpen = false;
      view.v13ContextCard = null;
      view.barPopover = null;
      view.barInlineError = null;
      view.v13IdleTucked = false;
      view.v13SiblingsTucked = false;
      if (view.hdExpanded) {
        view.v13DrawerTab = value;
        if (value === 'search') {
          view.barMode = 'search';
          view.v13AlertsOpen = false;
          ensureRecentChatsLoaded();
          render();
          window.requestAnimationFrame(() => focus('bar-search-input'));
        } else if (value === 'control') {
          // Switching to Control focuses the Ask Control input without auto-starting the microphone.
          view.barMode = 'wingsuit';
          view.v13AlertsOpen = false;
          render();
          window.requestAnimationFrame(() => focus('bar-ws-input'));
        } else if (value === 'dictate') {
          // Clicking the Speak/Dictate nav icon switches mode cleanly without auto-starting the mic.
          view.v13AlertsOpen = false;
          view.dictateReadyMode = true;
          view.barMode = 'dictate';
          render();
        } else {
          view.barMode = 'ticker';
          view.v13AlertsOpen = true;
          render();
        }
        if (wasInSettings) resetTickerTimer();
      } else {
        // Minimized switching keeps the bar minimized across Control, Search, and Monitor!
        if (value === 'search') {
          view.v13AlertsOpen = false;
          openBarSearch(false);
        } else if (value === 'control') {
          // Minimized Control goes straight to inline Ask Control input with cursor focused (no auto-listening).
          view.v13AlertsOpen = false;
          view.barMode = 'wingsuit-input';
          view.v13DrawerTab = 'control';
          view.wingsuitTyping = true;
          focusAfterResize = 'bar-ws-input';
          render();
          window.requestAnimationFrame(() => focus('bar-ws-input'));
        } else if (value === 'dictate') {
          // Switching to Speak/Dictate mode shows "Dictate · Tap to start speaking" without auto-listening.
          view.v13AlertsOpen = false;
          view.dictateReadyMode = true;
          view.barMode = 'dictate';
          render();
        } else {
          // Minimized Monitor stays minimized and rotates between Usage Rings and Status ("All clear").
          view.barMode = 'ticker';
          view.v13AlertsOpen = true;
          view.hdExpanded = false;
          view.hdManualExpanded = false;
          view.v13DrawerTab = 'alerts';
          view.v13MonitorSlide = 0;
          resetTickerTimer();
          render();
        }
      }
      scheduleV13PillTuck(true);
      break;
    }
    case 'v13-open-usage-provider': {
      if (!isUsageProvider(value)) break;
      if (view.v13ContextCard?.kind === 'usage-provider' && view.v13ContextCard.provider === value) {
        animateV13Collapse(() => {
          view.v13ContextCard = null;
          resetTickerTimer();
          render();
        });
        break;
      }
      cancelV13ClosingAnimation();
      view.v13ContextCard = { kind: 'usage-provider', provider: value };
      view.hdExpanded = false;
      view.hdManualExpanded = false;
      view.barPopover = null;
      resetTickerTimer();
      render();
      break;
    }
    case 'v13-context-close':
      animateV13Collapse(() => {
        view.v13ContextCard = null;
        view.v13QaBusy = false;
        view.v13QaNotice = null;
        resetTickerTimer();
        render();
      });
      break;
    case 'v13-drawer-close':
      animateV13Collapse(() => {
        view.v13SettingsOpen = false;
        view.v13KeyEditorOpen = false;
        view.v13ContextCard = null;
        hdExpandController.onUserCollapse();
        view.v13AlertsOpen = false;
        if (view.barMode === 'search') {
          closeBarSearch();
          return;
        }
        if (view.barMode === 'wingsuit' || view.barMode === 'wingsuit-input' || (view.barMode === 'dictate' && view.state.phase !== 'listening' && view.state.phase !== 'transcribing')) {
          view.barMode = 'ticker';
        }
        resetTickerTimer();
        render();
      });
      break;
    case 'v13-settings-tab': {
      if (value === 'general' || value === 'ai-voice' || value === 'apps' || value === 'dev') {
        if (value === 'dev' && !isSuperAdminEligible(view)) break;
        if (value === 'apps' && (!view.state.official || view.state.settings.hideLitePreview)) break;
        view.v13SettingsOpen = true;
        view.v13SettingsTab = value;
        render();
      }
      break;
    }
    case 'v13-settings-back': {
      setCapture(false);
      view.v13SettingsOpen = false;
      view.v13KeyEditorOpen = false;
      const targetTab = view.v13SettingsReturnTab ?? 'control';
      view.v13DrawerTab = targetTab;
      view.hdExpanded = true;
      view.hdManualExpanded = true;
      if (targetTab === 'search') {
        view.barMode = 'search';
        view.v13AlertsOpen = false;
        render();
        window.requestAnimationFrame(() => focus('bar-search-input'));
      } else if (targetTab === 'control') {
        view.barMode = 'wingsuit';
        view.v13AlertsOpen = false;
        render();
      } else if (targetTab === 'alerts') {
        view.barMode = 'ticker';
        view.v13AlertsOpen = true;
        render();
      } else {
        view.barMode = 'dictate';
        view.v13AlertsOpen = false;
        render();
      }
      break;
    }
    case 'v13-toggle-key-editor': {
      view.v13KeyEditorOpen = !view.v13KeyEditorOpen;
      render();
      if (view.v13KeyEditorOpen) {
        window.requestAnimationFrame(() => focus('ctrl-ws-key-input'));
      }
      break;
    }
    case 'v13-pick-key-vendor': {
      if (value) {
        view.wingsuitKeyVendor = value;
        view.wingsuitKeyDraft = '';
        view.v13KeyEditorOpen = true;
        render();
        window.requestAnimationFrame(() => focus('ctrl-ws-key-input'));
      }
      break;
    }
    case 'v13-dev-bar-visibility': {
      if (!isSuperAdminEligible(view)) break;
      view.devBarHidden = !(view.devBarHidden === true);
      try {
        window.localStorage.setItem('mini.devBarHidden', view.devBarHidden ? '1' : '0');
      } catch {
        // Ignore storage errors.
      }
      render();
      break;
    }
    case 'v13-drawer-tab': {
      if (!isV13DrawerTab(value)) break;
      view.v13ContextCard = null;
      view.hdExpanded = true;
      view.hdManualExpanded = true;
      view.v13DrawerTab = value;
      if (value === 'search') {
        view.barMode = 'search';
        view.v13AlertsOpen = false;
        ensureRecentChatsLoaded();
        render();
        window.requestAnimationFrame(() => focus('bar-search-input'));
      } else if (value === 'control') {
        view.barMode = 'wingsuit';
        view.v13AlertsOpen = false;
        render();
      } else if (value === 'dictate') {
        view.barMode = 'dictate';
        view.v13AlertsOpen = false;
        render();
      } else {
        view.barMode = 'ticker';
        view.v13AlertsOpen = true;
        render();
      }
      break;
    }
    case 'v13-alerts-filter':
      if (isV13AlertsFilter(value)) {
        view.v13AlertsFilter = value;
        if (value === 'voice' && hasHost) {
          void refreshHistory();
        }
        render();
      }
      break;
    case 'v13-open-alerts-hub':
      view.v13ContextCard = null;
      view.barPopover = null;
      view.barMode = 'ticker';
      view.v13AlertsOpen = true;
      view.hdExpanded = true;
      view.hdManualExpanded = true;
      view.v13DrawerTab = 'alerts';
      view.v13AlertsFilter = 'all';
      render();
      break;
    case 'v13-open-usage-speeds':
      view.v13ContextCard = null;
      view.barPopover = null;
      view.barMode = 'ticker';
      view.v13AlertsOpen = true;
      view.hdExpanded = true;
      view.hdManualExpanded = true;
      view.v13DrawerTab = 'alerts';
      view.v13AlertsFilter = 'usage-speeds';
      render();
      break;
    case 'v13-ambient-dismiss': {
      if (value === 'news' || value === 'speeds') {
        view.v13AmbientSlideDismissed = { ...(view.v13AmbientSlideDismissed ?? {}), [value]: true };
        if (value === 'news' && view.v13ContextCard?.kind === 'news') {
          view.v13ContextCard = null;
        }
        const slides = availableV13AmbientSlides(view);
        view.v13AmbientIndex = ((view.v13AmbientIndex ?? 0) % Math.max(1, slides.length));
        resetTickerTimer();
        render();
      }
      break;
    }
    case 'v13-ambient-prev':
    case 'v13-ambient-next': {
      const delta = action === 'v13-ambient-next' ? 1 : -1;
      const surface = resolveBarSurface(view);
      if (view.v13AlertsOpen && !view.hdExpanded && !view.v13SettingsOpen) {
        if (view.state.usage.readings.length > 0) {
          view.v13MonitorSlide = (((view.v13MonitorSlide ?? 0) + delta) % 2 + 2) % 2;
        }
        resetTickerTimer();
        render();
        break;
      }
      if (activeAgentSpeech(view) && !view.editorProtectsSurface) {
        stopTalkbackNow();
        const slides = availableV13AmbientSlides(view);
        if (slides.length > 0) {
          view.v13AmbientIndex = (((view.v13AmbientIndex ?? 0) + delta) % slides.length + slides.length) % slides.length;
        }
        resetTickerTimer();
        render();
        break;
      }
      if (surface.kind === 'alert' && !view.hdExpanded && !view.v13AlertsOpen) {
        const attn = attentionBossDots(view.state.wingsuit);
        if (attn.length > 1) {
          const curIdx = ((view.v13AlertIndex ?? 0) % attn.length + attn.length) % attn.length;
          const nextAlert = curIdx + delta;
          if (nextAlert >= 0 && nextAlert < attn.length) {
            view.v13AlertIndex = nextAlert;
            resetTickerTimer();
            render();
            break;
          }
        }
        const key = bossAlertKey(view.state.wingsuit);
        if (key) view.alertDismissedId = key;
        const slides = availableV13AmbientSlides(view);
        if (slides.length > 0) {
          view.v13AmbientIndex = delta > 0 ? 0 : slides.length - 1;
        }
        resetTickerTimer();
        render();
        break;
      }
      const slides = availableV13AmbientSlides(view);
      if (slides.length > 0) {
        const curSlide = currentV13AmbientSlide(view);
        if (curSlide === 'news') {
          const headlines = view.state.newsHeadlines ?? [];
          const cap = Math.min(3, headlines.length);
          const curNews = ((view.newsIndex ?? 0) % Math.max(1, headlines.length) + Math.max(1, headlines.length)) % Math.max(1, headlines.length);
          const nextNews = curNews + delta;
          if (cap > 1 && nextNews >= 0 && nextNews < cap) {
            view.newsIndex = nextNews;
            resetTickerTimer();
            render();
            break;
          }
        }
        if (curSlide === 'last-ai') {
          const summaries = collectAiSummaries(view);
          const curAi = ((view.v13LastAiIndex ?? 0) % Math.max(1, summaries.length) + Math.max(1, summaries.length)) % Math.max(1, summaries.length);
          const nextAi = curAi + delta;
          if (summaries.length > 1 && nextAi >= 0 && nextAi < summaries.length) {
            view.v13LastAiIndex = nextAi;
            resetTickerTimer();
            render();
            break;
          }
        }
        view.v13AmbientIndex = (((view.v13AmbientIndex ?? 0) + delta) % slides.length + slides.length) % slides.length;
        const landed = currentV13AmbientSlide(view);
        if (landed === 'news') {
          const cap = Math.min(3, view.state.newsHeadlines?.length ?? 0);
          view.newsIndex = delta < 0 && cap > 0 ? cap - 1 : 0;
        } else if (landed === 'last-ai') {
          const cnt = collectAiSummaries(view).length;
          view.v13LastAiIndex = delta < 0 && cnt > 0 ? cnt - 1 : 0;
        }
        resetTickerTimer();
        render();
      }
      break;
    }
    case 'v13-dev-toggle':
      view.v13DevExpanded = !view.v13DevExpanded;
      render();
      break;
    case 'v13-alert-prev':
    case 'v13-alert-next': {
      const attn = attentionBossDots(view.state.wingsuit);
      if (attn.length > 1) {
        const delta = action === 'v13-alert-prev' ? -1 : 1;
        const curSid = view.v13ContextCard?.kind === 'alert' ? view.v13ContextCard.sessionId : undefined;
        const curPos = curSid ? attn.findIndex((d) => d.sessionId === curSid) : -1;
        const baseIdx = curPos >= 0 ? curPos : (((view.v13AlertIndex ?? 0) % attn.length + attn.length) % attn.length);
        const nextIdx = ((baseIdx + delta) % attn.length + attn.length) % attn.length;
        const nextDot = attn[nextIdx];
        view.v13AlertIndex = nextIdx;
        if (view.v13ContextCard?.kind === 'alert' && nextDot) {
          view.v13ContextCard = { kind: 'alert', sessionId: nextDot.sessionId };
          view.v13QaIndex = 0;
          view.v13QaNotice = null;
        }
        resetTickerTimer();
        render();
      }
      break;
    }
    case 'v13-open-alert-card': {
      cancelV13ClosingAnimation();
      openAsk(view, session || bossAlertDot(view.state.wingsuit)?.sessionId);
      advanceCaretSpin(view);
      resetTickerTimer();
      render();
      break;
    }
    case 'v13-qa-pick': {
      const qid = target.dataset.qid ?? '';
      if (session && qid && value) {
        view.v13QaNotice = null;
        const dot = view.state.wingsuit?.bossDots?.find((d) => d.sessionId === session);
        const qs = dot?.questions ?? [];
        const q = qs.find((item) => item.id === qid);
        const cur = view.v13QaAnswers?.[session]?.[qid] ?? [];
        const hasPreview = Boolean(q?.options.some((o) => Boolean(o.preview?.trim())));
        const alreadyPicked = !q?.multiSelect && cur.length === 1 && cur[0] === value;
        const next = q?.multiSelect
          ? (cur.includes(value) ? cur.filter((v) => v !== value) : [...cur, value])
          : [value];
        view.v13QaAnswers = {
          ...(view.v13QaAnswers ?? {}),
          [session]: { ...(view.v13QaAnswers?.[session] ?? {}), [qid]: next },
        };
        if (!q?.multiSelect && view.v13QaCustom?.[session]?.[qid]) {
          view.v13QaCustom = {
            ...(view.v13QaCustom ?? {}),
            [session]: { ...(view.v13QaCustom?.[session] ?? {}), [qid]: '' },
          };
        }
        // Smooth Claude-style step forward on multi-question single-select when next page is unanswered.
        // On split-preview questions, first click pins & selects the choice so the user can inspect/compare
        // its preview (or click Next ->); clicking an already-selected choice advances immediately.
        if (!q?.multiSelect && qs.length > 1 && (!hasPreview || alreadyPicked)) {
          const curIdx = view.v13QaIndex ?? 0;
          if (curIdx + 1 < qs.length) {
            const nextQ = qs[curIdx + 1];
            const nextPicked = view.v13QaAnswers?.[session]?.[nextQ.id] ?? [];
            const nextCustom = (view.v13QaCustom?.[session]?.[nextQ.id] ?? '').trim();
            if (nextPicked.length === 0 && !nextCustom) {
              view.v13QaIndex = curIdx + 1;
            }
          }
        }
        render();
      }
      break;
    }
    case 'v13-qa-prev':
    case 'v13-qa-next': {
      const dot = (session
        ? view.state.wingsuit?.bossDots?.find((d) => d.sessionId === session)
        : undefined) ?? bossAlertDot(view.state.wingsuit);
      const total = dot?.questions?.length ?? 0;
      if (total > 1) {
        view.v13QaNotice = null;
        const cur = view.v13QaIndex ?? 0;
        view.v13QaIndex = Math.max(0, Math.min(total - 1, cur + (action === 'v13-qa-next' ? 1 : -1)));
        render();
      }
      break;
    }
    case 'v13-qa-next-unanswered': {
      const dot = (session
        ? view.state.wingsuit?.bossDots?.find((d) => d.sessionId === session)
        : undefined) ?? bossAlertDot(view.state.wingsuit);
      const qs = dot?.questions ?? [];
      if (dot && qs.length > 1) {
        view.v13QaNotice = null;
        const cur = view.v13QaIndex ?? 0;
        let nextIdx = -1;
        for (let step = 1; step <= qs.length; step++) {
          const cand = (cur + step) % qs.length;
          const q = qs[cand];
          const picked = view.v13QaAnswers?.[dot.sessionId]?.[q.id] ?? [];
          const custom = (view.v13QaCustom?.[dot.sessionId]?.[q.id] ?? '').trim();
          if (picked.length === 0 && !custom) {
            nextIdx = cand;
            break;
          }
        }
        view.v13QaIndex = nextIdx >= 0 ? nextIdx : Math.min(qs.length - 1, cur + 1);
        render();
      }
      break;
    }
    case 'v13-qa-skip': {
      const alertKey = bossAlertKey(view.state.wingsuit);
      if (alertKey) view.alertDismissedId = alertKey;
      animateV13Collapse(() => {
        view.v13ContextCard = null;
        view.v13QaIndex = 0;
        view.v13QaBusy = false;
        view.v13QaNotice = null;
        resetTickerTimer();
        render();
      });
      break;
    }
    case 'v13-qa-submit': {
      const dot = (session
        ? view.state.wingsuit?.bossDots?.find((d) => d.sessionId === session)
        : undefined) ?? bossAlertDot(view.state.wingsuit);
      if (dot) {
        submitStructuredQaAnswers(dot);
      }
      break;
    }
    case 'v13-news-prev':
    case 'v13-news-next': {
      const len = view.state.newsHeadlines?.length ?? 0;
      if (len > 0) {
        const delta = action === 'v13-news-next' ? 1 : -1;
        view.newsIndex = (((view.newsIndex ?? 0) + delta) % len + len) % len;
        resetTickerTimer();
        render();
      }
      break;
    }
    case 'v13-news-refresh': {
      if (hasHost) {
        const mark = replies.mark();
        void run('mini_news_refresh').then((state) => {
          if (state && replies.fresh(mark)) {
            view.state = state;
            render();
          }
        });
      } else {
        render();
      }
      break;
    }
    case 'v13-usage-speeds-refresh': {
      if (hasHost) {
        const markUsage = replies.mark();
        void run('mini_usage_refresh').then((state) => {
          if (state && replies.fresh(markUsage)) {
            view.state = state;
            render();
          }
        });
        if (view.state.official && !view.state.wingsuit?.localOnly) {
          const markSpeeds = replies.mark();
          void run('mini_model_speeds_refresh').then((state) => {
            if (state && replies.fresh(markSpeeds)) {
              view.state = state;
              render();
            }
          });
        }
      } else {
        render();
      }
      break;
    }
    case 'v13-set-default-hotkey': {
      if (value === 'search' || value === 'control' || value === 'dictate') {
        void setSettings({ defaultHotkeyAction: value satisfies DefaultHotkeyAction });
      }
      break;
    }
    case 'v13-search-recency':
      view.v13SearchRecency = view.v13SearchRecency === 'all' ? '7d' : 'all';
      render();
      break;
    case 'v13-recent-chat-open': {
      const sid = target.dataset.session;
      const chat = sid ? chatsState().hits.find((c) => c.sessionId === sid) : undefined;
      if (chat) {
        view.barMode = 'search';
        view.v13DrawerTab = 'search';
        view.hdExpanded = true;
        view.hdManualExpanded = true;
        openInlineChatPreview({
          kind: 'chat',
          id: `chat:${chat.sessionId}`,
          badge: 'Chat',
          sessionId: chat.sessionId,
          title: chat.title || 'Untitled session',
          subtitle: (chat.ask ?? '').trim() || chat.providerLabel,
          providerLabel: chat.providerLabel,
          age: undefined,
        });
      } else if (value) {
        view.barMode = 'search';
        view.v13DrawerTab = 'search';
        applySearchVoiceText(value, true);
      }
      break;
    }
    case 'v13-search-history-pick':
      if (value) {
        view.barMode = 'search';
        view.v13DrawerTab = 'search';
        applySearchVoiceText(value, true);
        const drawerInput = root.querySelector<HTMLInputElement>('#drawer-search-input');
        if (drawerInput) drawerInput.value = value;
      }
      break;
    case 'bar-agent-dismiss': {
      const speech = activeAgentSpeech(view);
      if (speech) view.agentCaptionDismissedText = speech.text;
      render();
      break;
    }
    case 'copy-last-take': {
      const latest = view.state.lastResult?.text ?? view.history[0]?.text ?? view.state.lastTakePreview;
      if (latest) {
        const feedbackKey = take || 'copy-last-take';
        void copy(latest).then((ok) => {
          if (ok) flashCopied(feedbackKey);
        });
      }
      break;
    }
    case 'bar-search-filter': {
      if (isHorizonSearchFilter(value)) {
        view.searchFilter = value;
        view.searchSelected = 0;
        render();
        focus('bar-search-input');
      }
      break;
    }
    case 'bar-search-wingsuit': {
      const q = (view.searchQuery ?? '').trim();
      closeBarSearch();
      if (q) {
        submitWingsuitUtterance(q);
      }
      break;
    }
    case 'bar-search-open-lite': {
      if (view.state.official) {
        handleLitePortal('search', session || view.searchPeek?.sessionId || null);
      }
      break;
    }
    case 'bar-search-copy-thread': {
      const peek = view.searchPeek ?? view.searchChatPreview;
      if (peek) {
        const text = peek.messages && peek.messages.length > 0
          ? peek.messages.map((m) => `${m.label}:\n${m.text}`).join('\n\n')
          : peek.snippet;
        void copy(text).then((ok) => {
          if (ok) flashCopied(`chat-thread:${peek.sessionId}`);
        });
      }
      break;
    }
    case 'toggle-auto-expand':
      void setSettings({ autoExpandWorking: !(view.state.settings.autoExpandWorking !== false) });
      break;
    case 'toggle-audio-alerts':
      void setSettings({ audioAlerts: !(view.state.settings.audioAlerts !== false) });
      break;
    case 'set-theme': {
      if (value === 'dark' || value === 'light' || value === 'auto') {
        view.themePref = value;
        try {
          window.localStorage.setItem(THEME_STORAGE_KEY, value);
        } catch {
          // Ignore storage errors.
        }
        applyLocalTheme(value, view.state.settings.followCoreLook === true);
        render();
      }
      break;
    }
    case 'v13-toggle-theme': {
      const currentlyLight = document.documentElement.dataset.miniMode === 'light';
      const nextTheme: MiniThemePref = currentlyLight ? 'dark' : 'light';
      view.themePref = nextTheme;
      try {
        window.localStorage.setItem(THEME_STORAGE_KEY, nextTheme);
      } catch {
        // Ignore storage errors.
      }
      if (view.state.settings.followCoreLook) {
        void setSettings({ followCoreLook: false });
      }
      applyLocalTheme(nextTheme, false);
      render();
      break;
    }
    case 'set-color-style': {
      if (value === 'satin-mist' || value === 'matte-charcoal' || value === 'lite-blue' || value === 'deep-navy') {
        void setSettings({ colorStyle: value });
      }
      break;
    }
    case 'set-corner-style': {
      if (value === 'subtle' || value === 'pronounced') {
        void setSettings({ cornerStyle: value });
      }
      break;
    }
    case 'set-subnav-style': {
      if (value === 'soft-wash' || value === 'underline' || value === 'minimal-dot') {
        void setSettings({ subnavStyle: value });
      }
      break;
    }
    case 'set-idle-pill-style': {
      if (value === 'small-icons' || value === 'color-bars') {
        void setSettings({ idlePillStyle: value });
      }
      break;
    }
    case 'set-density': {
      if (value === 'compact' || value === 'balanced' || value === 'airy') {
        void setSettings({ density: value });
      }
      break;
    }
    case 'set-font-size': {
      if (value === 'small' || value === 'medium' || value === 'large') {
        void setSettings({ fontSize: value });
      }
      break;
    }
    case 'set-bar-layout': {
      const validLayouts: readonly MiniBarLayout[] = [
        'ambient-dock',
        'accordion-pill',
        'tri-icon',
        'dual-capsule',
        'jev-omni',
        'command-pills',
        'logo-boss',
        'hybrid',
      ];
      if (value && validLayouts.includes(value as MiniBarLayout)) {
        const nextLayout = value as MiniBarLayout;
        const patch: SettingsPatch = { barLayout: nextLayout };
        // Selecting Jev Omni when smart routing is Off upgrades routing so it works immediately.
        if (nextLayout === 'jev-omni' && (view.state.settings.smartVoiceRouting ?? 'wake-word') === 'off') {
          const ws = view.state.wingsuit;
          const hasJevKey = Boolean(ws?.hasJevKey || ws?.savedKeyVendors?.includes('typesafe'));
          patch.smartVoiceRouting = hasJevKey ? 'auto-jev' : 'wake-word';
        }
        void setSettings(patch);
        resetTickerTimer();
      }
      break;
    }
    case 'set-smart-voice-routing': {
      if (value === 'off' || value === 'wake-word' || value === 'auto-jev') {
        void setSettings({ smartVoiceRouting: value as MiniSmartVoiceRouting });
      }
      break;
    }
    case 'bar-width-step': {
      const delta = Number(value);
      if (Number.isFinite(delta) && delta !== 0) {
        const minW = view.state.settings.minimalMode === true ? BAR_MIN_WIDTH_MINIMAL : BAR_MIN_WIDTH;
        const current = resolveBarWidth(view);
        const nextWidth = Math.max(minW, Math.min(BAR_MAX_WIDTH, Math.round(current + delta)));
        void setSettings({ barWidth: nextWidth });
      }
      break;
    }
    case 'reset-bar-width':
      void setSettings({ barWidth: null });
      break;
    case 'toggle-wingsuit-local-only': {
      const ws = view.state.wingsuit;
      if (!ws) break;
      const nextLocal = !ws.localOnly;
      const localSpec = ws.configuredApiProviders?.find((p) => p.spec.startsWith('ollama:'))?.spec ?? 'fake:demo';
      const cloudSpec = ws.detectedClis?.codex
        ? 'cli:codex'
        : ws.detectedClis?.claude
          ? 'cli:claude'
          : 'gemini:gemini-2.5-flash';
      const targetSpec = nextLocal ? localSpec : cloudSpec;
      if (!hasHost) {
        previewPatchWingsuit({
          providerSpec: targetSpec,
          providerLabel: nextLocal ? (targetSpec === 'fake:demo' ? 'Offline Demo' : targetSpec) : 'Gemini 2.5 Flash',
          localOnly: nextLocal,
          egressRecipient: nextLocal ? 'Local device only (zero network egress)' : targetSpec,
        });
      } else {
        void run('mini_wingsuit_set_provider', { spec: targetSpec });
      }
      break;
    }
    case 'settings-window-close':
      setCapture(false);
      if (hasHost) {
        void call('mini_settings_close');
      } else {
        closeBarPopover(false);
      }
      break;
    case 'reset-window-position':
      if (!hasHost) {
        view.state = {
          ...view.state,
          settings: { ...view.state.settings, windowPosition: null },
        };
        render();
      } else {
        const mark = replies.mark();
        void run('mini_reset_window_position').then((state) => {
          if (state && replies.fresh(mark)) {
            view.state = state;
            render();
          }
        });
      }
      break;
    case 'bar-popover-pad':
      openCatchPadPopover(false);
      break;
    case 'bar-error-dismiss':
      view.barInlineError = null;
      view.failure = null;
      render();
      break;
    case 'bar-popover-clipboard':
      openClipboardPopover(true);
      break;
    case 'bar-popover-watchtower':
      openWatchtowerPopover(true);
      break;
    case 'bar-popover-usage':
      openUsagePopover(true);
      break;
    case 'bar-popover-close':
      closeBarPopover(false);
      break;
    case 'bar-lite-portal':
      handleLitePortal(isLiteOpenTab(tab) ? tab : null);
      break;
    case 'open-lite-download':
      closeBarPopover(false);
      if (hasHost) void run('mini_open_destination', { destination: 'lite', menu: 'preview' });
      break;
    case 'hide-lite-preview':
      view.barPopover = null;
      void setSettings({ hideLitePreview: true });
      break;
    case 'showcase-tab':
      if (isShowcaseTab(value)) {
        view.showcaseTab = value;
        render();
      }
      break;
    case 'controls-tab':
      if (isControlsTab(value)) {
        setCapture(false);
        view.confirmSettingsAction = undefined;
        view.controlsTab = value;
        render();
        if (value === 'mini') refreshSharedLook();
        if (value === 'tape' && hasHost) void refreshHistory();
      }
      break;
    case 'controls-dict-kind':
      if (value === 'spelling' || value === 'snippet') {
        view.controlsDictKind = value;
        render();
      }
      break;
    case 'controls-dict-edit': {
      if (view.dictionaryBusy || !value) break;
      const entry = view.state.dictionary.find((item) => item.id === value);
      if (entry) {
        view.controlsDictEditId = entry.id;
        view.controlsDictKind = entry.kind ?? 'spelling';
        view.controlsDictSpoken = entry.spoken;
        view.controlsDictPreferred = entry.preferred;
        render();
        const spokenEl = root.querySelector<HTMLInputElement>('#ctrl-dict-spoken');
        const prefEl = root.querySelector<HTMLInputElement | HTMLTextAreaElement>('#ctrl-dict-preferred');
        if (spokenEl) spokenEl.value = entry.spoken;
        if (prefEl) prefEl.value = entry.preferred;
        prefEl?.focus();
      }
      break;
    }
    case 'controls-dict-cancel':
      view.controlsDictEditId = undefined;
      view.controlsDictSpoken = '';
      view.controlsDictPreferred = '';
      render();
      break;
    case 'controls-dict-add':
      void submitControlsDictEntry();
      break;
    case 'tape-filter':
      if (isTapeFilter(value)) {
        view.tapeFilter = value;
        render();
      }
      break;
    case 'tape-clear-ask':
      view.confirmSettingsAction = 'clear-activity';
      render();
      break;
    case 'toggle-app-context':
      void setSettings({ appContextEnabled: !(view.state.settings.appContextEnabled !== false) });
      break;
    case 'toggle-lite-portal':
      void setSettings({ hideLitePreview: !(view.state.settings.hideLitePreview === true) });
      break;
    case 'bar-rebind-hotkey':
      if (hasHost && view.windowKind !== 'settings') {
        openControlsPopover('voice', false);
        break;
      }
      openControlsPopover('voice', false);
      recorder = shortcutRecorder(view.state.platform);
      setCapture(true);
      render();
      break;
    case 'app-quick-action': {
      const prompt = view.state.activeApp?.quickPrompt?.trim();
      if (prompt) {
        openWingsuitBar();
        submitWingsuitUtterance(prompt);
      }
      break;
    }
    case 'paste-take':
      if (value) {
        const fbId = take ? (take.includes(':') ? take : `paste:${take}`) : undefined;
        pasteTakeText(value, fbId);
      }
      break;
    case 'copy-text':
      if (value) {
        const fbId = take;
        void copy(value).then((ok) => {
          if (ok && fbId && view.state.bar) flashCopied(fbId);
        });
      }
      break;
    case 'promote-last-take': {
      const seed = (value ?? '').trim().split(/\s+/u).slice(0, 4).join(' ');
      view.controlsDictKind = 'spelling';
      view.controlsDictPreferred = seed;
      view.controlsDictSpoken = '';
      openControlsPopover('voice', false);
      focusAfterResize = 'ctrl-dict-preferred';
      break;
    }
    case 'voice-lens':
      if (isVoiceLens(value)) applyVoiceLens(value);
      break;
    case 'pin-app-lens': {
      const proc = target.dataset.process ?? view.state.activeApp?.process ?? '';
      if (!proc) break;
      const pinned = resolvePinnedAppLens(view.state);
      if (pinned) {
        setAppVoiceProfile(pinned.key, null);
      } else {
        const lensCandidate = target.dataset.lens;
        const targetLens: VoiceLens = isVoiceLens(lensCandidate) ? lensCandidate : resolveEffectiveLens(view.state);
        setAppVoiceProfile(normalizeAppProcessStem(proc), targetLens);
      }
      break;
    }
    case 'remove-app-profile':
      if (value) setAppVoiceProfile(value, null);
      break;
    case 'toggle-private-mode':
      togglePrivateMode();
      break;
    case 'toggle-always-own-shortcut': {
      const next = !(view.state.settings.alwaysOwnShortcut === true);
      if (!hasHost) {
        view.state = {
          ...view.state,
          settings: { ...view.state.settings, alwaysOwnShortcut: next },
          ...(next ? { owner: { owner: 'this', ownerLabel: 'Automater Mini', canTakeOver: false } } : {}),
        };
        render();
      } else {
        void setSettings({ alwaysOwnShortcut: next });
      }
      break;
    }
    case 'toggle-jev': {
      const gate = canEnableJev(view.state.wingsuit);
      if (!gate.allowed) {
        view.wingsuitHint = gate.reason;
        view.wingsuitReplyDismissedId = null;
        render();
        break;
      }
      const next = !isJevEffectivelyEnabled(view.state);
      if (!hasHost) {
        view.state = {
          ...view.state,
          settings: { ...view.state.settings, jevEnabled: next },
          ...(view.state.wingsuit ? { wingsuit: { ...view.state.wingsuit, jevEnabled: next } } : {}),
        };
        render();
      } else {
        void setSettings({ jevEnabled: next });
      }
      break;
    }
    case 'jev-test':
      runJevTest();
      break;
    case 'watchtower-select': {
      const idx = Number(index);
      if (Number.isFinite(idx)) {
        view.watchtowerSelected = idx;
        render();
        focus('wt-reply-input');
      }
      break;
    }
    case 'watchtower-quick-reply': {
      if (session && value && target.dataset.ask) {
        submitAskAnswer({ sessionId: session, askId: target.dataset.ask, reply: value });
      } else if (session && value) {
        const dot = view.state.wingsuit?.bossDots?.find((d) => d.sessionId === session);
        submitWatchtowerReply(session, value, dot?.title);
      }
      break;
    }
    case 'undo-snippet':
      undoLatestSnippet();
      break;
    case 'ws-set-provider':
      if (value) {
        if (!hasHost) {
          const localOnly = value.startsWith('fake:') || value.startsWith('ollama:');
          const label = value === 'cli:codex' ? 'CLI · codex'
            : value === 'cli:claude' ? 'CLI · claude'
              : value === 'fake:demo' ? 'Offline Demo'
                : value.startsWith('ollama:') ? `Local GPU · ${value.slice('ollama:'.length)}`
                  : value;
          previewPatchWingsuit({
            providerSpec: value,
            providerLabel: label,
            localOnly,
            egressRecipient: localOnly ? 'Local device only (zero network egress)' : `CLI · ${value.replace(/^cli:/u, '')}`,
          });
        } else {
          void run('mini_wingsuit_set_provider', { spec: value });
        }
      }
      break;
    case 'flight-key-toggle':
      view.flightKeyOpen = !view.flightKeyOpen;
      render();
      if (view.flightKeyOpen) focus('flight-key-input');
      break;
    case 'flight-save-key':
      saveWingsuitApiKey(false, 'flight-key-input');
      break;
    case 'flight-clear-key':
      saveWingsuitApiKey(true, 'flight-key-input');
      break;
    case 'ctrl-ws-save-key':
      saveWingsuitApiKey(false, 'ctrl-ws-key-input');
      break;
    case 'ctrl-ws-clear-key':
      saveWingsuitApiKey(true, 'ctrl-ws-key-input');
      break;
    case 'usage-refresh':
      if (hasHost) {
        const mark = replies.mark();
        void run('mini_usage_refresh').then((state) => {
          if (state && replies.fresh(mark)) {
            view.state = state;
            render();
          }
        });
      }
      break;
    case 'usage-toggle-chip':
      if (isUsageProvider(value)) toggleUsageProvider(value);
      break;
    case 'pad-capture-toggle': {
      const armed = view.state.padCaptureArmed !== true;
      if (!hasHost) {
        view.state = { ...view.state, padCaptureArmed: armed };
        render();
      } else {
        const mark = replies.mark();
        void run('mini_set_pad_capture', { armed }).then((state) => {
          if (state && replies.fresh(mark)) {
            view.state = state;
            render();
          }
        });
      }
      break;
    }
    case 'pad-dictate':
      startBarDictation(false, 'pad');
      break;
    case 'pad-paste-all': {
      const ta = root.querySelector<HTMLTextAreaElement>('#bar-catch-pad');
      const text = (ta?.value ?? view.noteDraft ?? view.state.settings.note).trim();
      if (text) {
        pasteTakeText(text, 'pad-paste-all', (outcome) => {
          if (outcome === 'pasted' || outcome === 'copied') {
            closeBarPopover(true);
          }
        });
      }
      break;
    }
    case 'pad-send-wingsuit': {
      const ta = root.querySelector<HTMLTextAreaElement>('#bar-catch-pad');
      const text = (ta?.value ?? view.noteDraft ?? view.state.settings.note).trim();
      if (text) {
        openWingsuitBar();
        submitWingsuitUtterance(text);
      }
      break;
    }
    case 'pad-clear': {
      const ta = root.querySelector<HTMLTextAreaElement>('#bar-catch-pad');
      if (ta) ta.value = '';
      changeNote('');
      if (!hasHost) view.state = { ...view.state, settings: { ...view.state.settings, note: '' } };
      render();
      focus('bar-catch-pad');
      break;
    }
    case 'bar-search-preview-back':
      view.searchChatPreview = null;
      view.searchPeek = null;
      render();
      focus('bar-search-input');
      break;
    case 'bar-search-preview-copy': {
      const peek = view.searchPeek ?? view.searchChatPreview;
      if (peek) {
        const previewId = `chat-preview:${peek.sessionId}`;
        const replyMsg = [...(peek.messages ?? [])].reverse().find((m) => m.role === 'assistant');
        void copy(replyMsg?.text ?? peek.snippet).then((ok) => {
          if (ok) flashCopied(previewId);
        });
      }
      break;
    }
    case 'bar-wingsuit-options':
      view.wingsuitTyping = false;
      view.barPopover = view.barPopover === 'flight-rack' ? null : 'flight-rack';
      view.flightKeyOpen = false;
      render();
      break;
    case 'bar-wingsuit-reply-dismiss':
      if (value) view.wingsuitReplyDismissedId = value;
      if (value?.startsWith('hint:')) view.wingsuitHint = null;
      if (value?.startsWith('failure:')) view.failure = null;
      render();
      break;
    case 'bar-wingsuit-reply-copy': {
      const reply = activeWingsuitReply(view);
      if (reply) {
        const replyFeedbackId = `ws-reply:${reply.id}`;
        void copy(reply.text).then((ok) => {
          if (ok) flashCopied(replyFeedbackId);
        });
      }
      break;
    }
    case 'bar-fleet-click':
      openWatchtowerPopover(true);
      break;
    case 'bar-mode-exit':
      window.clearTimeout(hoverEnterTimer);
      window.clearTimeout(barSearchDebounce);
      hoverEnterTimer = undefined;
      searchGuard.invalidate();
      view.pendingWingsuitUtterance = null;
      view.pendingWatchtowerReply = null;
      view.barInlineError = null;
      if (micController.isStarting() || view.state.phase === 'listening' || view.state.phase === 'transcribing') {
        micController.cancelDictation();
        break;
      }
      view.barMode = 'ticker';
      view.barHovered = false;
      view.barPopover = null;
      view.flightKeyOpen = false;
      view.wingsuitTyping = false;
      view.searchQuery = '';
      view.searchResults = [];
      view.searchChatPreview = null;
      view.searchSelected = 0;
      render();
      break;
    case 'bar-wingsuit-typing':
      view.barMode = 'wingsuit';
      view.barPopover = null;
      view.wingsuitTyping = true;
      focusAfterResize = 'bar-wingsuit-input';
      render();
      focus('bar-wingsuit-input');
      break;
    case 'bar-wingsuit-typing-close':
      view.wingsuitTyping = false;
      render();
      break;
    case 'bar-wingsuit-run': {
      const barInput = root.querySelector<HTMLInputElement>('#bar-wingsuit-input');
      const text = (barInput?.value ?? view.wingsuitDraft ?? '').trim();
      view.wingsuitTyping = false;
      if (text) submitWingsuitUtterance(text);
      else render();
      break;
    }
    case 'dictation-toggle':
    case 'bar-dictate':
    case 'bar-mode-dictate':
      if (micController.consumeClickSuppression()) {
        break;
      }
      if (view.state.phase === 'listening') stopBarDictation();
      else startBarDictation(false, 'pill');
      break;
    case 'bar-search-open':
    case 'bar-mode-search':
      if (stripDragMoved) {
        stripDragMoved = false;
        break;
      }
      openBarSearch(action === 'bar-mode-search');
      break;
    case 'bar-search-close':
      closeBarSearch();
      break;
    case 'bar-ambient-dismiss':
      clearAmbientFlash(true);
      break;
    case 'search-voice-toggle': {
      clearAmbientFlash(false);
      if (view.searchVoiceActive) {
        if (!hasHost) {
          view.searchVoiceActive = false;
          if (view.state.wingsuit) {
            view.state = {
              ...view.state,
              wingsuit: { ...view.state.wingsuit, voicePhase: 'idle', voiceTranscript: '', voiceLevel: 0, voiceElapsedMs: 0 },
            };
          }
          const finalText = (view.searchQuery ?? '').trim() || 'invoice';
          applySearchVoiceText(finalText, true);
        } else {
          void run('mini_wingsuit_voice_stop');
        }
      } else {
        view.searchVoiceActive = true;
        view.wingsuitHint = null;
        view.barInlineError = null;
        if (!hasHost) {
          if (view.state.wingsuit) {
            view.state = {
              ...view.state,
              wingsuit: {
                ...view.state.wingsuit,
                voicePhase: 'listening',
                voiceTranscript: 'invoice',
                voiceLevel: 0.68,
                voiceElapsedMs: 1200,
                voiceError: null,
              },
            };
          }
          applySearchVoiceText('invoice', true);
        } else {
          render();
          void call('mini_wingsuit_voice_start', { forSearch: true }).catch((error) => {
            view.searchVoiceActive = false;
            view.barInlineError = commandFailure(error);
            render();
          });
        }
      }
      break;
    }
    case 'open-desktop-app': {
      if (!hasHost) break;
      void call('mini_open_desktop').catch(() => {
        void run('mini_open_destination', { destination: 'desktop' });
      });
      break;
    }
    case 'bar-mode-wingsuit-input':
      if (wsHoldTriggered) {
        wsHoldTriggered = false;
        break;
      }
      if (stripDragMoved) {
        stripDragMoved = false;
        break;
      }
      openBarWingsuitInput(true);
      break;
    case 'bar-ws-input-close':
      closeBarWingsuitInput();
      break;
    case 'run-last-take-in-wingsuit': {
      const spoken = (view.state.lastResult?.text ?? view.history[0]?.text ?? view.state.lastTakePreview ?? '').trim();
      if (!spoken) break;
      view.barMode = 'ticker';
      if (!hasHost && view.state.bar) {
        view.state = {
          ...view.state,
          phase: 'idle',
          bar: { content: 'home', stage: 'press', countdown: null, fading: false },
        };
      }
      submitWingsuitUtterance(spoken);
      break;
    }
    case 'bar-search-select': {
      const trimmedQ = (view.searchQuery ?? '').trim();
      if (!trimmedQ) break;
      recordV13SearchHistory(trimmedQ);
      const idx = Number(index);
      const filtered = filterSearchHits(view.searchResults ?? [], view.searchFilter);
      const hit = filtered[idx];
      if (hit) executeBarSearchHit(hit);
      break;
    }
    case 'bar-alert-check': {
      const alertKey = bossAlertKey(view.state.wingsuit);
      if (alertKey) view.alertDismissedId = alertKey;
      view.barPopover = null;
      view.barMode = 'wingsuit';
      view.wingsuitTyping = false;
      submitWingsuitUtterance(`check ${value || 'agents'}`);
      break;
    }
    case 'bar-alert-dismiss': {
      window.clearTimeout(hoverEnterTimer);
      hoverEnterTimer = undefined;
      const alertKey = bossAlertKey(view.state.wingsuit);
      if (alertKey) view.alertDismissedId = alertKey;
      view.barMode = 'ticker';
      view.barHovered = false;
      render();
      break;
    }
    case 'bar-ticker-dot': {
      const idx = Number(index);
      if (Number.isFinite(idx)) {
        view.tickerIndex = idx;
        view.tickerManual = true;
        resetTickerTimer();
        render();
      }
      break;
    }
    case 'bar-ticker-next': {
      const next = ((view.tickerIndex ?? 0) + 1) % 4;
      view.tickerIndex = next;
      view.tickerManual = true;
      if (next === 0 && (view.state.newsHeadlines?.length ?? 0) > 1) {
        view.newsIndex = ((view.newsIndex ?? 0) + 1) % view.state.newsHeadlines!.length;
      }
      resetTickerTimer();
      render();
      break;
    }
    case 'bar-ticker-news': {
      const idx = Number(index ?? 0);
      if (hasHost && Number.isFinite(idx)) void run('mini_open_news_item', { index: idx });
      break;
    }
    case 'bar-copy-last': {
      const latest = view.state.lastResult?.text ?? view.history[0]?.text ?? view.state.lastTakePreview;
      if (latest) {
        void copy(latest).then((ok) => {
          if (ok) flashCopied('bar-copy-last');
        });
      }
      break;
    }
    case 'ws-voice-stop':
      if (!hasHost) {
        previewPatchWingsuit({ voicePhase: 'idle', voiceTranscript: '', voiceLevel: 0, voiceElapsedMs: 0 });
        submitWingsuitUtterance('Briefly describe what is on my screen right now.');
      } else {
        void run('mini_wingsuit_voice_stop');
      }
      break;
    case 'ws-voice-start':
    case 'wingsuit-voice-toggle': {
      view.barMode = 'wingsuit';
      view.v13AlertsOpen = false;
      if (view.state.wingsuit && view.state.wingsuit.livePhase !== 'off') {
        if (!hasHost) previewPatchWingsuit({ livePhase: 'off', liveProviderLabel: null });
        else void run('mini_wingsuit_toggle_live', { direct: false });
        break;
      }
      triggerWingsuitVoiceStart();
      break;
    }
    case 'wingsuit-live-voice-mode-btn': {
      if (
        value === 'auto'
        || value === 'gemini-live'
        || value === 'gemini-duplex'
        || value === 'openai-realtime'
        || value === 'hands-free'
      ) {
        const mode = value as Commands['mini_wingsuit_set_live_voice_mode'][0]['mode'];
        if (!hasHost) {
          const labelMap: Record<typeof mode, string> = {
            auto: 'Automater Fast · Direct & Hybrid',
            'gemini-live': 'Gemini Live 1',
            'gemini-duplex': 'Gemini Duplex',
            'openai-realtime': 'GPT Realtime 2.1',
            'hands-free': 'Hands-Free',
          };
          previewPatchWingsuit({ liveVoiceMode: mode, liveEffectiveLabel: labelMap[mode], liveError: null });
        } else {
          void run('mini_wingsuit_set_live_voice_mode', { mode });
        }
      }
      break;
    }
    case 'ws-voice-cancel':
    case 'wingsuit-voice-cancel':
      if (!hasHost) {
        previewPatchWingsuit({ voicePhase: 'idle', voiceTranscript: '', voiceLevel: 0, voiceElapsedMs: 0, voiceError: null });
      } else {
        void run('mini_wingsuit_voice_cancel');
      }
      break;
    case 'wingsuit-options-toggle':
      view.wingsuitOptionsOpen = !view.wingsuitOptionsOpen;
      render();
      break;
    case 'wingsuit-speak-toggle': {
      const next = !(view.state.wingsuit?.speakReplies ?? true);
      if (!hasHost) previewPatchWingsuit({ speakReplies: next });
      else void run('mini_wingsuit_set_speak_replies', { enabled: next });
      break;
    }
    case 'wingsuit-quick':
      if (value === '__hud__') {
        if (!hasHost) window.open('/overlay.html?demo=1', '_blank', 'noopener');
        else void run('mini_wingsuit_preview_overlay');
      } else if (value) {
        submitWingsuitUtterance(value);
      }
      break;
    case 'wingsuit-run':
      submitWingsuitUtterance();
      break;
    case 'wingsuit-try-demo':
      if (!hasHost) {
        previewPatchWingsuit({ mode: 'dry-run' });
        submitWingsuitUtterance('scroll down');
      } else {
        void run('mini_wingsuit_set_mode', { mode: 'dry-run' }).then(() =>
          run('mini_wingsuit_run', { utterance: 'scroll down' }),
        );
      }
      break;
    case 'wingsuit-mode':
      if (value === 'background' || value === 'guide' || value === 'drive' || value === 'dry-run') {
        const oneApp = value === 'background';
        if (hasHost) void run('mini_wingsuit_set_mode', { mode: value });
        else previewPatchWingsuit({ mode: value, targetScope: oneApp ? 'private-app' : 'screen', privateApp: oneApp ? 'Cursor' : null, choosingApp: false });
      }
      break;
    case 'wingsuit-choose-app':
      if (hasHost) void run('mini_wingsuit_choose_app', { on: value === 'on' });
      else previewPatchWingsuit({ choosingApp: value === 'on' });
      break;
    case 'wingsuit-target':
      if (value === 'screen' || value === 'private-app' || value === 'ai-fleet') {
        const resolved = resolveWingsuitTargetArgs(view.state, value);
        if (!resolved.ok) {
          view.wingsuitHint = resolved.hint;
          view.wingsuitReplyDismissedId = null;
          render();
          break;
        }
        if (!hasHost) previewPatchWingsuit({ targetScope: resolved.scope, privateApp: resolved.privateApp });
        else void run('mini_wingsuit_set_target', { scope: resolved.scope, privateApp: resolved.privateApp });
      }
      break;
    case 'wingsuit-accept-disclosure':
    case 'ws-accept-disclosure': {
      const queued = view.pendingWingsuitUtterance ?? null;
      const queuedReply = view.pendingWatchtowerReply ?? null;
      view.pendingWingsuitUtterance = null;
      view.pendingWatchtowerReply = null;
      if (!hasHost) {
        previewPatchWingsuit({ disclosureAccepted: true });
        if (queuedReply) {
          view.barPopover = 'watchtower';
          submitWatchtowerReply(queuedReply.sessionId, queuedReply.reply, queuedReply.title);
        } else if (queued) {
          submitWingsuitUtterance(queued);
        }
      } else {
        void run('mini_wingsuit_accept_disclosure').then((state) => {
          if (state) {
            view.state = state;
            render();
            if (queuedReply && state.wingsuit?.disclosureAccepted) {
              view.barPopover = 'watchtower';
              submitWatchtowerReply(queuedReply.sessionId, queuedReply.reply, queuedReply.title);
            } else if (queued && state.wingsuit?.disclosureAccepted) {
              submitWingsuitUtterance(queued);
            }
          } else {
            if (queued) view.pendingWingsuitUtterance = queued;
            if (queuedReply) view.pendingWatchtowerReply = queuedReply;
            render();
          }
        });
      }
      break;
    }
    case 'mini-hosted-refresh':
    case 'mini-hosted-send':
    case 'mini-hosted-verify':
    case 'mini-hosted-billing':
    case 'mini-hosted-cancel':
    case 'mini-hosted-disconnect': {
      if (!hasHost || !view.state.wingsuit?.hosted || target.hasAttribute('disabled')) break;
      const accountAction = action.slice('mini-hosted-'.length) as Commands['mini_wingsuit_account'][0]['action'];
      const input = target.closest('.ws-account')?.querySelector<HTMLInputElement>('[data-hosted-input]');
      const provided = accountAction === 'send' || accountAction === 'verify' ? (input?.value.trim() ?? '') : '';
      if (input) input.value = '';
      target.setAttribute('disabled', '');
      void run('mini_wingsuit_account', { action: accountAction, input: provided }).then((state) => {
        if (state) acceptState(state);
        target.removeAttribute('disabled');
        if (state && accountAction === 'send') root.querySelector<HTMLInputElement>('[data-hosted-input]')?.focus();
      });
      break;
    }
    case 'mini-hosted-end':
    case 'mini-hosted-direct':
    case 'mini-hosted-hybrid':
    case 'wingsuit-toggle-live': {
      const liveGate = canStartWingsuitLive(view.state.wingsuit);
      if (!liveGate.allowed) {
        view.wingsuitHint = liveGate.hint;
        view.wingsuitReplyDismissedId = null;
        render();
        break;
      }
      const wasOff = view.state.wingsuit?.livePhase === 'off';
      if (wasOff && view.state.wingsuit && !view.state.wingsuit.disclosureAccepted && view.state.wingsuit.owner !== 'foreign') {
        view.barMode = 'wingsuit';
        view.hdExpanded = false;
        render();
        break;
      }
      if (!hasHost) {
        const mode = view.state.wingsuit?.liveVoiceMode ?? 'auto';
        const previewLabel = action === 'mini-hosted-direct'
          ? 'Automater · Direct voice'
          : mode === 'gemini-duplex'
            ? 'Live · Gemini Duplex'
            : mode === 'openai-realtime'
              ? 'Live · GPT 2.1'
              : mode === 'hands-free'
                ? 'Live · Hands-Free'
                : 'Live · Gemini 1';
        previewPatchWingsuit({
          livePhase: wasOff ? 'listening' : 'off',
          liveProviderLabel: wasOff ? previewLabel : null,
        });
      } else {
        const direct: boolean | undefined = action === 'mini-hosted-direct'
          ? true
          : action === 'mini-hosted-hybrid'
            ? false
            : undefined;
        if (action === 'mini-hosted-end' && wasOff) break;
        const onLiveReady = (state: MiniState) => {
          view.state = state;
          view.wingsuitHint = null;
          view.barInlineError = null;
          render();
          if (wasOff && state.wingsuit?.livePhase === 'listening' && state.wingsuit.mode === 'drive' && !view.state.bar) {
            window.setTimeout(() => {
              if (!view.state.bar && view.state.wingsuit?.livePhase === 'listening' && view.state.wingsuit.mode === 'drive') {
                void returnToStrip(false);
              }
            }, 600);
          }
        };
        const onLiveError = (error: unknown) => {
          const msg = commandFailure(error) ?? 'Live mode could not start. Check your brain or API key in Settings.';
          view.wingsuitHint = msg;
          view.barInlineError = msg;
          view.wingsuitReplyDismissedId = null;
          render();
        };
        void call('mini_wingsuit_toggle_live', direct === undefined ? undefined : { direct }).then(onLiveReady).catch((error) => {
          if (wasOff && direct === true) {
            // If hosted Direct Voice relay is unavailable, transparently fall back to Hands-Free Live
            // (which also has full screen context & actions) instead of failing silently!
            void call('mini_wingsuit_toggle_live', { direct: false }).then(onLiveReady).catch(onLiveError);
            return;
          }
          onLiveError(error);
        });
      }
      break;
    }
    case 'wingsuit-save-key':
      saveWingsuitApiKey(false);
      break;
    case 'wingsuit-clear-key':
      saveWingsuitApiKey(true);
      break;
    case 'wingsuit-undo':
    case 'ws-undo':
      if (target.dataset.receipts === 'toggle' && (view.state.wingsuit?.receipts?.length ?? 0) > 0) {
        view.wingsuitTyping = false;
        view.barPopover = view.barPopover === 'receipts' ? null : 'receipts';
        render();
        break;
      }
      if (!hasHost) {
        const ws = view.state.wingsuit;
        if (ws) {
          const nextDepth = Math.max(0, ws.undoDepth - 1);
          const nextReceipts = [...(ws.receipts ?? [])];
          const topRev = nextReceipts.findIndex((r) => r.reversible);
          if (topRev >= 0) nextReceipts.splice(topRev, 1);
          if (nextDepth === 0 && nextReceipts.length === 0 && view.barPopover === 'receipts') {
            view.barPopover = null;
          }
          previewPatchWingsuit({ undoDepth: nextDepth, receipts: nextReceipts });
        }
      } else {
        void run('mini_wingsuit_undo');
      }
      break;
    case 'wingsuit-stop':
      view.hdRunSteps = undefined;
      view.hdRunStartedAt = null;
      view.hdActiveRunId = null;
      view.hdActiveTaskTitle = null;
      view.hdUserCollapsedRunId = null;
      if (!hasHost) {
        previewPatchWingsuit({ livePhase: 'off', liveProviderLabel: null, runStage: null, pendingConfirm: null, steps: undefined, timeline: undefined });
        hdExpandController.sync();
      } else {
        void run('mini_wingsuit_stop');
      }
      break;
    case 'wingsuit-confirm':
      if (isTooSoon(view, controlAsk(view), performance.now())) break;
      if (!hasHost) previewPatchWingsuit({ pendingConfirm: null });
      else void run('mini_wingsuit_confirm');
      break;
    case 'wingsuit-reject':
      if (!hasHost) previewPatchWingsuit({ pendingConfirm: null });
      else void run('mini_wingsuit_reject');
      break;
    case 'wingsuit-accessibility':
      if (!hasHost) previewPatchWingsuit({ accessibilityOn: true });
      else void run('mini_wingsuit_turn_on_accessibility');
      break;
    case 'wingsuit-refresh-watchtower':
      if (!hasHost) render();
      else void run('mini_wingsuit_refresh_watchtower');
      break;
    case 'wingsuit-preview-overlay':
      if (!hasHost) window.open('/overlay.html?demo=1', '_blank', 'noopener');
      else void run('mini_wingsuit_preview_overlay');
      break;
    case 'wingsuit-inspect-dot':
      if (value) {
        submitWingsuitUtterance(`check ${value}`);
      }
      break;
    case 'wingsuit-take-over':
      if (!hasHost) previewPatchWingsuit({ owner: 'this-app', ownerLabel: 'Automater Mini', canTakeOver: false });
      else void run('mini_wingsuit_take_over');
      break;
    case 'close':
      setCapture(false);
      cancelReturn();
      cancelV13ClosingAnimation();
      delete root.dataset.folding;
      view.stripMenu = false;
      view.barPopover = null;
      view.hdExpanded = false;
      view.hdManualExpanded = false;
      view.v13SettingsOpen = false;
      view.v13KeyEditorOpen = false;
      view.v13ContextCard = null;
      view.v13AlertsOpen = false;
      if (view.barMode === 'search' || view.barMode === 'wingsuit' || view.barMode === 'wingsuit-input') {
        view.barMode = 'ticker';
        view.searchQuery = '';
      }
      render();
      void run('mini_window_hide');
      break;
    case 'quick-toggle':
      view.quickOpen = !view.quickOpen;
      render();
      focus('quick-toggle');
      break;
    case 'destination':
      closeQuickMenu();
      if (
        value === 'website'
        || value === 'account'
        || value === 'downloads'
        || value === 'desktop'
        || value === 'lite'
        || value === 'mobile'
        || value === 'mini-confirm'
        || value === 'mini-info'
        || value === 'lite-info'
        || value === 'desktop-info'
        || value === 'mobile-info'
      ) {
        const menu = target.dataset.menu;
        void run('mini_open_destination', {
          destination: value satisfies Destination,
          menu: menu === 'usage' || menu === 'usage-popover' || menu === 'more-apps' ? menu : undefined,
        });
      }
      break;
    case 'note-open':
      closeQuickMenu();
      setCapture(false);
      selectTab('voice');
      view.page = 'note';
      render();
      break;
    case 'note-back':
      activateTab('voice', true);
      break;
    case 'note-copy': {
      const note = root.querySelector<HTMLTextAreaElement>('#mini-note');
      if (note?.value) void copy(note.value);
      break;
    }
    case 'note-clear': {
      const note = root.querySelector<HTMLTextAreaElement>('#mini-note');
      if (note) {
        note.value = '';
        changeNote('');
        note.focus();
        followNoteCaret();
      }
      break;
    }
    case 'dictionary-open':
      setCapture(false);
      view.page = 'dictionary';
      render();
      focus('dictionary-preferred');
      break;
    case 'dictionary-back':
      selectTab('settings');
      view.page = undefined;
      view.dictionaryDraft = undefined;
      render();
      root.querySelector<HTMLElement>('[data-action="dictionary-open"]')?.focus();
      break;
    case 'dictionary-edit': {
      if (view.dictionaryBusy) break;
      const entry = view.state.dictionary.find((item) => item.id === value);
      if (entry) {
        view.dictionaryDraft = { id: entry.id, spoken: entry.spoken, preferred: entry.preferred, kind: entry.kind };
        render();
        setDictionaryFields();
      }
      break;
    }
    case 'dictionary-cancel':
      view.dictionaryDraft = undefined;
      render();
      setDictionaryFields();
      break;
    case 'dictionary-remove':
      if (value && !view.dictionaryBusy) {
        if (!hasHost) {
          view.state = { ...view.state, dictionary: view.state.dictionary.filter((item) => item.id !== value) };
          render();
          break;
        }
        view.dictionaryBusy = true;
        void run('mini_dictionary_remove', { id: value }).then((state) => {
          view.dictionaryBusy = false;
          if (state) {
            view.state = state;
            if (view.dictionaryDraft?.id === value) view.dictionaryDraft = undefined;
          }
          render();
          if (state && !view.state.bar) focus('dictionary-preferred');
        });
      }
      break;
    case 'toggle-corrections':
      void setSettings({ correctionLearning: !view.state.settings.correctionLearning });
      break;
    case 'settings-version':
      if (isSettingsVersion(value) && value !== (view.state.settings.settingsVersion ?? DEFAULT_SETTINGS_VERSION)) {
        setCapture(false);
        view.settingsSection = undefined;
        view.confirmSettingsAction = undefined;
        view.page = undefined;
        void setSettings({ settingsVersion: value }).then(() => {
          if (view.tab === 'settings' && !view.settingsSection && !view.page) focus(`mini-layout-${view.state.settings.settingsVersion ?? DEFAULT_SETTINGS_VERSION}`);
        });
      }
      break;
    case 'settings-section':
      if (value === 'usage') {
        openUsageSettings();
      } else if (isSettingsSection(value)) {
        setCapture(false);
        view.settingsSection = value;
        view.confirmSettingsAction = undefined;
        view.usagePopover = undefined;
        render();
        focus('mini-settings-heading');
        // These pages show the saved appearance report. Read it once when opened.
        if (value === 'appearance' || value === 'core' || value === 'apps') refreshSharedLook();
      }
      break;
    case 'show-usage':
      if (view.state.bar) openUsagePopover(true);
      else openUsageSettings();
      break;
    case 'usage-ring':
      if (view.state.bar) {
        openUsagePopover(true);
        break;
      }
      view.usagePopover = view.usagePopover === value ? undefined : isUsageProvider(value) ? value : undefined;
      render();
      break;
    case 'settings-back': {
      setCapture(false);
      const last = view.settingsSection;
      view.settingsSection = settingsParent(last, view.state.settings.settingsVersion);
      view.confirmSettingsAction = undefined;
      render();
      const opener = document.getElementById(`mini-open-${last}`);
      if (opener) opener.focus({ preventScroll: true });
      else focus('tab-settings');
      break;
    }
    case 'settings-ask-clear':
    case 'settings-ask-owner':
      view.confirmSettingsAction = action === 'settings-ask-clear' ? 'clear-activity' : 'take-over';
      render();
      focus(action === 'settings-ask-clear' ? 'mini-clear-cancel' : 'mini-keep-owner');
      break;
    case 'settings-keep-activity':
    case 'settings-keep-owner':
      view.confirmSettingsAction = undefined;
      render();
      focus(action === 'settings-keep-activity' ? 'mini-clear-activity' : 'mini-owner-action');
      break;
    case 'set':
      if (key && value) void setSettings({ [key]: value } as SettingsPatch);
      break;
    case 'toggle-core-look': {
      const next = !view.state.settings.followCoreLook;
      void setSettings({ followCoreLook: next }).then(() => {
        // A fresh read only on the user's flip; turning off just re-stamps.
        stampSharedLook(view.state.settings.followCoreLook === true);
        if (view.state.settings.followCoreLook) refreshSharedLook();
      });
      break;
    }
    case 'toggle-less-prominent':
      void setSettings({ lessProminent: !(view.state.settings.lessProminent === true) });
      break;
    case 'toggle-minimal-mode':
      void setSettings({ minimalMode: !(view.state.settings.minimalMode === true) });
      break;
    case 'toggle-hud':
      void setSettings({ hudEnabled: !view.state.settings.hudEnabled });
      break;
    case 'toggle-autostart':
      void setSettings({ autostart: !view.state.settings.autostart });
      break;
    case 'copy':
      if (take) {
        const text = takeText(take);
        if (text !== undefined) {
          const copyId = take;
          void copy(text).then((ok) => {
            if (ok && view.state.bar) flashCopied(copyId);
          });
        }
      }
      break;
    case 'copy-agent':
      if (line) {
        const agentLine = view.agents.find((item) => item.id === line);
        if (agentLine?.text) {
          const copyId = `agent:${line}`;
          void copy(agentLine.text).then((ok) => {
            if (ok && view.state.bar) flashCopied(copyId);
          });
        }
      }
      break;
    case 'activity-clear':
    case 'history-purge':
      activityRequest++;
      clearActivityProjections(view, !hasHost);
      render();
      if (hasHost) {
        void run(action === 'history-purge' ? 'mini_history_purge' : 'mini_activity_clear');
      }
      break;
    case 'activity-replay':
      if (line) void run('mini_activity_replay', { id: line });
      break;
    case 'hotkey-change':
      recorder = shortcutRecorder(view.state.platform);
      setCapture(true);
      render();
      root.querySelector<HTMLElement>('[data-action="hotkey-cancel"]')?.focus();
      break;
    case 'hotkey-cancel':
      stopCapture();
      break;
    case 'models-folder':
      void run('mini_models_dir_pick').then((state) => {
        if (state) {
          view.state = state;
          render();
        }
      });
      break;
    case 'dictation-start':
      void run('mini_dictation_start', { origin: 'window' });
      break;
    case 'dictation-stop':
      if (view.state.bar) stopBarDictation();
      else void run('mini_dictation_stop');
      break;
    case 'dictation-cancel':
      if (view.state.bar) micController.cancelDictation();
      else void run('mini_dictation_cancel');
      break;
    case 'owner-take-over':
      view.confirmSettingsAction = undefined;
      if (!hasHost) {
        view.state = { ...view.state, owner: { owner: 'this', ownerLabel: 'Automater Mini', canTakeOver: false } };
        render();
      } else {
        render();
        void run('mini_owner_take_over');
      }
      break;
    case 'owner-takeover':
      view.confirmSettingsAction = undefined;
      if (!hasHost) {
        view.state = {
          ...view.state,
          owner: { owner: 'this', ownerLabel: 'Automater Mini', canTakeOver: false },
          ...(view.state.official ? { settings: { ...view.state.settings, alwaysOwnShortcut: true } } : {}),
        };
        render();
      } else {
        render();
        void run('mini_owner_take_over').then(() => {
          if (view.state.official && view.state.settings.alwaysOwnShortcut !== true) {
            void setSettings({ alwaysOwnShortcut: true });
          }
        });
      }
      break;
    case 'models-start':
    case 'download-start':
      if (!hasHost) {
        view.state = {
          ...view.state,
          models: {
            ...view.state.models,
            paused: false,
            files: view.state.models.files.map((f, i) => (i === 0 ? { ...f, state: 'downloading' } : f)),
          },
        };
        render();
      } else {
        void run('mini_models_download_start');
      }
      break;
    case 'models-pause':
      if (!hasHost) {
        view.state = {
          ...view.state,
          models: {
            ...view.state.models,
            paused: true,
            files: view.state.models.files.map((f) => (f.state === 'downloading' ? { ...f, state: 'paused' } : f)),
          },
        };
        render();
      } else {
        void run('mini_models_download_pause');
      }
      break;
    case 'talkback-toggle':
      void run('mini_talkback_set_enabled', { enabled: !view.state.talkBack.enabled });
      break;
    case 'talkback-test':
      void run('mini_talkback_test');
      break;
    case 'hooks-add':
      void run('mini_hooks_add_project');
      break;
    case 'hooks-remove':
      if (path) void run('mini_hooks_remove_project', { path });
      break;
    case 'answers-on':
      if (path) void run('mini_answers_turn_on', { path });
      break;
  }
}

function onChange(event: Event): void {
  const target = event.target;
  if (target instanceof HTMLInputElement && target.dataset.action === 'usage-toggle' && isUsageProvider(target.dataset.value)) {
    toggleUsageProvider(target.dataset.value);
    return;
  }
  const select = event.target as HTMLSelectElement;
  const { action, key } = select.dataset;
  if (action === 'talkback-voice') {
    void run('mini_talkback_set_voice', { voice: select.value });
  } else if (action === 'wingsuit-provider') {
    if (!hasHost) {
      const localOnly = select.value.startsWith('fake:') || select.value.startsWith('ollama:');
      previewPatchWingsuit({
        providerSpec: select.value,
        providerLabel: select.options[select.selectedIndex]?.text ?? select.value,
        localOnly,
        egressRecipient: localOnly ? 'Local device only (zero network egress)' : `CLI · ${select.value.replace(/^cli:/u, '')}`,
      });
    } else {
      void run('mini_wingsuit_set_provider', { spec: select.value });
    }
  } else if (action === 'wingsuit-live-voice-mode') {
    const mode = select.value as Commands['mini_wingsuit_set_live_voice_mode'][0]['mode'];
    if (!hasHost) {
      const labels: Record<string, string> = {
        auto: 'Gemini Live 1 + codex',
        'gemini-live': 'Gemini Live 1',
        'gemini-duplex': 'Gemini Duplex',
        'openai-realtime': 'GPT Realtime 2.1',
        'hands-free': 'Hands-Free CLI',
      };
      previewPatchWingsuit({
        liveVoiceMode: mode,
        liveEffectiveLabel: labels[mode] ?? mode,
      });
    } else {
      void run('mini_wingsuit_set_live_voice_mode', { mode });
    }
  } else if (action === 'wingsuit-key-vendor') {
    view.wingsuitKeyVendor = select.value;
    view.wingsuitKeyDraft = '';
    render();
  } else if (action === 'set-bar-layout-select') {
    const validLayouts: readonly MiniBarLayout[] = [
      'ambient-dock',
      'accordion-pill',
      'tri-icon',
      'dual-capsule',
      'jev-omni',
      'command-pills',
      'logo-boss',
      'hybrid',
    ];
    if (validLayouts.includes(select.value as MiniBarLayout)) {
      const nextLayout = select.value as MiniBarLayout;
      const patch: SettingsPatch = { barLayout: nextLayout };
      if (nextLayout === 'jev-omni' && (view.state.settings.smartVoiceRouting ?? 'wake-word') === 'off') {
        const ws = view.state.wingsuit;
        const hasJevKey = Boolean(ws?.hasJevKey || ws?.savedKeyVendors?.includes('typesafe'));
        patch.smartVoiceRouting = hasJevKey ? 'auto-jev' : 'wake-word';
      }
      void setSettings(patch);
      resetTickerTimer();
    }
  } else if (action === 'set-smart-voice-routing-select') {
    if (select.value === 'off' || select.value === 'wake-word' || select.value === 'auto-jev') {
      void setSettings({ smartVoiceRouting: select.value as MiniSmartVoiceRouting });
    }
  } else if (action === 'set-select' && key === 'micDeviceId') {
    void setSettings({ micDeviceId: select.value || null });
  }
}

function stopCapture(): void {
  setCapture(false);
  render();
  root.querySelector<HTMLElement>('[data-action="hotkey-change"]')?.focus();
}

/** Capture phase so a recorded chord cannot also act on the page. */
function onKeyDown(event: KeyboardEvent): void {
  if (!view) return;
  if (view.ambientFlash) clearAmbientFlash(true);
  if (event.target instanceof HTMLInputElement && event.target.hasAttribute('data-hosted-input')) {
    if (event.key === 'Enter' && !event.isComposing) {
      event.preventDefault();
      event.target.closest('.ws-account')?.querySelector<HTMLButtonElement>('.is-primary')?.click();
    }
    return;
  }
  keyboardNavigation = true;
  cancelReturn();
  if (!view.capturingHotkey) {
    if (event.key === 'Escape' && shouldIgnoreEscape(event.isComposing, event.target instanceof Element ? event.target.tagName : undefined)) {
      return;
    }
    if (pages.length && (event.key === 'PageUp' || event.key === 'PageDown')
      && !(event.target instanceof Element && event.target.closest('input, textarea, select, [contenteditable="true"]'))) {
      event.preventDefault();
      turnPage(event.key === 'PageDown' ? 1 : -1);
      if (pageBody?.contains(document.activeElement)) pageBody.parentElement?.focus({ preventScroll: true });
      return;
    }
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === 'k') {
      event.preventDefault();
      if (view.state.bar) {
        if (resolveBarMode(view) === 'search') closeBarSearch();
        else openBarSearch();
      } else if (paletteState().open) {
        closePalette();
      } else {
        openPalette();
      }
      return;
    }
    if ((event.ctrlKey || event.metaKey) && event.altKey && event.key.toLowerCase() === 'n' && view.state.bar) {
      event.preventDefault();
      openCatchPadPopover(true);
      return;
    }
    if ((event.ctrlKey || event.metaKey) && event.altKey && event.key.toLowerCase() === 'v' && view.state.bar) {
      event.preventDefault();
      openClipboardPopover(true);
      return;
    }
    if (event.key === 'Enter' && event.target instanceof HTMLInputElement && (event.target.id === 'ctrl-dict-spoken' || event.target.id === 'ctrl-dict-preferred') && !event.isComposing) {
      event.preventDefault();
      void submitControlsDictEntry();
      return;
    }
    if (event.key === 'Enter' && (event.ctrlKey || event.metaKey) && event.target instanceof HTMLTextAreaElement && event.target.id === 'ctrl-dict-preferred' && !event.isComposing) {
      event.preventDefault();
      void submitControlsDictEntry();
      return;
    }
    if (event.key === 'Enter' && event.target instanceof HTMLInputElement && event.target.id === 'flight-key-input' && !event.isComposing) {
      event.preventDefault();
      saveWingsuitApiKey(false, 'flight-key-input');
      return;
    }
    if (event.key === 'Enter' && event.target instanceof HTMLInputElement && event.target.id === 'ctrl-ws-key-input' && !event.isComposing) {
      event.preventDefault();
      saveWingsuitApiKey(false, 'ctrl-ws-key-input');
      return;
    }
    if (view.windowKind === 'settings' && event.key === 'Escape') {
      event.preventDefault();
      if (hasHost) void call('mini_settings_close');
      return;
    }
    if (event.target instanceof HTMLInputElement && (event.target.id === 'bar-wingsuit-input' || event.target.id === 'bar-ws-input')) {
      if (event.key === 'Enter' && !event.isComposing) {
        event.preventDefault();
        const text = event.target.value.trim();
        view.wingsuitTyping = false;
        if (text) submitWingsuitUtterance(text);
        else render();
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        if (view.barPopover === 'flight-rack') {
          closeBarPopover(false);
          return;
        }
        hdExpandController.onUserCollapse();
        view.wingsuitTyping = false;
        view.barMode = 'ticker';
        render();
        return;
      }
    }
    if (event.key === 'Enter' && event.target instanceof HTMLInputElement && event.target.id === 'v13-alert-reply-input' && !event.isComposing) {
      event.preventDefault();
      const sid = event.target.dataset.session ?? bossAlertDot(view.state.wingsuit)?.sessionId ?? '';
      const reply = replyDraft(view, sid).trim();
      const dot = view.state.wingsuit?.bossDots?.find((d) => d.sessionId === sid);
      const askId = replyAsk(view, sid, event.target.dataset.ask);
      if (askId !== undefined) {
        if (reply) submitAskAnswer({ sessionId: sid, askId, reply });
      } else if (dot && isQuestionDot(dot)) {
        // The same way as "Send Answer", which can reach the AI's own app.
        view.v13AlertReplyDraft = reply;
        submitStructuredQaAnswers(dot);
      } else if (sid && reply) {
        view.v13AlertReplyDraft = '';
        event.target.value = '';
        submitWatchtowerReply(sid, reply);
      }
      return;
    }
    if (event.key === 'Enter' && event.target instanceof HTMLInputElement && event.target.id === 'v13-qa-other-input' && !event.isComposing) {
      event.preventDefault();
      const sid = event.target.dataset.session ?? '';
      const dot = view.state.wingsuit?.bossDots?.find((d) => d.sessionId === sid);
      if (dot && isQuestionDot(dot)) {
        const total = dot.questions?.length ?? 1;
        const curIdx = view.v13QaIndex ?? 0;
        if (total > 1 && curIdx + 1 < total) {
          view.v13QaIndex = curIdx + 1;
          render();
        } else {
          submitStructuredQaAnswers(dot);
        }
      }
      return;
    }
    if (event.key === 'Enter' && event.target instanceof HTMLInputElement && event.target.id === 'v13-control-input' && !event.isComposing) {
      event.preventDefault();
      const text = event.target.value.trim();
      if (text) {
        view.wingsuitDraft = '';
        event.target.value = '';
        submitWingsuitUtterance(text);
      }
      return;
    }
    if (
      view.state.bar
      && view.windowKind !== 'settings'
      && isV13ShellLayout(resolveBarLayout(view))
      && event.key === 'Tab'
      && !event.altKey
      && !event.metaKey
    ) {
      const inField = event.target instanceof Element
        && Boolean(event.target.closest('input, textarea, select, [contenteditable="true"]'));
      if (event.ctrlKey || !inField) {
        event.preventDefault();
        runV13ModeCycle();
        return;
      }
    }
    if (view.state.bar && event.key === 'Escape') {
      if (isV13ShellLayout(resolveBarLayout(view)) && view.v13SettingsOpen) {
        event.preventDefault();
        setCapture(false);
        view.v13SettingsOpen = false;
        view.v13KeyEditorOpen = false;
        render();
        return;
      }
      if (isV13ShellLayout(resolveBarLayout(view)) && view.v13ContextCard) {
        event.preventDefault();
        animateV13Collapse(() => {
          view.v13ContextCard = null;
          render();
        });
        return;
      }
      if (isV13ShellLayout(resolveBarLayout(view)) && view.hdExpanded && !(view.searchPeek ?? view.searchChatPreview)) {
        event.preventDefault();
        animateV13Collapse(() => {
          hdExpandController.onUserCollapse();
          view.v13AlertsOpen = false;
          if (view.barMode === 'search') {
            closeBarSearch();
            return;
          }
          if (view.barMode === 'wingsuit' || (view.barMode === 'dictate' && view.state.phase !== 'listening' && view.state.phase !== 'transcribing')) {
            view.barMode = 'ticker';
          }
          render();
        });
        return;
      }
      const surface = resolveBarSurface(view);
      switch (surface.kind) {
        case 'menu':
          event.preventDefault();
          void returnToStrip(false);
          return;
        case 'inline-error':
          event.preventDefault();
          view.barInlineError = null;
          view.failure = null;
          render();
          return;
        case 'agent': {
          event.preventDefault();
          const speech = activeAgentSpeech(view);
          if (speech) view.agentCaptionDismissedText = speech.text;
          render();
          return;
        }
        case 'popover':
          event.preventDefault();
          closeBarPopover(false);
          return;
        case 'dictate':
          event.preventDefault();
          if (micController.isStarting() || view.state.phase === 'listening' || view.state.phase === 'transcribing') {
            micController.cancelDictation();
          } else {
            window.clearTimeout(hoverEnterTimer);
            hoverEnterTimer = undefined;
            view.barMode = 'ticker';
            view.barHovered = false;
            render();
          }
          return;
        case 'search':
          event.preventDefault();
          if (view.searchPeek || view.searchChatPreview) {
            view.searchPeek = null;
            view.searchChatPreview = null;
            render();
            focus('bar-search-input');
          } else {
            closeBarSearch();
          }
          return;
        case 'wingsuit-input':
          event.preventDefault();
          closeBarWingsuitInput();
          return;
        case 'wingsuit-voice':
          event.preventDefault();
          if (!hasHost) previewPatchWingsuit({ voicePhase: 'idle', voiceTranscript: '', voiceLevel: 0, voiceElapsedMs: 0, voiceError: null });
          else void run('mini_wingsuit_voice_cancel');
          return;
        case 'working': {
          event.preventDefault();
          // Clicking Esc while Working card is open collapses & latches hdUserCollapsedRunId!
          if (surface.expanded) {
            hdExpandController.onUserCollapse();
            render();
            return;
          }
          // Already collapsed -> Esc cancels pending confirm or stops Wingsuit.
          if (view.state.wingsuit?.pendingConfirm) {
            if (!hasHost) previewPatchWingsuit({ pendingConfirm: null });
            else void run('mini_wingsuit_reject');
            return;
          }
          view.hdRunSteps = undefined;
          view.hdRunStartedAt = null;
          view.hdActiveRunId = null;
          view.hdActiveTaskTitle = null;
          view.hdUserCollapsedRunId = null;
          if (!hasHost) {
            previewPatchWingsuit({ livePhase: 'off', liveProviderLabel: null, runStage: null, pendingConfirm: null, steps: undefined, timeline: undefined });
            hdExpandController.sync();
          } else {
            void run('mini_wingsuit_stop');
          }
          return;
        }
        case 'disclosure':
          event.preventDefault();
          view.pendingWingsuitUtterance = null;
          view.pendingWatchtowerReply = null;
          view.barMode = 'ticker';
          render();
          return;
        case 'expanded-idle': {
          event.preventDefault();
          const reply = activeWingsuitReply(view);
          if (reply) {
            view.wingsuitReplyDismissedId = reply.id;
            if (reply.id.startsWith('hint:')) view.wingsuitHint = null;
            if (reply.id.startsWith('failure:')) view.failure = null;
          } else {
            hdExpandController.onUserCollapse();
            view.barMode = 'ticker';
          }
          render();
          return;
        }
        case 'alert':
          event.preventDefault();
          if (view.state.wingsuit?.pendingConfirm) {
            if (!hasHost) previewPatchWingsuit({ pendingConfirm: null });
            else void run('mini_wingsuit_reject');
          } else {
            window.clearTimeout(hoverEnterTimer);
            hoverEnterTimer = undefined;
            const alertKey = bossAlertKey(view.state.wingsuit);
            if (alertKey) view.alertDismissedId = alertKey;
            view.barMode = 'ticker';
            view.barHovered = false;
            render();
          }
          return;
        case 'ticker':
          if (view.barHovered) {
            event.preventDefault();
            window.clearTimeout(hoverEnterTimer);
            hoverEnterTimer = undefined;
            view.barHovered = false;
            render();
            return;
          }
          break;
        default:
          break;
      }
    }
    if (view.state.bar && resolveBarSurface(view).kind === 'popover') {
      const popSurface = resolveBarSurface(view);
      if (popSurface.kind === 'popover' && popSurface.popover === 'watchtower') {
        const visibleDots = sortWatchtowerDots(view.state.wingsuit?.bossDots ?? []).slice(0, 5);
        if ((event.key === 'ArrowDown' || event.key === 'ArrowUp') && visibleDots.length > 0 && !inAskText(event.target)) {
          event.preventDefault();
          view.watchtowerSelected = stepWatchtowerSelection(view.watchtowerSelected, event.key, visibleDots.length);
          render();
          focus('wt-reply-input');
          return;
        }
        if (
          event.key === 'Enter'
          && event.target instanceof HTMLInputElement
          && event.target.id === 'wt-reply-input'
          && !event.isComposing
          && visibleDots.length > 0
        ) {
          event.preventDefault();
          const { session: sid, ask } = event.target.dataset;
          if (sid && ask) {
            const reply = replyDraft(view, sid).trim();
            const askId = replyAsk(view, sid, ask);
            if (reply && askId !== undefined) submitAskAnswer({ sessionId: sid, askId, reply });
            return;
          }
          const selected = visibleDots[clampWatchtowerIndex(view.watchtowerSelected, visibleDots.length)];
          if (selected) submitWatchtowerReply(selected.sessionId, event.target.value, selected.title);
          return;
        }
      }
    }
    if (view.state.bar && resolveBarSurface(view).kind === 'wingsuit-input') {
      if (event.key === 'Enter' && !event.isComposing) {
        const input = root.querySelector<HTMLInputElement>('#bar-ws-input');
        const text = (input?.value ?? view.wingsuitDraft ?? '').trim();
        event.preventDefault();
        if (text) {
          view.barMode = 'ticker';
          view.wingsuitDraft = '';
          submitWingsuitUtterance(text);
        }
      }
      return;
    }
    if (view.state.bar && resolveBarSurface(view).kind === 'search') {
      const hits = filterSearchHits(view.searchResults ?? [], view.searchFilter).slice(0, 4);
      const query = (view.searchQuery ?? '').trim();
      const hasQuery = query.length > 0;
      const inPeek = Boolean(view.searchPeek ?? view.searchChatPreview);

      if (event.key === 'Tab' && hasQuery && !inPeek) {
        event.preventDefault();
        view.searchFilter = cycleSearchFilter(view.searchFilter);
        view.searchSelected = 0;
        render();
        return;
      }
      if (event.key === 'ArrowRight' && hasQuery && hits.length > 0 && !inPeek) {
        const input = event.target instanceof HTMLInputElement && event.target.id === 'bar-search-input' ? event.target : null;
        const atEnd = !input || (input.selectionStart === input.value.length && input.selectionEnd === input.value.length);
        if (atEnd) {
          event.preventDefault();
          const hit = hits[Math.max(0, Math.min(view.searchSelected ?? 0, hits.length - 1))];
          if (hit) openSearchHitPeek(hit);
          return;
        }
      }
      if (event.key === 'ArrowLeft' && inPeek) {
        event.preventDefault();
        view.searchPeek = null;
        view.searchChatPreview = null;
        render();
        focus('bar-search-input');
        return;
      }
      if (event.key === 'ArrowDown' && hasQuery && hits.length > 0 && !inPeek) {
        event.preventDefault();
        view.searchSelected = ((view.searchSelected ?? 0) + 1) % hits.length;
        render();
      } else if (event.key === 'ArrowUp' && hasQuery && hits.length > 0 && !inPeek) {
        event.preventDefault();
        view.searchSelected = ((view.searchSelected ?? 0) - 1 + hits.length) % hits.length;
        render();
      } else if (event.key === 'Enter' && event.shiftKey && !event.isComposing && hasQuery) {
        event.preventDefault();
        closeBarSearch();
        submitWingsuitUtterance(query);
      } else if (event.key === 'Enter' && !event.isComposing && !inPeek) {
        event.preventDefault();
        if (hasQuery) recordV13SearchHistory(query);
        if (hasQuery && hits.length === 0) {
          closeBarSearch();
          submitWingsuitUtterance(query);
          return;
        }
        const visibleTray = Boolean(root.querySelector('.hd-search-card:not(.is-peek), .v13-card.is-pale'));
        if (!searchGuard.canExecuteEnter(view.searchQuery, hits.length, visibleTray)) return;
        const hit = hits[Math.max(0, Math.min(view.searchSelected ?? 0, hits.length - 1))];
        if (hit) executeBarSearchHit(hit);
      }
      return;
    }
    if (paletteState().open) {
      if (event.target instanceof Element && event.target.closest('.drawer-pages') && event.key === 'Enter') return;
      const palette = paletteState();
      const items = flattenPaletteItems(palette.result);
      if (event.key === 'Escape') {
        event.preventDefault();
        closePalette();
      } else if (event.key === 'ArrowDown' && items.length > 0) {
        event.preventDefault();
        palette.activeIndex = (palette.activeIndex + 1) % items.length;
        render();
        revealOnPage(root.querySelector('.palette-item.is-active'));
      } else if (event.key === 'ArrowUp' && items.length > 0) {
        event.preventDefault();
        palette.activeIndex = (palette.activeIndex - 1 + items.length) % items.length;
        render();
        revealOnPage(root.querySelector('.palette-item.is-active'));
      } else if (event.key === 'Enter' && items.length > 0) {
        event.preventDefault();
        const item = items[palette.activeIndex];
        if (item) executePaletteItem(item);
      }
      return;
    }
    if (event.key === 'Enter' && event.target instanceof HTMLInputElement && event.target.id === 'wingsuit-input' && !event.isComposing) {
      event.preventDefault();
      submitWingsuitUtterance();
      return;
    }
    if (event.key === 'Enter' && event.target instanceof HTMLInputElement && event.target.id === 'wingsuit-key-input' && !event.isComposing) {
      event.preventDefault();
      saveWingsuitApiKey(false);
      return;
    }
    if (event.key === 'Escape' && view.tab === 'chats' && (view.chats?.detail || view.chats?.detailRequest)) {
      event.preventDefault();
      backToChats(chatsState());
      render();
    } else if (event.key === 'Escape' && view.usagePopover) {
      event.preventDefault();
      view.usagePopover = undefined;
      render();
    } else if (event.key === 'Escape' && view.quickOpen) {
      event.preventDefault();
      closeQuickMenu();
    } else if (event.key === 'Escape' && view.confirmSettingsAction === 'clear-activity') {
      event.preventDefault();
      root.querySelector<HTMLButtonElement>('[data-action="settings-keep-activity"]')?.click();
    } else if (event.key === 'Escape' && !event.isComposing && !(event.target instanceof HTMLSelectElement)
      && view.tab === 'settings' && (view.state.settings.settingsVersion !== 'v1' || view.settingsSection === 'usage')) {
      const selector = view.confirmSettingsAction === 'take-over' ? '[data-action="settings-keep-owner"]'
        : view.page === 'dictionary' ? '[data-action="dictionary-back"]' : '[data-action="settings-back"]';
      const back = root.querySelector<HTMLButtonElement>(selector);
      event.preventDefault();
      if (back) back.click();
      else if (!view.state.bar) void returnToStrip(false);
    } else if (event.key === 'Escape' && !view.state.bar && !event.isComposing && !(event.target instanceof HTMLSelectElement)) {
      event.preventDefault();
      void returnToStrip(false);
    } else if (event.target instanceof HTMLElement && event.target.getAttribute('role') === 'tab') {
      const tablist = event.target.closest<HTMLElement>('[role="tablist"]');
      if (!tablist) return;
      const tabs = Array.from(tablist.querySelectorAll<HTMLElement>('[role="tab"]'));
      const currentIndex = tabs.indexOf(event.target);
      const nextIndex = resolveTablistKey(event.key, currentIndex, tabs.length);
      if (nextIndex !== null) {
        event.preventDefault();
        const nextTab = tabs[nextIndex];
        const nextAction = nextTab.dataset.action;
        const nextValue = nextTab.dataset.value;
        if (nextAction === 'controls-tab' && isControlsTab(nextValue)) {
          setCapture(false);
          view.confirmSettingsAction = undefined;
          view.controlsTab = nextValue;
          render();
          focus(`ctrl-tab-${nextValue}`);
          if (nextValue === 'mini') refreshSharedLook();
          if (nextValue === 'tape' && hasHost) void refreshHistory();
        } else if (nextAction === 'showcase-tab' && isShowcaseTab(nextValue)) {
          view.showcaseTab = nextValue;
          render();
          focus(`sc-tab-${nextValue}`);
        } else if (nextAction === 'v13-drawer-tab' && isV13DrawerTab(nextValue)) {
          view.v13ContextCard = null;
          view.hdExpanded = true;
          view.hdManualExpanded = true;
          view.v13DrawerTab = nextValue;
          view.barMode = nextValue === 'search' ? 'search' : nextValue === 'control' ? 'wingsuit' : nextValue === 'dictate' ? 'dictate' : 'ticker';
          view.v13AlertsOpen = nextValue === 'alerts';
          render();
          focus(`v13-tab-${nextValue}`);
        } else if (nextAction === 'tab' && nextTab.dataset.tab) {
          activateTab(nextTab.dataset.tab as Tab, true);
        }
      }
    }
    return;
  }
  event.preventDefault();
  event.stopPropagation();
  if (event.key === 'Escape') {
    stopCapture();
    return;
  }
  settle(recorder.keyDown(event));
}

/** A chord of modifiers only lands when one of them is released. */
function onKeyUp(event: KeyboardEvent): void {
  if (!view?.capturingHotkey) return;
  event.preventDefault();
  event.stopPropagation();
  settle(recorder.keyUp(event));
}

function settle(captured: ShortcutCapture | null): void {
  if (!captured) return;
  if ('error' in captured) {
    view.failure = captured.error;
    render();
    return;
  }
  stopCapture();
  void setSettings({ hotkey: captured.accelerator });
}

function acceptState(rawState: MiniState): void {
  const state = ensureLiveV13BarState(rawState);
  const before = view.state;
  view.state = state;
  // The only settings key the state event re-stamps; dataset writes only,
  // so a busy take never turns this into a disk loop.
  stampSharedLook(view.state.settings.followCoreLook === true);
  applyLocalTheme(view.themePref ?? 'dark', view.state.settings.followCoreLook === true);
  const bar = view.state.bar;
  // Reset dismissed agent speech when a new speech caption arrives or clears.
  const nextSpeechText = state.agentSpeech?.text ?? (bar?.content === 'agent' ? bar.agent?.text : null) ?? null;
  if (view.agentCaptionDismissedText && nextSpeechText !== view.agentCaptionDismissedText) {
    view.agentCaptionDismissedText = null;
  }
  // A new take or playback interrupts the inline menu once, never on each word.
  if (!bar || (bar.content !== 'home' && bar.stage === 'press'
    && (before.bar?.content !== bar.content || before.bar?.stage !== bar.stage))) {
    view.stripMenu = false;
  }
  if (before.bar?.content !== 'take' && bar?.content === 'take') {
    setCapture(false);
    selectTab('voice');
    view.page = undefined;
    view.quickOpen = false;
    view.barInlineError = null;
    view.barMode = 'dictate';
  }
  if (before.bar?.content === 'take' && bar?.content === 'home' && view.barMode === 'dictate') {
    view.barMode = 'ticker';
    view.pttActive = false;
  }
  // Track live Wingsuit runStage transitions into structured step timeline rows.
  const ws = state.wingsuit;
  if (isWingsuitWorking(view)) {
    const nowMs = clock();
    if (!view.hdRunStartedAt) view.hdRunStartedAt = nowMs;
    if (!view.hdActiveRunId) view.hdActiveRunId = deriveActiveRunId(view);
    const stage = ws?.runStage?.trim() || null;
    if (stage && stage !== lastRecordedRunStage && !(ws?.steps?.length || ws?.timeline?.length)) {
      const steps = [...(view.hdRunSteps ?? [])];
      const elapsedStep = Math.max(100, nowMs - (lastStageChangedAt || view.hdRunStartedAt));
      for (let i = 0; i < steps.length; i++) {
        if (steps[i].status === 'working') {
          steps[i] = { ...steps[i], status: 'done', durationMs: elapsedStep };
        }
      }
      steps.push({ id: `step-${steps.length + 1}`, label: stage, status: 'working' });
      view.hdRunSteps = steps;
      lastRecordedRunStage = stage;
      lastStageChangedAt = nowMs;
    }
  } else {
    lastRecordedRunStage = null;
    view.hdRunSteps = undefined;
    view.hdRunStartedAt = null;
    view.hdActiveRunId = null;
    view.hdActiveTaskTitle = null;
  }
  // Host-owned Catch Pad updates (e.g., host appended a take while padCaptureArmed === true):
  // sync mounted textarea cleanly when there is no local unsaved draft.
  if (state.settings.note !== before.settings.note && view.noteDraft === undefined) {
    const padTa = root.querySelector<HTMLTextAreaElement>('#bar-catch-pad');
    if (padTa && padTa.value !== state.settings.note) {
      padTa.value = state.settings.note;
    }
    const noteTa = root.querySelector<HTMLTextAreaElement>('#mini-note');
    if (noteTa && noteTa.value !== state.settings.note) {
      noteTa.value = state.settings.note;
    }
  }
  if ((state.wingsuit?.attentionAgents ?? 0) === 0 && view.alertDismissedId) {
    view.alertDismissedId = null;
  }
  followSelectedAi(view, before.wingsuit);
  if (closeAnsweredCard(view)) resetTickerTimer();
  if (before.bar && !bar) {
    window.clearTimeout(hoverEnterTimer);
    hoverEnterTimer = undefined;
    view.barHovered = false;
    view.wingsuitTyping = false;
  }
  if (!before.bar && bar) {
    window.clearTimeout(hoverEnterTimer);
    hoverEnterTimer = undefined;
    view.wingsuitTyping = false;
    view.barHovered = false;
    if (bar.content === 'home') view.barMode = 'ticker';
  }
  // Live Search Voice: mirror partial local STT directly into #bar-search-input without leaving Search mode.
  if (view.searchVoiceActive && view.barMode === 'search') {
    const nextWs = state.wingsuit;
    const partial = nextWs?.voiceTranscript?.trim() ?? '';
    if (partial && partial !== (view.searchQuery ?? '').trim() && (nextWs?.voicePhase === 'listening' || nextWs?.voicePhase === 'transcribing')) {
      applySearchVoiceText(partial, false);
    }
    if (
      before.wingsuit?.voicePhase !== 'idle'
      && nextWs?.voicePhase === 'idle'
      && nextWs?.voiceError
    ) {
      view.searchVoiceActive = false;
      view.barInlineError = errorSentence(nextWs.voiceError);
    }
  }
  hdExpandController.sync();
  // Ask the host about a countdown that starts under the pointer.
  if (pointerInside && view.state.bar?.countdown && !before.bar?.countdown) barActivity('hover');
  render();
  if (canShowAmbientFlash()) scheduleAmbientFlash();
  else if (!view.ambientFlash) clearAmbientTimers();
  if (before.activityRevision !== view.state.activityRevision) void refreshHistory();
  const chatsChanged =
    before.chats?.lastRefreshedAt !== view.state.chats?.lastRefreshedAt ||
    before.chats?.totalSessions !== view.state.chats?.totalSessions;
  if (chatsChanged) {
    if (view.tab === 'chats' && !chatsState().detail) void loadChatsList(false, null);
    else if (view.state.bar && !chatsState().detail) ensureRecentChatsLoaded(true);
    if (paletteState().open) void runPaletteSearch();
  }
}

async function boot(): Promise<void> {
  watchWorkArea();
  sizeObserver.observe(root);
  const syncQaPreviewDom = (split: HTMLElement, rawPreview: string, label: string, activeBtn?: HTMLElement | null) => {
    const headEl = split.querySelector<HTMLElement>('[data-qa-preview-head]');
    const bodyEl = split.querySelector<HTMLElement>('[data-qa-preview-body]');
    const paneEl = split.querySelector<HTMLElement>('[data-qa-preview-pane]');
    if (!headEl || !bodyEl) return;
    const parsed = splitOptionPreviewText(rawPreview, label);
    headEl.textContent = parsed.head;
    bodyEl.textContent = parsed.body;
    if (paneEl && label) paneEl.setAttribute('aria-label', `Preview: ${label}`);
    for (const btn of split.querySelectorAll<HTMLElement>('.v13-qa-opt[data-preview-label]')) {
      const match = activeBtn ? btn === activeBtn : btn.dataset.previewLabel === label;
      btn.classList.toggle('is-preview-active', match);
    }
  };

  root.addEventListener('focusin', event => {
    if (event.target instanceof Element && event.target.id !== 'mini-note') revealOnPage(event.target);
    const qaOpt = event.target instanceof Element ? event.target.closest<HTMLElement>('.v13-qa-opt[data-preview]') : null;
    if (qaOpt) {
      const split = qaOpt.closest<HTMLElement>('.v13-qa-split');
      if (split) syncQaPreviewDom(split, qaOpt.dataset.preview ?? '', qaOpt.dataset.previewLabel ?? '', qaOpt);
    }
  });
  document.addEventListener('selectionchange', followNoteCaret);
  root.addEventListener('keyup', followNoteCaret);
  root.addEventListener('click', onClick);
  root.addEventListener('change', onChange);
  root.addEventListener('input', onInput);
  root.addEventListener('compositionend', onInput);
  root.addEventListener('submit', onDictionarySubmit);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) {
      if (view?.capturingHotkey) stopCapture();
      micController.abortGesture('visibilitychange');
    }
  });
  document.addEventListener('keydown', onKeyDown, { capture: true });
  document.addEventListener('keyup', onKeyUp, { capture: true });
  root.addEventListener('pointerenter', enterShell);
  root.addEventListener('pointerleave', leaveShell);
  document.documentElement.addEventListener('pointerleave', leaveShell);
  root.addEventListener('pointerover', (event) => {
    const qaOpt = event.target instanceof Element ? event.target.closest<HTMLElement>('.v13-qa-opt[data-preview]') : null;
    if (qaOpt) {
      const split = qaOpt.closest<HTMLElement>('.v13-qa-split');
      if (split) syncQaPreviewDom(split, qaOpt.dataset.preview ?? '', qaOpt.dataset.previewLabel ?? '', qaOpt);
    }
    const target = event.target instanceof Element ? event.target.closest('.v13-tp-wrap') : null;
    if (target && !pillPointerInside) {
      pillPointerInside = true;
      clearV13PillTuck();
    }
  });
  root.addEventListener('pointerout', (event) => {
    const fromSplit = event.target instanceof Element ? event.target.closest<HTMLElement>('.v13-qa-split') : null;
    const toSplit = event.relatedTarget instanceof Element ? event.relatedTarget.closest<HTMLElement>('.v13-qa-split') : null;
    if (fromSplit && toSplit !== fromSplit) {
      syncQaPreviewDom(
        fromSplit,
        fromSplit.dataset.qaDefaultPreview ?? '',
        fromSplit.dataset.qaDefaultLabel ?? '',
        null,
      );
    }
    const fromPill = event.target instanceof Element ? event.target.closest('.v13-tp-wrap') : null;
    const toPill = event.relatedTarget instanceof Element ? event.relatedTarget.closest('.v13-tp-wrap') : null;
    if (fromPill && !toPill && pillPointerInside) {
      pillPointerInside = false;
      if (view?.state.bar && isV13ShellLayout(resolveBarLayout(view))) {
        const curActive = resolveV13ActiveMode(view, resolveBarSurface(view));
        if (curActive !== null) {
          // Hold sibling icons visible for ~3.5s after mouse moves away, then tuck behind the active pill.
          if (view.v13SiblingsTucked) {
            view.v13SiblingsTucked = false;
            render();
          }
          scheduleV13PillTuck(false);
          return;
        }
      }
      scheduleV13PillTuck(false);
    }
  });
  root.addEventListener('pointerdown', onRootPointerDown);
  root.addEventListener('dblclick', (event) => {
    if (event.target instanceof Element && event.target.closest('.hd-resize-handle')) {
      event.preventDefault();
      event.stopPropagation();
      void setSettings({ barWidth: null });
    }
  });
  root.addEventListener('lostpointercapture', onLostPointerCapture);
  window.addEventListener('pointerup', onGlobalPointerUp);
  window.addEventListener('pointercancel', onGlobalPointerCancel);
  // Removing the hovered editor during navigation can suppress its native leave.
  // The next pointer move or viewport exit still sees the real boundary.
  window.addEventListener('pointermove', event => {
    if (horizontalResize && event.pointerId === horizontalResize.pointerId && view) {
      const minW = view.state.settings.minimalMode === true ? BAR_MIN_WIDTH_MINIMAL : BAR_MIN_WIDTH;
      const dx = event.screenX - horizontalResize.startScreenX;
      const raw = horizontalResize.edge === 'right'
        ? horizontalResize.startWidth + dx
        : horizontalResize.startWidth - dx;
      const nextWidth = Math.round(Math.max(minW, Math.min(BAR_MAX_WIDTH, raw)));
      if (nextWidth !== horizontalResize.currentWidth) {
        horizontalResize.currentWidth = nextWidth;
        view.liveBarWidth = nextWidth;
        root.style.setProperty('--bar-width', `${nextWidth}px`);
        horizontalResizeQueued = {
          width: nextWidth,
          height: horizontalResize.currentHeight,
          anchorEdge: horizontalResize.edge === 'right' ? 'left' : 'right',
          commit: false,
        };
        void flushHorizontalResize();
      }
      return;
    }
    if (wsHoldStart && Math.hypot(event.clientX - wsHoldStart.x, event.clientY - wsHoldStart.y) > 4) {
      cancelWingsuitHold();
    }
    const press = stripDragStart && stripPress(stripDragStart, event);
    if (press === 'over') stripDragStart = null;
    if (stripDragStart && !stripDragMoved && press === 'drag') {
      stripDragMoved = true;
      cancelWingsuitHold();
      if (stripDragStart.canMove && hasHost && view?.windowKind !== 'settings') {
        stripDragStart = null;
        void getCurrentWindow().startDragging().catch(() => undefined);
      }
    }
    if (event.pointerType === 'touch') return;
    if (event.composedPath().includes(root)) {
      if (event.movementX || event.movementY) keyboardNavigation = false;
      enterShell();
    } else if (pointerInside) leaveShell(event);
  }, { capture: true, passive: true });
  window.addEventListener('storage', (event) => {
    if (event.key === THEME_STORAGE_KEY && view) {
      const next = readSavedThemePref();
      view.themePref = next;
      applyLocalTheme(next, view.state.settings.followCoreLook === true);
      render();
    }
  });
  root.addEventListener('focusout', () => queueMicrotask(() => {
    if (view?.editorProtectsSurface && !isProtectedEditorActive()) {
      view.editorProtectsSurface = false;
      view.deferredAgentCaption = null;
      render();
    }
    scheduleReturn();
  }));
  window.addEventListener('blur', () => {
    keyboardNavigation = false;
    micController.abortGesture('blur');
    if (leftShell) scheduleReturn();
  });
  root.addEventListener('wheel', (event) => {
    barActivity('pointer');
    if (view?.windowKind !== 'settings' && view?.state.bar && activeBarPopover(view) === null && resolveBarMode(view) === 'ticker') {
      const dir = (event.deltaY || event.deltaX) >= 0 ? 1 : -1;
      if (isV13ShellLayout(resolveBarLayout(view)) && !isV13SurfaceExpanded(view, resolveBarSurface(view))) {
        const slides = availableV13AmbientSlides(view);
        if (slides.length > 1) {
          view.v13AmbientIndex = (((view.v13AmbientIndex ?? 0) + dir) % slides.length + slides.length) % slides.length;
          resetTickerTimer();
          render();
        }
        return;
      }
      view.tickerIndex = ((view.tickerIndex ?? 0) + dir + 4) % 4;
      view.tickerManual = true;
      resetTickerTimer();
      render();
    }
  }, { passive: true });

  if (!hasHost) {
    // The standalone community export omits the trademarked board artwork.
    root.addEventListener('error', (event) => {
      if (event.target instanceof HTMLImageElement && event.target.classList.contains('logo-mark') && view?.state.official) {
        view.state = { ...view.state, official: false };
        render();
      }
    }, { capture: true });
    const params = new URLSearchParams(location.search);
    const hdParam = params.get('hd');
    const qParam = params.get('q');
    const themeParam = params.get('theme');
    const initialTheme: MiniThemePref = params.get('light') === '1' || themeParam === 'light'
      ? 'light'
      : themeParam === 'dark'
        ? 'dark'
        : readSavedThemePref();
    if (initialTheme === 'light' || initialTheme === 'dark') {
      document.documentElement.dataset.miniMode = initialTheme;
    }
    const name = params.get('board');
    const board: Board = BOARDS[isBoardName(name) ? name : 'StripHome'];
    const modeParam = params.get('mode') as BarMode | null;
    const validModes: BarMode[] = ['ticker', 'wingsuit', 'wingsuit-input', 'dictate', 'search', 'alert'];
    const popoverParam = params.get('popover') as BarPopover | null;
    const validPopovers: Exclude<BarPopover, null>[] = ['clipboard', 'flight-rack', 'watchtower', 'usage', 'catch-pad', 'controls', 'lite-showcase', 'receipts'];
    const ctabParam = params.get('ctab') ?? undefined;
    const stabParam = params.get('stab');
    const previewState = previewSettingsLayout(board.state, params);
    const officialOverride = false;

    const colorParam = params.get('color');
    const cornersParam = params.get('corners');
    const subnavParam = params.get('subnav');
    const idlePillParam = params.get('idlepill');
    const densityParam = params.get('density');
    const fontSizeParam = params.get('fontSize');
    const widthParam = params.get('width');
    const barLayoutParam = params.get('barlayout') ?? params.get('bar_layout');
    const routingParam = params.get('routing');
    const previewSettingsPatch: Partial<MiniState['settings']> = {};
    if (colorParam === 'satin-mist' || colorParam === 'matte-charcoal' || colorParam === 'lite-blue' || colorParam === 'deep-navy') {
      previewSettingsPatch.colorStyle = colorParam;
    }
    if (cornersParam === 'subtle' || cornersParam === 'pronounced') {
      previewSettingsPatch.cornerStyle = cornersParam;
    }
    if (subnavParam === 'soft-wash' || subnavParam === 'underline' || subnavParam === 'minimal-dot') {
      previewSettingsPatch.subnavStyle = subnavParam;
    }
    if (idlePillParam === 'small-icons' || idlePillParam === 'color-bars') {
      previewSettingsPatch.idlePillStyle = idlePillParam;
    }
    if (densityParam === 'compact' || densityParam === 'balanced' || densityParam === 'airy') {
      previewSettingsPatch.density = densityParam;
    }
    if (fontSizeParam === 'small' || fontSizeParam === 'medium' || fontSizeParam === 'large') {
      previewSettingsPatch.fontSize = fontSizeParam;
    }
    if (
      barLayoutParam === 'ambient-dock'
      || barLayoutParam === 'accordion-pill'
      || barLayoutParam === 'tri-icon'
      || barLayoutParam === 'dual-capsule'
      || barLayoutParam === 'jev-omni'
      || barLayoutParam === 'command-pills'
      || barLayoutParam === 'logo-boss'
      || barLayoutParam === 'hybrid'
    ) {
      previewSettingsPatch.barLayout = barLayoutParam;
    }
    if (routingParam === 'off' || routingParam === 'wake-word' || routingParam === 'auto-jev') {
      previewSettingsPatch.smartVoiceRouting = routingParam;
    }
    if (widthParam && Number.isFinite(Number(widthParam))) {
      previewSettingsPatch.barWidth = Math.round(Math.max(BAR_MIN_WIDTH_MINIMAL, Math.min(BAR_MAX_WIDTH, Number(widthParam))));
    }

    // Horizon Drift Playwright visual preview states (?hd=expanded|working|working-collapsed|search|search-peek|done|listening)
    let stateOverrides: Partial<MiniState> = Object.keys(previewSettingsPatch).length > 0
      ? { settings: { ...previewState.settings, ...previewSettingsPatch } }
      : {};
    let viewOverrides: Partial<View> = {};

    const sampleInvoiceHits: SearchHit[] = [
      {
        kind: 'chat',
        id: 'chat:q4-invoice',
        badge: 'Chat',
        title: 'Q4 client invoice breakdown',
        subtitle: 'Claude · Updated the PDF totals for Acme…',
        sessionId: 'claude-code:q4-invoice',
        providerLabel: 'Claude',
        age: '18m',
      },
      {
        kind: 'chat',
        id: 'chat:stripe-invoice',
        badge: 'Chat',
        title: 'Stripe invoice webhook fix',
        subtitle: 'Codex · Retry idempotency key on 422…',
        sessionId: 'codex:stripe-invoice',
        providerLabel: 'Codex',
        age: '2h',
      },
      {
        kind: 'take',
        id: 'take:grace-invoice',
        badge: 'Voice',
        title: '"Send Grace the updated invoice"',
        subtitle: 'Voice take · Pasted in Outlook',
        text: 'Send Grace the updated invoice',
        age: '11:20 AM',
      },
      {
        kind: 'ai',
        id: 'ai:invoice-parser',
        badge: 'AI',
        title: 'Invoice parser script',
        subtitle: 'Local · Extract line items to CSV…',
        sessionId: 'local:invoice-parser',
        providerLabel: 'Local',
        age: 'Yesterday',
      },
    ];

    const samplePeek: SearchChatPreview = {
      sessionId: 'claude-code:q4-invoice',
      title: 'Q4 client invoice breakdown',
      providerLabel: 'Claude',
      snippet: 'Updated the PDF totals for Acme: subtotal is $14,820 after the 10% retainer credit. Ready to attach.',
      age: '18m',
      messages: [
        {
          role: 'user',
          label: 'You',
          text: 'Can you verify the Q4 totals on the Acme invoice before I email Grace?',
          meta: '11:42 AM',
        },
        {
          role: 'assistant',
          label: 'Claude',
          text: 'Updated the PDF totals for Acme: subtotal is $14,820 after the 10% retainer credit. Ready to attach.',
          meta: 'Matched snippet',
          matched: true,
        },
      ],
    };

    const workingSteps = [
      { id: 's1', label: 'Heard "reply to Grace"', status: 'done' as const, durationMs: 900 },
      { id: 's2', label: 'Opened the email', status: 'working' as const },
      { id: 's3', label: 'Clicked Reply', status: 'pending' as const },
      { id: 's4', label: 'Typed the reply', status: 'pending' as const },
      { id: 's5', label: 'Press Send (asks first)', status: 'gated' as const },
    ];

    const sampleV13History = [
      { query: 'Q4 client invoice breakdown', atMs: FIXTURE_NOW - 18 * 60_000 },
      { query: 'stripe webhook 422 retry', atMs: FIXTURE_NOW - 120 * 60_000 },
      { query: 'grace tuesday email', atMs: FIXTURE_NOW - 24 * 3_600_000 },
    ];

    if (hdParam && hdParam.startsWith('v13')) {
      const devParam = params.get('dev') === '1';
      const devOpenParam = params.get('dev') === 'open';
      const hostedSuperAdmin = (devParam || devOpenParam)
        ? {
          connected: true,
          codeSent: false,
          credits: 94.5,
          included: 40,
          ready: true,
          audioAllowed: true,
          isSuperAdmin: true,
          role: 'superadmin',
          lastProvider: 'openai',
          lastModel: 'gpt-5.4-mini',
          lastProtocol: 'openai_compatible',
          lastEndpoint: 'https://api.openai.com/v1/chat/completions',
          lastCredentialRef: 'oa-fast-main',
          lastBillingMode: 'payg',
          lastPolicyVersion: 14,
          lastRequestId: 'req-fast-91a4',
          lastModelMs: 265,
          lastCost: 0.00065,
          firstAudioMs: 292,
          configuredFastRoutes: [
            {
              provider: 'openai',
              model: 'gpt-5.4-mini',
              protocol: 'openai_compatible',
              endpoint: 'https://api.openai.com/v1/chat/completions',
              credentialRef: 'oa-fast-main',
              billingMode: 'payg',
              weight: 100,
              quarantined: false,
            },
            {
              provider: 'google',
              model: 'gemini-2.5-flash',
              protocol: 'google_gemini',
              endpoint: 'https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent',
              credentialRef: 'goog-fast-2',
              billingMode: 'payg',
              weight: 60,
              quarantined: false,
            },
          ],
          configuredVoiceRoute: {
            provider: 'openai',
            model: 'gpt-realtime-2.1-mini',
            protocol: 'openai_realtime_ws',
            endpoint: 'wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1-mini',
            credentialRef: 'oa-voice-prod',
            billingMode: 'payg',
            quarantined: false,
          },
          activeVoiceTrace: hdParam === 'v13-control-live'
            ? {
              atMs: FIXTURE_NOW - 4_000,
              op: 'DIRECT-VOICE',
              hostedEndpoint: '/api/hosted-ai/v1/realtime',
              requestedModel: 'automater-live-audio',
              provider: 'openai',
              model: 'gpt-realtime-2.1-mini',
              protocol: 'openai_realtime_ws',
              endpoint: 'wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1-mini',
              credentialRef: 'oa-voice-prod',
              billingMode: 'payg',
              requestId: 'req-voice-88c1',
              policyVersion: 14,
              ttftMs: 292,
            }
            : null,
          recentTraces: [
            {
              atMs: FIXTURE_NOW - 12_000,
              op: 'PLAN',
              hostedEndpoint: '/api/hosted-ai/v1/chat/completions',
              requestedModel: 'automater-fast',
              provider: 'openai',
              model: 'gpt-5.4-mini',
              protocol: 'openai_compatible',
              endpoint: 'https://api.openai.com/v1/chat/completions',
              credentialRef: 'oa-fast-main',
              billingMode: 'payg',
              legRole: 'failover',
              attemptNo: 2,
              requestId: 'req-fast-91a4',
              policyVersion: 14,
              ttftMs: 148,
              durationMs: 265,
              inputTokens: 312,
              outputTokens: 44,
              upstreamCostMicrousd: 420,
              retailChargedMicrousd: 650,
              attempts: [
                {
                  attempt: 1,
                  legRole: 'primary',
                  provider: 'groq',
                  model: 'llama-4-scout',
                  protocol: 'openai_compatible',
                  endpoint: 'https://api.groq.com/openai/v1/chat/completions',
                  credentialRef: 'groq-edge-1',
                  billingMode: 'payg',
                  status: 'failed',
                  durationMs: 92,
                  errorCode: 'http_429',
                },
                {
                  attempt: 2,
                  legRole: 'failover',
                  provider: 'openai',
                  model: 'gpt-5.4-mini',
                  protocol: 'openai_compatible',
                  endpoint: 'https://api.openai.com/v1/chat/completions',
                  credentialRef: 'oa-fast-main',
                  billingMode: 'payg',
                  status: 'succeeded',
                  durationMs: 265,
                  errorCode: null,
                },
              ],
            },
            {
              atMs: FIXTURE_NOW - 48_000,
              op: 'DIRECT-VOICE',
              hostedEndpoint: '/api/hosted-ai/v1/realtime',
              requestedModel: 'automater-live-audio',
              provider: 'openai',
              model: 'gpt-realtime-2.1-mini',
              protocol: 'openai_realtime_ws',
              endpoint: 'wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1-mini',
              credentialRef: 'oa-voice-prod',
              billingMode: 'payg',
              requestId: 'req-voice-88c1',
              policyVersion: 14,
              ttftMs: 292,
            },
          ],
          error: null,
        }
        : SAMPLE_V13_WINGSUIT.hosted;
      const v13Base: Partial<MiniState> = {
        settings: { ...previewState.settings, barLayout: 'ambient-dock', defaultHotkeyAction: 'control', voiceLens: 'clean', ...previewSettingsPatch },
        usage: SAMPLE_V13_USAGE,
        modelSpeeds: SAMPLE_V13_SPEEDS,
        newsHeadlines: SAMPLE_V13_NEWS,
        wingsuit: {
          ...SAMPLE_V13_WINGSUIT,
          hosted: hostedSuperAdmin,
          attentionAgents: 0,
          bossDots: SAMPLE_V13_WINGSUIT.bossDots.map((d) => ({ ...d, state: 'working' as const })),
        },
        litePresence: 'running',
        desktopPresence: 'running',
        corePresence: {
          state: 'running',
          pid: 103316,
          port: 52298,
          protocolVersion: '1.0.0',
          capabilitiesCount: 48,
          hasComputerControl: true,
          hasArchive: true,
          hasUsage: true,
          hasVoiceEngine: true,
        },
        activeApp: { process: 'Cursor.exe', label: 'Cursor', suggestedLens: 'code', quickAction: 'Explain', quickPrompt: 'Explain' },
      };
      if (hdParam === 'v13-idle') {
        stateOverrides = v13Base;
        viewOverrides = { v13AmbientIndex: 0, v13IdleTucked: params.get('tuck') === 'idle' };
      } else if (hdParam === 'v13-control-min') {
        stateOverrides = v13Base;
        viewOverrides = { barMode: 'wingsuit-input', v13DrawerTab: 'control', hdExpanded: false, v13SiblingsTucked: params.get('tuck') === 'siblings' };
      } else if (hdParam === 'v13-monitor-min') {
        stateOverrides = v13Base;
        viewOverrides = { barMode: 'ticker', v13AlertsOpen: true, hdExpanded: false, v13MonitorSlide: 0 };
      } else if (hdParam === 'v13-monitor-min-status') {
        stateOverrides = v13Base;
        viewOverrides = { barMode: 'ticker', v13AlertsOpen: true, hdExpanded: false, v13MonitorSlide: 1 };
      } else if (hdParam === 'v13-settings-general') {
        stateOverrides = v13Base;
        viewOverrides = { hdExpanded: true, hdManualExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'general', v13SettingsReturnTab: 'control', caretSpinDeg: 180 };
      } else if (hdParam === 'v13-settings-ai') {
        stateOverrides = v13Base;
        viewOverrides = { hdExpanded: true, hdManualExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'ai-voice', v13SettingsReturnTab: 'control', caretSpinDeg: 180 };
      } else if (hdParam === 'v13-settings-apps') {
        stateOverrides = v13Base;
        viewOverrides = { hdExpanded: true, hdManualExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'apps', v13SettingsReturnTab: 'control', caretSpinDeg: 180 };
      } else if (hdParam === 'v13-settings-dev') {
        stateOverrides = v13Base;
        viewOverrides = { hdExpanded: true, hdManualExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'dev', v13SettingsReturnTab: 'alerts', v13DevExpanded: params.get('dev') === '1', caretSpinDeg: 180 };
      } else if (hdParam === 'v13-alert') {
        stateOverrides = { ...v13Base, wingsuit: { ...SAMPLE_V13_WINGSUIT, hosted: hostedSuperAdmin } };
      } else if (hdParam === 'v13-usage') {
        stateOverrides = v13Base;
        viewOverrides = { v13AmbientIndex: 1 };
      } else if (hdParam === 'v13-news') {
        stateOverrides = v13Base;
        viewOverrides = { v13AmbientIndex: 2 };
      } else if (hdParam === 'v13-speeds') {
        stateOverrides = v13Base;
        viewOverrides = { v13AmbientIndex: 3 };
      } else if (hdParam === 'v13-hotkey') {
        stateOverrides = v13Base;
        viewOverrides = { v13AmbientIndex: 4 };
      } else if (hdParam === 'v13-speaking') {
        stateOverrides = {
          ...v13Base,
          agentSpeech: { text: 'Claude: Cargo tests passed', durationMs: 4000, kind: 'agent' },
        };
      } else if (hdParam === 'v13-provider') {
        stateOverrides = v13Base;
        viewOverrides = { v13ContextCard: { kind: 'usage-provider', provider: 'claude' }, caretSpinDeg: 180 };
      } else if (hdParam === 'v13-alert-card') {
        stateOverrides = { ...v13Base, wingsuit: SAMPLE_V13_WINGSUIT };
        viewOverrides = { v13ContextCard: { kind: 'alert', sessionId: 'claude-payments' }, caretSpinDeg: 180 };
      } else if (hdParam === 'v13-qa-card') {
        const qaDot = {
          sessionId: 'claude:frosty-cohen',
          provider: 'claude',
          title: 'Lite: make accent button text readable in dark themes',
          workspace: '/repo/automater',
          state: 'waiting' as const,
          prompt: '(1/3) Automater Lite, dark mode, seven colour themes: switch white text on coloured buttons to dark text?',
          promptKind: 'question' as const,
          questions: [
            {
              id: 'Dark themes',
              header: 'Dark themes',
              question: 'Automater Lite, dark mode, seven colour themes (Solar, Verdant, Tide, Bloom, Cosmos, Bronze, Steel): the white text on coloured buttons is hard to read. Switch it to dark text, as in the "New" column of picture 1 (dark-buttons.png)?',
              multiSelect: false,
              options: [
                {
                  label: 'Dark text',
                  description: 'Contrast goes from 1.8-2.9 to 4.7-8.6; 4.5 is the usual minimum. The icon on red buttons turns dark in these themes too.',
                  recommended: true,
                },
                {
                  label: 'Keep white text',
                  description: 'Nothing changes. These seven stay below the minimum, and the new test lists them as your choice.',
                  recommended: false,
                },
              ],
            },
            {
              id: 'Light themes',
              header: 'Light themes',
              question: 'Automater Lite, light mode, three colour themes (Solar, Verdant, Tide): white button text is below 4.5. Which fix from picture 2?',
              multiSelect: false,
              options: [
                { label: 'A: deeper colour', description: 'White text stays and the theme colour gets darker.', recommended: true },
                { label: 'B: dark text', description: 'Theme colour stays and the button text turns dark.', recommended: false },
              ],
            },
            {
              id: 'Brand blue',
              header: 'Brand blue',
              question: 'Automater Lite, dark mode, blue themes (Aurora, Prism, Classic): what should happen to the brand blue?',
              multiSelect: false,
              options: [
                { label: 'A: deeper blue', description: 'White text stays. Buttons get a deeper blue.', recommended: true },
                { label: 'B: dark text', description: 'Today’s blue stays and button text turns dark.', recommended: false },
              ],
            },
          ],
          targetHost: null,
          updatedAtMs: FIXTURE_NOW - 12_000,
        };
        stateOverrides = {
          ...v13Base,
          wingsuit: {
            ...SAMPLE_V13_WINGSUIT,
            attentionAgents: 1,
            bossDots: [qaDot],
          },
        };
        viewOverrides = {
          v13ContextCard: { kind: 'alert', sessionId: 'claude:frosty-cohen' },
          v13QaIndex: 0,
          v13QaAnswers: { 'claude:frosty-cohen': { 'Dark themes': ['Dark text'] } },
          caretSpinDeg: 180,
        };
      } else if (hdParam === 'v13-news-card') {
        stateOverrides = v13Base;
        viewOverrides = { v13ContextCard: { kind: 'news' }, caretSpinDeg: 180 };
      } else if (hdParam === 'v13-search') {
        stateOverrides = v13Base;
        const q = (qParam ?? '').trim();
        viewOverrides = {
          hdExpanded: true,
          hdManualExpanded: true,
          barMode: 'search',
          v13DrawerTab: 'search',
          searchQuery: q,
          searchResults: q ? sampleInvoiceHits : [],
          searchSelected: 0,
          chats: {
            ...emptyChatsView(),
            hits: [
              {
                sessionId: 'claude-code:q4-invoice',
                provider: 'claude-code',
                providerLabel: 'Claude',
                title: 'Q4 client invoice breakdown',
                project: 'acme-billing',
                projectRaw: '/projects/acme-billing',
                lastAt: new Date(FIXTURE_NOW - 18 * 60_000).toISOString(),
                turns: 14,
                isSubagent: false,
                ask: 'Updated the PDF totals for Acme: subtotal is $14,820 after applying the 10% retainer credit.',
                evidence: null,
              },
              {
                sessionId: 'codex:stripe-webhook',
                provider: 'codex',
                providerLabel: 'Codex',
                title: 'Stripe webhook 422 retry idempotency',
                project: 'payments-api',
                projectRaw: '/projects/payments-api',
                lastAt: new Date(FIXTURE_NOW - 120 * 60_000).toISOString(),
                turns: 9,
                isSubagent: false,
                ask: 'Added exponential backoff with jitter and a deterministic idempotency key on 422 retries.',
                evidence: null,
              },
              {
                sessionId: 'grok:release-notes',
                provider: 'grok',
                providerLabel: 'Grok',
                title: 'Automater Mini v0.1.22 launch checklist',
                project: 'automater',
                projectRaw: '/projects/automater',
                lastAt: new Date(FIXTURE_NOW - 24 * 3_600_000).toISOString(),
                turns: 6,
                isSubagent: false,
                ask: 'Verify Authenticode signing thumbprint from candidate.json before silent Windows update.',
                evidence: null,
              },
            ],
          },
          v13SearchHistory: sampleV13History,
          caretSpinDeg: 180,
        };
      } else if (hdParam === 'v13-control') {
        stateOverrides = {
          ...v13Base,
          wingsuit: {
            ...SAMPLE_V13_WINGSUIT,
            attentionAgents: 0,
            mode: 'background',
            runId: 'run-reply-grace',
            goal: 'When Running → Live Timeline',
            runStage: 'Opening the email…',
            elapsedMs: 4_000,
            steps: workingSteps.slice(0, 3).concat([{ id: 's5', label: 'Press Send (asks first)', status: 'gated' }]),
            pendingConfirm: 'Send email to Grace',
          },
        };
        viewOverrides = {
          hdExpanded: true,
          hdManualExpanded: true,
          v13DrawerTab: 'control',
          caretSpinDeg: 180,
        };
      } else if (hdParam === 'v13-dictate') {
        stateOverrides = {
          ...v13Base,
          phase: 'listening',
          elapsedMs: 8_000,
          liveText: 'Hi Grace, updated the Q4 invoice totals after the retainer credit — Tuesday at 10 works great',
          liveTentative: '',
          bar: { content: 'take', stage: 'press', countdown: null, fading: false },
        };
        viewOverrides = { hdExpanded: true, hdManualExpanded: true, barMode: 'dictate', v13DrawerTab: 'dictate', caretSpinDeg: 180 };
      } else if (hdParam === 'v13-search-bar') {
        stateOverrides = v13Base;
        viewOverrides = { barMode: 'search', searchQuery: qParam ?? 'invoice', searchResults: sampleInvoiceHits, searchSelected: 0 };
      } else if (hdParam === 'v13-control-listening') {
        stateOverrides = {
          ...v13Base,
          wingsuit: {
            ...v13Base.wingsuit!,
            attentionAgents: 0,
            voicePhase: 'listening',
            voiceTranscript: qParam ?? 'Open Grace email and draft reply',
            voiceLevel: 0.72,
            voiceElapsedMs: 2_400,
            voiceError: null,
          },
        };
        viewOverrides = { ...viewOverrides, barMode: 'wingsuit' };
      } else if (hdParam === 'v13-control-input') {
        stateOverrides = v13Base;
        viewOverrides = { barMode: 'wingsuit-input', wingsuitDraft: qParam ?? '' };
      } else if (hdParam === 'v13-control-idle') {
        const drive = { mode: 'drive', targetScope: 'screen', privateApp: null } as const;
        stateOverrides = params.get('preview') === 'screen' ? { ...v13Base, wingsuit: { ...v13Base.wingsuit!, ...drive } } : v13Base;
        viewOverrides = {
          hdExpanded: true,
          hdManualExpanded: true,
          barMode: 'wingsuit',
          v13DrawerTab: 'control',
          v13DevExpanded: params.get('dev') === '1',
          caretSpinDeg: 180,
        };
      } else if (hdParam === 'v13-control-live') {
        stateOverrides = {
          ...v13Base,
          wingsuit: {
            ...v13Base.wingsuit!,
            attentionAgents: 0,
            livePhase: 'listening',
            liveProviderLabel: 'Live · Gemini 1',
            liveEffectiveLabel: 'Gemini Live 1',
            voiceTranscript: qParam ?? 'Move the browser window to the right half',
            voiceLevel: 0.78,
          },
        };
        viewOverrides = { ...viewOverrides, barMode: 'wingsuit', hdExpanded: params.get('expanded') === '1', hdManualExpanded: params.get('expanded') === '1', v13DrawerTab: 'control', caretSpinDeg: params.get('expanded') === '1' ? 180 : 0 };
      } else if (hdParam === 'v13-dictate-ready') {
        stateOverrides = v13Base;
        viewOverrides = { barMode: 'dictate', dictateReadyMode: true };
      } else if (hdParam === 'v13-alerts-all' || hdParam === 'v13-alerts-usage' || hdParam === 'v13-alerts-actions' || hdParam === 'v13-alerts-voice') {
        stateOverrides = { ...v13Base, wingsuit: SAMPLE_V13_WINGSUIT };
        viewOverrides = {
          hdExpanded: true,
          hdManualExpanded: true,
          v13AlertsOpen: true,
          v13DrawerTab: 'alerts',
          v13AlertsFilter: hdParam === 'v13-alerts-usage'
            ? 'usage-speeds'
            : hdParam === 'v13-alerts-actions'
              ? 'actions'
              : hdParam === 'v13-alerts-voice'
                ? 'voice'
                : 'all',
          caretSpinDeg: 180,
          history: [
            { id: 'in-1', text: 'Refactor the retry queue to use exponential backoff and add a test for the jitter', at: new Date(FIXTURE_NOW - 4 * 60_000).toISOString(), engine: 'parakeet', model: 'parakeet-tdt-0.6b-v3', inserted: true },
            { id: 'in-2', text: 'Explain why the payments webhook test is returning 422 on retries', at: new Date(FIXTURE_NOW - 18 * 60_000).toISOString(), engine: 'parakeet', model: 'parakeet-tdt-0.6b-v3', inserted: true },
          ],
          agents: [
            { id: 'out-1', text: 'Claude: Cargo tests passed — 148 green with zero regressions.', at: new Date(FIXTURE_NOW - 2 * 60_000).toISOString(), voice: 'af_heart', durationMs: 2800, volume: 0.9 },
            { id: 'out-2', text: 'Control: Opened email to Grace and drafted the Q4 invoice totals.', at: new Date(FIXTURE_NOW - 11 * 60_000).toISOString(), voice: 'af_heart', durationMs: 3100, volume: 0.9 },
          ],
        };
      } else {
        stateOverrides = v13Base;
      }
      if ((devParam || devOpenParam) && stateOverrides.wingsuit) {
        stateOverrides = {
          ...stateOverrides,
          wingsuit: { ...stateOverrides.wingsuit, hosted: hostedSuperAdmin },
        };
      }
      if (devOpenParam) {
        viewOverrides = { ...viewOverrides, v13DevExpanded: true };
      }
      if (params.get('tuck') === 'idle') {
        viewOverrides = { ...viewOverrides, v13IdleTucked: true };
      } else if (params.get('tuck') === 'siblings') {
        viewOverrides = { ...viewOverrides, v13SiblingsTucked: true };
      }
    } else if (hdParam === 'idle') {
      stateOverrides = {
        settings: { ...previewState.settings, ...previewSettingsPatch },
        wingsuit: { ...previewState.wingsuit!, attentionAgents: 0, bossDots: [] },
      };
    } else if (hdParam === 'expanded') {
      stateOverrides = {
        settings: { ...previewState.settings, ...previewSettingsPatch, usageProviders: ['claude', 'codex'] },
        usage: BOARDS.StripUsage.state.usage,
      };
      viewOverrides = {
        hdExpanded: true,
        hdManualExpanded: true,
      };
    } else if (hdParam === 'wingsuit-input') {
      viewOverrides = {
        barMode: 'wingsuit-input',
        wingsuitDraft: qParam ?? '',
      };
    } else if (hdParam === 'wingsuit-voice') {
      stateOverrides = {
        wingsuit: {
          ...previewState.wingsuit!,
          voicePhase: 'listening',
          voiceTranscript: qParam ?? '',
          voiceLevel: 0.72,
          voiceElapsedMs: 2_100,
          voiceError: null,
        },
      };
    } else if (hdParam === 'search-voice') {
      const q = (qParam ?? '').trim();
      stateOverrides = {
        wingsuit: {
          ...previewState.wingsuit!,
          voicePhase: 'listening',
          voiceTranscript: q,
          voiceLevel: 0.72,
          voiceElapsedMs: 1_400,
          voiceError: null,
        },
      };
      viewOverrides = {
        barMode: 'search',
        searchVoiceActive: true,
        searchQuery: q,
        searchResults: q ? sampleInvoiceHits : [],
      };
    } else if (hdParam === 'ambient-usage') {
      stateOverrides = {
        settings: { ...previewState.settings, ...previewSettingsPatch, barLayout: 'command-pills', usageProviders: ['claude', 'codex'] },
        usage: BOARDS.StripUsage.state.usage,
        wingsuit: { ...previewState.wingsuit!, attentionAgents: 0, bossDots: [] },
      };
      viewOverrides = {
        ambientFlash: {
          kind: 'usage',
          label: 'Usage',
          text: 'Claude 68% left · Codex 80% left',
          bars: [
            { name: 'Claude', leftPct: 68, tone: 'azure' },
            { name: 'Codex', leftPct: 80, tone: 'azure' },
          ],
        },
        ambientFlashPhase: 'in',
      };
    } else if (hdParam === 'ambient-ai') {
      stateOverrides = {
        settings: { ...previewState.settings, ...previewSettingsPatch, barLayout: 'command-pills' },
        wingsuit: { ...previewState.wingsuit!, attentionAgents: 0, bossDots: [] },
      };
      viewOverrides = {
        ambientFlash: {
          kind: 'ai',
          label: 'Claude',
          text: 'The payment tests passed and the PR is ready for review.',
        },
        ambientFlashPhase: 'in',
      };
    } else if (hdParam === 'working') {
      stateOverrides = {
        wingsuit: {
          ...previewState.wingsuit!,
          mode: 'background',
          runId: 'run-reply-grace',
          goal: 'Reply to Grace',
          runStage: 'Opening the email…',
          elapsedMs: 4_000,
          steps: workingSteps,
          pendingConfirm: 'Send email to Grace Mwangi',
        },
      };
      viewOverrides = {
        hdExpanded: true,
        hdAutoOpenedRunId: 'run-reply-grace',
      };
    } else if (hdParam === 'working-collapsed') {
      stateOverrides = {
        wingsuit: {
          ...previewState.wingsuit!,
          mode: 'background',
          runId: 'run-reply-grace',
          goal: 'Reply to Grace',
          runStage: 'Opening the email…',
          elapsedMs: 4_000,
          steps: workingSteps,
          pendingConfirm: null,
        },
      };
      viewOverrides = {
        hdExpanded: false,
        hdUserCollapsedRunId: 'run-reply-grace',
      };
    } else if (hdParam === 'search') {
      const q = (qParam ?? 'invoice').trim() || 'invoice';
      viewOverrides = {
        barMode: 'search',
        searchQuery: q,
        searchFilter: 'all',
        searchResults: sampleInvoiceHits,
        searchSelected: 0,
      };
    } else if (hdParam === 'search-peek') {
      const q = (qParam ?? 'invoice').trim() || 'invoice';
      viewOverrides = {
        barMode: 'search',
        searchQuery: q,
        searchFilter: 'all',
        searchResults: sampleInvoiceHits,
        searchSelected: 0,
        searchPeek: samplePeek,
        searchChatPreview: samplePeek,
      };
    } else if (hdParam === 'done') {
      const doneTake: Take = {
        id: 'take-hd-done',
        text: 'Send Grace the updated Q4 invoice totals after applying the ten percent retainer credit',
        at: new Date(FIXTURE_NOW).toISOString(),
        engine: 'local',
        model: 'parakeet-tdt-0.6b-v3',
        inserted: true,
      };
      stateOverrides = {
        phase: 'result',
        lastResult: doneTake,
        bar: { content: 'take', stage: 'done', countdown: { leftMs: 2400, totalMs: 3000 }, fading: false },
      };
    } else if (hdParam === 'listening') {
      stateOverrides = {
        phase: 'listening',
        elapsedMs: 3_000,
        liveText: '',
        liveTentative: '',
        bar: { content: 'take', stage: 'press', countdown: null, fading: false },
      };
    } else if (isSettingsWindow) {
      // Rich realistic defaults for Standalone Settings visual review
      const showHostedPreview = params.get('hosted') === '1';
      stateOverrides = {
        mics: [{ id: 'shure', label: 'Default Mic (Shure)' }],
        settings: { ...previewState.settings, usageProviders: ['claude', 'codex'] },
        usage: BOARDS.StripUsage.state.usage,
        talkBack: BOARDS.Agents.state.talkBack,
        litePresence: 'running',
        desktopPresence: 'absent',
        wingsuit: {
          ...previewState.wingsuit!,
          ...(showHostedPreview
            ? {
                providerSpec: 'automater:fast',
                providerLabel: 'Automater Fast · included credits',
                hosted: {
                  connected: false,
                  codeSent: false,
                  credits: null,
                  included: null,
                  ready: false,
                  lastModelMs: null,
                  lastCost: null,
                  error: null,
                },
              }
            : {}),
          hasJevKey: true,
          savedKeyVendors: ['gemini', 'typesafe'],
          recentTasks: [
            {
              id: 'fl-1',
              utterance: 'Reply to Grace',
              mode: 'background',
              usedInstant: false,
              usedRoutine: null,
              stepCount: 5,
              totalMs: 6200,
              answer: null,
              awaitingConfirm: null,
              completed: true,
              createdAtMs: FIXTURE_NOW - 120_000,
            },
            {
              id: 'fl-2',
              utterance: 'Save latest Stripe invoice',
              mode: 'background',
              usedInstant: false,
              usedRoutine: null,
              stepCount: 4,
              totalMs: 4800,
              answer: null,
              awaitingConfirm: null,
              completed: true,
              createdAtMs: FIXTURE_NOW - 600_000,
            },
          ],
        },
        recentTakes: [
          {
            id: 't-1',
            text: 'Send Grace the updated invoice',
            at: new Date(FIXTURE_NOW - 240_000).toISOString(),
            engine: 'local',
            model: 'whisper',
            inserted: true,
          },
          {
            id: 't-2',
            text: 'Switch Wingsuit to Background mode',
            at: new Date(FIXTURE_NOW - 1800_000).toISOString(),
            engine: 'local',
            model: 'whisper',
            inserted: true,
          },
        ],
      };
    }

    const mergedSettings = {
      ...previewState.settings,
      ...(stateOverrides.settings ?? {}),
      ...previewSettingsPatch,
      ...(params.get('subtle') === '1' ? { lessProminent: true } : {}),
      ...(params.get('minimal') === '1' ? { minimalMode: true } : {}),
    };
    const stateWithSubtle: MiniState = {
      ...previewState,
      ...stateOverrides,
      official: officialOverride,
      settings: mergedSettings,
    };
    const activePopover: BarPopover = popoverParam && validPopovers.includes(popoverParam) ? popoverParam : null;
    view = {
      state: stateWithSubtle,
      history: board.history,
      agents: board.agents ?? [],
      tab: board.tab,
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
      settingsSection: board.settingsSection,
      usagePopover: board.usagePopover,
      chats: board.chats ?? emptyChatsView(),
      palette: board.palette ?? emptyPaletteState(),
      windowKind: isSettingsWindow ? 'settings' : 'bar',
      settingsWindowOpen: params.get('settingsOpen') === '1',
      barMode: modeParam && validModes.includes(modeParam) ? modeParam : 'ticker',
      barHovered: true,
      barPopover: isSettingsWindow ? null : activePopover,
      controlsTab: normalizeControlsTab(ctabParam) ?? 'mini',
      showcaseTab: isShowcaseTab(stabParam ?? undefined) ? (stabParam as ShowcaseTab) : 'desk',
      tickerIndex: 0,
      newsIndex: 0,
      wingsuitTyping: false,
      wingsuitReplyDismissedId: params.get('reply') === '1' ? null : (board.state.wingsuit?.recentTasks?.[0]?.id ?? null),
      copiedFeedback: null,
      searchQuery: '',
      searchResults: [],
      searchFilter: 'all',
      searchSelected: 0,
      alertDismissedId: null,
      themePref: initialTheme,
      v13SearchHistory: readV13SearchHistory().length > 0 ? readV13SearchHistory() : sampleV13History,
      v13AmbientIndex: 0,
      v13SearchRecency: '7d',
      ...viewOverrides,
    };
    render();
    resetTickerTimer();
    return;
  }

  // Events can arrive while the initial IPC snapshot is in flight.
  let latest: MiniState | undefined;
  await listen<MiniState>(STATE_EVENT, ({ payload }) => {
    replies.heard();
    if (view) acceptState(payload);
    else latest = payload;
  });
  if (isSettingsWindow) {
    await listen<string>(SETTINGS_TAB_EVENT, ({ payload }) => {
      const normalized = normalizeControlsTab(payload);
      if (!view || !normalized) return;
      setCapture(false);
      view.confirmSettingsAction = undefined;
      view.controlsTab = normalized;
      render();
      if (normalized === 'mini') refreshSharedLook();
      if (normalized === 'tape') void refreshHistory();
    });
  } else {
    await listen<SettingsWindowState>(SETTINGS_WINDOW_EVENT, ({ payload }) => {
      if (!view) return;
      view.settingsWindowOpen = Boolean(payload?.open);
      render();
    });
    await listen('mini://wingsuit-summon', () => {
      if (!view) return;
      openWingsuitBar(false);
    });
    await listen('mini://search-summon', () => {
      if (!view) return;
      openBarSearch(false);
    });
    await listen<{ action?: DefaultHotkeyAction } | DefaultHotkeyAction>(HOTKEY_ACTION_EVENT, ({ payload }) => {
      if (!view) return;
      const act = typeof payload === 'string' ? payload : payload?.action;
      if (act === 'search') {
        view.v13ContextCard = null;
        view.v13AlertsOpen = false;
        openBarSearch(false);
      } else if (act === 'control') {
        view.v13ContextCard = null;
        view.v13AlertsOpen = false;
        if (isV13ShellLayout(resolveBarLayout(view))) {
          view.barMode = 'wingsuit';
          view.v13DrawerTab = 'control';
          const ws = view.state.wingsuit;
          if (!isWingsuitWorking(view) && ws?.voicePhase !== 'listening' && ws?.voicePhase !== 'transcribing') {
            triggerWingsuitVoiceStart();
          }
          render();
        } else {
          openBarWingsuitInput(false);
        }
      } else if (act === 'dictate') {
        view.v13ContextCard = null;
        view.v13AlertsOpen = false;
        if (view.state.phase !== 'listening' && view.state.phase !== 'transcribing') {
          startBarDictation(false, 'pill');
        }
      }
    });
    await listen<unknown>('mini://ui-action', ({ payload }) => {
      handleUiAction(payload);
    });
    await listen<string>('mini://wingsuit-voice-final', ({ payload }) => {
      if (!view) return;
      if (view.searchVoiceActive) {
        view.searchVoiceActive = false;
        const spoken = (payload ?? '').trim();
        if (spoken) {
          applySearchVoiceText(spoken, true);
        } else {
          render();
        }
        return;
      }
      if (!payload?.trim()) return;
      view.wingsuitHint = null;
      submitWingsuitUtterance(payload);
    });
  }
  const initial = await invoke<MiniState>('mini_get_state');
  const state = latest ?? initial;
  // The computer-owned look: the saved opt-in paints before the first
  // render, then ONE bounded read of Core's shared report — never a timer.
  installSharedLook({
    read: () => call('mini_shared_look_read'),
    followAtInstall: state.settings.followCoreLook === true,
    changed: () => { if (view.windowKind === 'settings' || view.tab === 'settings' || view.barPopover === 'controls') render(); },
  });
  refreshSharedLook();
  const initialCtab = new URLSearchParams(location.search).get('ctab') ?? undefined;
  const savedTheme = readSavedThemePref();
  applyLocalTheme(savedTheme, state.settings.followCoreLook === true);
  view = {
    state,
    history: [],
    agents: [],
    tab: 'voice',
    now: Date.now(),
    failure: null,
    capturingHotkey: false,
    chats: emptyChatsView(),
    palette: emptyPaletteState(),
    windowKind: isSettingsWindow ? 'settings' : 'bar',
    settingsWindowOpen: false,
    barMode: 'ticker',
    barHovered: true,
    barPopover: null,
    controlsTab: normalizeControlsTab(initialCtab) ?? 'mini',
    showcaseTab: 'desk',
    tickerIndex: 0,
    newsIndex: 0,
    wingsuitTyping: false,
    wingsuitReplyDismissedId: state.wingsuit?.recentTasks?.[0]?.id ?? null,
    copiedFeedback: null,
    searchQuery: '',
    searchResults: [],
    searchFilter: 'all',
    searchSelected: 0,
    alertDismissedId: null,
    themePref: savedTheme,
    v13SearchHistory: readV13SearchHistory(),
    v13AmbientIndex: 0,
    v13SearchRecency: '7d',
    caretSpinDeg: 0,
    devBarHidden: (() => {
      try {
        return window.localStorage.getItem('mini.devBarHidden') === '1';
      } catch {
        return false;
      }
    })(),
  };
  hdExpandController.sync();
  render();
  resetTickerTimer();
  scheduleAmbientFlash();
  scheduleV13PillTuck(true);
  if (!isSettingsWindow && state.settings.usageProviders.length) void run('mini_usage_refresh');
  await refreshHistory();
  if (!isSettingsWindow) ensureRecentChatsLoaded();
  // Keeps "12 min ago" honest while the window stays open.
  window.setInterval(render, 30_000);
}

void boot();
