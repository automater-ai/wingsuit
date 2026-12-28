// SPDX-License-Identifier: MPL-2.0
// Deterministic Interaction Replay Harness for the 504px Pill-Native Instrument.
// Drives the REAL renderer (`renderApp`, `computeBarSize`, `resolveBarSurface`)
// and REAL state machines (`bar-logic.ts`) across 6 scripted multi-step timelines
// with a deterministic virtual clock and fake native IPC adapters (zero flakiness).

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import {
  applyActivityClearView,
  canEnableJev,
  clampWatchtowerIndex,
  createMicController,
  createSearchSequenceGuard,
  gateWatchtowerReply,
  isJevEffectivelyEnabled,
  nextWatchtowerIndexAfterReply,
  normalizeAppProcessStem,
  PTT_HOLD_MS,
  resolveEffectiveLens,
  resolvePinnedAppLens,
  scopedTablistArrow,
  sortWatchtowerDots,
  stepWatchtowerSelection,
} from './bar-logic';
import type {
  ActiveAppContext,
  DictationOrigin,
  JevDecision,
  JevTestResult,
  MiniState,
  VoiceLens,
  WingsuitAgentDot,
  WingsuitReceipt,
  WingsuitState,
} from './contracts/ipc';
import {
  BOARDS,
  FIXTURE_NOW,
  SAMPLE_ACTIVE_APPS,
  SAMPLE_JEV_DECISION,
  SAMPLE_RECENT_TAKES,
  SAMPLE_TAKE_LATENCY,
  SAMPLE_WINGSUIT_RECEIPTS,
} from './fixtures';
import {
  BAR_EXPANDED_SIZE,
  BAR_STEALTH_SIZE,
  buildBarSearchHits,
  computeBarSize,
  renderApp,
  resolveBarSurface,
  type View,
} from './ui/app';

interface ScheduledTimer {
  id: number;
  at: number;
  cb: () => void;
  cleared: boolean;
}

/** Deterministic virtual clock — executes scheduled timers in exact timestamp order. */
class VirtualClock {
  private currentMs: number;
  private nextId = 1;
  private timers: ScheduledTimer[] = [];

  constructor(startMs = FIXTURE_NOW) {
    this.currentMs = startMs;
  }

  now(): number {
    return this.currentMs;
  }

  setTimer(cb: () => void, delayMs: number): number {
    const id = this.nextId++;
    this.timers.push({ id, at: this.currentMs + Math.max(0, delayMs), cb, cleared: false });
    return id;
  }

  clearTimer(handle: unknown): void {
    const entry = this.timers.find((t) => t.id === handle);
    if (entry) entry.cleared = true;
  }

  advance(ms: number): void {
    const target = this.currentMs + Math.max(0, ms);
    while (true) {
      const next = this.timers
        .filter((t) => !t.cleared && t.at <= target)
        .sort((a, b) => a.at - b.at || a.id - b.id)[0];
      if (!next) break;
      next.cleared = true;
      this.currentMs = next.at;
      next.cb();
    }
    this.currentMs = target;
  }
}

async function flushMicrotasks(rounds = 4): Promise<void> {
  for (let i = 0; i < rounds; i++) {
    await Promise.resolve();
  }
}

interface IpcCall {
  cmd: string;
  args?: unknown;
}

/** Scriptable fake native host adapter mirroring Rust state transitions deterministically. */
class FakeNativeHarness {
  readonly clock: VirtualClock;
  readonly ipcLog: IpcCall[] = [];
  readonly view: View;
  private renders = 0;

  constructor(viewOverrides: Partial<View> = {}, stateOverrides: Partial<MiniState> = {}) {
    this.clock = new VirtualClock(FIXTURE_NOW);
    const baseWs = BOARDS.StripHome.state.wingsuit!;
    const quietWs: WingsuitState = {
      ...baseWs,
      attentionAgents: 0,
      bossDots: baseWs.bossDots.map((d) => ({ ...d, state: 'working' })),
      savedKeyVendors: ['gemini'],
      hasLiveKey: true,
      hasJevKey: false,
      jevEnabled: false,
      jevModel: 'jev-1.16.0',
      jevLastDecision: null,
      receipts: SAMPLE_WINGSUIT_RECEIPTS,
      undoDepth: 2,
    };
    this.view = {
      state: {
        ...BOARDS.StripHome.state,
        chats: BOARDS.Chats.state.chats,
        wingsuit: quietWs,
        recentTakes: SAMPLE_RECENT_TAKES,
        settings: {
          ...BOARDS.StripHome.state.settings,
          voiceLens: 'raw',
          appVoiceProfiles: {},
          jevEnabled: false,
        },
        activeApp: null,
        privateMode: false,
        effectiveLens: 'raw',
        lastLatency: SAMPLE_TAKE_LATENCY,
        ...stateOverrides,
      },
      history: [...SAMPLE_RECENT_TAKES],
      agents: [...(BOARDS.History.agents ?? [])],
      tab: 'voice',
      now: this.clock.now(),
      failure: null,
      capturingHotkey: false,
      barMode: 'ticker',
      barHovered: true,
      barPopover: null,
      controlsTab: 'voice',
      showcaseTab: 'desk',
      tickerIndex: 0,
      watchtowerSelected: 0,
      watchtowerReplyDraft: '',
      ...viewOverrides,
    };
  }

