// SPDX-License-Identifier: MPL-2.0
// Horizon Drift Floating Bar & Detached Mist-Blue Cards Test Suite:
// - 384×48 Standard Concentric Pill & 352×32 Minimal Mode Pill
// - ONLY 2 permanent circular buttons ([Mic] [Chevron]) + 1 calm center line
// - Live current STEP always in top bar (never task title); Now card holds task title
// - Strict Auto-Expand (600ms / immediate confirm) + User-Collapse Override latch
// - Expanded Idle Split Deck (12px + 8px transparent air gaps, full-label usage, no CL/CX)
// - Conversation Search (All|Chats|Voice|AIs, <mark> highlight, Quick Peek, Shift+Enter Wingsuit)
// - Mist-Blue Standalone Settings Window (Audio alerts, Auto-expand, Official-only Summary receiver)
// - Strict OSS Community neutrality guard

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import {
  createHorizonExpandController,
  currentWorkingStep,
  currentWorkingTitle,
  filterSearchHits,
  HD_AUTO_COLLAPSE_MS,
  HD_AUTO_EXPAND_MS,
  isWorkingCardOpen,
} from './bar-logic';
import type { MiniState, WingsuitState } from './contracts/ipc';
import { BOARDS, FIXTURE_NOW } from './fixtures';
import {
  BAR_MINIMAL_SIZE,
  BAR_STANDARD_SIZE,
  bossAlertKey,
  buildAmbientFlashItems,
  buildBarSearchHits,
  computeBarSize,
  renderApp,
  resolveBarSurface,
  type View,
} from './ui/app';

function hdView(overrides: Partial<View> = {}, stateOverrides: Partial<MiniState> = {}): View {
  const baseWs = BOARDS.StripHome.state.wingsuit!;
  const quietWs: WingsuitState = {
    ...baseWs,
    attentionAgents: 0,
    bossDots: baseWs.bossDots.map((dot) => ({ ...dot, state: 'working' })),
  };
  return {
    state: {
      ...BOARDS.StripHome.state,
      settings: { ...BOARDS.StripHome.state.settings, barLayout: 'hybrid' },
      wingsuit: quietWs,
      ...stateOverrides,
    },
    history: BOARDS.Main.history,
    agents: BOARDS.History.agents ?? [],
    tab: 'voice',
    now: FIXTURE_NOW,
    failure: null,
    capturingHotkey: false,
    barMode: 'ticker',
    barHovered: false,
    tickerIndex: 0,
    wingsuitTyping: false,
    searchQuery: '',
    searchResults: [],
    searchFilter: 'all',
    searchSelected: 0,
    alertDismissedId: null,
    ...overrides,
  };
}

