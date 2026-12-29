// SPDX-License-Identifier: MPL-2.0
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { WingsuitState } from './contracts/ipc';
import { BOARDS, FIXTURE_NOW } from './fixtures';
import { renderApp } from './ui/app';
import { renderWingsuit } from './ui/wingsuit';

function sampleWingsuit(overrides: Partial<WingsuitState> = {}): WingsuitState {
  return {
    protocol: 'wingsuit.v1',
    mode: 'background',
    targetScope: 'ai-fleet',
    privateApp: null,
    providerSpec: 'cli:claude',
    providerLabel: 'CLI · claude',
    egressRecipient: 'Local CLI (claude)',
    localOnly: false,
    disclosureAccepted: false,
    livePhase: 'off',
    owner: 'this-app',
    ownerLabel: 'Automater Mini',
    canTakeOver: false,
    detectedClis: { claude: true, codex: true, ollama: true },
    attentionAgents: 1,
    bossDots: [
      {
        sessionId: 'claude-1',
        provider: 'claude',
        title: 'payments-api',
        workspace: '/repo',
        state: 'waiting',
        prompt: 'Allow cargo test?',
        targetHost: null,
        updatedAtMs: 100,
      },
    ],
    supervisorPolicy: 'notify-and-ask',
    recentTasks: [
      {
        id: 'ws-1',
        utterance: 'scroll down',
        mode: 'background',
        usedInstant: true,
        usedRoutine: null,
        stepCount: 1,
        totalMs: 1.2,
        answer: null,
        awaitingConfirm: null,
        completed: true,
      },
    ],
    routines: [],
    undoDepth: 1,
    ready: true,
    readinessProblems: [],
    ...overrides,
  };
}

