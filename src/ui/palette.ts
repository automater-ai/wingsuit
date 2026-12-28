// SPDX-License-Identifier: MPL-2.0
// Ctrl+K Search Everything palette: unified keyboard-first search across
// Core-5 conversations, dictation takes, agent speech lines and quick actions.
// Pure HTML renderer: state in, escaped HTML string out.

import type {
  AgentLine,
  ChatSearchHit,
  PaletteAction,
  SearchScope,
  Take,
  UnifiedSearchResult,
} from '../contracts/ipc';
import { providerBadgeLabel } from './chats';
import { escapeHtml, icons, pageControls, relativeTime } from './parts';

export interface PaletteState {
  open: boolean;
  query: string;
  scope: SearchScope;
  activeIndex: number;
  loading: boolean;
  result: UnifiedSearchResult;
}

export type PaletteItem =
  | { kind: 'chat'; hit: ChatSearchHit }
  | { kind: 'take'; take: Take }
  | { kind: 'agent'; agent: AgentLine }
  | { kind: 'action'; action: PaletteAction };

export const PALETTE_SCOPES: { id: SearchScope; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'chats', label: 'Chats' },
  { id: 'takes', label: 'Dictations' },
  { id: 'agents', label: 'Agents' },
  { id: 'actions', label: 'Actions' },
];

export const DEFAULT_PALETTE_ACTIONS: PaletteAction[] = [
  { id: 'tab-wingsuit', label: 'Open Wingsuit', hint: 'Desktop AI, Boss Watchtower & Guide mode', keywords: 'wingsuit screen desktop control boss guide' },
  { id: 'wingsuit-guide', label: 'Wingsuit Guide mode', hint: 'Explain & draw visually without clicking', keywords: 'guide draw circle arrow teach help' },
  { id: 'start-dictation', label: 'Start dictation', hint: 'Record voice in Mini', keywords: 'mic record speak voice dictate' },
  { id: 'tab-chats', label: 'Open Chats', hint: 'Browse Claude, Codex, Gemini, Grok & Grok Bot sessions', keywords: 'conversations transcripts history recall' },
  { id: 'refresh-chats', label: 'Refresh chat index', hint: 'Scan local folders for new sessions', keywords: 'sync reindex scan recall chats' },
  { id: 'note-open', label: 'Open Notepad', hint: 'Quick local scratchpad', keywords: 'note scratchpad write draft' },
  { id: 'dictionary-open', label: 'Open Dictionary', hint: 'Manage custom dictation spellings', keywords: 'words spelling replacements' },
  { id: 'tab-history', label: 'Open Activity', hint: 'Recent dictations and agent speech', keywords: 'history takes activity spoken' },
  { id: 'tab-agents', label: 'Open Agents', hint: 'Talk-back voice and Claude Code hooks', keywords: 'tts voice kokoro hooks talk back' },
  { id: 'settings-usage', label: 'Plan usage rings', hint: 'Configure footer usage providers (up to 6)', keywords: 'usage limits rings quota claude codex' },
  { id: 'tab-settings', label: 'Open Settings', hint: 'Hotkey, microphone, models, appearance', keywords: 'preferences config hotkey mic models' },
];

export function emptyPaletteState(): PaletteState {
  return {
    open: false,
    query: '',
    scope: 'all',
    activeIndex: 0,
    loading: false,
    result: {
      query: '',
      chats: [],
      takes: [],
      agents: [],
      actions: DEFAULT_PALETTE_ACTIONS.slice(0, 5),
      indexing: false,
    },
  };
}

/** Flattens grouped results in exact display order for ↑/↓/Enter navigation. */
export function flattenPaletteItems(result: UnifiedSearchResult): PaletteItem[] {
  const items: PaletteItem[] = [];
  for (const hit of result.chats) items.push({ kind: 'chat', hit });
  for (const take of result.takes) items.push({ kind: 'take', take });
  for (const agent of result.agents) items.push({ kind: 'agent', agent });
  for (const action of result.actions) items.push({ kind: 'action', action });
  return items;
}

/** Browser-preview local fallback when running outside Tauri (`?board=`). */
export function localSearchFallback(
  query: string,
  scope: SearchScope,
  chats: ChatSearchHit[],
  takes: Take[],
  agents: AgentLine[],
): UnifiedSearchResult {
  const trimmed = query.trim();
  const terms = trimmed.toLowerCase().split(/\s+/).filter(Boolean);
  const match = (text: string) => terms.every((term) => text.toLowerCase().includes(term));

  const matchedChats = (scope === 'all' || scope === 'chats')
    ? chats.filter((c) => !terms.length || match(`${c.title} ${c.ask} ${c.project ?? ''} ${c.providerLabel} ${c.evidence?.matchText ?? ''}`)).slice(0, scope === 'chats' ? 10 : 5)
    : [];
  const matchedTakes = (scope === 'all' || scope === 'takes')
    ? takes.filter((t) => !terms.length || match(t.text)).slice(0, scope === 'takes' ? 10 : 4)
    : [];
  const matchedAgents = (scope === 'all' || scope === 'agents')
    ? agents.filter((a) => !terms.length || match(a.text)).slice(0, scope === 'agents' ? 10 : 4)
    : [];
  const matchedActions = (scope === 'all' || scope === 'actions')
    ? DEFAULT_PALETTE_ACTIONS.filter((a) => !terms.length || match(`${a.label} ${a.hint} ${a.keywords}`)).slice(0, scope === 'actions' ? 10 : 5)
    : [];

  return {
    query: trimmed,
    chats: matchedChats,
    takes: matchedTakes,
    agents: matchedAgents,
    actions: matchedActions,
    indexing: false,
  };
}