  render(): string {
    this.renders++;
    this.view.now = this.clock.now();
    return renderApp(this.view);
  }

  renderCount(): number {
    return this.renders;
  }

  switchActiveApp(app: ActiveAppContext | null): string {
    const nextState: MiniState = {
      ...this.view.state,
      activeApp: app,
      effectiveLens: undefined,
    };
    nextState.effectiveLens = resolveEffectiveLens(nextState);
    this.view.state = nextState;
    return this.render();
  }

  setAppVoiceProfile(process: string, lens: VoiceLens | null): string {
    this.ipcLog.push({ cmd: 'mini_set_app_voice_profile', args: { process, lens } });
    const nextProfiles: Record<string, VoiceLens> = {
      ...(this.view.state.settings.appVoiceProfiles ?? {}),
    };
    const stem = normalizeAppProcessStem(process);
    if (lens === null) {
      delete nextProfiles[process];
      delete nextProfiles[stem];
    } else if (stem) {
      nextProfiles[stem] = lens;
    }
    const nextState: MiniState = {
      ...this.view.state,
      settings: { ...this.view.state.settings, appVoiceProfiles: nextProfiles },
      effectiveLens: undefined,
    };
    nextState.effectiveLens = resolveEffectiveLens(nextState);
    this.view.state = nextState;
    return this.render();
  }

  setPrivateMode(enabled: boolean): string {
    this.ipcLog.push({ cmd: 'mini_set_private_mode', args: { enabled } });
    this.view.state = { ...this.view.state, privateMode: enabled };
    return this.render();
  }

  deliverAgentCaption(text: string, editorActive: boolean): string {
    const agent = { text, durationMs: 2500, kind: 'agent' as const };
    this.view.state = {
      ...this.view.state,
      bar: {
        content: 'agent',
        stage: 'press',
        countdown: null,
        fading: false,
        agent,
      },
    };
    if (editorActive) {
      this.view.editorProtectsSurface = true;
      this.view.deferredAgentCaption = agent;
    } else {
      this.view.editorProtectsSurface = false;
      this.view.deferredAgentCaption = null;
    }
    return this.render();
  }

  blurProtectedEditor(): string {
    this.view.editorProtectsSurface = false;
    this.view.deferredAgentCaption = null;
    return this.render();
  }

  triageReply(sessionId: string, reply: string, title?: string): { sent: boolean; html: string } {
    const trimmed = reply.trim();
    if (!gateWatchtowerReply(this.view, sessionId, trimmed, title)) {
      return { sent: false, html: this.render() };
    }
    this.ipcLog.push({ cmd: 'mini_wingsuit_triage_reply', args: { sessionId, reply: trimmed } });
    const ws = this.view.state.wingsuit!;
    const updatedDots = ws.bossDots.map((dot) =>
      dot.sessionId === sessionId
        ? { ...dot, state: 'working' as const, prompt: `Sent: ${trimmed}`, updatedAtMs: this.clock.now() }
        : dot,
    );
    const sortedAfter = sortWatchtowerDots(updatedDots).slice(0, 5);
    this.view.watchtowerReplyDraft = '';
    this.view.watchtowerSelected = nextWatchtowerIndexAfterReply(sortedAfter, sessionId);
    this.view.state = {
      ...this.view.state,
      wingsuit: {
        ...ws,
        bossDots: updatedDots,
        attentionAgents: updatedDots.filter((d) => d.state === 'blocked' || d.state === 'waiting').length,
      },
    };
    return { sent: true, html: this.render() };
  }

  acceptDisclosure(): string {
    this.ipcLog.push({ cmd: 'mini_wingsuit_accept_disclosure' });
    const queuedReply = this.view.pendingWatchtowerReply ?? null;
    this.view.pendingWatchtowerReply = null;
    this.view.state = {
      ...this.view.state,
      wingsuit: { ...this.view.state.wingsuit!, disclosureAccepted: true },
    };
    if (queuedReply) {
      this.view.barPopover = 'watchtower';
      this.view.barMode = 'ticker';
      return this.triageReply(queuedReply.sessionId, queuedReply.reply, queuedReply.title).html;
    }
    return this.render();
  }