describe('Wingsuit tab in Automater Mini', () => {
  it('keeps Mini and overlay commands in sync with the standalone native host', () => {
    const names = (path: string, pattern: RegExp) =>
      Array.from(readFileSync(new URL(path, import.meta.url), 'utf8').matchAll(pattern), match => match[1]).sort();
    const registered = names('../src-tauri/src/lib.rs', /commands::(mini_wingsuit_\w+)\b/g);
    const implemented = names('../src-tauri/src/commands.rs', /pub (?:async )?fn (mini_wingsuit_\w+)\b/g);
    const contract = names('./contracts/ipc.ts', /^\s*(mini_wingsuit_\w+):/gm);
    expect(registered).toEqual(implemented);
    expect(contract).toEqual(registered);
    expect(registered).toEqual(expect.arrayContaining([
      'mini_wingsuit_run', 'mini_wingsuit_voice_start', 'mini_wingsuit_take_over',
      'mini_wingsuit_overlay_ready', 'mini_wingsuit_overlay_hide',
    ]));
    for (const entry of ['./main.ts', './overlay.ts']) {
      for (const command of names(entry, /['"](mini_wingsuit_\w+)['"]/g)) {
        expect(registered).toContain(command);
      }
    }
  });

  it('leaves the keyboard to the app behind when it folds up for an order', () => {
    const main = readFileSync(new URL('./main.ts', import.meta.url), 'utf8');
    const order = main.slice(main.indexOf('view.wingsuitBusy = true;'), main.indexOf("void run('mini_wingsuit_run', { utterance })"));
    expect(order).toContain('returnToStrip(false, false)');
    expect(main).toContain("barActivity(keyboard ? 'compact' : 'leave', keyboard ? 'strip-menu' : undefined)");
  });

  it('renders disclosure, 4 modes, Boss AI Watchtower dots, and Undo controls', () => {
    const state = { ...BOARDS.Main.state, wingsuit: sampleWingsuit() };
    const html = renderApp({
      state,
      history: BOARDS.Main.history,
      agents: [],
      tab: 'wingsuit',
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
    });
    expect(html).toContain('id="tab-wingsuit"');
    expect(html).toContain('What leaves your computer');
    expect(html).toContain('Local CLI (claude)');
    expect(html).toContain('Your AI Sessions');
    expect(html).toContain('payments-api');
    expect(html).toContain('Undo (1)');
    expect(html).toContain('Instant');
    expect(html).toContain('Recent actions');
    expect(html).toContain('Tap to talk');
  });

  it('renders live listening voice stage with transcript and cancel control', () => {
    const state = {
      ...BOARDS.Main.state,
      wingsuit: sampleWingsuit({
        disclosureAccepted: true,
        voicePhase: 'listening',
        voiceTranscript: 'scroll down',
        voiceLevel: 0.72,
        voiceElapsedMs: 2400,
      }),
    };
    const html = renderWingsuit(state);
    expect(html).toContain('Listening… tap to send');
    expect(html).toContain('scroll down');
    expect(html).toContain('data-action="wingsuit-voice-cancel"');
  });

  it('shows amber attention line and chevron pip on the Horizon Drift floating strip', () => {
    // Default Option A v13 renders amber approval line + Approve pill + spinning caret
    const html = renderApp({
      state: BOARDS.StripHome.state,
      history: [],
      agents: [],
      tab: 'voice',
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
    });
    expect(html).toContain('data-action="hd-toggle-expand"');
    expect(html).toContain('is-v13-amber');
    expect(html).toContain('<strong>payments-api</strong> · Allow cargo test?');
    expect(html).toContain('>Approve<');

    // Legacy Hybrid layout preserves amber chevron pip
    const hybridHtml = renderApp({
      state: {
        ...BOARDS.StripHome.state,
        settings: { ...BOARDS.StripHome.state.settings, barLayout: 'hybrid' },
      },
      history: [],
      agents: [],
      tab: 'voice',
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
    });
    expect(hybridHtml).toContain('class="hd-amber-pip"');
    expect(hybridHtml).toContain('payments-api · Allow cargo test?');
  });

  it('shows Lite standby card with Take over when foreign owner holds seat', () => {
    const state = {
      ...BOARDS.Main.state,
      wingsuit: sampleWingsuit({
        owner: 'foreign',
        ownerLabel: 'Automater Lite',
        canTakeOver: true,
        disclosureAccepted: true,
      }),
    };
    const html = renderWingsuit(state);
    expect(html).toContain('Handled by Automater Lite');
    expect(html).toContain('data-action="wingsuit-take-over"');
    expect(html).not.toContain('What leaves your computer');
  });

  it('escapes untrusted Boss prompts and task utterances', () => {
    const state = {
      ...BOARDS.Main.state,
      wingsuit: sampleWingsuit({
        bossDots: [
          {
            sessionId: 'x',
            provider: 'claude',
            title: '<script>alert(1)</script>',
            workspace: null,
            state: 'blocked',
            prompt: '<img src=x onerror=alert(2)>',
            targetHost: null,
            updatedAtMs: 1,
          },
        ],
      }),
    };
    const html = renderWingsuit(state);
    expect(html).not.toContain('<script>');
    expect(html).not.toContain('<img src=x');
    expect(html).toContain('&lt;script&gt;');
  });

  it('renders Confirm Action banner, Test overlay chip, Watchtower refresh, and configured API providers in Options', () => {
    const state = {
      ...BOARDS.Main.state,
      wingsuit: sampleWingsuit({
        disclosureAccepted: true,
        pendingConfirm: 'Press { chord: "ctrl+w" }',
        configuredApiProviders: [{ spec: 'openai:gpt-4o', label: 'OpenAI · gpt-4o' }],
      }),
    };
    const html = renderWingsuit(state, '', false, true, null);
    expect(html).toContain('Confirm before Wingsuit acts');
    expect(html).toContain('data-action="wingsuit-confirm"');
    expect(html).toContain('data-action="wingsuit-reject"');
    expect(html).not.toContain('data-action="wingsuit-accessibility"');
    const silent = { ...state, wingsuit: { ...state.wingsuit, accessibilityOn: false } };
    expect(renderWingsuit(silent, '', false, true, null)).toContain('data-action="wingsuit-accessibility"');
    expect(html).toContain('Test overlay');
    expect(html).toContain('data-action="wingsuit-refresh-watchtower"');
    expect(html).toContain('OpenAI · gpt-4o');
    expect(html).toContain('Speak answers aloud');
    expect(html).toContain('id="wingsuit-key-input"');
  });

  it('shows Go Live button when a Live key is available, and Live Flight Card when active', () => {
    const withKey = {
      ...BOARDS.Main.state,
      wingsuit: sampleWingsuit({
        disclosureAccepted: true,
        hasLiveKey: true,
        savedKeyVendors: ['gemini'],
      }),
    };
    const idleHtml = renderWingsuit(withKey, '', false, true, null);
    expect(idleHtml).toContain('Go Live');
    expect(idleHtml).toContain('Gemini ✓');
    expect(idleHtml).not.toContain('sk-');

    const active = {
      ...BOARDS.Main.state,
      wingsuit: sampleWingsuit({
        disclosureAccepted: true,
        hasLiveKey: true,
        livePhase: 'listening',
        liveProviderLabel: 'Live · Gemini (Realtime)',
      }),
    };
    const liveHtml = renderWingsuit(active);
    expect(liveHtml).toContain('Live · Gemini (Realtime)');
    expect(liveHtml).toContain('End Live');

    const stripHtml = renderApp({
      state: {
        ...BOARDS.StripHome.state,
        wingsuit: active.wingsuit,
      },
      history: [],
      agents: [],
      tab: 'wingsuit',
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
    });
    expect(stripHtml).toContain('class="v13-wave is-green"');
    expect(stripHtml).toContain('Listening live…');
    expect(stripHtml).toContain('data-action="v13-nav-mode" data-value="control"');

    const hybridStripHtml = renderApp({
      state: {
        ...BOARDS.StripHome.state,
        settings: { ...BOARDS.StripHome.state.settings, barLayout: 'hybrid' },
        wingsuit: active.wingsuit,
      },
      history: [],
      agents: [],
      tab: 'wingsuit',
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
    });
    expect(hybridStripHtml).toContain('class="hd-wave"');
    expect(hybridStripHtml).toContain('class="hd-live-tag"');
    expect(hybridStripHtml).toContain('Listening live…');
    expect(hybridStripHtml).toContain('End Live');
    expect(hybridStripHtml).toContain('data-action="wingsuit-stop"');
  });

  it('surfaces Go Live in Horizon Drift expanded deck, Live voice engine in Settings, and Official Automater Fast credits', () => {
    const expandedHtml = renderApp({
      state: {
        ...BOARDS.StripHome.state,
        wingsuit: sampleWingsuit({
          disclosureAccepted: true,
          providerSpec: 'cli:codex',
          providerLabel: 'CLI · codex',
          localOnly: false,
          hasLiveKey: true,
          liveVoiceMode: 'auto',
          liveEffectiveLabel: 'Gemini Live 1 + codex',
          liveReadyVendors: ['gemini', 'openai'],
          savedKeyVendors: ['gemini', 'openai'],
        }),
      },
      history: [],
      agents: [],
      tab: 'wingsuit',
      hdExpanded: true,
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
    });
    expect(expandedHtml).toContain('data-action="wingsuit-toggle-live"');
    expect(expandedHtml).toContain('Go Live');
    expect(expandedHtml).toContain('Gemini Live 1 + codex');

    // Settings -> Wingsuit tab displays Live voice engine selector & keys summary.
    const settingsHtml = renderApp({
      state: {
        ...BOARDS.StripHome.state,
        wingsuit: sampleWingsuit({
          disclosureAccepted: true,
          providerSpec: 'cli:codex',
          providerLabel: 'CLI · codex',
          localOnly: false,
          hasLiveKey: true,
          liveVoiceMode: 'gemini-duplex',
          liveEffectiveLabel: 'Gemini Duplex + codex',
          liveReadyVendors: ['gemini', 'openai'],
          savedKeyVendors: ['gemini', 'openai'],
        }),
      },
      history: [],
      agents: [],
      tab: 'wingsuit',
      windowKind: 'settings',
      controlsTab: 'wingsuit',
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
    });
    expect(settingsHtml).toContain('data-action="wingsuit-live-voice-mode"');
    expect(settingsHtml).toContain('Gemini Live 1');
    expect(settingsHtml).toContain('Gemini Duplex');
    expect(settingsHtml).toContain('GPT Realtime 2.1');
    expect(settingsHtml).toContain('Hands-Free CLI');
    expect(settingsHtml).toContain('Gemini Duplex + codex');
    expect(settingsHtml).toContain('Keys: Gemini, OpenAI');

    // Official Automater Fast signed-out shows Free credits CTA; signed-in with >=20 credits wires Direct voice.
    const hostedOut = renderApp({
      state: {
        ...BOARDS.StripHome.state,
        official: true,
        wingsuit: sampleWingsuit({
          disclosureAccepted: true,
          providerSpec: 'automater:fast',
          providerLabel: 'Automater Fast',
          localOnly: false,
          hosted: {
            connected: false,
            codeSent: false,
            credits: null,
            included: null,
            ready: false,
            audioAllowed: false,
            lastModelMs: null,
            lastCost: null,
            error: null,
          },
        }),
      },
      history: [],
      agents: [],
      tab: 'wingsuit',
      hdExpanded: true,
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
    });
    expect(hostedOut).toContain('Free credits');

    const hostedReady = renderApp({
      state: {
        ...BOARDS.StripHome.state,
        official: true,
        wingsuit: sampleWingsuit({
          disclosureAccepted: true,
          providerSpec: 'automater:fast',
          providerLabel: 'Automater Fast',
          localOnly: false,
          hosted: {
            connected: true,
            codeSent: false,
            credits: 40,
            included: 40,
            ready: true,
            audioAllowed: true,
            lastModelMs: null,
            lastCost: null,
            error: null,
          },
        }),
      },
      history: [],
      agents: [],
      tab: 'wingsuit',
      hdExpanded: true,
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
    });
    expect(hostedReady).toContain('data-action="mini-hosted-direct"');
    expect(hostedReady).toContain('Go Live');
  });
});

describe('Automater Fast in official Mini', () => {
  const ws = sampleWingsuit({
    providerSpec: 'automater:fast', providerLabel: 'Automater Fast', egressRecipient: 'Automater',
    hosted: { connected: false, codeSent: false, credits: null, included: null,
      ready: false, lastModelMs: null, lastCost: null, error: null },
  });
  it('keeps local and BYOK selections independent of account features', () => {
    const community = renderWingsuit({ ...BOARDS.Main.state, official: false, wingsuit: sampleWingsuit() }, '', false, true);
    expect(community).not.toContain('mini-hosted-');
    expect(community).not.toContain('automater:fast');
    expect(community).toContain('fake:demo');
  });
  it('makes the data boundary and optional sign-in visible before voice', () => {
    const html = renderWingsuit({ ...BOARDS.Main.state, wingsuit: ws });
    expect(html).toContain('mini-hosted-send');
    expect(html).toContain('visible control labels');
    expect(html).not.toContain('mini-hosted-direct');
    expect(html).not.toContain('Screenshots are sent');
  });
  it('shows both voice paths and blocks the hold without sufficient credits', () => {
    const render = (credits: number) => renderWingsuit({ ...BOARDS.Main.state, wingsuit: {
      ...ws, disclosureAccepted: true, hosted: { ...ws.hosted!, connected: true, ready: true, audioAllowed: true, credits, included: 5 },
    } });
    expect(render(22)).toContain('mini-hosted-hybrid');
    expect(render(22)).toContain('mini-hosted-direct">');
    expect(render(19.999)).toContain('mini-hosted-direct" disabled');
    expect(render(19.999)).toContain((19.999).toLocaleString() + ' credits');
    expect(render(19)).toContain('mini-hosted-direct" disabled');
    expect(render(19)).toContain('mini-hosted-billing');
  });
});
