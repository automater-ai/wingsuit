// SPDX-License-Identifier: MPL-2.0
// Chats tab: browse and read local Core-5 AI coding sessions (Claude Code,
// Codex, Gemini CLI, Grok CLI, Grok Bot) indexed on this computer. Pure HTML
// renderer: state in, escaped HTML string out.

import type { ChatProviderId, ChatSearchHit, ChatSessionDetail, ChatsSummary } from '../contracts/ipc';
import { escapeHtml, icons, relativeTime } from './parts';

export type ChatProviderFilter = 'all' | ChatProviderId;

export interface ChatsViewState {
  query: string;
  provider: ChatProviderFilter;
  hits: ChatSearchHit[];
  nextCursor: number | null;
  loading: boolean;
  detail: ChatSessionDetail | null;
  detailRequest: symbol | null;
}

export const CHAT_PROVIDERS: { id: ChatProviderFilter; shortLabel: string; label: string }[] = [
  { id: 'all', shortLabel: 'All', label: 'All providers' },
  { id: 'claude-code', shortLabel: 'Claude', label: 'Claude Code' },
  { id: 'codex', shortLabel: 'Codex', label: 'Codex' },
  { id: 'gemini', shortLabel: 'Gemini', label: 'Gemini CLI' },
  { id: 'grok', shortLabel: 'Grok', label: 'Grok CLI' },
  { id: 'grok-bot', shortLabel: 'Grok Bot', label: 'Grok Bot' },
];

export function emptyChatsView(): ChatsViewState {
  return {
    query: '',
    provider: 'all',
    hits: [],
    nextCursor: null,
    loading: false,
    detail: null,
    detailRequest: null,
  };
}

// Back and tab changes retire the request, even when the user opens the same session again.
export function beginChatDetail(chats: ChatsViewState, append: boolean) {
  const request = Symbol();
  chats.detailRequest = request;
  if (!append) chats.detail = null;
  return (result?: ChatSessionDetail): boolean => {
    if (chats.detailRequest !== request) return false;
    chats.detailRequest = null;
    if (result && !append) {
      chats.detail = result;
    } else if (result && chats.detail?.sessionId === result.sessionId) {
      const seen = new Set(chats.detail.messages.map((m) => m.ordinal));
      chats.detail = {
        ...result,
        messages: [...chats.detail.messages, ...result.messages.filter((m) => !seen.has(m.ordinal))],
      };
    }
    return true;
  };
}

export function backToChats(chats: ChatsViewState): void {
  chats.detailRequest = null;
  chats.detail = null;
}

export function providerBadgeLabel(provider: ChatProviderId): string {
  switch (provider) {
    case 'claude-code':
      return 'Claude';
    case 'codex':
      return 'Codex';
    case 'gemini':
      return 'Gemini';
    case 'grok':
      return 'Grok';
    case 'grok-bot':
      return 'Grok Bot';
  }
}

function renderDetail(detail: ChatSessionDetail, loading: boolean, now: number): string {
  const metaParts = [
    `<span class="chat-provider is-${escapeHtml(detail.provider)}">${escapeHtml(providerBadgeLabel(detail.provider))}</span>`,
    detail.project ? `<span class="chat-project">${escapeHtml(detail.project)}</span>` : '',
    `<span>${detail.turns} ${detail.turns === 1 ? 'turn' : 'turns'}</span>`,
    detail.lastAt ? `<span>${escapeHtml(relativeTime(detail.lastAt, now))}</span>` : '',
  ].filter(Boolean).join('');

  const messages = detail.messages.map((msg) => {
    const roleLabel = msg.role === 'user' ? 'You' : detail.providerLabel;
    const when = msg.at ? `<span>${escapeHtml(relativeTime(msg.at, now))}</span>` : '';
    return `<article class="chat-msg is-${msg.role}">
      <div class="chat-msg-head">
        <span class="chat-msg-role">${escapeHtml(roleLabel)}</span>
        <span class="chat-msg-meta">${when}<button type="button" class="link-button" data-action="chat-copy-msg" data-ordinal="${msg.ordinal}">Copy</button></span>
      </div>
      <p class="chat-msg-text">${escapeHtml(msg.text)}</p>
    </article>`;
  }).join('');

  const more = detail.truncatedAfter && detail.nextCursor !== null
    ? `<button type="button" class="chip-button chat-more" data-action="chat-load-more" data-cursor="${detail.nextCursor}"${loading ? ' disabled' : ''}>${loading ? 'Loading…' : 'Load more turns'}</button>`
    : '';

  const folderBtn = detail.projectRaw
    ? `<button type="button" class="chip-button" data-action="chat-open-folder" data-session="${escapeHtml(detail.sessionId)}">Open folder</button>`
    : '';

  return `<section class="card fill chats-card chats-detail">
    <div class="chat-detail-bar">
      <button type="button" class="link-button chat-back" data-action="chat-back">${icons.chevronLeft}<span>Chats</span></button>
      <div class="chat-detail-actions">
        <button type="button" class="chip-button" data-action="chat-copy-all">Copy all</button>
        ${folderBtn}
      </div>
    </div>
    <div class="chat-detail-head">
      <h2 class="chat-detail-title">${escapeHtml(detail.title)}</h2>
      <div class="chat-meta">${metaParts}</div>
    </div>
    <div class="chat-messages" role="log" aria-label="Conversation transcript">
      ${messages || '<p class="hint">No readable text turns in this session.</p>'}
      ${more}
    </div>
  </section>`;
}