  undoWingsuit(): string {
    this.ipcLog.push({ cmd: 'mini_wingsuit_undo' });
    const ws = this.view.state.wingsuit!;
    const nextReceipts = [...(ws.receipts ?? [])];
    const topRev = nextReceipts.findIndex((r) => r.reversible);
    if (topRev >= 0) nextReceipts.splice(topRev, 1);
    const nextDepth = Math.max(0, ws.undoDepth - 1);
    this.view.state = {
      ...this.view.state,
      wingsuit: { ...ws, undoDepth: nextDepth, receipts: nextReceipts },
    };
    return this.render();
  }
}

describe('Deterministic Interaction Replay Harness', () => {
  it('Timeline 1: delayed mic open (200ms) + early Walkie-Talkie PTT release + subsequent normal mic tap', async () => {
    const harness = new FakeNativeHarness({ barMode: 'ticker', barHovered: true });
    const starts: DictationOrigin[] = [];
    let stopCount = 0;
    let cancelCount = 0;

    const mic = createMicController({
      getView: () => harness.view,
      startIpc: (origin) => {
        starts.push(origin);
        harness.ipcLog.push({ cmd: 'mini_dictation_start', args: { origin } });
        return new Promise<void>((resolve) => {
          // Simulate a 200ms audio device open delay on the virtual clock.
          harness.clock.setTimer(() => {
            harness.view.state = {
              ...harness.view.state,
              phase: 'listening',
              bar: { content: 'take', stage: 'press', countdown: null, fading: false },
            };
            resolve();
          }, 200);
        });
      },
      stopIpc: () => {
        stopCount++;
        harness.ipcLog.push({ cmd: 'mini_dictation_stop' });
        harness.view.state = {
          ...harness.view.state,
          phase: 'idle',
          bar: { content: 'home', stage: 'press', countdown: null, fading: false },
        };
        harness.view.barMode = 'ticker';
      },
      cancelIpc: () => {
        cancelCount++;
        harness.ipcLog.push({ cmd: 'mini_dictation_cancel' });
      },
      formatError: () => 'Dictation failed',
      render: () => { harness.render(); },
      setTimer: (cb, ms) => harness.clock.setTimer(cb, ms),
      clearTimer: (h) => harness.clock.clearTimer(h),
    });

    // t=0ms: pointerDown on Mic begins PTT hold window (250ms)
    expect(mic.pointerDown(101)).toBe(1);
    expect(starts).toHaveLength(0);

    // t=250ms: PTT timer fires -> starts dictation while mic open takes 200ms (resolves at t=450ms)
    harness.clock.advance(PTT_HOLD_MS);
    expect(starts).toEqual(['pill']);
    expect(mic.isStarting()).toBe(true);
    expect(resolveBarSurface(harness.view)).toEqual({ kind: 'dictate' });
    expect(computeBarSize(harness.view)).toEqual(BAR_EXPANDED_SIZE);
    expect(harness.render()).toContain('Starting mic…');

    // t=320ms (70ms into 200ms mic open): user releases early + synthetic lostpointercapture arrives
    harness.clock.advance(70);
    mic.pointerUp(101);
    mic.abortGesture('lostpointercapture', 101);
    expect(stopCount).toBe(0);
    expect(cancelCount).toBe(0);

    // t=450ms (200ms elapsed since start): mic open resolves -> delivers EXACTLY 1 stop, 0 cancels
    harness.clock.advance(130);
    await flushMicrotasks();
    expect(starts).toHaveLength(1);
    expect(stopCount).toBe(1);
    expect(cancelCount).toBe(0);
    expect(mic.isStarting()).toBe(false);

    // t=520ms: subsequent normal short mic tap (60ms < 250ms) must NOT be suppressed and starts cleanly!
    harness.clock.advance(70);
    expect(mic.pointerDown(102)).toBe(2);
    harness.clock.advance(60);
    mic.pointerUp(102);
    expect(mic.consumeClickSuppression()).toBe(false);

    // Simulated click handler after normal tap
    const tapPromise = mic.startDictation(false, 'pill');
    expect(starts).toEqual(['pill', 'pill']);
    harness.clock.advance(200);
    await tapPromise;
    expect(harness.view.state.phase).toBe('listening');
    expect(stopCount).toBe(1);
    expect(cancelCount).toBe(0);
  });

  it('Timeline 2: rapid app switching (VS Code -> Slack -> Terminal) with per-app voice profiles & Pin/Unpin', () => {
    const harness = new FakeNativeHarness(
      { barMode: 'ticker', barHovered: true, barPopover: 'clipboard' },
      {
        settings: {
          ...BOARDS.StripHome.state.settings,
          voiceLens: 'raw',
          appVoiceProfiles: { code: 'code', slack: 'clean' },
        },
      },
    );

    // 1. Switch to VS Code -> effectiveLens = 'code', shows Pinned · VS Code + Unpin VS Code
    const vscodeHtml = harness.switchActiveApp(SAMPLE_ACTIVE_APPS.vscode);
    expect(harness.view.state.effectiveLens).toBe('code');
    expect(resolvePinnedAppLens(harness.view.state)?.lens).toBe('code');
    expect(vscodeHtml).toContain('Pinned · VS Code');
    expect(vscodeHtml).toContain('Unpin VS Code');
    expect(vscodeHtml).toContain('class="lens-chip is-active" aria-pressed="true" data-action="voice-lens" data-value="code"');

    // 2. Rapid switch to Slack -> effectiveLens = 'clean', shows Pinned · Slack + Unpin Slack
    const slackHtml = harness.switchActiveApp(SAMPLE_ACTIVE_APPS.slack);
    expect(harness.view.state.effectiveLens).toBe('clean');
    expect(slackHtml).toContain('Pinned · Slack');
    expect(slackHtml).toContain('Unpin Slack');
    expect(slackHtml).toContain('class="lens-chip is-active" aria-pressed="true" data-action="voice-lens" data-value="clean"');

    // 3. Rapid switch to Terminal (not yet pinned) -> effectiveLens falls back to global 'raw', shows Pin for Terminal
    const termHtml = harness.switchActiveApp(SAMPLE_ACTIVE_APPS.terminal);
    expect(harness.view.state.effectiveLens).toBe('raw');
    expect(resolvePinnedAppLens(harness.view.state)).toBeNull();
    expect(termHtml).not.toContain('Pinned · Terminal');
    expect(termHtml).toContain('Pin for Terminal');
    expect(termHtml).toContain('data-action="pin-app-lens"');

    // 4. Pin Code lens for Terminal -> saves profile + updates effectiveLens & renders Pinned · Terminal
    const pinnedTermHtml = harness.setAppVoiceProfile(SAMPLE_ACTIVE_APPS.terminal.process, 'code');
    expect(harness.view.state.effectiveLens).toBe('code');
    expect(pinnedTermHtml).toContain('Pinned · Terminal');
    expect(pinnedTermHtml).toContain('Unpin Terminal');
    expect(harness.ipcLog).toContainEqual({
      cmd: 'mini_set_app_voice_profile',
      args: { process: 'WindowsTerminal.exe', lens: 'code' },
    });

    // 5. Inspect ⚙ → Voice saved profiles list & remove one profile cleanly
    harness.view.barPopover = 'controls';
    harness.view.controlsTab = 'voice';
    const voiceCtrlHtml = harness.render();
    expect(voiceCtrlHtml).toContain('VS Code');
    expect(voiceCtrlHtml).toContain('Slack');
    expect(voiceCtrlHtml).toContain('Terminal');
    expect(voiceCtrlHtml).toContain('data-action="remove-app-profile" data-value="slack"');

    const afterRemoveHtml = harness.setAppVoiceProfile('slack', null);
    expect(afterRemoveHtml).not.toContain('data-action="remove-app-profile" data-value="slack"');
    expect(harness.view.state.settings.appVoiceProfiles?.slack).toBeUndefined();

    // 6. Verify effectiveLens resolves pinned vs global cleanly as apps switch
    harness.view.barPopover = null;
    harness.switchActiveApp(SAMPLE_ACTIVE_APPS.vscode);
    expect(resolvePinnedAppLens(harness.view.state)?.lens).toBe('code');
    expect(harness.view.state.effectiveLens).toBe('code');
    harness.switchActiveApp(SAMPLE_ACTIVE_APPS.slack);
    expect(resolvePinnedAppLens(harness.view.state)).toBeNull();
    expect(harness.view.state.effectiveLens).toBe('raw');
  });

  it('Timeline 3: incoming agent caption interrupts active Catch Pad AND Watchtower reply input without stealing focus', () => {
    const dots: WingsuitAgentDot[] = [
      {
        sessionId: 'claude-db',
        provider: 'claude',
        title: 'payments-api',
        workspace: 'payments-api',
        state: 'blocked',
        prompt: 'Allow prisma migrate deploy?',
        targetHost: null,
        updatedAtMs: FIXTURE_NOW - 90_000,
      },
    ];
    const harness = new FakeNativeHarness(
      { barPopover: 'catch-pad', noteDraft: 'Drafting release notes for v1.2' },
      { wingsuit: { ...BOARDS.StripHome.state.wingsuit!, attentionAgents: 1, bossDots: dots } },
    );

    // Case A: User is actively typing in Catch Pad when agent caption arrives
    const padProtectedHtml = harness.deliverAgentCaption('CI build succeeded.', true);
    expect(resolveBarSurface(harness.view)).toEqual({ kind: 'popover', popover: 'catch-pad', mode: 'ticker' });
    expect(padProtectedHtml).toContain('id="bar-catch-pad"');
    expect(padProtectedHtml).toContain('Drafting release notes for v1.2');
    expect(padProtectedHtml).toContain('class="bar-caption-pill"');
    expect(padProtectedHtml).toContain('CI build succeeded.');
    expect(padProtectedHtml).not.toContain('data-bar-mode="agent"');

    // Case B: User is actively typing in Watchtower triage reply input when another agent caption arrives
    harness.view.barPopover = 'watchtower';
    harness.view.watchtowerSelected = 0;
    harness.view.watchtowerReplyDraft = 'Yes, run migration on staging';
    const wtProtectedHtml = harness.deliverAgentCaption('Worker-2 finished unit tests.', true);
    expect(resolveBarSurface(harness.view)).toEqual({ kind: 'popover', popover: 'watchtower', mode: 'ticker' });
    expect(wtProtectedHtml).toContain('id="wt-reply-input"');
    expect(wtProtectedHtml).toContain('value="Yes, run migration on staging"');
    expect(wtProtectedHtml).toContain('class="bar-caption-pill"');
    expect(wtProtectedHtml).toContain('Worker-2 finished unit tests.');
    expect(wtProtectedHtml).not.toContain('data-bar-mode="agent"');

    // Case C: Once editor blurs, agent caption surface renders normally
    const afterBlurHtml = harness.blurProtectedEditor();
    expect(resolveBarSurface(harness.view)).toEqual({ kind: 'agent' });
    expect(afterBlurHtml).toContain('data-bar-mode="agent"');
    expect(afterBlurHtml).toContain('Worker-2 finished unit tests.');
  });

  it('Timeline 4: late stale Search response arriving after input clear + Enter press causes 0 stale executions', () => {
    const harness = new FakeNativeHarness({ barMode: 'search', barHovered: true });
    const guard = createSearchSequenceGuard();
    const executed: string[] = [];

    // 1. User types "payments" -> request seq1 goes in flight
    harness.view.searchQuery = 'payments';
    const seq1 = guard.beginRequest();
    harness.view.searchLoading = true;
    harness.view.searchResults = buildBarSearchHits('payments', BOARDS.SearchPalette.palette!.result, harness.view);
    expect(resolveBarSurface(harness.view)).toEqual({ kind: 'search', hasTray: true, preview: false });
    expect(computeBarSize(harness.view).height).toBeGreaterThan(50);

    // 2. User clears search input synchronously before seq1 returns
    guard.invalidate();
    harness.view.searchQuery = '';
    harness.view.searchResults = [];
    harness.view.searchLoading = false;
    const clearedSurface = resolveBarSurface(harness.view);
    expect(clearedSurface).toEqual({ kind: 'search', hasTray: false, preview: false });
    expect(computeBarSize(harness.view)).toEqual(BAR_EXPANDED_SIZE);

    // 3. User hits Enter on empty input -> guard blocks execution
    if (guard.canExecuteEnter(harness.view.searchQuery, harness.view.searchResults.length, clearedSurface.kind === 'search' && clearedSurface.hasTray)) {
      executed.push('stale-enter');
    }
    expect(executed).toHaveLength(0);

    // 4. Late response for seq1 arrives 180ms later -> guard rejects it cleanly
    harness.clock.advance(180);
    if (guard.shouldAccept(seq1, 'payments', harness.view.barMode, harness.view.searchQuery)) {
      harness.view.searchResults = buildBarSearchHits('payments', BOARDS.SearchPalette.palette!.result, harness.view);
    }
    expect(harness.view.searchResults).toEqual([]);
    expect(executed).toHaveLength(0);

    // 5. Also verify applyActivityClearView wipes residual in-memory search & history projections
    harness.view.searchResults = buildBarSearchHits('test', null, harness.view);
    applyActivityClearView(harness.view, true);
    expect(harness.view.searchResults).toEqual([]);
    expect(harness.view.history).toEqual([]);
    expect(harness.view.state.recentTakes).toEqual([]);
  });

  it('Timeline 5: Watchtower keyboard triage (ArrowDown/ArrowUp across 2 blocked agents + disclosure gate + Enter reply + auto-advance)', () => {
    const unsortedDots: WingsuitAgentDot[] = [
      {
        sessionId: 'gemini-working',
        provider: 'gemini',
        title: 'docs-site',
        workspace: 'docs-site',
        state: 'working',
        prompt: 'Building static assets',
        targetHost: null,
        updatedAtMs: FIXTURE_NOW - 5_000,
      },
      {
        sessionId: 'codex-blocked-newer',
        provider: 'codex',
        title: 'shop-frontend',
        workspace: 'shop-frontend',
        state: 'blocked',
        prompt: 'Allow vitest run --watch=false?',
        targetHost: null,
        updatedAtMs: FIXTURE_NOW - 30_000,
      },
      {
        sessionId: 'claude-blocked-oldest',
        provider: 'claude',
        title: 'payments-api',
        workspace: 'payments-api',
        state: 'blocked',
        prompt: 'Allow cargo test --workspace?',
        targetHost: null,
        updatedAtMs: FIXTURE_NOW - 120_000,
      },
    ];
    const harness = new FakeNativeHarness(
      { barMode: 'ticker', barHovered: true, barPopover: 'watchtower', watchtowerSelected: 0 },
      {
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          disclosureAccepted: false,
          attentionAgents: 2,
          bossDots: unsortedDots,
        },
      },
    );

    // 1. Verify blocked oldest-waiting comes first, then newer blocked, then working
    const sorted = sortWatchtowerDots(unsortedDots);
    expect(sorted.map((d) => d.sessionId)).toEqual([
      'claude-blocked-oldest',
      'codex-blocked-newer',
      'gemini-working',
    ]);
    const initialHtml = harness.render();
    expect(initialHtml.indexOf('payments-api')).toBeLessThan(initialHtml.indexOf('shop-frontend'));
    expect(initialHtml.indexOf('shop-frontend')).toBeLessThan(initialHtml.indexOf('docs-site'));
    expect(initialHtml).toContain('Allow cargo test --workspace?');
    expect(initialHtml).toContain('placeholder="Reply to payments-api… (Enter)"');
    expect(initialHtml).toContain('>Approve<');
    expect(initialHtml).toContain('>Run tests<');
    expect(initialHtml).toContain('>Check<');

    // 2. ArrowDown selects codex-blocked-newer; ArrowUp returns to claude-blocked-oldest
    harness.view.watchtowerSelected = stepWatchtowerSelection(harness.view.watchtowerSelected, 'ArrowDown', sorted.length);
    expect(harness.view.watchtowerSelected).toBe(1);
    const downHtml = harness.render();
    expect(downHtml).toContain('Allow vitest run --watch=false?');
    expect(downHtml).toContain('placeholder="Reply to shop-frontend… (Enter)"');

    harness.view.watchtowerSelected = stepWatchtowerSelection(harness.view.watchtowerSelected, 'ArrowUp', sorted.length);
    expect(harness.view.watchtowerSelected).toBe(0);
    expect(harness.render()).toContain('Allow cargo test --workspace?');

    // 3. Disclosure gate blocks reply until Allow is clicked
    const gated = harness.triageReply('claude-blocked-oldest', 'Approve', 'payments-api');
    expect(gated.sent).toBe(false);
    expect(harness.ipcLog).toHaveLength(0);
    expect(harness.view.pendingWatchtowerReply).toEqual({
      sessionId: 'claude-blocked-oldest',
      reply: 'Approve',
      title: 'payments-api',
    });
    expect(gated.html).toContain('Allow Wingsuit for “Approve”?');
    expect(gated.html).toContain('data-action="ws-accept-disclosure"');

    // 4. Accepting disclosure sends the queued reply via mini_wingsuit_triage_reply AND auto-advances to codex-blocked-newer!
    const afterAcceptHtml = harness.acceptDisclosure();
    expect(harness.ipcLog).toContainEqual({
      cmd: 'mini_wingsuit_triage_reply',
      args: { sessionId: 'claude-blocked-oldest', reply: 'Approve' },
    });
    const postSorted = sortWatchtowerDots(harness.view.state.wingsuit!.bossDots);
    const nextSelected = postSorted[clampWatchtowerIndex(harness.view.watchtowerSelected, postSorted.length)];
    expect(nextSelected.sessionId).toBe('codex-blocked-newer');
    expect(afterAcceptHtml).toContain('placeholder="Reply to shop-frontend… (Enter)"');
    expect(afterAcceptHtml).toContain('Allow vitest run --watch=false?');

    // 5. Verify scopedTablistArrow wraps cleanly across 4 Controls tabs
    expect(scopedTablistArrow('ArrowRight', 0, 4)).toBe(1);
    expect(scopedTablistArrow('ArrowRight', 3, 4)).toBe(0);
    expect(scopedTablistArrow('ArrowLeft', 0, 4)).toBe(3);
  });

  it('Timeline 6: Private Dictation Mode + 3-step Action Receipts + BYOK Jev gating + Latency Diagnostics + DPI height clamp', () => {
    const receipts: WingsuitReceipt[] = [
      {
        id: 'r1',
        summary: 'Scrolled editor down',
        targetApp: 'VS Code',
        atMs: FIXTURE_NOW - 15_000,
        reversible: true,
        route: 'local-fast',
      },
      {
        id: 'r2',
        summary: 'Routed prompt to Claude session',
        targetApp: 'Terminal',
        atMs: FIXTURE_NOW - 75_000,
        reversible: false,
        route: 'jev-router',
        jevLatencyMs: 94,
      },
      {
        id: 'r3',
        summary: 'Vetoed rm -rf command',
        targetApp: 'Terminal',
        atMs: FIXTURE_NOW - 190_000,
        reversible: false,
        route: 'planner',
        jevLatencyMs: 82,
        jevVetoed: true,
      },
    ];
    const harness = new FakeNativeHarness(
      { barMode: 'ticker', barHovered: false, barPopover: null },
      {
        lastLatency: {
          micOpenMs: 28,
          firstPartialMs: 145,
          transcribeMs: 210,
          pasteMs: 29,
          totalMs: 412,
          coldModel: true,
          hint: null,
        },
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          attentionAgents: 0,
          localOnly: true,
          hasJevKey: true,
          savedKeyVendors: ['gemini', 'typesafe'],
          jevEnabled: false,
          jevModel: 'jev-1.16.0',
          jevLastDecision: SAMPLE_JEV_DECISION,
          receipts,
          undoDepth: 2,
        },
      },
    );

    // 6a. Idle pill has ZERO latency chrome; Private Mode toggle shows lock pill & notices cleanly
    const idleHtml = harness.render();
    expect(idleHtml).not.toContain('Last take · 412ms');
    expect(computeBarSize(harness.view)).toEqual(BAR_STEALTH_SIZE);

    const privateStealthHtml = harness.setPrivateMode(true);
    expect(privateStealthHtml).toContain('class="hd-meta-pill is-private"');
    expect(privateStealthHtml).toContain('data-action="toggle-private-mode"');
    expect(privateStealthHtml).toContain('>Private<');

    harness.view.barPopover = 'catch-pad';
    const privatePadHtml = harness.render();
    expect(privatePadHtml).toContain('PRIVATE');
    expect(privatePadHtml).toContain('Private · Not saved');

    harness.view.barPopover = 'clipboard';
    const privateClipHtml = harness.render();
    expect(privateClipHtml).toContain('PRIVATE');
    expect(privateClipHtml).toContain('takes &amp; snippets are not saved');

    harness.view.barPopover = 'controls';
    harness.view.controlsTab = 'voice';
    const privateVoiceCtrlHtml = harness.render();
    expect(privateVoiceCtrlHtml).toContain('Private mode (Incognito)');
    expect(privateVoiceCtrlHtml).toContain("Don't save transcripts to local history");
    expect(privateVoiceCtrlHtml).toContain('aria-checked="true" aria-label="Private mode (Incognito)"');
    // Local Latency Diagnostics row in ⚙ → Voice
    expect(privateVoiceCtrlHtml).toContain('Last take · <strong>412ms</strong>');
    expect(privateVoiceCtrlHtml).toContain('mic 28 · 1st 145ms · stt 210 · paste 29');
    expect(privateVoiceCtrlHtml).toContain('Cold model');

    // Turning Private Mode off removes lock pill cleanly
    harness.view.barPopover = null;
    const afterPrivateOffHtml = harness.setPrivateMode(false);
    expect(afterPrivateOffHtml).not.toContain('is-private');

    // 6b. 3-step Wingsuit Action Receipts popover + Undo last + direct-undo fallback when receipts absent
    harness.view.barMode = 'wingsuit';
    harness.view.barPopover = 'receipts';
    const rcptSize = computeBarSize(harness.view);
    expect(rcptSize.width).toBe(444);
    expect(rcptSize.height).toBeGreaterThan(48);
    const rcptHtml = harness.render();
    expect(rcptHtml).toContain('ACTION RECEIPTS');
    expect(rcptHtml).toContain('Scrolled editor down');
    expect(rcptHtml).toContain('VS Code');
    expect(rcptHtml).toContain('Local &lt;1ms');
    expect(rcptHtml).toContain('Jev 94ms');
    expect(rcptHtml).toContain('Planner');
    expect(rcptHtml).toContain('Jev vetoed');
    expect(rcptHtml).toContain('data-action="ws-undo"');
    expect(rcptHtml).toContain('Undo last');

    harness.undoWingsuit();
    expect(harness.view.state.wingsuit!.undoDepth).toBe(1);
    expect(harness.view.state.wingsuit!.receipts).toHaveLength(2);

    // Fallback when receipts array is absent: Flight Rack Undo (N) chip has NO data-receipts="toggle" so it calls undo directly
    harness.view.barPopover = 'flight-rack';
    harness.view.state = {
      ...harness.view.state,
      wingsuit: { ...harness.view.state.wingsuit!, receipts: undefined, undoDepth: 1 },
    };
    const fallbackWsHtml = harness.render();
    expect(fallbackWsHtml).toContain('data-action="ws-undo"');
    expect(fallbackWsHtml).not.toContain('data-receipts="toggle"');

    // 6c. BYOK TypeSafe Jev strictly gated while localOnly: true; unlocked when cloud brain + TypeSafe key
    expect(canEnableJev(harness.view.state.wingsuit)).toEqual({
      allowed: false,
      reason: 'Requires TypeSafe key & non-local brain',
    });
    expect(isJevEffectivelyEnabled(harness.view.state)).toBe(false);
    harness.view.barPopover = 'flight-rack';
    harness.view.flightKeyOpen = true;
    harness.view.wingsuitKeyVendor = 'typesafe';
    const gatedRackHtml = harness.render();
    expect(gatedRackHtml).toContain('TypeSafe Jev');
    expect(gatedRackHtml).toContain('placeholder="ts_... or sk-or-..."');
    expect(gatedRackHtml).toContain('console.typesafe.ai');
    expect(gatedRackHtml).toContain('Jev router &amp; Control veto (BYOK)');
    expect(gatedRackHtml).toContain('disabled title="Requires TypeSafe key &amp; non-local brain"');
    expect(gatedRackHtml).not.toContain('Jev · router · 94ms');

    // Switch to cloud brain + enable Jev + live Test Jev result
    const liveDecision: JevDecision = {
      seat: 'router',
      verdict: 'fast-local',
      confidence: 0.97,
      latencyMs: 94,
      atMs: FIXTURE_NOW,
    };
    const testResult: JevTestResult = {
      ok: true,
      model: 'jev-1.16.0',
      endpoint: 'console.typesafe.ai',
      latencyMs: 98,
      error: null,
    };
    harness.view.jevTestResult = testResult;
    harness.view.state = {
      ...harness.view.state,
      settings: { ...harness.view.state.settings, jevEnabled: true },
      wingsuit: {
        ...harness.view.state.wingsuit!,
        localOnly: false,
        providerSpec: 'gemini:gemini-2.5-flash',
        providerLabel: 'Gemini Flash',
        hasJevKey: true,
        jevEnabled: true,
        jevLastDecision: liveDecision,
      },
    };
    expect(canEnableJev(harness.view.state.wingsuit)).toEqual({ allowed: true });
    expect(isJevEffectivelyEnabled(harness.view.state)).toBe(true);
    const activeRackHtml = harness.render();
    expect(activeRackHtml).toContain('aria-checked="true" aria-label="Jev router &amp; Control veto (BYOK)"');
    expect(activeRackHtml).toContain('Jev · router · 94ms');
    expect(activeRackHtml).toContain('✓ jev-1.16.0 · 98ms');
    expect(activeRackHtml).toContain('data-action="jev-test"');

    // Same Jev telemetry & Test Jev inside ⚙ → Wingsuit
    harness.view.barPopover = 'controls';
    harness.view.controlsTab = 'wingsuit';
    const activeWsCtrlHtml = harness.render();
    expect(activeWsCtrlHtml).toContain('Jev · router · 94ms');
    expect(activeWsCtrlHtml).toContain('✓ jev-1.16.0 · 98ms');
    expect(activeWsCtrlHtml).toContain('console.typesafe.ai');
    expect(activeWsCtrlHtml).toContain('placeholder="ts_... or sk-or-..."');

    // 6d. DPI work-area height clamp across popovers on constrained displays
    for (const pop of ['controls', 'watchtower', 'receipts', 'flight-rack'] as const) {
      harness.view.barPopover = pop;
      harness.view.barMode = pop === 'receipts' || pop === 'flight-rack' ? 'wingsuit' : 'ticker';
      const clamped = computeBarSize(harness.view, 420, 260);
      expect(clamped.width).toBe(444);
      expect(clamped.height).toBeLessThanOrEqual(260);
    }
  });

  it('maintains Light Mode parity and strict XSS escaping across all Pack A & Jev surfaces', () => {
    const xss = '<script>alert("xss")</script>';
    const harness = new FakeNativeHarness(
      {
        barMode: 'wingsuit',
        barPopover: 'receipts',
        jevTestResult: { ok: false, model: null, endpoint: null, latencyMs: 0, error: xss },
      },
      {
        lastLatency: { micOpenMs: 10, transcribeMs: 20, pasteMs: 5, totalMs: 35, hint: xss },
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          attentionAgents: 0,
          undoDepth: 1,
          receipts: [
            { id: 'x1', summary: xss, targetApp: xss, atMs: FIXTURE_NOW, reversible: true, route: 'planner' },
          ],
        },
      },
    );
    const rcptHtml = harness.render();
    expect(rcptHtml).not.toContain('<script>');
    expect(rcptHtml).toContain('&lt;script&gt;');

    harness.view.barPopover = 'controls';
    harness.view.controlsTab = 'voice';
    const voiceHtml = harness.render();
    expect(voiceHtml).not.toContain('<script>');
    expect(voiceHtml).toContain('&lt;script&gt;');

    harness.view.controlsTab = 'wingsuit';
    const wsHtml = harness.render();
    expect(wsHtml).not.toContain('<script>');
    expect(wsHtml).toContain('&lt;script&gt;');

    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toContain(":root[data-mini-mode='light'] .bar-private-pill");
    expect(css).toContain(":root[data-mini-mode='light'] .wt-triage");
    expect(css).toContain(":root[data-mini-mode='light'] .rcpt-row");
    expect(css).toContain(":root[data-mini-mode='light'] .ctrl-row.is-latency");
    expect(css).toContain(":root[data-mini-mode='light'] .clip-pin-btn");
  });
});
