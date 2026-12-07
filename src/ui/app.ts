// SPDX-License-Identifier: MPL-2.0
// The window: head row (drag region, tabs, Close), the open tab, an optional
// failure line, and the status box. As the bar: the head row and the
// Dictation card, then the newest take with the countdown once the take ends.

import type { AgentLine, BarState, MiniState, Take, UsageProviderId } from '../contracts/ipc';
import { renderAgents } from './agents';
import { emptyChatsView, renderChats, type ChatsViewState } from './chats';
import { renderHistory } from './history';
import { renderPalette, type PaletteState } from './palette';
import { countdownRing, durationSeconds, escapeHtml, icons, productLine } from './parts';
import { renderDictionary, renderSettings, type SettingsSection } from './settings';
import { usageFooter } from './usage';
import { dictationCard, lastTakes, renderVoice } from './voice';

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
  /** The section the Overview leads to; unset is the Overview itself. */
  settingsSection?: SettingsSection;
  confirmSettingsAction?: 'clear-activity' | 'take-over';
  quickOpen?: boolean;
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

function head(view: View): string {
  const showLabels = !view.state.bar && view.state.settings.navigationStyle !== 'icons';
  const tabs = TABS.map(
    ({ tab, label, icon }) =>
      `<button type="button" id="tab-${tab}" role="tab" class="tab" aria-selected="${view.tab === tab}"${view.state.bar ? '' : ' aria-controls="mini-panel"'} tabindex="${view.tab === tab ? 0 : -1}" aria-label="${label}"${!showLabels && !view.state.bar ? ` title="${label}"` : ''} data-action="tab" data-tab="${tab}">${showLabels ? label : icon}</button>`,
  ).join('');
  const searchBtn = view.state.bar
    ? ''
    : `<button type="button" id="search-toggle" class="icon-button" aria-label="Search everything (Ctrl+K)" title="Search everything (Ctrl+K)" data-action="palette-open">${icons.search}</button>`;
  // The Automater mark belongs to the official build only.
  return `<div class="head" data-tauri-drag-region>
    ${mark(view.state.official)}
    <div class="tabs${showLabels ? ' has-labels' : ''}" role="tablist" aria-label="Sections" data-tauri-drag-region>${tabs}</div>
    ${searchBtn}
    <button type="button" class="icon-button" aria-label="Close" data-action="close">${icons.close}</button>
  </div>`;
}

function footer(view: View): string {
  const words = view.history.reduce((total, take) => total + (take.text.match(/\S+/gu)?.length ?? 0), 0);
  const wordsHtml = `<span title="Words in retained dictation activity">${words.toLocaleString()} ${words === 1 ? 'word' : 'words'} dictated<span class="visually-hidden"> in retained dictation activity</span></span>`;
  return `<footer class="status quick-footer" aria-label="${escapeHtml(productLine(view.state))}">
    <button type="button" id="quick-toggle" class="chip-button quick-toggle" aria-label="Quick actions" aria-expanded="${Boolean(view.quickOpen)}" aria-controls="quick-actions" data-action="quick-toggle">+</button>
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
    <textarea id="mini-note" aria-label="Note" spellcheck="true" maxlength="65536">
${escapeHtml(view.noteDraft ?? view.state.settings.note)}</textarea>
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

/** The bar is the Voice tab cropped: nothing below the card while the take runs. */
function renderBar(view: View, bar: BarState, failure: string): string {
  if (bar.content === 'agent' && bar.agent) {
    return `<div class="mini is-bar is-agent-bar${bar.fading ? ' is-fading' : ''}">
      <div class="agent-notice">
        ${mark(view.state.official)}
        <span class="agent-message">${escapeHtml(bar.agent.text)}</span>
        <span class="agent-tag">Agent · ${durationSeconds(bar.agent.durationMs)}</span>
      </div>
    </div>`;
  }
  const takes = bar.stage === 'done' ? lastTakes(view, 1, false, countdownRing(bar.countdown)) : '';
  return `<div class="mini is-bar${bar.fading ? ' is-fading' : ''}">
    ${head({ ...view, tab: 'voice' })}
    ${dictationCard(view)}
    ${takes}
    ${failure}
  </div>`;
}

export function renderApp(view: View): string {
  const failure = view.failure
    ? `<div class="status failure" role="alert">${escapeHtml(view.failure)}</div>`
    : '';
  if (view.state.bar) return renderBar(view, view.state.bar, failure);
  const palette = view.palette?.open ? renderPalette(view.palette, view.now) : '';
  return `<div class="mini">
    ${head(view)}
    <main class="main-panel" id="mini-panel" role="tabpanel" aria-labelledby="tab-${view.tab}" tabindex="0" data-render-key="${view.page ?? view.settingsSection ?? (view.tab === 'settings' ? `settings-${view.state.settings.settingsVersion ?? 'v2'}` : view.tab)}">
      ${body(view)}
    </main>
    ${failure}
    ${footer(view)}
    ${palette}
  </div>`;
}
