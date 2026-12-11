// SPDX-License-Identifier: MPL-2.0
// Boot: fetch the state, follow the host's state event, render, wire the
// controls. Without the Tauri bridge (a plain browser on the Vite dev server)
// it renders the fixture named by `?board=` instead. As the bar it measures
// itself for the host and reports pointer and key activity.

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { currentMonitor, getCurrentWindow } from '@tauri-apps/api/window';
import { DEFAULT_SETTINGS_VERSION, isSettingsVersion, STATE_EVENT, type BarActivity, type ChatProviderId, type CommandName, type Commands, type Destination, type MiniState, type SearchScope, type SettingsPatch, type Take, type UsageProviderId } from './contracts/ipc';
import { BOARDS, FIXTURE_NOW, isBoardName, previewSettingsLayout, type Board } from './fixtures';
import { shortcutRecorder, type ShortcutCapture } from './shortcut';
import { drawerPages, renderApp, TABS, type Tab, type View } from './ui/app';
import { emptyChatsView, type ChatProviderFilter } from './ui/chats';
import { emptyPaletteState, flattenPaletteItems, localSearchFallback, type PaletteItem } from './ui/palette';
import { isSettingsSection, settingsParent } from './ui/settings';
import { errorSentence } from './ui/parts';
import { installSharedLook, refreshSharedLook, stampSharedLook } from './shared-look';
import { stateGate } from './state-gate';

const HISTORY_LIMIT = 200;
/** A command's state reply never overwrites a newer state event. */
const replies = stateGate();
const hasHost = '__TAURI_INTERNALS__' in window;
const root = document.getElementById('app') as HTMLElement;
/** The fixtures' relative times are measured from their own clock. */
const clock = hasHost ? () => Date.now() : () => FIXTURE_NOW;

let view: View;
/** The Settings hotkey recorder, new for each capture. */
let recorder = shortcutRecorder('windows');
/** CSS size for the last reported strip or drawer. */
let reportedSize = '';
let nextSize: { height: number; drawer: boolean } | undefined;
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
let activityRequest = 0;
let chatsRequest = 0;
let chatsDebounce: number | undefined;
let paletteRequest = 0;
let paletteDebounce: number | undefined;
let noteSaving = false;

/** Keep controls mounted across state and clock ticks. A live editor keeps its
 * selection, undo stack and IME composition as surrounding content updates. */
function renderKey(node: Node): string | null {
  if (!(node instanceof HTMLElement)) return null;
  const { renderKey, action, key, tab, take, value, line, path } = node.dataset;
  if (renderKey || node.id) return renderKey ?? node.id;
  return action ? [action, key, tab, take, value, line, path].join(' ') : null;
}

function matches(node: Node, next: Node): boolean {
  return node.nodeName === next.nodeName && renderKey(node) === renderKey(next);
}

function updateChildren(parent: Node, next: Node): void {
  let current = parent.firstChild;
  for (const desired of Array.from(next.childNodes)) {
    if (!current || !matches(current, desired)) {
      const key = renderKey(desired);
      const existing = key ? Array.from(parent.childNodes).find(
        (child) => child !== current && matches(child, desired),
      ) : undefined;
      if (existing) {
        parent.insertBefore(existing, current);
        current = existing;
      } else {
        parent.insertBefore(desired.cloneNode(true), current);
        continue;
      }
    }
    if (current instanceof Element && desired instanceof Element) {
      for (const name of current.getAttributeNames()) {
        if (!desired.hasAttribute(name)) current.removeAttribute(name);
      }
      for (const { name, value } of desired.attributes) {
        if (current instanceof HTMLInputElement && name === 'value' && current === document.activeElement) continue;
        if (current.getAttribute(name) !== value) current.setAttribute(name, value);
      }
      // Value changes for mounted editors are explicit actions, never a render side effect.
      if (!(current instanceof HTMLTextAreaElement) && !current.classList.contains('note-measure')) updateChildren(current, desired);
      if (current instanceof HTMLSelectElement && desired instanceof HTMLSelectElement && current.value !== desired.value) {
        current.value = desired.value;
      }
      if (current instanceof HTMLInputElement && desired instanceof HTMLInputElement && current !== document.activeElement && current.value !== desired.value) {
        current.value = desired.value;
      }
    } else if (current.nodeValue !== desired.nodeValue) {
      current.nodeValue = desired.nodeValue;
    }
    current = current.nextSibling;
  }
  while (current) {
    const stale = current;
    current = current.nextSibling;
    parent.removeChild(stale);
  }
}

