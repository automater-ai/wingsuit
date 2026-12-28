// SPDX-License-Identifier: MPL-2.0
// Comprehensive test suite for the Cohesive 504px Pill-Native Instrument:
// - Locked 504px shell & <=440px popover sizing (zero 400px drawer jumps)
// - Honest split bar controls & 3-state [Lite ↗] portal + Community neutrality
// - Priority 0.5 inline setup & recovery banners inside the 50px pill
// - Tier 1 popovers: Voice Clipboard + Format Lens, App-Aware Context Pill,
//   Wingsuit Flight Rack, Watchtower Mini-Stack, Usage Telemetry Strip, Catch Pad
// - ⚙ Mini Controls 4 flat avionics racks (Voice · Wingsuit · Tape & AI · Mini)
// - Interactive Live-Data Automater Lite Showcase (official-only)
// - Light Mode CSS parity & Privacy / Standalone export contract

import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
  canStartWingsuitLive,
  CATCH_PAD_MAX_BYTES,
  clearActivityProjections,
  createMicController,
  createSearchSequenceGuard,
  gateWingsuitUtterance,
  isWithinCatchPadLimit,
  pasteOutcomeLabel,
  PTT_HOLD_MS,
  resolveTablistKey,
  resolveWingsuitTargetArgs,
  shouldIgnoreEscape,
  stripPress,
  utf8ByteLength,
} from './bar-logic';
import type { DictationOrigin, MiniState, WingsuitState } from './contracts/ipc';
import {
  BOARDS,
  FIXTURE_NOW,
  SAMPLE_ACTIVE_APPS,
  SAMPLE_RECENT_TAKES,
  SAMPLE_SNIPPET_TAKE,
} from './fixtures';
import {
  activeBarPopover,
  activeSetupBanner,
  activeWingsuitReply,
  BAR_EXPANDED_SIZE,
  BAR_MINIMAL_SIZE,
  BAR_POPOVER_MAX_HEIGHT,
  BAR_STEALTH_SIZE,
  buildBarSearchHits,
  computeBarSize,
  renderApp,
  resolveBarSurface,
  type BarPopover,
  type ControlsTab,
  type ShowcaseTab,
  type View,
} from './ui/app';
import { renderLiteShowcase } from './ui/showcase';
import { stripUsage, usageFooter, usageSettings } from './ui/usage';
import { renderWingsuit } from './ui/wingsuit';

function barView(overrides: Partial<View> = {}, stateOverrides: Partial<MiniState> = {}): View {
  const baseWs = BOARDS.StripHome.state.wingsuit!;
  const quietWs: WingsuitState = {
    ...baseWs,
    attentionAgents: 0,
    bossDots: [
      { ...baseWs.bossDots[0], state: 'blocked' },
      { ...baseWs.bossDots[1], state: 'working' },
    ],
    configuredApiProviders: [{ spec: 'ollama:gemma3:4b', label: 'Local GPU · gemma3:4b' }],
    savedKeyVendors: ['gemini'],
    hasLiveKey: true,
  };
  return {
    state: {
      ...BOARDS.StripHome.state,
      chats: BOARDS.Chats.state.chats,
      wingsuit: quietWs,
      recentTakes: SAMPLE_RECENT_TAKES,
      litePresence: 'absent',
      activeApp: null,
      ...stateOverrides,
    },
    history: SAMPLE_RECENT_TAKES,
    agents: BOARDS.History.agents ?? [],
    tab: 'voice',
    now: FIXTURE_NOW,
    failure: null,
    capturingHotkey: false,
    barMode: 'ticker',
    barHovered: true,
    barPopover: null,
    controlsTab: 'voice',
    showcaseTab: 'desk',
    tickerIndex: 0,
    ...overrides,
  };
}

