// SPDX-License-Identifier: MPL-2.0
// Expanded pages and the floating strip share a window and a native drag grip.

import { DEFAULT_SETTINGS_VERSION, type AgentLine, type BarState, type MiniState, type Take, type UsageProviderId } from '../contracts/ipc';
import { shortcutParts } from '../shortcut';
import { renderAgents } from './agents';
import { emptyChatsView, renderChats, type ChatsViewState } from './chats';
import { renderHistory } from './history';
import { renderPalette, type PaletteState } from './palette';
import { countdownRing, errorSentence, escapeHtml, formatElapsed, icons, pageControls, percent, productLine } from './parts';
import { renderDictionary, renderSettings, type SettingsSection } from './settings';
import { stripUsage, usageFooter } from './usage';
import { liveWords, renderVoice } from './voice';

export type Tab = 'voice' | 'chats' | 'history' | 'agents' | 'settings';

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
  dictionaryDraft?: { id?: string; spoken: string; preferred: string };
  dictionaryBusy?: boolean;
  /** The footer ring whose popover is open. */
  usagePopover?: UsageProviderId;
  /** Local Core-5 Chats tab state (loaded on demand via IPC). */
  chats?: ChatsViewState;
  /** Ctrl+K Search Everything modal state. */
  palette?: PaletteState;
}

export const TABS: { tab: Tab; label: string; icon: string }[] = [
  { tab: 'voice', label: 'Voice', icon: icons.micTab },
  { tab: 'chats', label: 'Chats', icon: icons.chat },
  { tab: 'history', label: 'Activity', icon: icons.history },
  { tab: 'agents', label: 'Agents', icon: icons.speaker },
  { tab: 'settings', label: 'Settings', icon: icons.sliders },
];

function mark(official: boolean): string {
  return official
    ? '<img class="logo-mark" src="/automater-mark.png" alt="" draggable="false" data-tauri-drag-region />'
    : '<div class="logo" aria-hidden="true" data-tauri-drag-region></div>';
}