function render(): void {
  view.now = clock();
  document.title = view.state.official ? 'Automater Mini' : 'Mini (community build)';
  // Mini's own accent (styles.css); a followed Core look still wins over it.
  document.documentElement.dataset.miniAccent = view.state.settings.accent ?? 'mint';
  const html = renderApp(view);
  const template = document.createElement('template');
  template.innerHTML = html;
  const focused = document.activeElement;
  const inside = focused instanceof HTMLElement && root.contains(focused);
  updateChildren(root, template.content);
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
    const monitor = await currentMonitor().catch(() => null);
    if (request === revision) setWorkHeight(monitor?.workArea ? monitor.workArea.size.height / monitor.scaleFactor : window.screen.availHeight);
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
  if (!view || !(shell instanceof HTMLElement)) return;
  const note = shell.querySelector<HTMLTextAreaElement>('#mini-note');
  if (note) measureNote(note);
  const live = root.querySelector('.follows-speech');
  if (live) live.scrollLeft = live.scrollWidth;
  fitPages(shell);
  const height = Math.ceil(shell.getBoundingClientRect().height);
  const drawer = !view.state.bar;
  const key = `${drawer ? 'drawer' : 'strip'}-${height}`;
  if (!hasHost || !height || reportedSize === key) return;
  reportedSize = key;
  nextSize = { height, drawer };
  void sendSize();
}

function holdOpen(): boolean {
  const editing = document.activeElement?.matches('input, textarea, select, [contenteditable="true"]');
  return Boolean(folderPickers || view.capturingHotkey || view.confirmSettingsAction || view.dictionaryBusy
    || (document.hasFocus() && (keyboardNavigation || editing)));
}

function cancelReturn(): void {
  window.clearTimeout(returnTimer);
  if (root.dataset.folding === 'auto') delete root.dataset.folding;
}

function enterShell(): void {
  if (pointerInside) return;
  pointerInside = true;
  leftShell = false;
  cancelReturn();
  barActivity('hover');
}