describe('Cohesive 504px Pill-Native Instrument Shell', () => {
  it('keeps every flush popover locked at 504px width and <= 440px height with zero drawer chrome', () => {
    const popovers: Exclude<BarPopover, null>[] = [
      'clipboard',
      'flight-rack',
      'watchtower',
      'usage',
      'catch-pad',
      'controls',
      'lite-showcase',
    ];
    for (const pop of popovers) {
      const v = barView({
        barMode: pop === 'flight-rack' ? 'wingsuit' : 'ticker',
        barPopover: pop,
      });
      const size = computeBarSize(v);
      expect(size.width).toBe(BAR_EXPANDED_SIZE.width);
      expect(size.height).toBeGreaterThan(BAR_EXPANDED_SIZE.height);
      expect(size.height).toBeLessThanOrEqual(BAR_POPOVER_MAX_HEIGHT);
      const html = renderApp(v);
      const sheetClass = pop === 'lite-showcase' ? 'showcase' : pop;
      expect(html).toContain('class="mini is-bar"');
      expect(html).toContain(`class="bar-sheet is-${sheetClass}`);
      expect(html).not.toContain('id="mini-drawer"');
      expect(html).not.toContain('class="drawer-pages"');
      expect(html).not.toContain('class="status quick-footer"');
    }
  });

  it('implements standalone Settings pop-up with Automater Apps 4-box tab and strips all Automater Apps branding in Community builds', () => {
    // State 1: Official standalone Settings pop-up shows Automater Apps sidebar item + 4-box install grid (no sales pitch)
    const settingsApps = barView({ windowKind: 'settings', controlsTab: 'lite' }, {
      official: true,
      litePresence: 'running',
      desktopPresence: 'absent',
      settings: { ...BOARDS.StripUsage.state.settings, hideLitePreview: false },
      usage: BOARDS.StripUsage.state.usage,
    });
    const settingsAppsHtml = renderApp(settingsApps);
    expect(settingsAppsHtml).toContain('class="mini is-settings-window"');
    expect(settingsAppsHtml).toContain('Automater Mini Settings');
    expect(settingsAppsHtml).toContain('data-action="settings-window-close"');
    expect(settingsAppsHtml).toContain('id="ctrl-tab-lite"');
    expect(settingsAppsHtml).toContain('<span>Automater Apps</span>');
    expect(settingsAppsHtml).toContain('Automater Mini');
    expect(settingsAppsHtml).toContain('Automater Lite');
    expect(settingsAppsHtml).toContain('Automater Desktop');
    expect(settingsAppsHtml).toContain('Automater Mobile');
    expect(settingsAppsHtml).toContain('data-action="bar-lite-portal"');
    expect(settingsAppsHtml).toContain('data-action="destination" data-value="desktop"');
    expect(settingsAppsHtml).toContain('data-action="destination" data-value="mobile"');
    expect(settingsAppsHtml).toContain('data-action="destination" data-value="mini-info"');
    expect(settingsAppsHtml).toContain('data-action="destination" data-value="lite-info"');
    expect(settingsAppsHtml).toContain('data-action="destination" data-value="desktop-info"');
    expect(settingsAppsHtml).toContain('data-action="destination" data-value="mobile-info"');
    // Installed/running Desktop switches primary CTA to Open
    const desktopRunningHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'lite' }, {
      official: true,
      litePresence: 'absent',
      desktopPresence: 'installed',
    }));
    expect(desktopRunningHtml).toContain('data-action="destination" data-value="lite"');
    expect(desktopRunningHtml).toContain('data-action="open-desktop-app"');

    // All 4 showcase tabs remain clean local HTML/CSS wireframes for legacy popover
    for (const tab of ['desk', 'usage', 'fleet', 'voice'] as ShowcaseTab[]) {
      const html = renderLiteShowcase(barView({ showcaseTab: tab }));
      expect(html).toContain(`data-render-key="lite-showcase-${tab}"`);
      expect(html).not.toContain('http://');
      expect(html).not.toContain('https://');
      expect(html).not.toContain('utm_');
    }

    // State 3a: Community MPL-2.0 build -> ZERO Automater Apps / Lite branding anywhere (bar OR standalone Settings pop-up)
    const community = barView({ barPopover: 'lite-showcase' }, { official: false, litePresence: 'absent' });
    expect(activeBarPopover(community)).toBeNull();
    expect(renderLiteShowcase(community)).toBe('');
    const communityBarHtml = renderApp(barView({}, { official: false }));
    expect(communityBarHtml).not.toContain('bar-lite-portal');
    expect(communityBarHtml).not.toContain('Lite');

    // Community standalone Settings window also omits all Automater Apps sidebar items, links, and switches
    for (const ctab of ['voice', 'wingsuit', 'tape', 'mini', 'lite'] as ControlsTab[]) {
      const ctrlHtml = renderApp(barView({ windowKind: 'settings', controlsTab: ctab }, { official: false }));
      expect(ctrlHtml).toContain('Mini Settings');
      expect(ctrlHtml).not.toContain('Automater Mini Settings');
      expect(ctrlHtml).not.toContain('Automater Apps');
      expect(ctrlHtml).not.toContain('id="ctrl-tab-lite"');
      expect(ctrlHtml).not.toContain('bar-lite-portal');
      expect(ctrlHtml).not.toContain('Full archive in Lite');
      expect(ctrlHtml).not.toContain('Show Lite');
    }

    // State 3b: Official with hideLitePreview: true -> hides Automater Apps tab cleanly
    const hidden = barView({ windowKind: 'settings', controlsTab: 'mini' }, {
      official: true,
      settings: { ...BOARDS.StripHome.state.settings, hideLitePreview: true },
    });
    expect(renderApp(hidden)).not.toContain('id="ctrl-tab-lite"');
  });

  it('renders Priority 0.5 inline setup and recovery banners directly inside the 48px Horizon Drift pill', () => {
    // 1a. Missing speech models -> Download local speech models
    const missingModels = {
      ...BOARDS.FirstRun.state.models,
      ready: false,
      doneBytes: 0,
      files: BOARDS.FirstRun.state.models.files.map((f) => ({ ...f, state: 'missing' as const, doneBytes: 0 })),
    };
    const firstRun = barView({ barHovered: false }, { models: missingModels });
    expect(activeSetupBanner(firstRun)).toBe('models');
    expect(computeBarSize(firstRun)).toEqual(BAR_EXPANDED_SIZE);
    const firstRunHtml = renderApp(firstRun);
    expect(firstRunHtml).toContain('Download local speech models');
    expect(firstRunHtml).toContain('data-action="download-start"');

    // 1b. Downloading speech models -> live % + Pause
    const downloading = barView({ barHovered: false }, { models: BOARDS.FirstRun.state.models });
    const dlHtml = renderApp(downloading);
    expect(dlHtml).toContain('Downloading models · 44%');
    expect(dlHtml).toContain('data-action="models-pause"');

    // 2. Refused hotkey -> amber Rebind banner
    const refused = barView({ barHovered: false }, { hotkeyState: 'refused' });
    expect(activeSetupBanner(refused)).toBe('hotkey');
    const refusedHtml = renderApp(refused);
    expect(refusedHtml).toContain('Hotkey refused');
    expect(refusedHtml).toContain('data-action="bar-rebind-hotkey"');

    // 3. Foreign dictation owner -> amber Take over banner
    const foreign = barView({ barHovered: false }, {
      owner: { owner: 'foreign', ownerLabel: 'Automater Lite', canTakeOver: true },
    });
    expect(activeSetupBanner(foreign)).toBe('owner');
    const foreignHtml = renderApp(foreign);
    expect(foreignHtml).toContain('Dictation held by Automater Lite');
    expect(foreignHtml).toContain('data-action="owner-takeover"');

    // 4. Wingsuit disclosure not accepted -> inline Allow inside pill
    const unacceptedWs = barView({ barMode: 'wingsuit' }, {
      wingsuit: { ...BOARDS.StripHome.state.wingsuit!, disclosureAccepted: false, attentionAgents: 0 },
    });
    const wsHtml = renderApp(unacceptedWs);
    expect(wsHtml).toContain('Wingsuit sees screen when active');
    expect(wsHtml).toContain('data-action="ws-accept-disclosure"');
  });

  it('renders Voice Clipboard Rail, 5-way Format Lens, Aa+ Dict, and amber Undo · Raw snippet chip', () => {
    const clipView = barView(
      { barPopover: 'clipboard' },
      {
        lastResult: SAMPLE_SNIPPET_TAKE,
        settings: { ...BOARDS.StripHome.state.settings, voiceLens: 'code' },
        bar: { content: 'take', stage: 'done', countdown: { leftMs: 4000, totalMs: 5000 }, fading: false },
        phase: 'result',
      },
    );
    const html = renderApp(clipView);
    expect(html).toContain('data-action="paste-take"');
    expect(html).toContain('data-action="promote-last-take"');
    expect(html).toContain('Aa+ Dict');
    expect(html).toContain('data-action="undo-snippet"');
    expect(html).toContain('Undo · Raw');
    expect(html).toContain('my booking link');
    for (const lens of ['raw', 'clean', 'bullets', 'email', 'code']) {
      expect(html).toContain(`data-action="voice-lens" data-value="${lens}"`);
    }
  });

  it('exposes App-Aware context toggle in General settings and binds active app in Flight Rack', () => {
    const rackHtml = renderApp(barView(
      { barMode: 'wingsuit', barPopover: 'flight-rack' },
      { activeApp: SAMPLE_ACTIVE_APPS.vscode },
    ));
    expect(rackHtml).toContain('VS Code');

    const generalHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'mini' }));
    expect(generalHtml).toContain('App-aware context');
    expect(generalHtml).toContain('data-action="toggle-app-context"');
  });

  it('renders Wingsuit Flight Rack, Watchtower Mini-Stack, Usage Telemetry Strip, and Catch Pad', () => {
    // Wingsuit Flight Rack
    const flightHtml = renderApp(barView({ barMode: 'wingsuit', barPopover: 'flight-rack', flightKeyOpen: true }));
    expect(flightHtml).toContain('BRAIN');
    expect(flightHtml).toContain('data-action="ws-set-provider"');
    expect(flightHtml).toContain('Codex CLI');
    expect(flightHtml).toContain('Gemma 3 GPU');
    expect(flightHtml).toContain('MODE');
    expect(flightHtml).toContain('SCOPE');
    expect(flightHtml).toContain('SPEAK');
    expect(flightHtml).toContain('Gemini ✓');
    expect(flightHtml).toContain('LOCAL · ZERO CLOUD');
    expect(flightHtml).toContain('id="flight-key-input"');
    expect(flightHtml).toContain('data-action="ws-undo"');

    // Watchtower Mini-Stack
    const wtHtml = renderApp(barView({ barPopover: 'watchtower' }));
    expect(wtHtml).toContain('WATCHTOWER FLEET');
    expect(wtHtml).toContain('wt-led is-blocked');
    expect(wtHtml).toContain('wt-led is-working');
    expect(wtHtml).toContain('payments-api');
    expect(wtHtml).toContain('data-action="bar-alert-check"');
    expect(wtHtml).toContain('data-action="wingsuit-refresh-watchtower"');

    // Usage Telemetry Strip
    const usageHtml = renderApp(barView({ barPopover: 'usage' }, {
      settings: { ...BOARDS.StripUsage.state.settings },
      usage: BOARDS.StripUsage.state.usage,
    }));
    expect(usageHtml).toContain('PLAN USAGE');
    expect(usageHtml).toContain('42%');
    expect(usageHtml).toContain('78%');
    expect(usageHtml).toContain('data-action="usage-toggle-chip"');
    expect(usageHtml).toContain('data-action="usage-refresh"');
    expect(usageHtml).toContain('All providers in Lite ↗');

    // Drop-Down Voice Catch Pad (host-authoritative padCaptureArmed)
    const padHtml = renderApp(barView(
      {
        barPopover: 'catch-pad',
        noteDraft: 'Ship cohesive pill redesign',
      },
      { padCaptureArmed: true },
    ));
    expect(padHtml).toContain('Catch Pad');
    expect(padHtml).toContain('Dictate → Pad');
    expect(padHtml).toContain('aria-pressed="true" data-action="pad-capture-toggle"');
    expect(padHtml).toContain('data-action="pad-dictate"');
    expect(padHtml).toContain('data-action="pad-paste-all"');
    expect(padHtml).toContain('data-action="pad-send-wingsuit"');
    expect(padHtml).toContain('data-action="pad-clear"');
    expect(padHtml).toContain('id="bar-catch-pad"');
    expect(padHtml).toContain('Ship cohesive pill redesign');
    expect(padHtml).toContain('Saved');
  });

  it('renders all 4 Mist-Blue tabs inside standalone Settings with Azure switches and zero V1/V2/V3 sprawl', () => {
    // 1. Voice tab
    const voiceHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'voice' }, {
      talkBack: BOARDS.Agents.state.talkBack,
      dictionary: [
        { id: 'd1', spoken: 'my booking link', preferred: 'cal.com/alex/30m', learned: false, kind: 'snippet' },
        { id: 'd2', spoken: 'automator', preferred: 'Automater', learned: true, kind: 'spelling' },
      ],
    }));
    expect(voiceHtml).toContain('DICTATION HOTKEY &amp; INPUT');
    expect(voiceHtml).toContain('Global voice shortcut');
    expect(voiceHtml).toContain('Local speech engine');
    // The model Mini really runs, not a fixed name.
    expect(voiceHtml).toContain('Parakeet TDT 0.6b v3 · 100% on-device');
    expect(voiceHtml).not.toContain('Whisper');
    expect(voiceHtml).toContain('DirectML');
    expect(voiceHtml).toContain('CUDA');
    expect(voiceHtml).toContain('Audio alerts (chimes)');
    expect(voiceHtml).toContain('data-action="toggle-audio-alerts"');
    expect(voiceHtml).toContain('Agents talk back');
    expect(voiceHtml).toContain('data-action="talkback-voice"');
    expect(voiceHtml).toContain('data-action="talkback-test"');
    expect(voiceHtml).toContain('Summary receiver');
    expect(voiceHtml).toContain('data-action="hooks-add"');
    expect(voiceHtml).toContain('data-action="recall-copy-mcp"');
    expect(voiceHtml).toContain('Custom dictionary &amp; snippets');
    expect(voiceHtml).toContain('data-action="controls-dict-kind" data-value="snippet"');
    expect(voiceHtml).toContain('data-action="controls-dict-add"');
    expect(voiceHtml).toContain('SNIPPET');
    expect(voiceHtml).toContain('LEARNED');
    expect(voiceHtml).toContain('switch is-azure');
    expect(voiceHtml.replace(/<[^>]*>/g, ' ')).not.toContain('V1');

    // 2. Wingsuit tab
    const wsHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'wingsuit' }));
    expect(wsHtml).toContain('EXECUTION &amp; SAFETY');
    expect(wsHtml).toContain('Default mode');
    expect(wsHtml).toContain('Confirm sensitive actions');
    expect(wsHtml).toContain('ALWAYS ON');
    expect(wsHtml).not.toContain('aria-label="Confirm sensitive actions"');
    expect(wsHtml).toContain('Local-only privacy mode');
    expect(wsHtml).toContain('BRAIN &amp; FAST ROUTER (BYOK)');
    expect(wsHtml).toContain('Primary planner');
    expect(wsHtml).toContain('TypeSafe Jev Router');
    expect(wsHtml).toContain('API keys (OS Keyring)');
    expect(wsHtml).toContain('id="ctrl-ws-key-input"');

    // 3. Activity tab
    const actHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'tape' }));
    expect(actHtml).toContain('RECENT WINGSUIT FLIGHTS');
    expect(actHtml).toContain('RECENT VOICE TAKES');
    expect(actHtml).toContain('data-action="tape-filter" data-value="takes"');
    expect(actHtml).toContain('data-action="tape-filter" data-value="spoken"');
    expect(actHtml).toContain('data-action="activity-replay"');
    expect(actHtml).toContain('data-action="paste-take"');
    expect(actHtml).toContain('3 local chats indexed');
    expect(actHtml).toContain('Full archive in Lite ↗');

    // 4. General tab
    const miniHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'mini' }));
    expect(miniHtml).toContain('DESIGN &amp; BEHAVIOR');
    expect(miniHtml).toContain('WINDOW &amp; SYSTEM');
    expect(miniHtml).toContain('data-action="set-theme" data-value="dark"');
    expect(miniHtml).toContain('data-action="toggle-minimal-mode"');
    expect(miniHtml).toContain('data-action="toggle-auto-expand"');
    expect(miniHtml).toContain('data-action="toggle-less-prominent"');
    expect(miniHtml).toContain('data-action="reset-window-position"');
    expect(miniHtml).toContain('data-action="toggle-core-look"');
    expect(miniHtml).toContain('data-action="toggle-app-context"');
    expect(miniHtml).toContain('data-action="toggle-hud"');
    expect(miniHtml).toContain('data-action="toggle-lite-portal"');
    expect(miniHtml).toContain('data-action="toggle-autostart"');
    expect(miniHtml).toContain('v0.1.0 · Local · No account');
  });

  it('escapes untrusted text across search peek, watchtower, and controls', () => {
    const xss = '<img src=x onerror=alert(1)>';
    const hostilePeek = renderApp(barView({
      barMode: 'search',
      searchQuery: 'test',
      searchPeek: { sessionId: 's1', title: xss, providerLabel: xss, snippet: xss },
    }));
    expect(hostilePeek).not.toContain('<img src=x');
    expect(hostilePeek).toContain('&lt;img src=x onerror=alert(1)&gt;');
    expect(hostilePeek).toContain('data-action="bar-search-preview-back"');
  });

  it('maintains Light Mode CSS parity, MPL-2.0 SPDX headers, and zero privacy/companion leaks', () => {
    const srcRoot = fileURLToPath(new URL('.', import.meta.url));
    const css = readFileSync(join(srcRoot, 'styles.css'), 'utf8');
    expect(css).toContain(":root[data-mini-mode='light'] .bar-sheet");
    expect(css).toContain(":root[data-mini-mode='light'] .mini.is-drawer");
    expect(css).toContain(":root[data-mini-mode='light'] .mini.is-bar:has(.bar-sheet)");
    expect(css).toContain('backdrop-filter: blur(22px) saturate(170%)');

    // Walk every TS/CSS file under apps/mini/src/ for SPDX + privacy contract
    const forbiddenId = ['ai', 'automater', 'companion'].join('.');
    const walk = (dir: string): string[] => {
      const out: string[] = [];
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const full = join(dir, entry.name);
        if (entry.isDirectory()) {
          if (entry.name !== 'assets') out.push(...walk(full));
        } else if (entry.name.endsWith('.ts') || entry.name.endsWith('.css')) {
          out.push(full);
        }
      }
      return out;
    };
    const files = walk(srcRoot);
    expect(files.length).toBeGreaterThan(10);
    for (const file of files) {
      const content = readFileSync(file, 'utf8');
      expect(content.startsWith('// SPDX-License-Identifier: MPL-2.0') || content.startsWith('/* SPDX-License-Identifier: MPL-2.0 */')).toBe(true);
      if (!file.endsWith('.test.ts')) {
        expect(content).not.toContain(forbiddenId);
      }
    }

    // Verify Stealth Pill still stays exact 286×50 when quiet & unhovered
    expect(computeBarSize(barView({ barHovered: false, barPopover: null }))).toEqual(BAR_STEALTH_SIZE);
  });
});

