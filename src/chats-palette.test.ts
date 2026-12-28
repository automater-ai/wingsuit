// SPDX-License-Identifier: MPL-2.0
import { describe, expect, it } from 'vitest';
import { BOARDS, FIXTURE_NOW } from './fixtures';
import { renderApp, type View } from './ui/app';
import { backToChats, beginChatDetail, CHAT_PROVIDERS, emptyChatsView } from './ui/chats';
import { emptyPaletteState, flattenPaletteItems, localSearchFallback } from './ui/palette';

function makeView(overrides: Partial<View> = {}): View {
  return {
    state: BOARDS.Chats.state,
    history: BOARDS.Main.history,
    agents: BOARDS.History.agents ?? [],
    tab: 'chats',
    now: FIXTURE_NOW,
    failure: null,
    capturingHotkey: false,
    chats: BOARDS.Chats.chats,
    palette: emptyPaletteState(),
    ...overrides,
  };
}

describe('Chats tab (Core 5 local transcripts)', () => {
  it('renders all Core 5 provider chips plus All with local counts', () => {
    const html = renderApp(makeView());
    expect(CHAT_PROVIDERS.map((p) => p.id)).toEqual([
      'all',
      'claude-code',
      'codex',
      'gemini',
      'grok',
      'grok-bot',
    ]);
    for (const { id, shortLabel } of CHAT_PROVIDERS) {
      expect(html).toContain(`data-action="chats-provider" data-value="${id}"`);
      expect(html).toContain(shortLabel);
    }
    expect(html).toContain('3 local');
    expect(html).toContain('data-action="palette-open"');
  });

  it('escapes hostile HTML in session titles, projects, previews and messages', () => {
    const hostileHit = {
      ...BOARDS.Chats.chats!.hits[0],
      sessionId: 'claude-code:" onclick="evil()',
      title: '<img src=x onerror=alert(1)>',
      project: '<script>p()</script>',
      ask: '<b>ask</b>',
      evidence: { ordinal: 0, matchText: '<svg onload=evil>', reply: null },
    };
    const listHtml = renderApp(
      makeView({
        chats: { ...emptyChatsView(), hits: [hostileHit] },
      }),
    );
    expect(listHtml).not.toContain('<img src=x');
    expect(listHtml).not.toContain('<script>p()');
    expect(listHtml).not.toContain('<svg onload');
    expect(listHtml).toContain('&lt;img src=x onerror=alert(1)&gt;');

    const hostileDetail = {
      ...BOARDS.ChatDetail.chats!.detail!,
      title: '<script>bad</script>',
      messages: [
        { ordinal: 0, role: 'user' as const, text: '<img src=x onerror=y>', at: null },
      ],
    };
    const detailHtml = renderApp(
      makeView({
        chats: { ...emptyChatsView(), detail: hostileDetail },
      }),
    );
    expect(detailHtml).not.toContain('<script>bad');
    expect(detailHtml).not.toContain('<img src=x');
    expect(detailHtml).toContain('&lt;img src=x onerror=y&gt;');
  });

  it('allows Back during opening and ignores a late page of turns after Back', () => {
    const chats = emptyChatsView();
    const detail = BOARDS.ChatDetail.chats!.detail!;
    const open = beginChatDetail(chats, false);
    expect(renderApp(makeView({ chats }))).toContain('data-action="chat-back"');
    backToChats(chats);
    expect(open(detail)).toBe(false);
    expect(chats.detail).toBeNull();

    expect(beginChatDetail(chats, false)(detail)).toBe(true);
    const more = beginChatDetail(chats, true);
    backToChats(chats);
    expect(chats.detailRequest).toBeNull();
    expect(more(detail)).toBe(false);
    expect(chats.detail).toBeNull();
  });

  it('keeps the latest chat request through out-of-order results and failures', () => {
    const chats = emptyChatsView();
    const detail = BOARDS.ChatDetail.chats!.detail!;
    const older = beginChatDetail(chats, false);
    const failing = beginChatDetail(chats, false);
    const latest = beginChatDetail(chats, false);
    expect(failing()).toBe(false);
    expect(chats.detailRequest).not.toBeNull();
    expect(latest(detail)).toBe(true);
    expect(older({ ...detail, title: 'Old title' })).toBe(false);
    expect(chats.detail).toBe(detail);
    expect(beginChatDetail(chats, true)(detail)).toBe(true);
    expect(chats.detail?.messages).toEqual(detail.messages);
  });

  it('shows Load more turns button when a session is paginated', () => {
    const paged = {
      ...BOARDS.ChatDetail.chats!.detail!,
      truncatedAfter: true,
      nextCursor: 12,
    };
    const html = renderApp(makeView({ chats: { ...emptyChatsView(), detail: paged } }));
    expect(html).toContain('data-action="chat-load-more" data-cursor="12"');
  });
});

describe('Ctrl+K Search Everything palette', () => {
  it('renders unified groups in keyboard-navigation order and escapes input', () => {
    const palette = {
      ...BOARDS.SearchPalette.palette!,
      query: '"<script>"',
      activeIndex: 1,
    };
    const html = renderApp(makeView({ tab: 'voice', palette }));
    expect(html).toContain('role="dialog" aria-modal="true" aria-label="Search everything"');
    expect(html).not.toContain('<script>');
    expect(html).toContain('&quot;&lt;script&gt;&quot;');
    expect(html).toContain('data-action="palette-select" data-index="1"');

    const flat = flattenPaletteItems(palette.result);
    expect(flat.map((item) => item.kind)).toEqual(['chat', 'take', 'agent', 'action', 'action']);
  });

  it('filters chats, dictations, agent speech and actions in local fallback mode', () => {
    const res = localSearchFallback(
      'webhook',
      'all',
      BOARDS.Chats.chats!.hits,
      BOARDS.Main.history,
      BOARDS.History.agents ?? [],
    );
    expect(res.chats).toHaveLength(1);
    expect(res.chats[0].sessionId).toBe('claude-code:demo-payments');
    expect(res.takes).toHaveLength(0);

    const actionsOnly = localSearchFallback('notepad', 'actions', [], [], []);
    expect(actionsOnly.actions.some((a) => a.id === 'note-open')).toBe(true);
    expect(actionsOnly.chats).toHaveLength(0);
  });

  it('omits search button and palette in compact bar mode', () => {
    const html = renderApp(
      makeView({
        state: BOARDS.BarPress.state,
        tab: 'voice',
        palette: BOARDS.SearchPalette.palette,
      }),
    );
    expect(html).not.toContain('id="search-toggle"');
    expect(html).not.toContain('palette-backdrop');
  });

  it('exposes Recall MCP setup card on Agents tab and Search everything in Quick actions', () => {
    const agentsHtml = renderApp(makeView({ tab: 'agents', state: BOARDS.Agents.state }));
    expect(agentsHtml).toContain('Recall MCP');
    expect(agentsHtml).toContain('read usage for up to six providers');
    expect(agentsHtml).toContain('data-action="recall-copy-mcp"');
    const quickHtml = renderApp(makeView({ tab: 'voice', quickOpen: true }));
    expect(quickHtml).toContain('Search everything (Ctrl+K)');
  });
});