function grip(official: boolean): string {
  return `<div class="window-grip" data-tauri-drag-region title="Drag to move Mini">
    ${mark(official)}<span class="grip-dots" aria-hidden="true"></span>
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
    ${usageFooter(view.state.usage, view.state.settings.usageProviders, wordsHtml, view.usagePopover, view.now)}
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

function stripLine(label: string, html: string, elapsed?: string, fullText?: string): string {
  const title = fullText ? ` title="${escapeHtml(fullText)}"` : '';
  return `<div class="strip-copy" data-tauri-drag-region${title}>
    <span class="strip-label"><span role="status">${escapeHtml(label)}</span>${elapsed ? ` · ${elapsed}` : ''}</span>
    <span class="strip-text${elapsed ? ' follows-speech' : ''}">${html}</span>
  </div>`;
}

function openVoice(label: string): string {
  return `<button type="button" class="strip-action" data-action="tab" data-tab="voice">${label}</button>`;
}

function stripHome(view: View): string {
  const { state } = view;
  if (view.failure) return stripLine('Needs you', escapeHtml(view.failure)) + openVoice('Open');
  if (state.owner.owner === 'foreign' || state.owner.owner === 'ambiguous') {
    return stripLine('Standby', escapeHtml(state.owner.ownerLabel ?? 'Dictation owner unavailable')) + openVoice('Voice');
  }
  if (!state.models.ready) {
    const downloading = state.models.files.some(file => file.state === 'downloading');
    const text = downloading ? `Downloading models · ${percent(state.models.doneBytes, state.models.totalBytes)}%`
      : state.models.paused ? 'Model download paused' : 'Set up speech models';
    return stripLine('Dictation', text) + openVoice('Setup');
  }
  if (state.hotkeyState === 'refused') {
    return stripLine('Needs you', 'Choose another hotkey') + '<button type="button" class="strip-action" data-action="tab" data-tab="settings">Settings</button>';
  }
  const picks = state.settings.usageProviders;
  const shortcut = shortcutParts(state.settings.hotkey).join(' + ');
  const label = state.hotkeyState === 'shared' ? 'Shared hotkey' : 'Dictation';
  const hint = state.hotkeyState === 'standby' ? 'Ready from Mini' : picks.length ? 'Ready' : shortcut;
  return stripLine(label, escapeHtml(hint)) + (picks.length
    ? `<div class="strip-usage">${stripUsage(state)}</div>`
    : icons.micButton);
}

function stripContent(view: View, bar: BarState): string {
  const { state } = view;
  if (bar.content === 'take') {
    if (state.phase === 'listening' || state.phase === 'transcribing') {
      const recording = state.phase === 'listening';
      const label = recording ? 'Listening' : 'Transcribing';
      const wave = recording ? '<span class="strip-wave" aria-hidden="true"><i></i><i></i><i></i><i></i></span>' : '';
      const actions = recording ? '<button type="button" class="strip-action" data-action="dictation-stop">Stop</button><button type="button" class="strip-icon" title="Cancel dictation" aria-label="Cancel dictation" data-action="dictation-cancel">×</button>' : '';
      const words = liveWords(state) || (state.errorMessage ? escapeHtml(errorSentence(state.errorMessage)) : recording ? 'Listening…' : 'Finishing take…');
      return wave + stripLine(label, words, formatElapsed(state.elapsedMs)) + actions;
    }
    if (state.phase === 'error') {
      return stripLine('Needs you', escapeHtml(errorSentence(state.errorMessage ?? 'take_failed'))) + openVoice('Voice');
    }
    const take = state.lastResult;
    if (bar.stage === 'done' && take) {
      const label = state.errorMessage === 'transcript_not_saved' ? 'Unsaved · copy now'
        : take.inserted ? 'Pasted' : take.kept ? 'Live words kept' : 'Ready to copy';
      return stripLine(label, escapeHtml(take.text), undefined, take.text) + `<button type="button" class="strip-action" data-action="copy" data-take="${escapeHtml(take.id)}">Copy</button>${countdownRing(bar.countdown)}`;
    }
  }
  if (bar.content === 'agent' && bar.agent) {
    const labels = { agent: bar.stage === 'press' ? 'Agent speaking' : 'Agent', 'needs-you': 'Needs you', message: 'Message', news: 'News', status: 'Status update' };
    const caption = escapeHtml(bar.agent.text);
    // A preview of a long spoken message should finish crossing the strip.
    const duration = Math.min(12000, Math.max(1000, bar.agent.durationMs));
    const line = `<span class="strip-caption" data-render-key="caption-${caption}" style="animation-duration:${duration}ms">${caption}</span>`;
    return `<span class="strip-speaker" aria-hidden="true">${icons.speaker}</span>` +
      stripLine(labels[bar.agent.kind ?? 'agent'], line, undefined, bar.agent.text);
  }
  return stripHome(view);
}

function stripHeader(view: View): string {
  const bar = view.state.bar;
  const menu = !bar || view.stripMenu;
  const mode = menu ? 'menu' : bar.content === 'take' ? view.state.phase : bar.content;
  return `<header class="strip" data-tauri-drag-region>
    ${grip(view.state.official)}
    <div id="strip-content" class="strip-slot" data-render-key="strip-${mode}" data-tauri-drag-region>
      ${menu ? navigation(view, !bar) : stripContent(view, bar)}
    </div>
    <button type="button" id="strip-menu" class="strip-toggle" aria-expanded="${Boolean(menu)}" aria-controls="${bar ? 'strip-content' : 'mini-drawer'}"${bar ? '' : ' aria-label="Back to strip"'} data-action="${bar ? 'strip-menu' : 'strip-home'}">${menu ? 'Back' : 'Menu'}</button>
  </header>`;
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
  const failure = view.failure
    ? `<div class="status failure" role="alert">${escapeHtml(view.failure)}</div>`
    : '';
  const header = stripHeader(view);
  if (view.state.bar) return `<div class="mini is-bar${view.state.bar.fading ? ' is-fading' : ''}">${header}</div>`;
  const palette = view.palette?.open ? renderPalette(view.palette, view.now) : '';
  return `<div class="mini is-drawer">
    ${header}
    <div id="mini-drawer" class="drawer">
    ${pageControls('mini-panel')}
    <main class="main-panel${view.tab === 'chats' && !view.page ? ' is-chat' : ''}" id="mini-panel" role="tabpanel" aria-labelledby="tab-${view.tab}" tabindex="0" data-render-key="${view.page ?? view.settingsSection ?? (view.tab === 'settings' ? `settings-${view.state.settings.settingsVersion ?? DEFAULT_SETTINGS_VERSION}` : view.tab)}">
      <div class="page-content">${body(view)}</div>
    </main>
    ${failure}
    ${footer(view)}
    ${palette}
    </div>
  </div>`;
}