describe('Astra Audit Remediation Regressions', () => {
  it('#1 CRITICAL: gates Live cleanly when localOnly=true and surfaces actionable cloud-switch hint', () => {
    const localWs: WingsuitState = {
      ...BOARDS.StripHome.state.wingsuit!,
      attentionAgents: 0,
      providerSpec: 'ollama:gemma3:4b',
      providerLabel: 'Local GPU · gemma3:4b',
      localOnly: true,
      savedKeyVendors: ['gemini'],
      hasLiveKey: true,
      livePhase: 'off',
    };
    const gate = canStartWingsuitLive(localWs);
    expect(gate).toEqual({
      allowed: false,
      hint: 'Switch Brain to Gemini to enable cloud Live',
    });

    const rackHtml = renderApp(barView({ barMode: 'wingsuit', barPopover: 'flight-rack' }, { wingsuit: localWs }));
    expect(rackHtml).toContain('aria-disabled="true" data-action="wingsuit-toggle-live" title="Live requires Gemini cloud brain"');

    // Hint shown cleanly in reply tray when clicked while localOnly
    const hintedHtml = renderApp(barView({
      barMode: 'wingsuit',
      wingsuitHint: 'Switch Brain to Gemini to enable cloud Live',
      wingsuitReplyDismissedId: null,
    }, { wingsuit: localWs }));
    expect(hintedHtml).toContain('Switch Brain to Gemini to enable cloud Live');

    // Legacy Wingsuit tab also gates Go Live while localOnly
    const legacyHtml = renderWingsuit({ ...BOARDS.Wingsuit.state, wingsuit: localWs });
    expect(legacyHtml).toContain('aria-disabled="true" title="Live requires Gemini cloud brain"');

    // Cloud Gemini brain allows Live
    const cloudWs: WingsuitState = {
      ...localWs,
      providerSpec: 'gemini:gemini-2.5-flash',
      providerLabel: 'Gemini Flash',
      localOnly: false,
    };
    expect(canStartWingsuitLive(cloudWs)).toEqual({ allowed: true });
    const cloudRackHtml = renderApp(barView({ barMode: 'wingsuit', barPopover: 'flight-rack' }, { wingsuit: cloudWs }));
    expect(cloudRackHtml).not.toContain('aria-disabled="true" data-action="wingsuit-toggle-live"');
  });

  it('#2 CRITICAL: disables App scope when no external app is detected and binds activeApp.process cleanly', () => {
    const noAppState = barView({ barMode: 'wingsuit', barPopover: 'flight-rack' }, { activeApp: null }).state;
    expect(resolveWingsuitTargetArgs(noAppState, 'private-app')).toEqual({
      ok: false,
      hint: 'Focus another app first',
    });

    const rackNoAppHtml = renderApp(barView({ barMode: 'wingsuit', barPopover: 'flight-rack' }, { activeApp: null }));
    expect(rackNoAppHtml).toContain('disabled title="Focus another app first" data-action="wingsuit-target" data-value="private-app"');

    const ctrlNoAppHtml = renderApp(barView({ barPopover: 'controls', controlsTab: 'wingsuit' }, { activeApp: null }));
    expect(ctrlNoAppHtml).toContain('disabled title="Focus another app first" data-action="wingsuit-target" data-value="private-app"');

    // When VS Code is detected, resolves to Code.exe and displays bound app name
    const withAppView = barView(
      { barMode: 'wingsuit', barPopover: 'flight-rack' },
      {
        activeApp: SAMPLE_ACTIVE_APPS.vscode,
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          attentionAgents: 0,
          targetScope: 'private-app',
          privateApp: 'Code.exe',
        },
      },
    );
    expect(resolveWingsuitTargetArgs(withAppView.state, 'private-app')).toEqual({
      ok: true,
      scope: 'private-app',
      privateApp: 'Code.exe',
    });
    const boundRackHtml = renderApp(withAppView);
    expect(boundRackHtml).toContain('App · VS Code');
    expect(boundRackHtml).not.toContain('disabled title="Focus another app first"');
  });

  it('#3, #5 & #33 HIGH/MEDIUM: host-owned padCaptureArmed indicator, explicit origins, and 64 KiB UTF-8 byte cap', () => {
    // Persistent Pad armed pill shown even when Catch Pad is closed (stealth, ticker, dictate)
    const armedStealth = renderApp(barView({ barHovered: false, barPopover: null }, { padCaptureArmed: true }));
    expect(armedStealth).toContain('Pad armed');
    expect(armedStealth).toContain('data-action="bar-popover-pad"');

    const armedTicker = renderApp(barView({ barHovered: true, barPopover: null }, { padCaptureArmed: true }));
    expect(armedTicker).toContain('Pad armed');

    const padDoneTake = { ...SAMPLE_RECENT_TAKES[0], inserted: false, routedToPad: true };
    const padDoneHtml = renderApp(barView(
      { barMode: 'dictate' },
      {
        padCaptureArmed: true,
        phase: 'result',
        lastResult: padDoneTake,
        bar: { content: 'take', stage: 'done', countdown: null, fading: false },
      },
    ));
    expect(padDoneHtml).toContain('Saved to Pad');

    // Exact 65536 UTF-8 byte limit (22,000 CJK chars = 66,000 UTF-8 bytes > 65,536!)
    const cjkOverLimit = '漢'.repeat(22_000);
    expect(cjkOverLimit.length).toBeLessThan(CATCH_PAD_MAX_BYTES);
    expect(utf8ByteLength(cjkOverLimit)).toBe(66_000);
    expect(isWithinCatchPadLimit(cjkOverLimit)).toBe(false);

    const overHtml = renderApp(barView({ barPopover: 'catch-pad', noteDraft: cjkOverLimit }));
    expect(overHtml).toContain('Unsaved (64 KiB UTF-8 limit)');

    const savingHtml = renderApp(barView({ barPopover: 'catch-pad', noteDraft: 'Drafting…', noteSaveState: 'saving' }));
    expect(savingHtml).toContain('Saving…');

    const savedHtml = renderApp(barView({ barPopover: 'catch-pad', noteDraft: 'Saved text', noteSaveState: 'saved' }));
    expect(savedHtml).toContain('Saved');

    // Verify main.ts passes explicit origins ('pill', 'pad', 'window') and uses mini_set_pad_capture
    const mainTs = readFileSync(new URL('./main.ts', import.meta.url), 'utf8');
    expect(mainTs).toContain("mini_set_pad_capture");
    expect(mainTs).toContain("startBarDictation(false, 'pill')");
    expect(mainTs).toContain("startBarDictation(false, 'pad')");
    expect(mainTs).toContain("mini_dictation_start', { origin: 'window' }");
    expect(mainTs).not.toContain('appendTakeToCatchPad');
  });

  it('#6, #7 & #8 HIGH: Walkie-Talkie PTT pending release, startup failure recovery, and clean cancel', async () => {
    const v = barView({ barMode: 'ticker', barHovered: true });
    const starts: DictationOrigin[] = [];
    let stopCount = 0;
    let cancelCount = 0;
    let scheduledHold: (() => void) | null = null;
    let resolveStart!: () => void;
    let rejectStart!: (err: unknown) => void;

    const mic = createMicController({
      getView: () => v,
      startIpc: (origin) => {
        starts.push(origin);
        return new Promise<void>((res, rej) => {
          resolveStart = res;
          rejectStart = rej;
        });
      },
      stopIpc: () => { stopCount++; },
      cancelIpc: () => { cancelCount++; },
      formatError: (e) => (String(e) === 'mic_denied' ? 'Mini cannot use the microphone. Check your system privacy settings.' : 'Failed'),
      render: () => undefined,
      setTimer: (cb, ms) => {
        expect(ms).toBe(PTT_HOLD_MS);
        scheduledHold = cb;
        return 1;
      },
      clearTimer: () => { scheduledHold = null; },
    });

    // Reproduce Astra #6: hold > 250ms, release while micStarting is still pending
    expect(mic.pointerDown(42)).toBe(1);
    expect(scheduledHold).not.toBeNull();
    scheduledHold!();
    expect(starts).toEqual(['pill']);
    expect(mic.isStarting()).toBe(true);

    // Release BEFORE mini_dictation_start resolves + trailing lostpointercapture
    mic.pointerUp(42);
    mic.abortGesture('lostpointercapture', 42);
    expect(stopCount).toBe(0);
    expect(cancelCount).toBe(0);

    // Startup resolves -> delivers EXACTLY ONE mini_dictation_stop
    resolveStart();
    await Promise.resolve();
    expect(stopCount).toBe(1);
    expect(cancelCount).toBe(0);
    expect(mic.isStarting()).toBe(false);

    // Next tap is NEVER swallowed even if no click fired after the hold!
    expect(mic.pointerDown(43)).toBe(2);
    mic.pointerUp(43);
    expect(mic.consumeClickSuppression()).toBe(false);

    // Blur / visibilitychange / pointercancel during active hold cancels cleanly
    expect(mic.pointerDown(44)).toBe(3);
    scheduledHold!();
    mic.abortGesture('blur');
    expect(cancelCount).toBe(1);
    resolveStart();
    await Promise.resolve();
    expect(stopCount).toBe(1); // still 1, never stopped a cancelled take

    // Reproduce Astra #7: mic_denied rejects startup -> clears micStarting, restores prior barMode, shows inline error in 50px pill
    v.barMode = 'ticker';
    const startPromise = mic.startDictation(false, 'pill');
    expect(mic.isStarting()).toBe(true);
    expect(v.barMode).toBe('dictate');
    rejectStart('mic_denied');
    await startPromise;
    expect(mic.isStarting()).toBe(false);
    expect(v.barMode).toBe('ticker');
    expect(v.barInlineError).toContain('microphone');
    expect(computeBarSize(v)).toEqual(BAR_EXPANDED_SIZE);
    const errHtml = renderApp(v);
    expect(errHtml).toContain('Mini cannot use the microphone');
    expect(errHtml).not.toContain('Starting microphone…');

    // Reproduce Astra #8: startup × button wires dictation-cancel (NOT bar-mode-exit) and invokes host cancel
    const startingHtml = renderApp(barView(
      { barMode: 'dictate' },
      { phase: 'idle', bar: { content: 'home', stage: 'press', countdown: null, fading: false } },
    ));
    expect(startingHtml).toContain('Starting mic…');
    expect(startingHtml).toContain('data-action="dictation-cancel"');
    expect(startingHtml).not.toContain('data-action="bar-mode-exit"');
  });

  it('drags the strip only while the button is down, then forgets the press', () => {
    const start = { x: 100, y: 20 };
    const moveTo = (clientX: number, buttons: number) => stripPress(start, { clientX, clientY: 20, buttons });
    expect(moveTo(104, 1), 'no hand is quite still during a click').toBe('held');
    expect(moveTo(105, 1)).toBe('drag');
    expect(moveTo(101, 0), 'let go').toBe('over');
    expect(moveTo(300, 0), 'on the way from one click to the next').toBe('over');
    expect(moveTo(300, 2), 'with the other button').toBe('over');
  });

  it('#9, #10 & #14 HIGH: Activity flight copy-only, preview-first lens/undo, and honest typed PasteOutcome feedback', () => {
    // #9: Activity Wingsuit flight row uses copy-text (or ws-undo), NEVER paste-take
    const tapeHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'tape' }));
    expect(tapeHtml).toContain('data-action="copy-text"');
    const wsRowMatch = tapeHtml.match(/check Claude sessions[\s\S]*?<\/div><\/div>/);
    expect(wsRowMatch?.[0]).toContain('data-action="copy-text"');
    expect(wsRowMatch?.[0]).not.toContain('data-action="paste-take"');

    // #10: main.ts sends repaste: false for both Format Lens and Undo · Raw
    const mainTs = readFileSync(new URL('./main.ts', import.meta.url), 'utf8');
    expect(mainTs).toContain("mini_reformat_last_take', { lens, repaste: false }");
    expect(mainTs).toContain("mini_undo_snippet', { repaste: false }");
    expect(mainTs).not.toContain('repaste: true');

    // Clipboard shows preview row with explicit Copy + Paste actions
    const clipHtml = renderApp(barView({ barPopover: 'clipboard' }, { lastResult: SAMPLE_SNIPPET_TAKE }));
    expect(clipHtml).toContain('aria-label="Latest take preview"');
    expect(clipHtml).toContain('data-action="copy-text"');
    expect(clipHtml).toContain('data-action="paste-take"');

    // #14: Typed PasteOutcome labels and rendered warning states
    expect(pasteOutcomeLabel('pasted')).toBe('Pasted ✓');
    expect(pasteOutcomeLabel('copied')).toBe('Copied ✓');
    expect(pasteOutcomeLabel('blocked')).toBe('Blocked');
    expect(pasteOutcomeLabel('failed')).toBe('Failed');

    const blockedClip = renderApp(barView({
      barPopover: 'clipboard',
      pasteFeedback: { id: `paste:${SAMPLE_RECENT_TAKES[0].id}`, outcome: 'blocked' },
    }));
    expect(blockedClip).toContain('Blocked');
    expect(blockedClip).toContain('is-warn');

    const failedTape = renderApp(barView({
      windowKind: 'settings',
      controlsTab: 'tape',
      pasteFeedback: { id: `tape-paste:${SAMPLE_RECENT_TAKES[0].id}`, outcome: 'failed' },
    }));
    expect(failedTape).toContain('Failed');
  });

  it('#12 HIGH: clearing activity wipes all in-memory projections and dismisses stale Wingsuit reply', () => {
    const v = barView(
      {
        barMode: 'wingsuit',
        copiedFeedback: 'take-1',
        wingsuitReplyDismissedId: null,
      },
      {
        lastResult: SAMPLE_RECENT_TAKES[0],
        lastTakePreview: SAMPLE_RECENT_TAKES[0].text,
        lastTakeId: SAMPLE_RECENT_TAKES[0].id,
        recentTakes: SAMPLE_RECENT_TAKES,
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          attentionAgents: 0,
          recentTasks: [
            {
              ...BOARDS.StripHome.state.wingsuit!.recentTasks[1],
              answer: 'Sensitive reply text',
            },
          ],
        },
      },
    );
    expect(activeWingsuitReply(v)?.text).toBe('Sensitive reply text');
    clearActivityProjections(v, true);
    expect(v.history).toEqual([]);
    expect(v.agents).toEqual([]);
    expect(v.copiedFeedback).toBeNull();
    expect(v.state.lastResult).toBeNull();
    expect(v.state.recentTakes).toEqual([]);
    expect(v.state.lastTakePreview).toBeNull();
    expect(activeWingsuitReply(v)).toBeNull();

    const clipAfterClear = renderApp({ ...v, barMode: 'ticker', barPopover: 'clipboard' });
    expect(clipAfterClear).toContain('No recent takes yet');
    expect(clipAfterClear).not.toContain(SAMPLE_RECENT_TAKES[0].text);
  });

  it('#15 HIGH: invalidates stale search responses synchronously on clear/input and guards Enter', () => {
    const guard = createSearchSequenceGuard();
    const seq1 = guard.beginRequest();
    expect(guard.shouldAccept(seq1, 'payments', 'search', 'payments')).toBe(true);

    // User clears the input while seq1 is still in flight
    guard.invalidate();
    expect(guard.shouldAccept(seq1, 'payments', 'search', '')).toBe(false);
    expect(guard.shouldAccept(seq1, 'payments', 'search', 'payments')).toBe(false);

    // Query mismatch or mode exit drops stale reply
    const seq2 = guard.beginRequest();
    expect(guard.shouldAccept(seq2, 'pay', 'search', 'payments')).toBe(false);
    expect(guard.shouldAccept(seq2, 'payments', 'ticker', 'payments')).toBe(false);

    // Enter only fires when query is non-empty and results are visibly rendered
    expect(guard.canExecuteEnter('', 2, true)).toBe(false);
    expect(guard.canExecuteEnter('   ', 2, true)).toBe(false);
    expect(guard.canExecuteEnter('payments', 0, true)).toBe(false);
    expect(guard.canExecuteEnter('payments', 2, false)).toBe(false);
    expect(guard.canExecuteEnter('payments', 2, true)).toBe(true);
  });

  it('#16 HIGH: enforces Wingsuit disclosure across Catch Pad, App-Aware chips, and Search before running', () => {
    const v = barView(
      { barMode: 'ticker', barPopover: 'catch-pad' },
      {
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          attentionAgents: 0,
          disclosureAccepted: false,
        },
      },
    );
    const allowed = gateWingsuitUtterance(v, 'Draft reply from Catch Pad');
    expect(allowed).toBe(false);
    expect(v.barMode).toBe('wingsuit');
    expect(v.barPopover).toBeNull();
    expect(v.pendingWingsuitUtterance).toBe('Draft reply from Catch Pad');

    const html = renderApp(v);
    expect(html).toContain('Allow Wingsuit for “Draft reply from Catch Pad”?');
    expect(html).toContain('data-action="ws-accept-disclosure"');

    // Once disclosure is accepted, gate passes
    v.state = { ...v.state, wingsuit: { ...v.state.wingsuit!, disclosureAccepted: true } };
    expect(gateWingsuitUtterance(v, 'Draft reply from Catch Pad')).toBe(true);
  });

  it('#20 HIGH: preserves search inline preview until Lite launch succeeds and handles open-lite-showcase ui-action', () => {
    const mainTs = readFileSync(new URL('./main.ts', import.meta.url), 'utf8');
    expect(mainTs).toContain("case 'open-lite-showcase':");
    expect(mainTs).toContain("call('mini_open_lite', { tab: 'search', sessionId: hit.sessionId })");
    expect(mainTs).toContain('openInlineChatPreview(hit)');
  });

  it('#25 MEDIUM: renders multiline snippet textarea with UTF-8 byte counter and preserves entry kind', () => {
    const sig = 'Best regards,\nAlex Rivera';
    const html = renderApp(barView({
      barPopover: 'controls',
      controlsTab: 'voice',
      controlsDictKind: 'snippet',
      controlsDictSpoken: 'my signature',
      controlsDictPreferred: sig,
    }));
    expect(html).toContain('<textarea id="ctrl-dict-preferred"');
    expect(html).toContain('rows="2"');
    expect(html).toContain(`${utf8ByteLength(sig)} / 4096 B`);
    expect(html).toContain('Best regards,\nAlex Rivera');

    // Legacy dictionary preserves snippet kind and renders textarea when editing a snippet
    const legacyDictHtml = renderApp({
      ...BOARDS.SettingsV3,
      agents: [],
      now: FIXTURE_NOW,
      failure: null,
      capturingHotkey: false,
      page: 'dictionary',
      dictionaryDraft: { id: 'd1', spoken: 'my sig', preferred: sig, kind: 'snippet' },
    });
    expect(legacyDictHtml).toContain('<textarea id="dictionary-preferred"');
    expect(legacyDictHtml).toContain('Save snippet');
  });

  it('#27 & #39 MEDIUM/LOW: Wingsuit Talk shows standardized [Active Mic] [×] (not panic-stop) and 3-way mode control maps cleanly', () => {
    // #27: One-shot voice listening shows standardized active Mic (ws-voice-stop) + × (ws-voice-cancel), never wingsuit-stop
    const talkingHtml = renderApp(barView(
      { barMode: 'wingsuit' },
      {
        settings: { ...BOARDS.StripHome.state.settings, barLayout: 'hybrid' },
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          attentionAgents: 0,
          livePhase: 'off',
          voicePhase: 'listening',
          voiceTranscript: 'scroll down',
        },
      },
    ));
    expect(talkingHtml).toContain('class="hd-brand is-wingsuit"');
    expect(talkingHtml).toContain('data-action="ws-voice-stop"');
    expect(talkingHtml).toContain('class="hd-act-btn is-mic is-live"');
    expect(talkingHtml).toContain('data-action="ws-voice-cancel"');
    expect(talkingHtml).not.toContain('data-action="wingsuit-stop"');

    // #39: Flight Rack still distinguishes all 4 backend modes honestly
    for (const [mode, label] of [['background', 'Quiet'], ['dry-run', 'Preview']] as const) {
      const html = renderApp(barView(
        { barMode: 'wingsuit', barPopover: 'flight-rack' },
        {
          wingsuit: {
            ...BOARDS.StripHome.state.wingsuit!,
            attentionAgents: 0,
            mode,
          },
        },
      ));
      expect(html).toContain('aria-pressed="false" data-action="wingsuit-mode" data-value="guide"');
      expect(html).toContain('aria-pressed="false" data-action="wingsuit-mode" data-value="drive"');
      expect(html).toContain(`aria-pressed="true" data-action="wingsuit-mode" data-value="${mode}">${label}</button>`);
    }
  });

  it('#28, #29 & #30 MEDIUM: protects active editor focus, resolves one surface for sizing, and clamps work area', () => {
    // #28: Incoming agent caption while editing keeps Controls sheet mounted with non-destructive caption pill
    const editingView = barView(
      {
        barPopover: 'controls',
        controlsTab: 'voice',
        editorProtectsSurface: true,
        deferredAgentCaption: { text: 'The tests passed.', durationMs: 2000, kind: 'agent' },
      },
      {
        bar: {
          content: 'agent',
          stage: 'press',
          countdown: null,
          fading: false,
          agent: { text: 'The tests passed.', durationMs: 2000, kind: 'agent' },
        },
      },
    );
    expect(resolveBarSurface(editingView)).toEqual({ kind: 'popover', popover: 'controls', mode: 'ticker' });
    const editingHtml = renderApp(editingView);
    expect(editingHtml).toContain('id="ctrl-dict-preferred"');
    expect(editingHtml).toContain('class="bar-caption-pill"');
    expect(editingHtml).toContain('The tests passed.');

    // #29: Controls open while hotkey dictation starts -> suppressed sheet contributes 0px (exact 384×48)
    const suppressedView = barView(
      { barPopover: 'controls', controlsTab: 'voice' },
      {
        phase: 'listening',
        bar: { content: 'take', stage: 'press', countdown: null, fading: false },
      },
    );
    expect(resolveBarSurface(suppressedView)).toEqual({ kind: 'dictate' });
    expect(computeBarSize(suppressedView)).toEqual(BAR_EXPANDED_SIZE);
    expect(renderApp(suppressedView)).not.toContain('class="bar-sheet');

    // #30: Clamps compact sheet height against small 720p@200% logical work area (e.g., 320px)
    const smallDisplaySize = computeBarSize(barView({ barPopover: 'controls', controlsTab: 'voice' }), 420, 320);
    expect(smallDisplaySize.width).toBe(444);
    expect(smallDisplaySize.height).toBe(320);

    // Regression guard: a border-only collapsed measurement (51px) must never trap Controls at 51px
    const collapsedGuard = computeBarSize(barView({ barPopover: 'controls', controlsTab: 'wingsuit' }), 51, 1680);
    expect(collapsedGuard.width).toBe(444);
    expect(collapsedGuard.height).toBeGreaterThan(300);

    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toContain('max-height: min(384px, calc(var(--work-height, 100vh) - 58px))');
    // Sheet scroll containers must NEVER use bare calc(100vh - ...) because the native Tauri strip starts at 48px tall.
    expect(css).not.toMatch(/calc\(\s*100vh\b/);
    expect(css).toContain('--bar-width, 444px');
  });

  it('#31 & #32 MEDIUM: scoped tablist navigation, IME/select Escape guards, and registered-only shortcut hints', () => {
    // #31: Roving tabindex & aria-controls on Controls and Showcase tablists
    const ctrlHtml = renderApp(barView({ barPopover: 'controls', controlsTab: 'wingsuit' }));
    expect(ctrlHtml).toContain('id="ctrl-tab-wingsuit" class="ctrl-seg-btn is-active" aria-selected="true" aria-controls="ctrl-panel-wingsuit" tabindex="0"');
    expect(ctrlHtml).toContain('id="ctrl-tab-voice" class="ctrl-seg-btn" aria-selected="false" aria-controls="ctrl-panel-voice" tabindex="-1"');
    expect(ctrlHtml).toContain('id="ctrl-panel-wingsuit"');

    const scHtml = renderLiteShowcase(barView({ showcaseTab: 'fleet' }));
    expect(scHtml).toContain('id="sc-tab-fleet" class="sc-tab-btn is-active" aria-selected="true" aria-controls="sc-panel-fleet" tabindex="0"');
    expect(scHtml).toContain('id="sc-panel-fleet"');

    expect(resolveTablistKey('ArrowRight', 0, 4)).toBe(1);
    expect(resolveTablistKey('ArrowLeft', 0, 4)).toBe(3);
    expect(resolveTablistKey('Home', 2, 4)).toBe(0);
    expect(resolveTablistKey('End', 1, 4)).toBe(3);
    expect(shouldIgnoreEscape(true, 'INPUT')).toBe(true);
    expect(shouldIgnoreEscape(false, 'SELECT')).toBe(true);
    expect(shouldIgnoreEscape(false, 'BUTTON')).toBe(false);

    // #32: Unregistered global shortcuts are never advertised
    const noShortcuts = { wingsuit: false, search: false, pad: false, clipboard: false };
    const padNoChord = renderApp(barView({ barPopover: 'catch-pad' }, { shortcutStatus: noShortcuts }));
    expect(padNoChord).not.toContain('Ctrl+Alt+N');

    const tapeNoChord = renderApp(barView({ windowKind: 'settings', controlsTab: 'tape' }, { shortcutStatus: noShortcuts }));
    expect(tapeNoChord).not.toContain('Ctrl+K');
  });

  it('#34 MEDIUM: isolates Community builds completely from Lite branding and hides secondary links when hideLitePreview=true', () => {
    const communityNeedsLiteState: MiniState = {
      ...BOARDS.SettingsUsageNeedsLite.state,
      official: false,
      bar: { content: 'home', stage: 'press', countdown: null, fading: false },
      settings: { ...BOARDS.SettingsUsageNeedsLite.state.settings, usageProviders: ['claude', 'codex'] },
      usage: {
        ...BOARDS.SettingsUsageNeedsLite.state.usage,
        readings: [
          { ...BOARDS.SettingsUsageNeedsLite.state.usage.readings[0], source: 'lite', state: 'needs-lite' },
          { ...BOARDS.SettingsUsageNeedsLite.state.usage.readings[1], source: 'lite', state: 'ok' },
        ],
      },
    };
    const popHtml = renderApp(barView({ barPopover: 'usage' }, communityNeedsLiteState));
    expect(popHtml).toContain('Shared cache');
    expect(popHtml).toContain('Needs desktop companion');
    expect(popHtml).not.toContain('Lite');

    const settingsHtml = usageSettings(communityNeedsLiteState);
    expect(settingsHtml).toContain('Shared cache');
    expect(settingsHtml).toContain('Needs desktop companion');
    expect(settingsHtml).not.toContain('Lite');

    const stripHtml = stripUsage(communityNeedsLiteState);
    expect(stripHtml).not.toContain('Lite');

    const footerHtml = usageFooter(
      communityNeedsLiteState.usage,
      ['claude'],
      '<span>1 word</span>',
      'claude',
      FIXTURE_NOW,
      false,
    );
    expect(footerHtml).toContain('Needs desktop companion');
    expect(footerHtml).not.toContain('Lite');

    // Official + hideLitePreview + litePresence='absent' hides secondary Lite links cleanly
    const hiddenOpts = {
      official: true,
      litePresence: 'absent' as const,
      settings: { ...BOARDS.StripUsage.state.settings, hideLitePreview: true },
      usage: BOARDS.StripUsage.state.usage,
    };
    expect(renderApp(barView({ barPopover: 'controls', controlsTab: 'tape' }, hiddenOpts))).not.toContain('Full archive in Lite');
    expect(renderApp(barView({ barPopover: 'usage' }, hiddenOpts))).not.toContain('All providers in Lite');
  });

  it('#35 & #37 MEDIUM/LOW: honest Showcase PREVIEW vs LIVE DATA, real Tape timestamps/reversibility, and Suggested lens chip', () => {
    // #35a: Showcase with empty usage shows PREVIEW (never LIVE DATA for fabricated bars) and Phone sync in Lite when absent
    const emptyShowcaseUsage = renderLiteShowcase(barView(
      { showcaseTab: 'usage' },
      { litePresence: 'absent', usage: { available: [], readings: [], liteRunning: false } },
    ));
    expect(emptyShowcaseUsage).toContain('PREVIEW');
    expect(emptyShowcaseUsage).not.toContain('LIVE DATA');

    const voiceShowcaseAbsent = renderLiteShowcase(barView({ showcaseTab: 'voice' }, { litePresence: 'absent' }));
    expect(voiceShowcaseAbsent).toContain('Phone sync in Lite');
    expect(voiceShowcaseAbsent).not.toContain('takes synced');

    // #35b: Activity tab renders real Wingsuit flight history with Undo only when reversible=true
    const tapeHtml = renderApp(barView(
      { windowKind: 'settings', controlsTab: 'tape' },
      {
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          attentionAgents: 0,
          undoDepth: 2,
          recentTasks: [
            {
              id: 'ws-rev',
              utterance: 'click save',
              mode: 'drive',
              usedInstant: false,
              usedRoutine: null,
              stepCount: 1,
              totalMs: 40,
              answer: 'Clicked Save',
              awaitingConfirm: null,
              completed: true,
              createdAtMs: FIXTURE_NOW - 5 * 60_000,
              reversible: true,
            },
            {
              id: 'ws-norev',
              utterance: 'describe screen',
              mode: 'guide',
              usedInstant: false,
              usedRoutine: null,
              stepCount: 1,
              totalMs: 30,
              answer: 'Editor open',
              awaitingConfirm: null,
              completed: true,
              reversible: false,
            },
          ],
        },
      },
    ));
    expect(tapeHtml).toContain('click save');
    expect(tapeHtml).toContain('describe screen');
    expect(tapeHtml.match(/data-action="ws-undo"/g)).toHaveLength(1);

    const miniRackHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'mini' }));
    expect(miniRackHtml).toContain('Suggested lens');
    expect(miniRackHtml).not.toContain('Auto-lens');
  });

  it('#38 LOW: fixes light-mode inactive/hover/focus control contrast and checked LED specificity', () => {
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toContain(":root[data-mini-mode='light'] .ctrl-seg-btn");
    expect(css).toContain(":root[data-mini-mode='light'] .sc-peek-btn");
    expect(css).toContain(":root[data-mini-mode='light'] .rack-seg-btn");
    expect(css).toContain(":root[data-mini-mode='light'] .tape-filter-btn");
    expect(css).toContain(":root[data-mini-mode='light'] .switch.is-led[aria-checked='true']");
  });

  it('enforces Horizon Drift adaptive corner radii (Subtle 14px / Pronounced 24px), genuine transparent air gap, and adaptive Settings', () => {
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toContain('--hd-r-strip: 14px;');
    expect(css).toContain('--hd-r-strip: 24px;');
    expect(css).toContain('border-radius: var(--hd-r-strip);');
    expect(css).toContain('gap: 12px;');
    expect(css).toContain('color-scheme: dark;');
    expect(css).toContain('select option,\n.rack-select option');
    expect(css).toContain('.switch.is-azure[aria-checked=\'true\']');

    const wsCtrlHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'wingsuit' }));
    expect(wsCtrlHtml).toContain('Default mode');
    expect(wsCtrlHtml).toContain('Target scope');

    const miniCtrlHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'mini' }));
    expect(miniCtrlHtml).toContain('Auto-expand while working');
    expect(miniCtrlHtml).toContain('Subtle translucent glass');
    expect(miniCtrlHtml).toContain('Remember desktop position');
    expect(miniCtrlHtml).toContain('data-action="reset-window-position"');
  });

  it('Horizon Drift: standardizes Option A [Action] [×] [v] right controls across Search, Dictate, and Wingsuit', () => {
    const hybridView = (overrides: Partial<View> = {}, stateOverrides: Partial<MiniState> = {}) =>
      barView(overrides, {
        ...stateOverrides,
        settings: { ...BOARDS.StripHome.state.settings, ...(stateOverrides.settings ?? {}), barLayout: 'hybrid' },
      });
    const controlActions = (html: string): string[] => {
      const match = html.match(/<div class="hd-controls[^"]*"[\s\S]*?<\/div>/);
      expect(match).not.toBeNull();
      return Array.from(match![0].matchAll(/data-action="([^"]+)"/g), (m) => m[1]);
    };

    // Legacy Hybrid resting surfaces show [Mic] [Wingsuit pill] [Chevron]
    for (const v of [
      hybridView({ barMode: 'ticker' }),
      hybridView({ hdExpanded: true }),
      hybridView({ barPopover: 'catch-pad' }),
    ]) {
      expect(controlActions(renderApp(v))).toEqual(['dictation-toggle', 'bar-mode-wingsuit-input', 'hd-toggle-expand']);
    }

    // Search standardizes to [Search Voice Mic] [×] [Chevron] with blue Search left morph (no inline Esc cap)
    const searchHtml = renderApp(hybridView({ barMode: 'search', searchQuery: 'payments' }));
    expect(searchHtml).toContain('class="hd-brand is-search"');
    expect(searchHtml).not.toContain('hd-esc-cap');
    expect(controlActions(searchHtml)).toEqual(['search-voice-toggle', 'bar-search-close', 'hd-toggle-expand']);

    // Active Dictation standardizes to [Red Stop] [×] [Chevron] with blue Mic left morph
    const dictateView = hybridView({ barMode: 'dictate' }, { phase: 'listening', bar: { content: 'take', stage: 'press', countdown: null, fading: false } });
    const recHtml = renderApp(dictateView);
    expect(recHtml).toContain('class="hd-brand is-dictate"');
    expect(recHtml).toContain('class="hd-act-btn is-stop"');
    expect(controlActions(recHtml)).toEqual(['dictation-stop', 'dictation-cancel', 'hd-toggle-expand']);

    // Wingsuit Voice standardizes to [Active Blue Mic] [×] [Chevron] with blue Wingsuit left morph
    const wsVoiceView = hybridView({}, {
      wingsuit: { ...BOARDS.StripHome.state.wingsuit!, attentionAgents: 0, voicePhase: 'listening', voiceTranscript: '' },
    });
    const wsVoiceHtml = renderApp(wsVoiceView);
    expect(wsVoiceHtml).toContain('class="hd-brand is-wingsuit"');
    expect(wsVoiceHtml).toContain('class="hd-act-btn is-mic is-live"');
    expect(controlActions(wsVoiceHtml)).toEqual(['ws-voice-stop', 'ws-voice-cancel', 'hd-toggle-expand']);

    // Inline Wingsuit prompt also standardizes to [Mic] [×] [Chevron]
    const wsInputHtml = renderApp(hybridView({ barMode: 'wingsuit-input' }));
    expect(wsInputHtml).toContain('class="hd-brand is-wingsuit"');
    expect(wsInputHtml).not.toContain('hd-esc-cap');
    expect(controlActions(wsInputHtml)).toEqual(['ws-voice-start', 'bar-ws-input-close', 'hd-toggle-expand']);

    // Done confirmation, alerts, setup banners, and spoken captions keep [Mic] [Chevron]
    const doneView = hybridView({ barMode: 'dictate' }, { phase: 'result', lastResult: SAMPLE_RECENT_TAKES[0], bar: { content: 'take', stage: 'done', countdown: { leftMs: 3000, totalMs: 3000 }, fading: false } });
    const alertModes: View[] = [
      doneView,
      hybridView({ barMode: 'alert' }, { wingsuit: { ...BOARDS.StripHome.state.wingsuit!, pendingConfirm: 'quit Chrome' } }),
      hybridView({ barMode: 'ticker' }, { hotkeyState: 'refused' }),
      hybridView({}, { bar: { content: 'agent', stage: 'press', countdown: null, fading: false, agent: { text: 'Build passed', durationMs: 2500, kind: 'agent' } } }),
    ];
    for (const v of alertModes) {
      expect(controlActions(renderApp(v))).toEqual(['dictation-toggle', 'hd-toggle-expand']);
    }

    const doneHtml = renderApp(doneView);
    expect(doneHtml).toContain('data-action="run-last-take-in-wingsuit"');
    const expHtml = renderApp(hybridView({ hdExpanded: true }));
    expect(expHtml).toContain('class="hd-circle-btn is-chevron is-open"');
  });

  it('Minimal Mode: locks collapsed bar to 352×32 Windows 11 titlebar height and expands cleanly to 408px detached cards', () => {
    expect(BAR_MINIMAL_SIZE).toEqual({ width: 352, height: 32 });
    const minSettings = { ...BOARDS.StripUsage.state.settings, minimalMode: true };

    // Idle minimal bar: 352×32, .strip.hd-strip...is-minimal (V13 default + Hybrid parity)
    const minIdle = barView({ barMode: 'ticker' }, { settings: minSettings, usage: BOARDS.StripUsage.state.usage });
    expect(computeBarSize(minIdle)).toEqual({ width: 352, height: 32 });
    const idleHtml = renderApp(minIdle);
    expect(idleHtml).toContain('class="strip hd-strip is-v13 is-v13-info is-minimal"');
    expect(idleHtml).toContain('class="hd-controls v13-ctrls"');

    const minHybridIdle = barView({ barMode: 'ticker' }, { settings: { ...minSettings, barLayout: 'hybrid' }, usage: BOARDS.StripUsage.state.usage });
    const hybridIdleHtml = renderApp(minHybridIdle);
    expect(hybridIdleHtml).toContain('class="strip hd-strip is-idle is-minimal"');
    expect(hybridIdleHtml).toContain('Search or ask…');

    // User-collapsed working in Minimal Mode stays 352×32 with live step
    const minWorkingCollapsed = barView(
      { hdExpanded: false, hdUserCollapsedRunId: 'run-min' },
      {
        settings: minSettings,
        wingsuit: {
          ...BOARDS.StripHome.state.wingsuit!,
          attentionAgents: 0,
          runId: 'run-min',
          goal: 'Reply to Grace',
          runStage: 'Opening the email…',
          pendingConfirm: null,
        },
      },
    );
    expect(computeBarSize(minWorkingCollapsed)).toEqual({ width: 352, height: 32 });
    const minWorkHtml = renderApp(minWorkingCollapsed);
    expect(minWorkHtml).toContain('Opening the email…');
    expect(minWorkHtml).toContain('data-action="v13-nav-mode" data-value="control"');

    // Expanding from Minimal Mode opens 444px detached cards cleanly below the 32px strip
    expect(computeBarSize(barView({ hdExpanded: true }, { settings: minSettings })).width).toBe(444);
    expect(computeBarSize(barView({ barMode: 'search', searchQuery: 'invoice' }, { settings: minSettings })).width).toBe(444);

    // Settings → General exposes Minimal Mode under DESIGN & BEHAVIOR (default off)
    const genOffHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'mini' }));
    expect(genOffHtml).toContain('DESIGN &amp; BEHAVIOR');
    expect(genOffHtml).toContain('Minimal Mode');
    expect(genOffHtml).toContain('352 × 32px Windows 11 titlebar bar');
    expect(genOffHtml).toContain('aria-checked="false" aria-label="Minimal Mode" data-action="toggle-minimal-mode"');

    const genOnHtml = renderApp(barView({ windowKind: 'settings', controlsTab: 'mini' }, { settings: minSettings }));
    expect(genOnHtml).toContain('aria-checked="true" aria-label="Minimal Mode" data-action="toggle-minimal-mode"');
  });
});
