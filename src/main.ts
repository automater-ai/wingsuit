// SPDX-License-Identifier: MPL-2.0
// Boot: fetch the state, follow the host's state event, render, wire the
// controls. Without the Tauri bridge (a plain browser on the Vite dev server)
// it renders the fixture named by `?board=` instead. As the bar it measures
// itself for the host and reports pointer and key activity.

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { STATE_EVENT, type BarActivity, type ChatProviderId, type CommandName, type Commands, type Destination, type MiniState, type SearchScope, type SettingsPatch, type Take, type UsageProviderId } from './contracts/ipc';
import { BOARDS, FIXTURE_NOW, isBoardName, type Board } from './fixtures';
import { shortcutRecorder, type ShortcutCapture } from './shortcut';
import { renderApp, TABS, type Tab, type View } from './ui/app';
import { emptyChatsView, type ChatProviderFilter } from './ui/chats';
import { emptyPaletteState, flattenPaletteItems, localSearchFallback, type PaletteItem } from './ui/palette';
import { isSettingsSection } from './ui/settings';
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
/** The bar's height as last told to the host (0: not told this time). */
let barHeight = 0;
let pointerInside = false;
let activityRequest = 0;
let chatsRequest = 0;
let chatsDebounce: number | undefined;
let paletteRequest = 0;
let paletteDebounce: number | undefined;
let settingsOpenerId = '';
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
      if (!(current instanceof HTMLTextAreaElement)) updateChildren(current, desired);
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
  const html = renderApp(view);
  if (view.state.bar || root.firstElementChild?.classList.contains('is-bar')) {
    root.innerHTML = html;
  } else {
    const template = document.createElement('template');
    template.innerHTML = html;
    const focused = document.activeElement;
    const inside = focused instanceof HTMLElement && root.contains(focused);
    updateChildren(root, template.content);
    if (inside && focused !== document.activeElement) {
      const key = renderKey(focused);
      const replacement = key && Array.from(root.querySelectorAll<HTMLElement>('[id], [data-action]'))
        .find((candidate) => matches(candidate, focused));
      if (replacement) replacement.focus({ preventScroll: true });
    }
  }
  if (view.state.bar) sizeBar();
  else barHeight = 0;
}

/** The host sizes the bar's window to what was just drawn. */
function sizeBar(): void {
  // The newest live words stay in sight once they pass the clamp.
  const live = root.querySelector('.live-text');
  if (live) live.scrollTop = live.scrollHeight;
  const height = Math.ceil(root.firstElementChild?.getBoundingClientRect().height ?? 0);
  if (!hasHost || height === 0 || height === barHeight) return;
  barHeight = height;
  void call('mini_bar_size', { height }).catch(() => undefined);
}

/** Pointer or key activity, told only while the window is the bar (and
 * pointer activity only while the countdown runs). */
function barActivity(kind: BarActivity): void {
  const bar = view?.state.bar;
  if (!hasHost || !bar || (kind !== 'open' && (bar.content === 'agent' || !bar.countdown))) return;
  void call('mini_bar_activity', { kind }).catch(() => undefined);
}

async function call<C extends CommandName>(command: C, args?: Commands[C][0]): Promise<Commands[C][1]> {
  if (!hasHost) throw 'no_host';
  return invoke<Commands[C][1]>(command, args ?? {});
}

/** Runs a command; a failure becomes the one line above the status box, in plain words
 * (a silent one, like a closed folder picker, clears it). */