describe('Horizon Drift — Concentric 2-Button Pill, Detached Cards & State Machine', () => {
  it('locks collapsed dimensions to 408×48 Standard and 352×32 Minimal with default Ambient Dock and Hybrid layout controls', () => {
    expect(BAR_STANDARD_SIZE).toEqual({ width: 444, height: 52 });
    expect(BAR_MINIMAL_SIZE).toEqual({ width: 352, height: 32 });

    // Default layout when barLayout is unset is V18 Telescoping Pill 'ambient-dock' at 444×52 (Balanced)
    const defaultV13 = hdView({}, { settings: { ...BOARDS.StripHome.state.settings, barLayout: undefined } });
    expect(computeBarSize(defaultV13)).toEqual({ width: 444, height: 52 });
    const v13Html = renderApp(defaultV13);
    expect(v13Html).toContain('data-bar-layout="ambient-dock"');
    expect(v13Html).toContain('class="v13-tp-wrap is-telescoping is-idle is-small-icons"');

    const idle = hdView();
    expect(computeBarSize(idle)).toEqual({ width: 444, height: 52 });
    const idleHtml = renderApp(idle);
    expect(idleHtml).toContain('class="strip hd-strip is-idle"');
    expect(idleHtml).toContain('data-bar-layout="hybrid"');
    expect(idleHtml).toContain('Search or ask…');
    expect(idleHtml).toContain('data-action="bar-mode-search"');
    // Hybrid layout: Logo anchored on left; bare Mic + Wingsuit pill + Chevron on right
    expect(idleHtml).toContain('class="hd-brand is-logo-mode"');
    expect(idleHtml).toContain('class="hd-ws-pill"');
    const controlsBlock = idleHtml.match(/<div class="hd-controls"[\s\S]*?<\/div>/)?.[0] ?? '';
    const controlActions = Array.from(controlsBlock.matchAll(/data-action="([^"]+)"/g), (m) => m[1]);
    expect(controlActions).toEqual(['dictation-toggle', 'bar-mode-wingsuit-input', 'hd-toggle-expand']);
    expect(idleHtml).not.toContain('CL 42%');
    expect(idleHtml).not.toContain('CX 78%');
    expect(idleHtml).not.toContain('class="drawer"');

    // Minimal Mode collapses to exact 352×32
    const minIdle = hdView({}, { settings: { ...BOARDS.StripHome.state.settings, barLayout: 'hybrid', minimalMode: true } });
    expect(computeBarSize(minIdle)).toEqual({ width: 352, height: 32 });
    const minHtml = renderApp(minIdle);
    expect(minHtml).toContain('class="strip hd-strip is-idle is-minimal"');
  });

  it('ALWAYS shows the live current STEP in the top bar while Now card shows bold Task Title, timeline & safety gate', () => {
    const workingWs: WingsuitState = {
      ...BOARDS.StripHome.state.wingsuit!,
      attentionAgents: 0,
      mode: 'background',
      runId: 'run-grace-1',
      goal: 'Reply to Grace',
      runStage: 'Opening the email…',
      elapsedMs: 4_000,
      steps: [
        { id: 's1', label: 'Heard "reply to Grace"', status: 'done', durationMs: 900 },
        { id: 's2', label: 'Opened the email', status: 'working' },
        { id: 's3', label: 'Clicked Reply', status: 'pending' },
        { id: 's4', label: 'Press Send (asks first)', status: 'gated' },
      ],
      pendingConfirm: 'Send email to Grace Mwangi',
    };

    const expandedWorking = hdView({ hdExpanded: true, hdAutoOpenedRunId: 'run-grace-1' }, { wingsuit: workingWs });
    expect(currentWorkingStep(expandedWorking)).toBe('Opening the email…');
    expect(currentWorkingTitle(expandedWorking)).toBe('Reply to Grace');
    expect(isWorkingCardOpen(expandedWorking)).toBe(true);

    const expandedSize = computeBarSize(expandedWorking);
    expect(expandedSize.width).toBe(444);
    expect(expandedSize.height).toBeGreaterThan(48 + 12);

    const html = renderApp(expandedWorking);
    const headerHtml = html.match(/<header[\s\S]*?<\/header>/)?.[0] ?? '';
    const cardHtml = html.match(/<section class="hd-card is-working"[\s\S]*?<\/section>/)?.[0] ?? '';
    // Top bar shows live current STEP + spinning azure ring — NEVER the overall task title!
    expect(headerHtml).toContain('hd-spin-ring');
    expect(headerHtml).toContain('Opening the email…');
    expect(headerHtml).not.toContain('Reply to Grace');
    // Detached Now card shows bold task title, Background pill, timer, Stop pill, vertical timeline, and inline safety gate
    expect(cardHtml).toContain('Reply to Grace');
    expect(cardHtml).toContain('Background');
    expect(cardHtml).toContain('0:04');
    expect(cardHtml).toContain('data-action="wingsuit-stop"');
    expect(cardHtml).toContain('0.9 s');
    expect(cardHtml).toContain('Opened the email');
    expect(cardHtml).toContain('Confirm before continuing?');
    expect(cardHtml).toContain('Send email to Grace Mwangi');
    expect(cardHtml).toContain('data-action="wingsuit-confirm"');
    expect(cardHtml).toContain('data-action="wingsuit-reject"');

    // User-Collapsed Working Override: zero cards below, live STEP + [■ Stop] pill inside top bar
    const collapsedWorking = hdView(
      { hdExpanded: false, hdUserCollapsedRunId: 'run-grace-1' },
      { wingsuit: { ...workingWs, pendingConfirm: null } },
    );
    expect(isWorkingCardOpen(collapsedWorking)).toBe(false);
    expect(computeBarSize(collapsedWorking)).toEqual({ width: 444, height: 52 });
    const collapsedHtml = renderApp(collapsedWorking);
    expect(collapsedHtml).toContain('Opening the email…');
    expect(collapsedHtml).toContain('data-action="wingsuit-stop"');
    expect(collapsedHtml).not.toContain('class="hd-card is-working"');
  });

  it('enforces strict Auto-Expand (600ms) + User-Collapse Override latch that NEVER re-opens on stage updates', () => {
    const timers: { id: number; at: number; cb: () => void; cleared: boolean }[] = [];
    let now = 0;
    let nextId = 1;
    let pointerInside = false;
    let renders = 0;

    const workingWs: WingsuitState = {
      ...BOARDS.StripHome.state.wingsuit!,
      attentionAgents: 0,
      runId: 'run-42',
      goal: 'Reply to Grace',
      runStage: 'Opening the email…',
      pendingConfirm: null,
    };
    const v = hdView({}, { wingsuit: workingWs });

    const ctrl = createHorizonExpandController({
      getView: () => v,
      isPointerInside: () => pointerInside,
      render: () => { renders++; },
      setTimer: (cb, ms) => {
        const id = nextId++;
        timers.push({ id, at: now + ms, cb, cleared: false });
        return id;
      },
      clearTimer: (h) => {
        const t = timers.find((x) => x.id === h);
        if (t) t.cleared = true;
      },
    });

    const advance = (ms: number) => {
      const target = now + ms;
      while (true) {
        const next = timers.filter((t) => !t.cleared && t.at <= target).sort((a, b) => a.at - b.at)[0];
        if (!next) break;
        next.cleared = true;
        now = next.at;
        next.cb();
      }
      now = target;
    };

    // 1. Entering working schedules 600ms auto-expand
    ctrl.sync();
    expect(v.hdExpanded).toBeFalsy();
    advance(HD_AUTO_EXPAND_MS - 1);
    expect(v.hdExpanded).toBeFalsy();
    advance(1);
    expect(v.hdExpanded).toBe(true);
    expect(v.hdAutoOpenedRunId).toBe('run-42');
    expect(renders).toBeGreaterThan(0);

    // 2. User clicks ⌃ / presses Esc -> latches hdUserCollapsedRunId = 'run-42'
    ctrl.onUserCollapse();
    expect(v.hdExpanded).toBe(false);
    expect(v.hdUserCollapsedRunId).toBe('run-42');

    // 3. Subsequent step updates AND even pendingConfirm on the same run MUST NOT re-open the card!
    v.state = {
      ...v.state,
      wingsuit: { ...workingWs, runStage: 'Typing reply…', pendingConfirm: 'Send email?' },
    };
    ctrl.sync();
    advance(2_000);
    expect(v.hdExpanded).toBe(false);
    expect(isWorkingCardOpen(v)).toBe(false);

    // 4. User manually clicks ⌄ -> clears latch and re-opens
    ctrl.onUserExpand();
    expect(v.hdExpanded).toBe(true);
    expect(v.hdUserCollapsedRunId).toBeNull();

    // 5. Auto-opened run finishes -> resets latch and collapses cleanly after 3.5s (unless hovered)
    v.hdManualExpanded = false;
    v.state = {
      ...v.state,
      wingsuit: { ...workingWs, runId: null, runStage: null, pendingConfirm: null },
    };
    pointerInside = true;
    ctrl.sync();
    advance(HD_AUTO_COLLAPSE_MS + 500);
    expect(v.hdExpanded).toBe(true); // paused while pointer inside

    pointerInside = false;
    ctrl.onPointerLeave();
    advance(HD_AUTO_COLLAPSE_MS);
    expect(v.hdExpanded).toBe(false);
  });

  it('renders Expanded Idle Split Deck with Wingsuit prompt, Guide|Background|Drive, adaptive Fleet, full-label Usage & Community Lite guard', () => {
    const withAttention = hdView(
      { hdExpanded: true, hdManualExpanded: true },
      {
        official: true,
        settings: { ...BOARDS.StripUsage.state.settings, barLayout: 'hybrid', usageProviders: ['claude', 'codex'] },
        usage: BOARDS.StripUsage.state.usage,
        wingsuit: BOARDS.StripHome.state.wingsuit!,
      },
    );
    const sz = computeBarSize(withAttention);
    expect(sz.width).toBe(444);
    expect(sz.height).toBeGreaterThan(220);

    const html = renderApp(withAttention);
    expect(html).toContain('class="hd-cards-stack"');
    expect(html).toContain('class="hd-card is-wingsuit-deck"');
    expect(html).toContain('class="hd-card-title-wrap"');
    expect(html).toContain('src="/automater-mark.png"');
    expect(html).not.toContain('id="bar-ws-input"');
    expect(html).toContain('data-action="bar-popover-controls"');
    expect(html).toContain('>Guide<');
    expect(html).toContain('>Background<');
    expect(html).toContain('>Drive<');
    expect(html).toContain('Works step by step in one app. Your mouse stays free.');
    // Card 2: Attention row + Full-label Usage + Official Lite ↗
    expect(html).toContain('payments-api');
    expect(html).toContain('Allow cargo test?');
    expect(html).toContain('>Approve<');
    expect(html).toContain('Claude');
    expect(html).toContain('58% left');
    expect(html).toContain('Codex');
    expect(html).toContain('22% left');
    expect(html).toContain('Lite ↗');
    expect(html).not.toContain('CL 42%');
    expect(html).not.toContain('CX 78%');

    // When zero AIs need attention, Card 2 trims cleanly to compact usage row
    const quietExpanded = hdView(
      { hdExpanded: true },
      {
        official: true,
        settings: { ...BOARDS.StripUsage.state.settings, barLayout: 'hybrid', usageProviders: ['claude', 'codex'] },
        usage: BOARDS.StripUsage.state.usage,
      },
    );
    const quietHtml = renderApp(quietExpanded);
    expect(quietHtml).toContain('class="hd-deck is-compact"');
    expect(quietHtml).not.toContain('class="hd-fleet-rows"');

    // Community build hides Lite ↗ completely!
    const communityExpanded = hdView(
      { hdExpanded: true },
      {
        official: false,
        settings: { ...BOARDS.StripUsage.state.settings, barLayout: 'hybrid', usageProviders: ['claude', 'codex'] },
        usage: BOARDS.StripUsage.state.usage,
      },
    );
    const commHtml = renderApp(communityExpanded);
    expect(commHtml).not.toContain('Lite');
    expect(commHtml).not.toContain('bar-lite-portal');
  });

  it('renders Conversation Search (All|Chats|Voice|AIs), <mark> highlights, Quick Peek, detached Shift+Enter Wingsuit pill, and bottom-anchor flip', () => {
    const emptySearch = hdView({ barMode: 'search', searchQuery: '', searchResults: [] });
    expect(computeBarSize(emptySearch)).toEqual({ width: 444, height: 52 });
    expect(renderApp(emptySearch)).toContain('id="bar-search-input"');

    const hits = buildBarSearchHits(
      'payments',
      BOARDS.SearchPalette.palette!.result,
      hdView({}, { wingsuit: BOARDS.StripHome.state.wingsuit }),
    );
    // Conversation search hits exclude Wingsuit fallback (it lives in its own detached Shift+Enter pill)
    expect(hits.some((h) => h.kind === 'wingsuit')).toBe(false);
    expect(hits.some((h) => h.kind === 'chat')).toBe(true);
    expect(filterSearchHits(hits, 'chats').every((h) => h.kind === 'chat')).toBe(true);
    expect(filterSearchHits(hits, 'voice').every((h) => h.kind === 'take' || h.kind === 'agent')).toBe(true);
    expect(filterSearchHits(hits, 'ais').every((h) => h.kind === 'ai')).toBe(true);

    const activeSearch = hdView({
      barMode: 'search',
      searchQuery: 'payments',
      searchFilter: 'all',
      searchResults: hits,
      searchSelected: 0,
      barAnchoredBottom: true,
    });
    const sz = computeBarSize(activeSearch);
    expect(sz.width).toBe(444);
    expect(sz.height).toBeGreaterThan(48 + 12);

    const html = renderApp(activeSearch);
    expect(html).toContain('is-bottom-anchored');
    // Detached cards render ABOVE strip when bottom-anchored
    expect(html.indexOf('hd-cards-stack')).toBeLessThan(html.indexOf('<header class="strip hd-strip is-search"'));
    expect(html).toContain('data-action="bar-search-filter" data-value="all"');
    expect(html).toContain('data-action="bar-search-filter" data-value="chats"');
    expect(html).toContain('data-action="bar-search-filter" data-value="voice"');
    expect(html).toContain('data-action="bar-search-filter" data-value="ais"');
    expect(html).toContain('<mark class="hd-mark">payments</mark>');
    expect(html).toContain('data-action="bar-search-wingsuit"');
    expect(html).toContain('Ask Wingsuit about');
    expect(html).toContain('Shift ↵');

    // Quick Peek renders Back, message bubbles, Copy reply, and Open in Lite (Official) vs Copy full thread (Community)
    const peekObj = {
      sessionId: 'claude-code:demo-payments',
      title: 'Q4 client invoice breakdown',
      providerLabel: 'Claude',
      snippet: 'Updated totals for Acme invoice.',
      age: '18m',
      messages: [
        { role: 'user' as const, label: 'You', text: 'Verify invoice totals?', meta: '11:42 AM' },
        { role: 'assistant' as const, label: 'Claude', text: 'Updated totals for Acme invoice.', meta: 'Matched snippet', matched: true },
      ],
    };
    const officialPeekHtml = renderApp(hdView({ barMode: 'search', searchQuery: 'invoice', searchPeek: peekObj }, { official: true }));
    expect(officialPeekHtml).toContain('‹ Back');
    expect(officialPeekHtml).toContain('Copy reply');
    expect(officialPeekHtml).toContain('Open in Lite ↗');
    expect(officialPeekHtml).toContain('<mark class="hd-mark">invoice</mark>');

    const communityPeekHtml = renderApp(hdView({ barMode: 'search', searchQuery: 'invoice', searchPeek: peekObj }, { official: false }));
    expect(communityPeekHtml).toContain('Copy full thread');
    expect(communityPeekHtml).not.toContain('Lite');
  });

  it('wires Rust global Ctrl+Alt+W and Ctrl+Alt+K shortcuts cleanly and preserves Settings controls', () => {
    const libRs = readFileSync(new URL('../src-tauri/src/lib.rs', import.meta.url), 'utf8');
    expect(libRs).toContain('Code::KeyW');
    expect(libRs).toContain('Code::KeyK');
    expect(libRs).toContain('bar::summon_compact(&h, true)');
    expect(libRs).toContain('"mini://wingsuit-summon"');
    expect(libRs).toContain('"mini://search-summon"');
    expect(libRs).not.toContain('bar::activity(&h, bar::Activity::Open)');

    // Boss Watchtower alert dismiss clears alert surface
    const ws = BOARDS.StripHome.state.wingsuit!;
    const dismissed = hdView({ alertDismissedId: bossAlertKey(ws) }, { wingsuit: ws });
    expect(resolveBarSurface(dismissed)).toEqual({ kind: 'ticker' });

    // Standalone Settings Mist-Blue tabs expose Audio alerts, Auto-expand while working, and Official-only Summary receiver
    const generalHtml = renderApp(hdView({ windowKind: 'settings', controlsTab: 'mini' }));
    expect(generalHtml).toContain('Auto-expand while working');
    expect(generalHtml).toContain('data-action="toggle-auto-expand"');
    expect(generalHtml).toContain('352 × 32px Windows 11 titlebar bar');
    expect(generalHtml).toContain('Subtle translucent glass');
    expect(generalHtml).toContain('data-action="set-theme" data-value="light"');

    const voiceOfficial = renderApp(hdView({ windowKind: 'settings', controlsTab: 'voice' }, { official: true }));
    expect(voiceOfficial).toContain('Audio alerts (chimes)');
    expect(voiceOfficial).toContain('data-action="toggle-audio-alerts"');
    expect(voiceOfficial).toContain('Always prioritize Mini');
    expect(voiceOfficial).toContain('data-action="toggle-always-own-shortcut"');
    expect(voiceOfficial).toContain('Summary receiver');
    expect(voiceOfficial).toContain('data-key="summaryReceiver" data-value="auto"');
    expect(voiceOfficial).toContain('data-key="summaryReceiver" data-value="lite"');

    const voiceCommunity = renderApp(hdView({ windowKind: 'settings', controlsTab: 'voice' }, { official: false }));
    expect(voiceCommunity).toContain('Audio alerts (chimes)');
    expect(voiceCommunity).not.toContain('Always prioritize Mini');
    expect(voiceCommunity).not.toContain('Summary receiver');
    expect(voiceCommunity).not.toContain('Lite');
  });

  it('exposes Less prominent design in Appearance settings, defaulting off', () => {
    const appearanceOff = renderApp({
      ...BOARDS.SettingsV3,
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
      settingsSection: 'appearance',
    });
    expect(appearanceOff).toContain('Less prominent design');
    expect(appearanceOff).toContain('data-action="toggle-less-prominent"');
    expect(appearanceOff).toContain('aria-checked="false" aria-label="Less prominent design"');
  });

  it('exposes 3 color styles, Subtle/Pronounced corners, Bar width controls, and side-edge resize handles', () => {
    const base = hdView({});
    const stripHtml = renderApp(base);
    expect(stripHtml).toContain('class="hd-resize-handle is-left" data-resize-edge="left"');
    expect(stripHtml).toContain('class="hd-resize-handle is-right" data-resize-edge="right"');
    expect(stripHtml).not.toMatch(/hd-resize-handle[^>]+data-tauri-drag-region/);

    // Custom saved bar width propagates to both collapsed and expanded surfaces and clamps cleanly.
    const wideIdle = hdView({}, { settings: { ...BOARDS.StripHome.state.settings, barWidth: 512 } });
    expect(computeBarSize(wideIdle)).toEqual({ width: 512, height: 52 });
    const wideExpanded = hdView({ hdExpanded: true }, { settings: { ...BOARDS.StripHome.state.settings, barWidth: 512 } });
    expect(computeBarSize(wideExpanded).width).toBe(512);
    const overWide = hdView({}, { settings: { ...BOARDS.StripHome.state.settings, barWidth: 9999 } });
    expect(computeBarSize(overWide).width).toBe(760);
    const tooNarrow = hdView({}, { settings: { ...BOARDS.StripHome.state.settings, barWidth: 100 } });
    expect(computeBarSize(tooNarrow).width).toBe(280);
    const minimalNarrow = hdView({}, { settings: { ...BOARDS.StripHome.state.settings, minimalMode: true, barWidth: 100 } });
    expect(computeBarSize(minimalNarrow)).toEqual({ width: 260, height: 32 });

    // Settings General exposes all 3 color styles, Subtle/Pronounced corners, and Bar width controls.
    const generalHtml = renderApp(
      hdView(
        { windowKind: 'settings', controlsTab: 'mini' },
        {
          settings: {
            ...BOARDS.StripHome.state.settings,
            colorStyle: 'lite-blue',
            cornerStyle: 'pronounced',
            barWidth: 480,
          },
        },
      ),
    );
    expect(generalHtml).toContain('data-action="set-color-style" data-value="matte-charcoal"');
    expect(generalHtml).toContain('data-action="set-color-style" data-value="lite-blue"');
    expect(generalHtml).toContain('data-action="set-color-style" data-value="deep-navy"');
    expect(generalHtml).toContain('data-action="set-corner-style" data-value="subtle"');
    expect(generalHtml).toContain('data-action="set-corner-style" data-value="pronounced"');
    expect(generalHtml).toContain('data-action="bar-width-step" data-value="-32"');
    expect(generalHtml).toContain('data-action="bar-width-step" data-value="32"');
    expect(generalHtml).toContain('data-action="reset-bar-width"');
    expect(generalHtml).toContain('Saved 480 px');

    // Speaker toggle lives in expanded Wingsuit header immediately to the left of Settings gear (NOT on collapsed strip).
    const expandedHtml = renderApp(hdView({ hdExpanded: true }));
    expect(expandedHtml).toContain('<span class="hd-card-title-wrap"><img class="logo-mark" src="/automater-mark.png"');
    expect(expandedHtml).toMatch(/<div class="hd-card-head-right">[\s\S]*data-action="toggle-audio-alerts"[\s\S]*data-action="bar-popover-controls"/);
    const stripControls = expandedHtml.match(/<div class="hd-controls"[\s\S]*?<\/div>/)?.[0] ?? '';
    expect(stripControls).not.toContain('toggle-audio-alerts');

    // Resting bar anchors Automater logo on left; Search flips to bare blue magnifier (zero right mic);
    // Inline Wingsuit prompt flips to bare blue Wingsuit delta; Alert keeps Automater logo + right Mic.
    expect(stripHtml).toContain('class="hd-brand is-logo-mode" data-tauri-drag-region data-render-key="hd-brand"');
    const searchHtml = renderApp(hdView({ barMode: 'search', searchQuery: 'invoice' }));
    expect(searchHtml).toContain('class="hd-brand is-search" data-tauri-drag-region data-render-key="hd-brand"');
    expect(searchHtml).toContain('class="hd-brand-face is-search-ico"');
    expect(searchHtml).not.toContain('class="hd-search-icon"');
    const searchRight = searchHtml.match(/<div class="hd-controls"[\s\S]*?<\/div>/)?.[0] ?? '';
    expect(searchRight).not.toContain('dictation-toggle');

    const wsInputHtml = renderApp(hdView({ barMode: 'wingsuit-input', wingsuitDraft: 'open Chrome' }));
    expect(wsInputHtml).toContain('class="hd-brand is-wingsuit" data-tauri-drag-region data-render-key="hd-brand"');
    expect(wsInputHtml).toContain('id="bar-ws-input"');
    expect(wsInputHtml).toContain('data-action="ws-voice-start"');

    const alertHtml = renderApp(hdView({}, { wingsuit: BOARDS.StripHome.state.wingsuit }));
    expect(alertHtml).toContain('class="hd-brand is-logo-mode" data-tauri-drag-region data-render-key="hd-brand"');
    const alertRight = alertHtml.match(/<div class="hd-controls"[\s\S]*?<\/div>/)?.[0] ?? '';
    expect(alertRight).toContain('dictation-toggle');
  });

  it('renders all 6 selectable bar layouts, Settings visual layout picker, and Smart Voice Routing controls', () => {
    const settingsHtml = renderApp(
      hdView({ windowKind: 'settings', controlsTab: 'mini' }),
    );
    for (const layout of ['tri-icon', 'dual-capsule', 'jev-omni', 'command-pills', 'logo-boss', 'hybrid'] as const) {
      expect(settingsHtml).toContain(`data-action="set-bar-layout" data-value="${layout}"`);
    }
    expect(settingsHtml).toContain('sp-layout-grid');
    expect(settingsHtml).toContain('sp-mini-preview');
    expect(settingsHtml).toContain('data-action="set-smart-voice-routing" data-value="off"');
    expect(settingsHtml).toContain('data-action="set-smart-voice-routing" data-value="wake-word"');
    expect(settingsHtml).toContain('data-action="set-smart-voice-routing" data-value="auto-jev"');

    const renderLayout = (
      barLayout: 'tri-icon' | 'dual-capsule' | 'jev-omni' | 'command-pills' | 'logo-boss' | 'hybrid',
      smartVoiceRouting: 'off' | 'wake-word' | 'auto-jev' = 'wake-word',
      overrides: Partial<View> = {},
    ) => renderApp(
      hdView(overrides, {
        settings: { ...BOARDS.StripHome.state.settings, barLayout, smartVoiceRouting },
      }),
    );

    const triHtml = renderLayout('tri-icon');
    expect(triHtml).toContain('data-bar-layout="tri-icon"');
    expect(triHtml).toContain('hd-circle-btn is-wingsuit');

    const dualHtml = renderLayout('dual-capsule');
    expect(dualHtml).toContain('class="hd-dual-cap"');
    expect(dualHtml).toContain('Search…');

    const jevHtml = renderLayout('jev-omni', 'auto-jev');
    expect(jevHtml).toContain('class="hd-smart-mic is-jev"');
    expect(jevHtml).toContain('Ask Wingsuit, or search…');
    const jevSearchHtml = renderLayout('jev-omni', 'auto-jev', { barMode: 'search', searchQuery: 'invoice' });
    expect(jevSearchHtml).toContain('class="hd-search-ws-top"');
    const jevExpandedHtml = renderLayout('jev-omni', 'auto-jev', { hdExpanded: true });
    expect(jevExpandedHtml).toContain('class="hd-routing-row"');

    const pillsHtml = renderLayout('command-pills');
    expect(pillsHtml).toContain('class="hd-cmd-launcher"');
    const searchIdx = pillsHtml.indexOf('hd-cmd-chip is-search');
    const wsIdx = pillsHtml.indexOf('hd-cmd-chip is-wingsuit');
    const dictIdx = pillsHtml.indexOf('hd-cmd-chip is-dictate');
    expect(searchIdx).toBeGreaterThan(-1);
    expect(wsIdx).toBeGreaterThan(searchIdx);
    expect(dictIdx).toBeGreaterThan(wsIdx);
    // Clicking middle Wingsuit pill skips empty text prompt and jumps straight into Wingsuit voice
    expect(pillsHtml).toContain('hd-cmd-chip is-wingsuit" data-action="ws-voice-start"');

    const bossHtml = renderLayout('logo-boss');
    expect(bossHtml).toContain('hd-brand is-logo-mode is-logo-boss');
    expect(bossHtml).toContain('class="hd-logo-boss-btn"');
    expect(bossHtml).toContain('class="hd-logo-boss-pip"');

    const hybridHtml = renderLayout('hybrid');
    expect(hybridHtml).toContain('class="hd-ws-pill"');
    expect(hybridHtml).toContain('Wingsuit');
  });

  it('keeps Search Voice inside Search mode, builds Idle Ambient Flash items, scales 3-pill icons, and styles Connect Account cleanly', () => {
    // 1. Search Voice stays in Search mode even while wingsuit.voicePhase === 'listening'
    const searchVoiceView = hdView(
      { barMode: 'search', searchVoiceActive: true, searchQuery: 'invoice' },
      {
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          voicePhase: 'listening',
          voiceTranscript: 'invoice',
        },
      },
    );
    expect(resolveBarSurface(searchVoiceView)).toEqual({ kind: 'search', hasTray: true, preview: false });
    const svHtml = renderApp(searchVoiceView);
    expect(svHtml).toContain('class="hd-brand is-search"');
    expect(svHtml).toContain('class="hd-act-btn is-mic is-live"');
    expect(svHtml).toContain('data-action="search-voice-toggle"');
    expect(svHtml).toContain('data-action="bar-search-close"');

    // 2. Idle Ambient Flash builds Provider Usage + Last AI Message and renders cleanly on resting 3-pill bar
    const ambientView = hdView(
      {
        agents: [{ id: 'a1', text: 'The payment tests passed.', at: new Date(FIXTURE_NOW - 1_000).toISOString(), voice: 'af_heart', durationMs: 1800, volume: 1 }],
      },
      {
        settings: { ...BOARDS.StripUsage.state.settings, barLayout: 'command-pills', usageProviders: ['claude', 'codex'] },
        usage: BOARDS.StripUsage.state.usage,
      },
    );
    const items = buildAmbientFlashItems(ambientView);
    expect(items.map((i) => i.kind)).toEqual(['usage', 'ai']);
    expect(items[0].text).toContain('Claude');
    expect(items[0].text).toContain('% left');
    expect(items[1].text).toContain('The payment tests passed.');

    const flashUsageHtml = renderApp({ ...ambientView, ambientFlash: items[0], ambientFlashPhase: 'in' });
    expect(flashUsageHtml).toContain('class="hd-ambient-flash is-usage"');
    expect(flashUsageHtml).toContain('Claude');
    const flashAiOutHtml = renderApp({ ...ambientView, ambientFlash: items[1], ambientFlashPhase: 'out' });
    expect(flashAiOutHtml).toContain('class="hd-ambient-flash is-ai is-fading-out"');
    expect(flashAiOutHtml).toContain('The payment tests passed.');

    // 3. Connect your Automater account form in Settings uses clean Mist-Blue row styling
    const hostedSettingsHtml = renderApp(hdView(
      { windowKind: 'settings', controlsTab: 'wingsuit' },
      {
        official: true,
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          providerSpec: 'automater:fast',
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
        },
      },
    ));
    expect(hostedSettingsHtml).toContain('class="ws-account is-settings-row"');
    expect(hostedSettingsHtml).toContain('class="ws-key-input sp-input"');
    expect(hostedSettingsHtml).toContain('Included credits');
    expect(hostedSettingsHtml).toContain('class="sp-pill-btn is-azure is-primary"');

    // 4. CSS checks: 3-pill icons are 19px wide (>17px narrow, both >25% over 13px),
    // red Dictation listening + emerald green Wingsuit operating states, & dark recess inputs
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toContain('.hd-cmd-ico svg {\n  width: 19px;\n  height: 19px;');
    expect(css).toContain(":root[data-mini-narrow='true'] .hd-cmd-ico svg {\n  width: 17px;\n  height: 17px;");
    expect(css).toContain('.hd-brand.is-dictate .hd-brand-face.is-mic-ico');
    expect(css).toContain('border-radius: 9px;\n  border: 1px solid var(--hd-border, var(--line));');
    expect(css).toContain('--hd-green: #10b981;');
    expect(css).toContain('.mini.is-bar > .strip.hd-strip.is-dictate.is-listening');
    expect(css).toContain('.mini.is-bar > .strip.hd-strip.is-wingsuit-voice');
    expect(css).toContain('.hd-card.is-working .hd-mode-badge');

    // 5. Tone classes distinguish red Dictation listening from emerald Wingsuit voice & operating states
    const dictateListeningHtml = renderApp(hdView({}, { phase: 'listening', elapsedMs: 2_000 }));
    expect(dictateListeningHtml).toContain('class="strip hd-strip is-dictate is-listening"');
    const wsVoiceActiveHtml = renderApp(hdView({}, {
      wingsuit: { ...BOARDS.StripHome.state.wingsuit!, voicePhase: 'listening', voiceTranscript: 'open Chrome' },
    }));
    expect(wsVoiceActiveHtml).toContain('class="strip hd-strip is-wingsuit-voice"');
    expect(wsVoiceActiveHtml).toContain('class="hd-brand is-wingsuit"');
    const wsWorkingHtml = renderApp(hdView({}, {
      wingsuit: { ...BOARDS.StripHome.state.wingsuit!, runId: 'run-green', goal: 'Open Chrome', runStage: 'Launching Chrome…', pendingConfirm: null },
    }));
    expect(wsWorkingHtml).toContain('class="strip hd-strip is-working"');
    expect(wsWorkingHtml).toContain('class="hd-brand is-wingsuit"');
  });
});
