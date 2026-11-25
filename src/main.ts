// SPDX-License-Identifier: MPL-2.0
// Boot: fetch the state, follow the host's state event, render, wire the
// controls. Without the Tauri bridge (a plain browser on the Vite dev server)
// it renders the fixture named by `?board=` instead. As the bar it measures
// itself for the host and reports pointer and key activity.

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { STATE_EVENT, type BarActivity, type CommandName, type Commands, type Destination, type MiniState, type SettingsPatch, type Take } from './contracts/ipc';
import { BOARDS, FIXTURE_NOW, isBoardName } from './fixtures';
import { shortcutRecorder, type ShortcutCapture } from './shortcut';
import { renderApp, TABS, type Tab, type View } from './ui/app';
import { isSettingsSection } from './ui/settings';
import { errorSentence } from './ui/parts';
import { installSharedLook, refreshSharedLook, stampSharedLook } from './shared-look';

const HISTORY_LIMIT = 200;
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
        if (current.getAttribute(name) !== value) current.setAttribute(name, value);
      }
      // Value changes for mounted editors are explicit actions, never a render side effect.
      if (!(current instanceof HTMLTextAreaElement)) updateChildren(current, desired);
      if (current instanceof HTMLSelectElement && desired instanceof HTMLSelectElement && current.value !== desired.value) {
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
  const state = await run('mini_set_settings', { patch });
  if (state) {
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

function activateTab(tab: Tab, moveFocus = false): void {
  setCapture(false);
  view.tab = tab;
  view.confirmSettingsAction = undefined;
  settingsOpenerId = '';
  view.page = undefined;
  view.settingsSection = undefined;
  render();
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

function onClick(event: MouseEvent): void {
  if (!view || !(event.target instanceof Element)) return;
  const target = event.target.closest<HTMLElement>('[data-action]');
  if (!event.target.closest('.quick-footer')) closeQuickMenu();
  if (!target || target.tagName === 'SELECT') return;
  const { action, tab, key, value, take, path, line } = target.dataset;
  if (target.tagName === 'A') event.preventDefault();
  switch (action) {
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
        render();
        focus('mini-settings-heading');
        // These pages show the saved appearance report. Read it once when opened.
        if (value === 'appearance' || value === 'core' || value === 'apps') refreshSharedLook();
      }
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
    if (event.key === 'Escape' && view.quickOpen) {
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
    const board = BOARDS[isBoardName(name) ? name : 'Main'];
    view = { state: board.state, history: board.history, agents: 'agents' in board ? board.agents : [], tab: board.tab, now: FIXTURE_NOW, failure: null, capturingHotkey: false };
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
  view = { state, history: [], agents: [], tab: 'voice', now: Date.now(), failure: null, capturingHotkey: false };
  render();
  await listen<MiniState>(STATE_EVENT, (event) => {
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
  });
  await refreshHistory();
  // Keeps "12 min ago" honest while the window stays open.
  window.setInterval(render, 30_000);
}

void boot();