async function run<C extends CommandName>(command: C, args?: Commands[C][0]): Promise<Commands[C][1] | undefined> {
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
  if (view.state.bar) return;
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
          view.tab = 'settings';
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
  setCapture(false);
  view.tab = tab;
  view.confirmSettingsAction = undefined;
  settingsOpenerId = '';
  view.page = undefined;
  view.settingsSection = undefined;
  view.usagePopover = undefined;
  render();
  if (tab === 'chats' && hasHost && !chatsState().detail) void loadChatsList(false, null);
  if (moveFocus) focus(`tab-${tab}`);
  barActivity('open');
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
  render();
  focus('mini-settings-heading');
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
      if ((value === 'v1' || value === 'v2') && value !== (view.state.settings.settingsVersion ?? 'v2')) {
        setCapture(false);
        view.settingsSection = undefined;
        view.confirmSettingsAction = undefined;
        view.page = undefined;
        settingsOpenerId = '';
        void setSettings({ settingsVersion: value });
      }
      break;
    case 'settings-section':
      if (isSettingsSection(value)) {
        setCapture(false);
        settingsOpenerId = target.id;
        view.settingsSection = value;
        view.confirmSettingsAction = undefined;
        view.usagePopover = undefined;
        render();
        focus('mini-settings-heading');
        // These pages show the saved appearance report. Read it once when opened.
        if (value === 'appearance' || value === 'core' || value === 'apps') refreshSharedLook();
        if (value === 'usage') {
          const mark = replies.mark();
          void run('mini_usage_refresh').then((state) => {
            if (state && replies.fresh(mark)) {
              view.state = state;
              render();
            }
          });
        }
      }
      break;
    case 'show-usage':
      openUsageSettings();
      break;
    case 'usage-ring':
      view.usagePopover = view.usagePopover === value ? undefined : isUsageProvider(value) ? value : undefined;
      render();
      break;
    case 'settings-back': {
      setCapture(false);
      const last = view.settingsSection;
      view.settingsSection = undefined;
      view.confirmSettingsAction = undefined;
      render();
      focus(settingsOpenerId || `mini-open-${last}`);
      settingsOpenerId = '';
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
      render();
      void run('mini_activity_clear');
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
  if (!view.capturingHotkey) {
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === 'k') {
      event.preventDefault();
      if (paletteState().open) closePalette();
      else openPalette();
      return;
    }
    if (paletteState().open) {
      const palette = paletteState();
      const items = flattenPaletteItems(palette.result);
      if (event.key === 'Escape') {
        event.preventDefault();
        closePalette();
      } else if (event.key === 'ArrowDown' && items.length > 0) {
        event.preventDefault();
        palette.activeIndex = (palette.activeIndex + 1) % items.length;
        render();
      } else if (event.key === 'ArrowUp' && items.length > 0) {
        event.preventDefault();
        palette.activeIndex = (palette.activeIndex - 1 + items.length) % items.length;
        render();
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
    } else if (event.key === 'Escape' && !event.isComposing && !(event.target instanceof HTMLSelectElement)
      && view.tab === 'settings' && view.state.settings.settingsVersion !== 'v1') {
      const selector = view.confirmSettingsAction === 'clear-activity' ? '[data-action="settings-keep-activity"]'
        : view.confirmSettingsAction === 'take-over' ? '[data-action="settings-keep-owner"]'
        : view.page === 'dictionary' ? '[data-action="dictionary-back"]' : '[data-action="settings-back"]';
      const back = root.querySelector<HTMLButtonElement>(selector);
      if (back) {
        event.preventDefault();
        back.click();
      }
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

async function boot(): Promise<void> {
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
  document.addEventListener('keydown', () => barActivity('open'));
  root.addEventListener('pointerenter', () => {
    pointerInside = true;
    barActivity('hover');
  });
  root.addEventListener('pointerleave', () => {
    pointerInside = false;
  });
  root.addEventListener('pointerdown', () => barActivity('pointer'));
  root.addEventListener('wheel', () => barActivity('pointer'), { passive: true });

  if (!hasHost) {
    const name = new URLSearchParams(location.search).get('board');
    const board: Board = BOARDS[isBoardName(name) ? name : 'Main'];
    view = {
      state: board.state,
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

  const state = await invoke<MiniState>('mini_get_state');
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
  await listen<MiniState>(STATE_EVENT, (event) => {
    replies.heard();
    const before = view.state;
    view.state = event.payload;
    // The only settings key the state event re-stamps; dataset writes only,
    // so a busy take never turns this into a disk loop.
    stampSharedLook(view.state.settings.followCoreLook === true);
    // The bar is the Voice tab cropped, and grows back into it.
    if (before.bar?.content !== 'take' && view.state.bar?.content === 'take') {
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
  });
  await refreshHistory();
  // Keeps "12 min ago" honest while the window stays open.
  window.setInterval(render, 30_000);
}

void boot();