function leaveShell(event: PointerEvent): void {
  pointerInside = false;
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

async function returnToStrip(automatic: boolean): Promise<void> {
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
  view.stripMenu = false;
  view.quickOpen = false;
  view.usagePopover = undefined;
  if (view.palette) view.palette.open = false;
  setCapture(false);
  if (view.state.bar) {
    render();
    if (!automatic) focus('strip-menu');
  } else {
    barActivity(automatic ? 'leave' : 'compact', automatic ? undefined : 'strip-menu');
  }
}

/** Pointer or key activity, told only while the window is the bar (and
 * pointer activity only while the countdown runs). */
function barActivity(kind: BarActivity, focusId?: string): void {
  const bar = view?.state.bar;
  if (!view || (!bar && kind !== 'compact' && kind !== 'leave')) return;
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

/** Runs a command; a failure becomes the one line above the status box, in plain words
 * (a silent one, like a closed folder picker, clears it). */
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
    view.failure = errorSentence(typeof error === 'string' ? error : error instanceof Error ? error.message : String(error)) || null;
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
  return [view.state.lastResult, ...view.history].find((take): take is Take => take?.id === id)?.text;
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

async function copy(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
  } catch (error) {
    if (copyByCommand(text)) return;
    view.failure = errorSentence(error instanceof Error ? error.message : String(error));
    render();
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
  view.tab = 'chats';
  view.page = undefined;
  view.settingsSection = undefined;
  if (!hasHost) {
    render();
    return;
  }
  chats.detailLoading = true;
  if (!append) chats.detail = null;
  render();
  const res = await run('mini_chats_get', {
    sessionId,
    level: 'full',
    around: null,
    cursor: append ? cursor : null,
    maxTokens: null,
  });
  chats.detailLoading = false;
  if (res) {
    if (append && chats.detail && chats.detail.sessionId === res.sessionId) {
      const seen = new Set(chats.detail.messages.map((m) => m.ordinal));
      chats.detail = {
        ...res,
        messages: [...chats.detail.messages, ...res.messages.filter((m) => !seen.has(m.ordinal))],
      };
    } else {
      chats.detail = res;
    }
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
        case 'start-dictation':
          activateTab('voice');
          void run('mini_dictation_start');
          break;
        case 'tab-chats':
          activateTab('chats');
          break;
        case 'refresh-chats':
          activateTab('chats');
          void refreshChatsIndex();
          break;
        case 'note-open':
          view.tab = 'voice';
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

function activateTab(tab: Tab, moveFocus = false): void {
  cancelReturn();
  view.stripMenu = Boolean(view.state.bar);
  if (view.palette) view.palette.open = false;
  setCapture(false);
  view.tab = tab;
  view.confirmSettingsAction = undefined;
  view.page = undefined;
  view.settingsSection = undefined;
  view.usagePopover = undefined;
  render();
  if (tab === 'chats' && hasHost && !chatsState().detail) void loadChatsList(false, null);
  if (moveFocus) focus(`tab-${tab}`);
  if (view.state.bar) barActivity('open', `tab-${tab}`);
}

function changeNote(text: string): void {
  view.noteDraft = text;
  if (!hasHost || noteSaving) return;
  void saveNote();
}

async function saveNote(): Promise<void> {
  noteSaving = true;
  try {
    while (view.noteDraft !== undefined) {
      const note = view.noteDraft;
      const state = await run('mini_set_settings', { patch: { note } });
      if (view.noteDraft !== note) continue;
      if (state && state.settings.note === note) view.noteDraft = undefined;
      break;
    }
  } finally {
    noteSaving = false;
  }
}

function setDictionaryFields(): void {
  const preferred = root.querySelector<HTMLInputElement>('#dictionary-preferred');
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
  } else if (target instanceof HTMLInputElement && target.form?.id === 'dictionary-form') {
    const draft = view.dictionaryDraft ??= { spoken: '', preferred: '' };
    if (target.name === 'preferred') draft.preferred = target.value;
    if (target.name === 'spoken') draft.spoken = target.value;
  } else if (target instanceof HTMLInputElement && target.id === 'chats-query') {
    chatsState().query = target.value;
    window.clearTimeout(chatsDebounce);
    chatsDebounce = window.setTimeout(() => void loadChatsList(false, null), 140);
  } else if (target instanceof HTMLInputElement && target.id === 'palette-input') {
    const palette = paletteState();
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
  const entry = {
    id: view.dictionaryDraft?.id,
    preferred: String(form.get('preferred') ?? '').trim(),
    spoken: String(form.get('spoken') ?? '').trim(),
  };
  if (!entry.preferred) {
    view.failure = errorSentence('invalid_dictionary_entry');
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
  return value === 'claude' || value === 'codex' || value === 'kimi' || value === 'zai';
}

function openUsageSettings(): void {
  setCapture(false);
  view.tab = 'settings';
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
  const next = picks.includes(id) ? picks.filter((item) => item !== id) : picks.length < 2 ? [...picks, id] : picks;
  if (next.length === picks.length && next.every((item, index) => item === picks[index])) return;
  void setSettings({ usageProviders: next });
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
      const snippet = JSON.stringify(
        { mcpServers: { 'automater-recall': { command: 'npx', args: ['-y', '@automater-ai/recall'] } } },
        null,
        2,
      );
      void copy(snippet);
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
      chatsState().detail = null;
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
    case 'close':
      setCapture(false);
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
      if (value === 'website' || value === 'account' || value === 'downloads' || value === 'desktop' || value === 'lite' || value === 'mobile') void run('mini_open_destination', { destination: value satisfies Destination });
      break;
    case 'note-open':
      closeQuickMenu();
      setCapture(false);
      view.tab = 'voice';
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
      view.tab = 'settings';
      view.page = undefined;
      view.dictionaryDraft = undefined;
      render();
      root.querySelector<HTMLElement>('[data-action="dictionary-open"]')?.focus();
      break;
    case 'dictionary-edit': {
      if (view.dictionaryBusy) break;
      const entry = view.state.dictionary.find((item) => item.id === value);
      if (entry) {
        view.dictionaryDraft = { id: entry.id, spoken: entry.spoken, preferred: entry.preferred };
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
        view.dictionaryBusy = true;
        void run('mini_dictionary_remove', { id: value }).then((state) => {
          view.dictionaryBusy = false;
          if (state) {
            view.state = state;
            if (view.dictionaryDraft?.id === value) view.dictionaryDraft = undefined;
          }
          render();
          if (state) focus('dictionary-preferred');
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
      openUsageSettings();
      break;
    case 'usage-ring':
      if (view.state.bar) {
        openUsageSettings();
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
    case 'toggle-hud':
      void setSettings({ hudEnabled: !view.state.settings.hudEnabled });
      break;
    case 'toggle-autostart':
      void setSettings({ autostart: !view.state.settings.autostart });
      break;
    case 'copy':
      if (take) {
        const text = takeText(take);
        if (text !== undefined) void copy(text);
      }
      break;
    case 'activity-clear':
      view.confirmSettingsAction = undefined;
      if (hasHost) void run('mini_activity_clear');
      else {
        view.history = [];
        view.agents = [];
      }
      render();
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
      void run('mini_dictation_start');
      break;
    case 'dictation-stop':
      void run('mini_dictation_stop');
      break;
    case 'dictation-cancel':
      void run('mini_dictation_cancel');
      break;
    case 'owner-take-over':
      view.confirmSettingsAction = undefined;
      render();
      void run('mini_owner_take_over');
      break;
    case 'models-start':
      void run('mini_models_download_start');
      break;
    case 'models-pause':
      void run('mini_models_download_pause');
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
  keyboardNavigation = true;
  cancelReturn();
  if (!view.capturingHotkey) {
    if (pages.length && (event.key === 'PageUp' || event.key === 'PageDown')
      && !(event.target instanceof Element && event.target.closest('input, textarea, select, [contenteditable="true"]'))) {
      event.preventDefault();
      turnPage(event.key === 'PageDown' ? 1 : -1);
      if (pageBody?.contains(document.activeElement)) pageBody.parentElement?.focus({ preventScroll: true });
      return;
    }
    if (view.state.bar && event.key === 'Escape' && view.stripMenu) {
      event.preventDefault();
      void returnToStrip(false);
      return;
    }
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === 'k') {
      event.preventDefault();
      if (paletteState().open) closePalette();
      else openPalette();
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
    if (event.key === 'Escape' && view.tab === 'chats' && chatsState().detail) {
      event.preventDefault();
      chatsState().detail = null;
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
      const selected = event.target.dataset.tab;
      const index = TABS.findIndex(({ tab }) => tab === selected);
      const destinations: Record<string, number> = {
        ArrowLeft: (index + TABS.length - 1) % TABS.length,
        ArrowRight: (index + 1) % TABS.length,
        Home: 0,
        End: TABS.length - 1,
      };
      if (Object.hasOwn(destinations, event.key)) {
        event.preventDefault();
        activateTab(TABS[destinations[event.key]].tab, true);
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

function acceptState(state: MiniState): void {
  const before = view.state;
  view.state = state;
  // The only settings key the state event re-stamps; dataset writes only,
  // so a busy take never turns this into a disk loop.
  stampSharedLook(view.state.settings.followCoreLook === true);
  const bar = view.state.bar;
  // A new take or playback interrupts the inline menu once, never on each word.
  if (!bar || (bar.content !== 'home' && bar.stage === 'press'
    && (before.bar?.content !== bar.content || before.bar?.stage !== bar.stage))) {
    view.stripMenu = false;
  }
  if (before.bar?.content !== 'take' && bar?.content === 'take') {
    setCapture(false);
    view.tab = 'voice';
    view.page = undefined;
    view.quickOpen = false;
  }
  // Ask the host about a countdown that starts under the pointer.
  if (pointerInside && view.state.bar?.countdown && !before.bar?.countdown) barActivity('hover');
  render();
  if (before.activityRevision !== view.state.activityRevision) void refreshHistory();
  const chatsChanged =
    before.chats?.lastRefreshedAt !== view.state.chats?.lastRefreshedAt ||
    before.chats?.totalSessions !== view.state.chats?.totalSessions;
  if (chatsChanged) {
    if (view.tab === 'chats' && !chatsState().detail) void loadChatsList(false, null);
    if (paletteState().open) void runPaletteSearch();
  }
}

async function boot(): Promise<void> {
  watchWorkArea();
  sizeObserver.observe(root);
  root.addEventListener('focusin', event => {
    if (event.target instanceof Element && event.target.id !== 'mini-note') revealOnPage(event.target);
  });
  document.addEventListener('selectionchange', followNoteCaret);
  root.addEventListener('keyup', followNoteCaret);
  root.addEventListener('click', onClick);
  root.addEventListener('change', onChange);
  root.addEventListener('input', onInput);
  root.addEventListener('compositionend', onInput);
  root.addEventListener('submit', onDictionarySubmit);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden && view?.capturingHotkey) stopCapture();
  });
  document.addEventListener('keydown', onKeyDown, { capture: true });
  document.addEventListener('keyup', onKeyUp, { capture: true });
  root.addEventListener('pointerenter', enterShell);
  root.addEventListener('pointerleave', leaveShell);
  document.documentElement.addEventListener('pointerleave', leaveShell);
  root.addEventListener('pointerdown', () => {
    keyboardNavigation = false;
    cancelReturn();
    barActivity('pointer');
  });
  // Removing the hovered editor during navigation can suppress its native leave.
  // The next pointer move or viewport exit still sees the real boundary.
  window.addEventListener('pointermove', event => {
    if (event.pointerType === 'touch') return;
    if (event.composedPath().includes(root)) {
      if (event.movementX || event.movementY) keyboardNavigation = false;
      enterShell();
    } else if (pointerInside) leaveShell(event);
  }, { capture: true, passive: true });
  root.addEventListener('focusout', () => queueMicrotask(scheduleReturn));
  window.addEventListener('blur', () => {
    keyboardNavigation = false;
    if (leftShell) scheduleReturn();
  });
  root.addEventListener('wheel', () => barActivity('pointer'), { passive: true });

  if (!hasHost) {
    // The standalone community export omits the trademarked board artwork.
    root.addEventListener('error', (event) => {
      if (event.target instanceof HTMLImageElement && event.target.classList.contains('logo-mark') && view?.state.official) {
        view.state = { ...view.state, official: false };
        render();
      }
    }, { capture: true });
    const params = new URLSearchParams(location.search);
    const name = params.get('board');
    const board: Board = BOARDS[isBoardName(name) ? name : 'StripHome'];
    view = {
      state: previewSettingsLayout(board.state, params),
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
    };
    render();
    return;
  }

  // Events can arrive while the initial IPC snapshot is in flight.
  let latest: MiniState | undefined;
  await listen<MiniState>(STATE_EVENT, ({ payload }) => {
    replies.heard();
    if (view) acceptState(payload);
    else latest = payload;
  });
  const initial = await invoke<MiniState>('mini_get_state');
  const state = latest ?? initial;
  // The computer-owned look: the saved opt-in paints before the first
  // render, then ONE bounded read of Core's shared report — never a timer.
  installSharedLook({
    read: () => call('mini_shared_look_read'),
    followAtInstall: state.settings.followCoreLook === true,
    changed: () => { if (view.tab === 'settings') render(); },
  });
  refreshSharedLook();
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
  };
  render();
  if (state.settings.usageProviders.length) void run('mini_usage_refresh');
  await refreshHistory();
  // Keeps "12 min ago" honest while the window stays open.
  window.setInterval(render, 30_000);
}

void boot();