export function renderPalette(palette: PaletteState, now: number): string {
  if (!palette.open) return '';

  const scopes = PALETTE_SCOPES.map(({ id, label }) => {
    const active = palette.scope === id;
    return `<button type="button" class="palette-scope${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="palette-scope" data-value="${id}">${escapeHtml(label)}</button>`;
  }).join('');

  let idx = 0;
  const groups: string[] = [];

  if (palette.result.chats.length > 0) {
    const rows = palette.result.chats.map((hit) => {
      const current = idx++;
      const active = current === palette.activeIndex;
      const preview = hit.evidence?.matchText || hit.ask;
      const meta = [
        `<span class="chat-provider is-${escapeHtml(hit.provider)}">${escapeHtml(providerBadgeLabel(hit.provider))}</span>`,
        hit.project ? `<span class="chat-project">${escapeHtml(hit.project)}</span>` : '',
        hit.lastAt ? `<span>${escapeHtml(relativeTime(hit.lastAt, now))}</span>` : '',
      ].filter(Boolean).join('');
      return `<button type="button" role="option" class="palette-item${active ? ' is-active' : ''}" aria-selected="${active}" data-action="palette-select" data-index="${current}">
        <div class="palette-item-top"><span class="palette-item-title">${escapeHtml(hit.title)}</span><span class="palette-item-meta">${meta}</span></div>
        ${preview ? `<div class="palette-item-sub">${escapeHtml(preview)}</div>` : ''}
      </button>`;
    }).join('');
    groups.push(`<div class="palette-group"><div class="palette-group-label">Chats</div>${rows}</div>`);
  }

  if (palette.result.takes.length > 0) {
    const rows = palette.result.takes.map((take) => {
      const current = idx++;
      const active = current === palette.activeIndex;
      return `<button type="button" role="option" class="palette-item${active ? ' is-active' : ''}" aria-selected="${active}" data-action="palette-select" data-index="${current}">
        <div class="palette-item-top"><span class="palette-item-title">${escapeHtml(take.text)}</span><span class="palette-item-meta"><span>${escapeHtml(relativeTime(take.at, now))}</span></span></div>
        <div class="palette-item-sub">Copy dictation take</div>
      </button>`;
    }).join('');
    groups.push(`<div class="palette-group"><div class="palette-group-label">Dictations</div>${rows}</div>`);
  }

  if (palette.result.agents.length > 0) {
    const rows = palette.result.agents.map((agent) => {
      const current = idx++;
      const active = current === palette.activeIndex;
      return `<button type="button" role="option" class="palette-item${active ? ' is-active' : ''}" aria-selected="${active}" data-action="palette-select" data-index="${current}">
        <div class="palette-item-top"><span class="palette-item-title">${escapeHtml(agent.text)}</span><span class="palette-item-meta"><span>${escapeHtml(relativeTime(agent.at, now))}</span></span></div>
        <div class="palette-item-sub">Agent speech · ${escapeHtml(agent.voice)}</div>
      </button>`;
    }).join('');
    groups.push(`<div class="palette-group"><div class="palette-group-label">Agent speech</div>${rows}</div>`);
  }

  if (palette.result.actions.length > 0) {
    const rows = palette.result.actions.map((action) => {
      const current = idx++;
      const active = current === palette.activeIndex;
      return `<button type="button" role="option" class="palette-item${active ? ' is-active' : ''}" aria-selected="${active}" data-action="palette-select" data-index="${current}">
        <div class="palette-item-top"><span class="palette-item-title">${escapeHtml(action.label)}</span><span class="palette-item-meta"><span class="palette-tag">Action</span></span></div>
        <div class="palette-item-sub">${escapeHtml(action.hint)}</div>
      </button>`;
    }).join('');
    groups.push(`<div class="palette-group"><div class="palette-group-label">Actions</div>${rows}</div>`);
  }

  const body = groups.length > 0
    ? groups.join('')
    : `<p class="hint palette-empty">${palette.loading ? 'Searching…' : 'No matching chats, dictations, agent lines or actions.'}</p>`;

  return `<div class="palette-backdrop" data-action="palette-close">
    <div class="palette-dialog" role="dialog" aria-modal="true" aria-label="Search everything" data-action="palette-stop">
      <div class="palette-head">
        <span class="palette-search-icon" aria-hidden="true">${icons.search}</span>
        <input id="palette-input" class="palette-input" type="search" placeholder="Search chats, dictations, agents, actions…" aria-label="Search everything" value="${escapeHtml(palette.query)}" autocomplete="off" />
        <button type="button" class="palette-esc" aria-label="Close search" data-action="palette-close">Esc</button>
      </div>
      <div class="palette-scopes" role="group" aria-label="Search scope">${scopes}</div>
      ${pageControls('palette-results')}
      <div id="palette-results" class="palette-results" role="listbox" aria-label="Search results"><div class="page-content" role="presentation">${body}</div></div>
      <div class="palette-foot">
        <span>↑↓ Navigate · Enter Select</span>
        <span>Ctrl+K</span>
      </div>
    </div>
  </div>`;
}