export function renderChats(
  chats: ChatsViewState,
  summary: ChatsSummary | undefined,
  now: number,
): string {
  if (chats.detail) {
    return renderDetail(chats.detail, chats.detailRequest !== null, now);
  }

  const total = summary?.totalSessions ?? chats.hits.length;
  const indexing = Boolean(summary?.indexing || chats.loading);
  const byProvider = summary?.byProvider ?? {};

  const chips = CHAT_PROVIDERS.map(({ id, shortLabel }) => {
    const count = id === 'all' ? total : (byProvider[id] ?? 0);
    const active = chats.provider === id;
    const suffix = count > 0 ? ` <span class="chat-chip-count">${count}</span>` : '';
    return `<button type="button" class="chat-chip${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="chats-provider" data-value="${id}">${escapeHtml(shortLabel)}${suffix}</button>`;
  }).join('');

  let listHtml: string;
  if (chats.detailRequest) {
    listHtml = `<button type="button" class="link-button chat-back" data-action="chat-back">${icons.chevronLeft}<span>Chats</span></button>
      <p class="hint chats-empty">Opening conversation…</p>`;
  } else if (chats.hits.length === 0) {
    if (indexing) {
      listHtml = '<p class="hint chats-empty">Scanning local sessions across Claude Code, Codex, Gemini CLI, Grok CLI and Grok Bot…</p>';
    } else if (chats.query.trim() || chats.provider !== 'all') {
      listHtml = '<p class="hint chats-empty">No local chats match that filter.</p>';
    } else {
      listHtml = '<p class="hint chats-empty">No local sessions found yet for Claude Code, Codex, Gemini CLI, Grok CLI or Grok Bot. Press Refresh after running an agent.</p>';
    }
  } else {
    const rows = chats.hits.map((hit) => {
      const preview = hit.evidence?.matchText || hit.ask;
      const meta = [
        `<span class="chat-provider is-${escapeHtml(hit.provider)}">${escapeHtml(providerBadgeLabel(hit.provider))}</span>`,
        hit.project ? `<span class="chat-project">${escapeHtml(hit.project)}</span>` : '',
        hit.lastAt ? `<span>${escapeHtml(relativeTime(hit.lastAt, now))}</span>` : '',
        `<span>${hit.turns}t</span>`,
      ].filter(Boolean).join('');
      return `<button type="button" class="chat-row" data-action="chat-open" data-session="${escapeHtml(hit.sessionId)}" data-render-key="chat-${escapeHtml(hit.sessionId)}">
        <div class="chat-meta">${meta}</div>
        <div class="chat-row-title">${escapeHtml(hit.title)}</div>
        ${preview ? `<div class="chat-row-preview">${escapeHtml(preview)}</div>` : ''}
      </button>`;
    }).join('');
    const moreBtn = chats.nextCursor !== null
      ? `<button type="button" class="chip-button chat-more" data-action="chats-more" data-cursor="${chats.nextCursor}"${chats.loading ? ' disabled' : ''}>${chats.loading ? 'Loading…' : 'Load more'}</button>`
      : '';
    listHtml = `${rows}${moreBtn}`;
  }

  return `<section class="card fill chats-card">
    <div class="card-head">
      <div class="chats-head-left">
        <h2 class="card-title">Chats</h2>
        <span class="badge ${indexing ? 'badge-downloading' : 'badge-ready'}">${indexing ? 'Indexing' : `${total} local`}</span>
      </div>
      <div class="chats-head-actions">
        <button type="button" class="icon-button chats-tool-btn" aria-label="Search everything (Ctrl+K)" title="Search everything (Ctrl+K)" data-action="palette-open">${icons.search}</button>
        <button type="button" class="icon-button chats-tool-btn" aria-label="Refresh chats" title="Refresh local chat index" data-action="chats-refresh"${indexing ? ' disabled' : ''}>${icons.refresh}</button>
      </div>
    </div>
    <div class="chats-search-row">
      <input id="chats-query" class="chats-input" type="search" placeholder="Filter local conversations…" aria-label="Filter local conversations" value="${escapeHtml(chats.query)}" autocomplete="off" />
    </div>
    <div class="chat-chips" role="group" aria-label="Filter by provider">${chips}</div>
    <div class="chats-list">${listHtml}</div>
    <div class="hint chats-foot">Core 5 local index · Masked before saving on this computer</div>
  </section>`;
}
