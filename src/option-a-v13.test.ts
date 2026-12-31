// SPDX-License-Identifier: MPL-2.0
// Option A v13 + V13.2 Comprehensive Test Suite:
// - 408×48 default Ambient Dock pill, 7 selectable layouts, ringless hero Automater A mask
// - 4-Circle Outlined Mac-Dock nav (26px active / scale(0.865) inactive, larger inner icons)
// - Logo click & Tab mode cycling (collapsed & expanded) + Speaking alert speaker mute
// - Cumulative clockwise spinning caret (+180deg) + Always-expandable from EVERY state
// - Ambient Info Cycle (6 slides + Master Default Hotkey Toggler)
// - Band 2 Direct Context Expansions (Lite Provider Detail, Alert Inspect, News Feed)
// - Band 3 Unified 4-Tab Tool Drawer (V13.2 33px/25px cap-trimmed nav + 31×31 optically-inset Big ×)
// - Strict Community Neutrality (official: false)

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import {
  advanceCaretSpin,
  currentWorkingStep,
  cycleV13Mode,
  gateWatchtowerReply,
  gateWingsuitUtterance,
  showUndeliveredReply,
  toggleV13Expand,
} from './bar-logic';
import type { MiniState, WingsuitState, WingsuitTaskItem } from './contracts/ipc';
import {
  BOARDS,
  FIXTURE_NOW,
  SAMPLE_ACTIVE_APPS,
  SAMPLE_V13_NEWS,
  SAMPLE_V13_SPEEDS,
  SAMPLE_V13_USAGE,
  SAMPLE_V13_WINGSUIT,
} from './fixtures';
import {
  BAR_STANDARD_SIZE,
  computeBarSize,
  renderApp,
  resolveBarLayout,
  resolveBarSurface,
  type V13AmbientSlideKind,
  type View,
} from './ui/app';
import {
  estimateV13CardHeight,
  activeV13QuestionHasPreview,
  availableV13AmbientSlides,
  buildQaAnswerPayload,
  currentV13AmbientSlide,
  isSuperAdminDevVisible,
  isV13SurfaceExpanded,
  resolveDevTelemetry,
  resolveV13ActiveMode,
  resolveV13DrawerTab,
  splitOptionPreviewText,
  superAdminDevDockHeight,
} from './ui/v13';
import { renderWingsuit } from './ui/wingsuit';

function v13View(overrides: Partial<View> = {}, stateOverrides: Partial<MiniState> = {}): View {
  const quietWs: WingsuitState = {
    ...SAMPLE_V13_WINGSUIT,
    attentionAgents: 0,
    bossDots: SAMPLE_V13_WINGSUIT.bossDots.map((d) => ({ ...d, state: 'working' })),
  };
  return {
    state: {
      ...BOARDS.StripV13.state,
      wingsuit: quietWs,
      ...stateOverrides,
    },
    history: BOARDS.StripV13.history,
    agents: BOARDS.StripV13.agents ?? [],
    tab: 'voice',
    now: FIXTURE_NOW,
    failure: null,
    capturingHotkey: false,
    barMode: 'ticker',
    barHovered: false,
    caretSpinDeg: 0,
    v13AmbientIndex: 0,
    v13SearchHistory: [
      { query: 'payments-api retry loop', atMs: FIXTURE_NOW - 18 * 60_000 },
      { query: 'shader compile regression', atMs: FIXTURE_NOW - 2 * 3_600_000 },
    ],
    ...overrides,
  };
}

describe('Option A v13 + V13.1 — Ambient Dock Floating Bar & Unified 4-Tab Drawer', () => {
  it('defaults to ambient-dock (V18 Telescoping) at 444×52 (Balanced) and lists V18 #1 + V17 Accordion #2 in Settings', () => {
    expect(BAR_STANDARD_SIZE).toEqual({ width: 444, height: 52 });

    const unsetLayout = v13View({}, { settings: { ...BOARDS.StripV13.state.settings, barLayout: undefined } });
    expect(resolveBarLayout(unsetLayout)).toBe('ambient-dock');
    expect(computeBarSize(unsetLayout)).toEqual({ width: 444, height: 52 });

    const html = renderApp(unsetLayout);
    expect(html).toContain('data-bar-layout="ambient-dock"');
    expect(html).toContain('class="strip hd-strip is-v13 is-v13-info"');

    // Accordion Pill (V17) renders the same V13 shell with 4-pillar accordion nav
    const accView = v13View({}, { settings: { ...BOARDS.StripV13.state.settings, barLayout: 'accordion-pill' } });
    expect(resolveBarLayout(accView)).toBe('accordion-pill');
    expect(computeBarSize(accView)).toEqual({ width: 444, height: 52 });
    const accHtml = renderApp(accView);
    expect(accHtml).toContain('data-bar-layout="accordion-pill"');
    expect(accHtml).toContain('class="v13-tp-wrap is-accordion is-idle"');

    // Settings → General exposes Telescoping Pill (V18) #1 + Accordion Pill (V17) #2 + all 6 legacy layouts
    const settingsHtml = renderApp(v13View({ windowKind: 'settings', controlsTab: 'mini' }));
    const layouts = [
      'ambient-dock',
      'accordion-pill',
      'tri-icon',
      'dual-capsule',
      'jev-omni',
      'command-pills',
      'logo-boss',
      'hybrid',
    ] as const;
    for (const id of layouts) {
      expect(settingsHtml).toContain(`data-action="set-bar-layout" data-value="${id}"`);
    }
    expect(settingsHtml).toContain('Telescoping Pill (V18)');
    expect(settingsHtml).toContain('Accordion Pill (V17)');
    expect(settingsHtml).toContain('Default');
    expect(settingsHtml.indexOf('data-value="ambient-dock"')).toBeLessThan(settingsHtml.indexOf('data-value="accordion-pill"'));
    expect(settingsHtml.indexOf('data-value="accordion-pill"')).toBeLessThan(settingsHtml.indexOf('data-value="tri-icon"'));
  });

  it('keeps permanent color-matched 36px V12 ringless A across every mode and flat amber speaker during talkback', () => {
    // Resting Info slide: bare ringless Automater A in darkened primary blue token, NO data-tauri-drag-region on button
    const infoHtml = renderApp(v13View());
    expect(infoHtml).toContain('class="v13-brand is-hero-a" data-render-key="v13-brand" data-action="v13-mode-cycle"');
    expect(infoHtml).not.toMatch(/<button[^>]+v13-brand[^>]+data-tauri-drag-region/);
    expect(infoHtml).toContain('class="v13-hero-a-glyph" style="background:var(--v13-logo-info, #165eb3);"');
    expect(infoHtml).not.toContain('v13-hero-ring');
    expect(infoHtml).not.toContain('hd-hero-mark-stack');

    // Alerts / Live Approval: alternate darker amber ringless A
    const alertHtml = renderApp(v13View({}, { wingsuit: SAMPLE_V13_WINGSUIT }));
    expect(alertHtml).toContain('class="v13-brand is-hero-a is-amber-a"');
    expect(alertHtml).toContain('class="v13-hero-a-glyph" style="background:var(--v13-logo-amber, #ad720b);"');

    // Permanent alternate darker color-matched A across Search, Control, and Dictation (never swapped for icon)
    const searchHtml = renderApp(v13View({ barMode: 'search' }));
    expect(searchHtml).toContain('class="v13-brand is-hero-a is-pale-blue"');
    expect(searchHtml).toContain('class="v13-hero-a-glyph" style="background:var(--v13-logo-search, #2e78cf);"');
    expect(searchHtml).toContain('is-v13-search');
    // Inline microphone button sits directly to the left of the down caret on Search input
    expect(searchHtml).toContain('class="v13-input-mic" data-action="search-voice-toggle"');
    expect(searchHtml.indexOf('data-action="search-voice-toggle"')).toBeLessThan(searchHtml.indexOf('data-action="hd-toggle-expand"'));

    const controlHtml = renderApp(v13View({ barMode: 'wingsuit-input' }));
    expect(controlHtml).toContain('class="v13-brand is-hero-a is-green"');
    expect(controlHtml).toContain('class="v13-hero-a-glyph" style="background:var(--v13-logo-green, #0c855d);"');
    expect(controlHtml).toContain('is-v13-green');
    // Idle Control bar omits redundant top-bar Live pill (only shown while Live is active); crisp white mic sits left of caret
    expect(controlHtml).not.toContain('class="v13-top-live');
    expect(controlHtml).toContain('class="v13-input-mic is-green" data-action="wingsuit-voice-toggle"');
    expect(controlHtml.indexOf('data-action="wingsuit-voice-toggle"')).toBeLessThan(controlHtml.indexOf('data-action="hd-toggle-expand"'));

    const dictateHtml = renderApp(v13View({ barMode: 'dictate' }, { phase: 'listening', liveText: 'testing dictation' }));
    expect(dictateHtml).toContain('class="v13-brand is-hero-a is-rose"');
    expect(dictateHtml).toContain('class="v13-hero-a-glyph" style="background:var(--v13-logo-rose, #ae223e);"');
    expect(dictateHtml).toContain('is-v13-rose');

    // Speaking AI Alert -> clickable amber speaker invoking v13-talkback-stop
    const speakingHtml = renderApp(v13View({}, {
      bar: {
        content: 'agent',
        stage: 'press',
        countdown: null,
        fading: false,
        agent: { text: 'CI finished green.', durationMs: 2400, kind: 'agent' },
      },
    }));
    expect(speakingHtml).toContain('class="v13-brand is-amber is-speaker"');
    expect(speakingHtml).toContain('data-action="v13-talkback-stop"');
    expect(speakingHtml).toContain('class="v13-wave is-amber"');
    expect(speakingHtml).toContain('CI finished green.');
  });

  it('renders V18 3-pillar Telescoping Pill (Speak removed) and V17 4-pillar Accordion Pill with monochrome inactive CSS', () => {
    // V18 (ambient-dock): 3 pillars ONLY (Control · Search · Monitor) — Small icons default when idle!
    const v18IdleHtml = renderApp(v13View());
    expect(v18IdleHtml).toContain('class="v13-tp-wrap is-telescoping is-idle is-small-icons"');
    expect(v18IdleHtml).not.toContain('class="v13-tp-idle"');
    expect(v18IdleHtml).not.toContain('class="v13-tri-slits"');
    expect(v18IdleHtml).toContain('data-action="v13-nav-mode" data-value="control"');
    expect(v18IdleHtml).toContain('data-action="v13-nav-mode" data-value="search"');
    expect(v18IdleHtml).toContain('data-action="v13-nav-mode" data-value="alerts"');
    expect(v18IdleHtml).not.toContain('data-action="v13-nav-mode" data-value="dictate"');

    // Selecting idlePillStyle: 'color-bars' renders the 3 colored vertical slits idle chip
    const v18ColorBarsHtml = renderApp(v13View({}, {
      settings: { ...BOARDS.StripV13.state.settings, idlePillStyle: 'color-bars' },
    }));
    expect(v18ColorBarsHtml).toContain('class="v13-tp-wrap is-telescoping is-idle"');
    expect(v18ColorBarsHtml).toContain('class="v13-tp-idle"');
    expect(v18ColorBarsHtml).toContain('class="v13-tri-slits"');

    // V18 Expanded Search drawer promotes top bar into unified main nav (all 3 pillars stay visible via is-expanded-nav)
    // and removes the redundant [Control | Search | Monitor] drawer tab bar!
    const v18SearchDrawer = renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'search' }, { wingsuit: SAMPLE_V13_WINGSUIT }));
    expect(v18SearchDrawer).toContain('class="v13-tp-wrap is-telescoping is-expanded-nav"');
    expect(v18SearchDrawer).not.toContain('class="hd-d-tabs v13-tabs');
    expect(v18SearchDrawer).toContain('class="v13-tp-it is-s is-active" aria-pressed="true" data-action="v13-nav-mode" data-value="search"');
    expect(v18SearchDrawer).toContain('class="v13-tabs-head v13-subnav-head"');
    expect(v18SearchDrawer).toContain('class="v13-subnav-pills"');
    expect(v18SearchDrawer).not.toContain('data-action="v13-nav-mode" data-value="dictate"');
    // Unread amber pip on inactive Monitor when attention is waiting
    expect(v18SearchDrawer).toContain('class="v13-tp-pip"');

    // V18 Global dictation hotkey pops standalone rose Speak hero pill + inline Stop pill (never ■ morph)
    const v18DictLive = renderApp(v13View({ barMode: 'dictate' }, { phase: 'listening' }));
    expect(v18DictLive).toContain('class="v13-tp-wrap is-rose-hero"');
    expect(v18DictLive).toContain('class="v13-tp-it is-d is-active" aria-pressed="true" data-action="v13-nav-mode" data-value="dictate"');
    expect(v18DictLive).toContain('class="v13-stop-pill is-rose" data-action="dictation-stop"');
    expect(v18DictLive).not.toContain('width="11.5" height="11.5"');

    // V17 (accordion-pill): 4 pillars (Control · Search · Speak · Monitor) in top bar + passive Speak with Start pill
    const v17Settings = { ...BOARDS.StripV13.state.settings, barLayout: 'accordion-pill' as const };
    const v17Drawer = renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'search' }, { settings: v17Settings }));
    expect(v17Drawer).toContain('class="v13-tp-wrap is-accordion"');
    expect(v17Drawer).not.toContain('class="hd-d-tabs v13-tabs');
    expect(v17Drawer).toContain('data-action="v13-nav-mode" data-value="dictate"');
    expect(v17Drawer).toContain('>Speak<');

    const v17DictReady = renderApp(v13View({ barMode: 'dictate', dictateReadyMode: true }, { phase: 'idle', settings: v17Settings }));
    expect(v17DictReady).toContain('<strong>Dictate</strong> · Tap to start speaking');
    expect(v17DictReady).toContain('class="v13-stop-pill is-start" data-action="dictation-toggle"');
    expect(v17DictReady).not.toContain('Starting mic…');

    // CSS locks enlarged 36px V12 ringless A pulled left, tight gap to pill, 13px right breathing space, and monochrome inactive slate
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toContain('url(\'/automater-a-only-mask.png\')');
    expect(css).not.toContain('automater-ring-mask.png');
    expect(css).not.toContain('automater-a-fullframe-mask.png');
    expect(css).toContain('width: 33px;\n  height: 33px;');
    expect(css).toContain('margin-right: -3px;');
    expect(css).toContain('margin-right: 7px;');
    expect(css).toContain('.v13-tp-wrap.is-telescoping .v13-tp-it:not(.is-active)');
    expect(css).toContain('color: #7a8fa8;');
  });

  it('cycles modes via logo click and Tab for both V18 (3-pillar) and V17 (4-pillar), and wires Control auto-speak', () => {
    // 1. V18 (ambient-dock) Collapsed cycle: Idle -> Control -> Search -> Alerts -> Idle (Speak removed!)
    const v18Collapsed = v13View();
    const v18CollapsedVisited: string[] = [];
    for (let i = 0; i < 4; i++) {
      const surface = resolveBarSurface(v18Collapsed);
      const cur = resolveV13ActiveMode(v18Collapsed, surface);
      const res = cycleV13Mode(v18Collapsed, cur);
      v18CollapsedVisited.push(res.target);
      expect(res.expanded).toBe(false);
    }
    expect(v18CollapsedVisited).toEqual(['control', 'search', 'alerts', 'idle']);

    // 2. V18 Expanded 3-tab drawer cycle: Control -> Search -> Alerts -> Control
    const v18Expanded = v13View({ hdExpanded: true, v13DrawerTab: 'control', barMode: 'wingsuit' });
    const v18ExpandedVisited: string[] = [];
    for (let i = 0; i < 3; i++) {
      const surface = resolveBarSurface(v18Expanded);
      const cur = resolveV13ActiveMode(v18Expanded, surface);
      const res = cycleV13Mode(v18Expanded, cur);
      v18ExpandedVisited.push(res.target);
      expect(res.expanded).toBe(true);
    }
    expect(v18ExpandedVisited).toEqual(['search', 'alerts', 'control']);

    // 3. V17 (accordion-pill) Collapsed 4-pillar cycle: Idle -> Control -> Search -> Dictate -> Alerts -> Idle
    const v17Settings = { ...BOARDS.StripV13.state.settings, barLayout: 'accordion-pill' as const };
    const v17Collapsed = v13View({}, { settings: v17Settings });
    const v17Visited: string[] = [];
    for (let i = 0; i < 5; i++) {
      const surface = resolveBarSurface(v17Collapsed);
      const cur = resolveV13ActiveMode(v17Collapsed, surface);
      const res = cycleV13Mode(v17Collapsed, cur);
      v17Visited.push(res.target);
    }
    expect(v17Visited).toEqual(['control', 'search', 'dictate', 'alerts', 'idle']);

    // Verify main.ts wires HOTKEY_ACTION_EVENT, mini_talkback_stop, Control auto-speak, Search voice auto-execute, and accordion-pill
    const mainTs = readFileSync(new URL('./main.ts', import.meta.url), 'utf8');
    expect(mainTs).toContain('HOTKEY_ACTION_EVENT');
    expect(mainTs).toContain('mini_talkback_stop');
    expect(mainTs).toContain('defaultHotkeyAction');
    expect(mainTs).toContain('cycleV13Mode');
    expect(mainTs).toContain('accordion-pill');
    expect(mainTs).toContain('triggerWingsuitVoiceStart()');
    expect(mainTs).toContain("value === 'voice' && hasHost");
  });

  it('spins caret continuously clockwise (+180deg) and expands cleanly from EVERY bar state', () => {
    const spinView = v13View({ caretSpinDeg: 0 });
    expect(advanceCaretSpin(spinView)).toBe(180);
    expect(advanceCaretSpin(spinView)).toBe(360);
    expect(advanceCaretSpin(spinView)).toBe(540);

    // Every bar state must expand on 1 click of caret and collapse cleanly on the next click
    const cases: { name: string; make: () => View; slide?: V13AmbientSlideKind; expectCtx?: string; expectTab?: string; expectAlertsFilter?: string }[] = [
      { name: 'ticker-jobs', make: () => v13View(), slide: 'jobs', expectTab: 'control' },
      { name: 'ticker-usage', make: () => v13View({ v13AmbientIndex: 1 }), slide: 'usage', expectTab: 'alerts' },
      { name: 'ticker-news', make: () => v13View({ v13AmbientIndex: 2 }), slide: 'news', expectCtx: 'news' },
      { name: 'ticker-speeds', make: () => v13View({ v13AmbientIndex: 3 }), slide: 'speeds', expectTab: 'alerts' },
      { name: 'ticker-hotkey', make: () => v13View({ v13AmbientIndex: 4 }), slide: 'hotkey', expectTab: 'control' },
      { name: 'live-alert', make: () => v13View({}, { wingsuit: SAMPLE_V13_WINGSUIT }), expectCtx: 'alert' },
      { name: 'search', make: () => v13View({ barMode: 'search' }), expectTab: 'search' },
      // V18 routes dictation expansion cleanly to Monitor -> Voice sub-tab
      { name: 'dictate-v18', make: () => v13View({ barMode: 'dictate' }, { phase: 'listening' }), expectTab: 'alerts', expectAlertsFilter: 'voice' },
      // V17 routes dictation expansion to its Speak tab
      {
        name: 'dictate-v17',
        make: () => v13View({ barMode: 'dictate' }, { phase: 'listening', settings: { ...BOARDS.StripV13.state.settings, barLayout: 'accordion-pill' } }),
        expectTab: 'dictate',
      },
      {
        name: 'wingsuit-voice',
        make: () => v13View({}, { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 0, voicePhase: 'listening' } }),
        expectTab: 'control',
      },
      { name: 'wingsuit-input', make: () => v13View({ barMode: 'wingsuit-input' }), expectTab: 'control' },
      {
        name: 'working-with-collapse-latch',
        make: () => v13View(
          { hdExpanded: false, hdUserCollapsedRunId: 'run-99' },
          { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 0, runId: 'run-99', runStage: 'Running tests…' } },
        ),
        expectTab: 'control',
      },
      {
        name: 'agent-speaking',
        make: () => v13View({}, {
          bar: { content: 'agent', stage: 'press', countdown: null, fading: false, agent: { text: 'Done.', durationMs: 2000 } },
        }),
        expectTab: 'alerts',
      },
      { name: 'inline-error', make: () => v13View({ barInlineError: 'Mic denied' }), expectTab: 'control' },
    ];

    for (const tc of cases) {
      const v = tc.make();
      const sBefore = resolveBarSurface(v);
      const isOpenBefore = isV13SurfaceExpanded(v, sBefore);
      expect(isOpenBefore).toBe(false);

      const opened = toggleV13Expand(v, {
        currentAmbientSlide: tc.slide ?? currentV13AmbientSlide(v),
        surfaceKind: sBefore.kind,
        alertSessionId: 'claude-payments',
        isOpen: isOpenBefore,
      });
      expect(opened).toBe('opened');
      expect(v.caretSpinDeg).toBe(180);
      expect(isV13SurfaceExpanded(v, resolveBarSurface(v))).toBe(true);
      if (tc.expectCtx) {
        expect(v.v13ContextCard?.kind).toBe(tc.expectCtx);
      } else if (tc.expectTab) {
        expect(resolveV13DrawerTab(v)).toBe(tc.expectTab);
      }
      if (tc.expectAlertsFilter) {
        expect(v.v13AlertsFilter).toBe(tc.expectAlertsFilter);
      }
      // Collapse back cleanly -> caret spins clockwise to 360deg
      const closed = toggleV13Expand(v, {
        currentAmbientSlide: tc.slide ?? currentV13AmbientSlide(v),
        surfaceKind: resolveBarSurface(v).kind,
        isOpen: true,
      });
      expect(closed).toBe('closed');
      expect(v.caretSpinDeg).toBe(360);
      expect(isV13SurfaceExpanded(v, resolveBarSurface(v))).toBe(false);
    }

    // Resize handle is narrow (4px) and stays z-index: 2 below .hd-controls (4) and .v13-chev (5)
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toMatch(/\.hd-resize-handle\s*\{[^}]*width:\s*4px;[^}]*z-index:\s*2;/u);
    expect(css).toMatch(/\.v13-chev\s*\{[^}]*z-index:\s*5;/u);
  });

  it('cycles all 6 Ambient Info slides including 6 Usage Rings, News, Live Speeds, and Master Default Hotkey Toggler', () => {
    const base = v13View();
    const slides = availableV13AmbientSlides(base);
    expect(slides).toEqual(['jobs', 'usage', 'news', 'speeds', 'hotkey', 'last-ai']);

    // Slide 0: Active Jobs
    const jobsHtml = renderApp(v13View({ v13AmbientIndex: 0 }));
    expect(jobsHtml).toContain('AIs active');

    // Slide 1: 6 Tight Automater Lite Usage Rings with real brand marks
    const usageHtml = renderApp(v13View({ v13AmbientIndex: 1 }));
    expect(usageHtml).toContain('class="v13-rings-cluster"');
    expect(usageHtml.match(/class="v13-lite-ring"/g)).toHaveLength(6);
    expect(usageHtml).toContain('>C</text>');
    expect(usageHtml).toContain('>B</text>');
    expect(usageHtml).toContain('>A</text>');
    expect(usageHtml).toContain('data-action="v13-open-usage-provider" data-value="claude"');

    // Slide 2: AI News & Releases (unified hover ‹ › arrows + 19px quiet timed ×)
    const newsHtml = renderApp(v13View({ v13AmbientIndex: 2 }));
    expect(newsHtml).toContain(SAMPLE_V13_NEWS[0].title);
    expect(newsHtml).toContain('data-action="v13-ambient-prev"');
    expect(newsHtml).toContain('data-action="v13-ambient-next"');
    expect(newsHtml).toContain('data-action="v13-ambient-dismiss" data-value="news"');
    expect(newsHtml).toContain('width:19px;height:19px;');

    // Unified hover ‹ › pager renders on EVERY idle slide (Jobs, Usage, News, Speeds, Hotkey, Last AI)
    for (let i = 0; i < slides.length; i++) {
      const slideHtml = renderApp(v13View({ v13AmbientIndex: i }));
      expect(slideHtml).toContain('class="v13-pager-pair v13-ambient-pager"');
      expect(slideHtml).toContain('data-action="v13-ambient-prev"');
      expect(slideHtml).toContain('data-action="v13-ambient-next"');
    }

    // Alerts also enter the ambient rotation when attention dots exist, and live/speaking alerts expose hover ‹ ›
    const withAlert = v13View({}, { wingsuit: SAMPLE_V13_WINGSUIT });
    expect(availableV13AmbientSlides(withAlert)).toContain('alerts');
    const liveAlertHtml = renderApp(withAlert);
    expect(liveAlertHtml).toContain('class="v13-pager-pair v13-ambient-pager"');
    expect(liveAlertHtml).toContain('data-action="v13-ambient-prev"');
    const speakAlertHtml = renderApp(v13View({}, {
      bar: {
        content: 'agent',
        stage: 'press',
        countdown: null,
        fading: false,
        agent: { text: 'Deploy finished.', durationMs: 2200, kind: 'agent' },
      },
    }));
    expect(speakAlertHtml).toContain('class="v13-pager-pair v13-ambient-pager"');
    expect(speakAlertHtml).toContain('data-action="v13-ambient-next"');

    // Slide 3: Live Model Speeds (amber bolt + top 3 speeds + timed ×)
    const speedsHtml = renderApp(v13View({ v13AmbientIndex: 3 }));
    expect(speedsHtml).toContain('142 t/s');
    expect(speedsHtml).toContain('AGY');
    expect(speedsHtml).toContain('118 t/s');
    expect(speedsHtml).toContain('Codex');
    expect(speedsHtml).toContain('data-action="v13-ambient-dismiss" data-value="speeds"');

    // Slide 4: Master Default Hotkey Toggler (active default expanded, siblings compact)
    const hotkeyHtml = renderApp(v13View({ v13AmbientIndex: 4 }));
    expect(hotkeyHtml).toContain('data-action="v13-set-default-hotkey" data-value="search"');
    expect(hotkeyHtml).toContain('data-action="v13-set-default-hotkey" data-value="control"');
    expect(hotkeyHtml).toContain('data-action="v13-set-default-hotkey" data-value="dictate"');
    expect(hotkeyHtml).toContain('class="v13-hk-opt is-c-on" aria-pressed="true"');
    const hkSeg = hotkeyHtml.slice(hotkeyHtml.indexOf('class="v13-hk-seg"'));
    expect(hkSeg).toContain('>Control<');
    expect(hkSeg).not.toContain('>Search</span>');
    expect(hotkeyHtml).not.toContain('class="v13-tri-nav"');

    // Slide 5: Last AI Message
    const lastAiHtml = renderApp(v13View({ v13AmbientIndex: 5 }));
    expect(lastAiHtml).toContain('The payment tests passed.');
  });

  it('shows every key of the shortcut and what it does, at any bar width and in both layouts', () => {
    for (const barLayout of ['ambient-dock', 'accordion-pill'] as const) {
      for (const barWidth of [undefined, 352, 760]) {
        const html = renderApp(v13View({ v13AmbientIndex: 4 }, {
          settings: {
            ...BOARDS.StripV13.state.settings,
            hotkey: 'Ctrl+Alt+Shift+Space',
            defaultHotkeyAction: 'dictate',
            barLayout,
            barWidth,
          },
        }));
        const slide = html.slice(html.indexOf('data-render-key="v13-slide-hotkey"'));
        const keys = [...slide.matchAll(/class="v13-kcap">([^<]+)</gu)].map((match) => match[1]);
        expect(keys).toEqual(['Ctrl', 'Alt', 'Shift', 'Space']);
        expect(slide).toContain('<span class="v13-hk-lbl">Dictate</span>');
      }
    }

    // The row drops its extras by the room it really has, so the three-way switch is never cut off.
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toMatch(/\.v13-hk-row \{[^}]*container: v13-hk \/ inline-size;/u);
    expect(css).toMatch(/@container v13-hk \(max-width: \d+px\) \{\s*\.v13-hk-lbl \{ display: none; \}/u);
  });

  it('renders Band 2 Direct Context Expansions: Lite Provider Detail, Alert Inspect, and News Feed', () => {
    // 1. Click Usage Ring -> Automater Lite Provider Detail Card
    const providerView = v13View({
      v13ContextCard: { kind: 'usage-provider', provider: 'claude' },
      caretSpinDeg: 180,
    });
    const provHtml = renderApp(providerView);
    expect(provHtml).toContain('data-render-key="v13-ctx-provider-claude"');
    expect(provHtml).toContain('Claude');
    expect(provHtml).toContain('Max 20x');
    expect(provHtml).toContain('r***@automater.ai');
    expect(provHtml).toContain('94 t/s · 0.6s');
    expect(provHtml).toContain('5-hour session');
    expect(provHtml).toContain('7-day weekly');
    expect(provHtml).toContain('Refresh usage');
    expect(provHtml).toContain('Open in Lite ↗');
    expect(provHtml).toContain('data-action="v13-context-close"');
    expect(computeBarSize(providerView).height).toBeGreaterThan(180);

    // 2. Expand Live Alert -> Direct Alert Inspect Card
    const alertView = v13View(
      { v13ContextCard: { kind: 'alert', sessionId: 'claude-payments' }, caretSpinDeg: 180 },
      { wingsuit: SAMPLE_V13_WINGSUIT },
    );
    const alertHtml = renderApp(alertView);
    expect(alertHtml).toContain('data-render-key="v13-ctx-alert"');
    expect(alertHtml).toContain('payments-api');
    expect(alertHtml).toContain('id="v13-alert-reply-input"');
    expect(alertHtml).toContain('Open Monitor →');
    expect(alertHtml).toContain('>Deny<');
    expect(alertHtml).toContain('>Approve<');

    // 3. Expand AI News -> Direct News Feed Card
    const newsView = v13View({ v13ContextCard: { kind: 'news' }, caretSpinDeg: 180 });
    const newsHtml = renderApp(newsView);
    expect(newsHtml).toContain('data-render-key="v13-ctx-news"');
    expect(newsHtml).toContain('AI News &amp; Releases');
    expect(newsHtml).toContain(SAMPLE_V13_NEWS[1].title);
    expect(newsHtml).toContain('data-action="v13-news-refresh"');
    expect(newsHtml).toContain('All intel ↗');
  });

  it('renders Band 3 Unified 4-Tab Tool Drawer (Search, 2-way Control, Dictate, Yellow Alerts Hub) with V13.2 precision nav', () => {
    // V13.2 CSS precision checks for 33px nav tray, 25px tabs, cap-trimmed 10.6px labels, 31×31 optically-inset Big ×
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toMatch(/\.hd-d-tabs,\s*\.v13-tabs\s*\{[^}]*height:\s*33px;[^}]*border-radius:\s*10px;/u);
    expect(css).toMatch(/\.hd-d-tab,\s*\.v13-tab\s*\{[^}]*height:\s*25px;[^}]*border-radius:\s*7\.5px;/u);
    expect(css).toContain('font-size: 10.6px;');
    expect(css).toContain('text-box-trim: trim-both;');
    expect(css).toContain('text-box-edge: cap alphabetic;');
    expect(css).toContain('.v13-big-x.is-nav-x {\n  width: 31px;\n  height: 31px;\n  margin: 1px;\n  border-radius: 9px;');
    expect(css).toContain('.mini .v13-search-box-input:focus-visible');
    expect(css).toContain('.mini .v13-reply-input:focus-visible');
    expect(css).toContain(":root[data-mini-color-style='matte-charcoal']");
    expect(css).toContain(":root[data-mini-color-style='lite-blue']");
    expect(css).toContain('.v13-lite-ring.is-empty .v13-lite-ring-track');
    expect(css).toContain('linear-gradient(180deg, rgba(var(--v13-prov-rgb, 217, 119, 87), 0.14) 0%, transparent 42%),\n    var(--v13-card)');

    // Tab 1: Search — single search input lives in top hat bar; drawer top row holds scope filters + Big ×
    const searchDrawer = renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'search', barMode: 'search' }));
    expect(searchDrawer).toContain('id="bar-search-input"');
    expect(searchDrawer).toContain('class="v13-tabs-head v13-subnav-head"');
    expect(searchDrawer).toContain('payments-api retry loop');
    expect(searchDrawer).toContain('Last 7d ▾');
    expect(searchDrawer).toContain('Type to search');
    expect(searchDrawer).toContain('class="v13-big-x is-nav-x"');
    expect(searchDrawer).toContain('width="12.5" height="12.5"');

    // Tab 2: Control — 2-way Background | Drive promoted to top subnav beside Big × (Guide removed!)
    const controlDrawer = renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'control' }));
    expect(controlDrawer).toContain('class="v13-seg v13-subnav-seg"');
    expect(controlDrawer).toContain('Go Live');
    expect(controlDrawer).toContain('data-value="background"><span class="v13-seg-two"><b>Background</b><small>One app</small></span></button>');
    expect(controlDrawer).toContain('data-value="drive"><span class="v13-seg-two"><b>Drive</b><small>Full desktop</small></span></button>');
    expect(controlDrawer).not.toContain('data-value="guide"');
    expect(controlDrawer).not.toContain('>Guide<');

    // Tab 3 (V17 Accordion Pill): Speak — Live transcript + blinking rose cursor + 4-way Format Lens + History
    const dictateDrawer = renderApp(v13View(
      { hdExpanded: true, v13DrawerTab: 'dictate' },
      {
        phase: 'listening',
        liveText: 'ship option a v13',
        liveTentative: 'today',
        settings: { ...BOARDS.StripV13.state.settings, barLayout: 'accordion-pill' },
      },
    ));
    expect(dictateDrawer).toContain('class="v13-transcript-box is-live"');
    expect(dictateDrawer).toContain('class="v13-cursor-bar"');
    expect(dictateDrawer).toContain('ship option a v13');
    for (const lens of ['raw', 'clean', 'bullets', 'email']) {
      expect(dictateDrawer).toContain(`data-action="voice-lens" data-value="${lens}"`);
    }
    expect(dictateDrawer).toContain('Parakeet Local · Cursor');

    // Tab 4: Monitor (Yellow Hub) — All | Actions | Usage & Speeds | Voice | News
    const alertsAll = renderApp(v13View(
      { hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'all' },
      { wingsuit: SAMPLE_V13_WINGSUIT },
    ));
    expect(alertsAll).toContain('Actionable Now');
    expect(alertsAll).toContain('Actions (1)');
    expect(alertsAll).toContain('Usage &amp; Speeds');
    expect(alertsAll).toContain('data-action="v13-alerts-filter" data-value="voice"');
    expect(alertsAll).toContain('Latest News');

    // Monitor -> Voice sub-tab: unified Incoming (IN) dictated & Outgoing (OUT) spoken history + Format Lens
    const alertsVoice = renderApp(v13View(
      {
        hdExpanded: true,
        v13DrawerTab: 'alerts',
        v13AlertsFilter: 'voice',
        history: [
          { id: 'in-1', text: 'Ship both V18 and V17 layouts live', at: new Date(FIXTURE_NOW - 120_000).toISOString(), engine: 'parakeet', model: 'parakeet-tdt-0.6b-v3', inserted: true },
        ],
        agents: [
          { id: 'out-1', text: 'Claude finished running the tests.', at: new Date(FIXTURE_NOW - 60_000).toISOString(), voice: 'af_heart', durationMs: 2200, volume: 0.9 },
        ],
      },
    ));
    expect(alertsVoice).toContain('Dictation &amp; Voice History');
    expect(alertsVoice).toContain('class="v13-dir-badge is-in">IN<');
    expect(alertsVoice).toContain('class="v13-dir-badge is-out">OUT<');
    expect(alertsVoice).toContain('Ship both V18 and V17 layouts live');
    expect(alertsVoice).toContain('Claude finished running the tests.');
    expect(alertsVoice).toContain('data-action="copy" data-take="in-1"');
    expect(alertsVoice).toContain('data-action="copy-agent" data-line="out-1"');
    expect(alertsVoice).toContain('data-action="activity-replay" data-line="out-1"');
    expect(alertsVoice).toContain('data-action="dictation-toggle"');

    const alertsUsageSpeeds = renderApp(v13View({
      hdExpanded: true,
      v13DrawerTab: 'alerts',
      v13AlertsFilter: 'usage-speeds',
    }));
    expect(alertsUsageSpeeds.match(/class="v13-blend-row"/g)).toHaveLength(6);
    expect(alertsUsageSpeeds).toContain('AGY');
    expect(alertsUsageSpeeds).toContain('142 t/s');
    expect(alertsUsageSpeeds).toContain('Codex');
    expect(alertsUsageSpeeds).toContain('Grok Bot');
    expect(alertsUsageSpeeds).toContain('Claude');
    expect(alertsUsageSpeeds).toContain('Kimi');
    expect(alertsUsageSpeeds).toContain('class="v13-spark"');
    expect(alertsUsageSpeeds).toContain('Refresh all');
    expect(computeBarSize(v13View({ hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'usage-speeds' })).height).toBeLessThanOrEqual(520);

    const alertsActions = renderApp(v13View(
      { hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'actions' },
      { wingsuit: SAMPLE_V13_WINGSUIT },
    ));
    expect(alertsActions).toContain('Running in Background');
    expect(alertsActions).toContain('id="v13-alert-reply-input"');

    const alertsNews = renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'news' }));
    expect(alertsNews).toContain(SAMPLE_V13_NEWS[0].title);
    expect(alertsNews).toContain('Refresh feed');
  });

  it('enforces strict Community neutrality across V13 bar, provider cards, and 4-tab drawer', () => {
    const commBase = v13View({}, {
      official: false,
      usage: SAMPLE_V13_USAGE,
      modelSpeeds: SAMPLE_V13_SPEEDS,
      newsHeadlines: SAMPLE_V13_NEWS,
    });
    // Community ambient slides omit official-only News & Speeds
    expect(availableV13AmbientSlides(commBase)).toEqual(['jobs', 'usage', 'hotkey', 'last-ai']);

    const surfaces = [
      renderApp(commBase),
      renderApp(v13View({ v13ContextCard: { kind: 'usage-provider', provider: 'claude' } }, { official: false, usage: SAMPLE_V13_USAGE })),
      renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'search' }, { official: false })),
      renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'control' }, { official: false })),
      renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'dictate' }, { official: false })),
      renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'all' }, { official: false, newsHeadlines: [] })),
      renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'usage-speeds' }, { official: false })),
    ];

    for (const html of surfaces) {
      expect(html).not.toContain('v13-hero-a-glyph');
      expect(html).not.toContain('automater-a-only-mask');
      expect(html).not.toContain('automater-ring-mask');
      expect(html).not.toContain('automater-a-fullframe-mask');
      expect(html).not.toContain('automater-a-mask');
      expect(html).not.toContain('Open in Lite');
      expect(html).not.toContain('All intel');
      expect(html).not.toContain('Automater Fast');
      expect(html).not.toContain('Free credits');
    }
    expect(surfaces[0]).toContain('class="v13-brand is-community-mono"');
  });

  it('caps visible usage rings on narrow custom widths and keeps expanded drawer at >=408px', () => {
    const narrow = v13View({ v13AmbientIndex: 1 }, {
      usage: SAMPLE_V13_USAGE,
      settings: { ...v13View().state.settings, barWidth: 323 },
    });
    const html = renderApp(narrow);
    const ringCount = (html.match(/data-action="v13-open-usage-provider"/gu) ?? []).length;
    expect(ringCount).toBe(5);

    const standard = v13View({ v13AmbientIndex: 1 }, { usage: SAMPLE_V13_USAGE });
    const stdCount = (renderApp(standard).match(/data-action="v13-open-usage-provider"/gu) ?? []).length;
    expect(stdCount).toBe(6);

    const v17Standard = v13View({ v13AmbientIndex: 1 }, {
      usage: SAMPLE_V13_USAGE,
      settings: { ...v13View().state.settings, barLayout: 'accordion-pill' },
    });
    const v17Count = (renderApp(v17Standard).match(/data-action="v13-open-usage-provider"/gu) ?? []).length;
    expect(v17Count).toBe(6);

    const expandedSize = computeBarSize(v13View({ hdExpanded: true, v13DrawerTab: 'alerts' }, {
      settings: { ...v13View().state.settings, barWidth: 323 },
    }));
    expect(expandedSize.width).toBe(444);
  });

  it('upgrades Control Go Live with top-bar Live left of Mic, Live Session Card, error surfacing, and 1-click Live Engine picker', () => {
    // 1. Control drawer (Live off): 1-click Live Engine pills + liveError surfacing
    const drawerOff = renderApp(v13View(
      { hdExpanded: true, v13DrawerTab: 'control' },
      {
        wingsuit: {
          ...SAMPLE_V13_WINGSUIT,
          attentionAgents: 0,
          livePhase: 'off',
          liveVoiceMode: 'auto',
          liveError: 'ws_connect_failed',
        },
      },
    ));
    expect(drawerOff).toContain('class="v13-mode-cue"');
    expect(drawerOff).toContain('<span>Select</span><span>Mode</span>');
    expect(drawerOff).toContain('class="v13-cue-arr is-right"');
    expect(drawerOff).not.toContain('class="v13-cue-arr is-down"');
    expect(drawerOff).toContain('class="v13-live-action-card"');
    expect(drawerOff).toContain('Live Voice Control');
    expect(drawerOff).toContain('class="v13-emerald-solid"');
    expect(drawerOff).toContain('<span>Go Live</span><span class="v13-cta-arr" aria-hidden="true">→</span>');
    expect(drawerOff).not.toContain('class="v13-top-live');
    expect(drawerOff).toContain('class="v13-eng-chip"');
    expect(drawerOff).toContain('data-action="wingsuit-live-voice-mode-btn" data-value="gemini-live"');
    expect(drawerOff).toContain('id="bar-ws-input"');
    expect(drawerOff).not.toContain('id="v13-control-input"');
    // liveError is visibly rendered instead of swallowed
    expect(drawerOff).toContain('hd-inline-reply is-warn');

    // 2. Control Live active: top bar pulses Live left of Mic, drawer shows Live Session Card
    const liveView = v13View(
      { hdExpanded: true, v13DrawerTab: 'control', barMode: 'wingsuit' },
      {
        wingsuit: {
          ...SAMPLE_V13_WINGSUIT,
          attentionAgents: 0,
          livePhase: 'listening',
          liveProviderLabel: 'Live · Gemini 1',
          voiceTranscript: 'open the staging dashboard',
          pendingConfirm: 'Click Deploy to staging?',
        },
      },
    );
    const liveHtml = renderApp(liveView);
    expect(liveHtml).toContain('class="v13-top-live is-live"');
    expect(liveHtml.indexOf('class="v13-top-live is-live"')).toBeLessThan(liveHtml.indexOf('data-action="wingsuit-voice-toggle"'));
    expect(liveHtml).toContain('data-render-key="v13-live-panel"');
    expect(liveHtml).toContain('Live · Gemini 1');
    expect(liveHtml).toContain('open the staging dashboard');
    expect(liveHtml).toContain('Click Deploy to staging?');
    expect(liveHtml).toContain('>End Live<');
  });

  describe('an order Mini must ask about, as the real host sends it (without steps of its own)', () => {
    const asking = (stages = 0): View => v13View(
      {
        hdExpanded: true,
        v13DrawerTab: 'control',
        barMode: 'wingsuit',
        hdActiveTaskTitle: 'close tab',
        hdRunSteps: [
          { id: 'heard', label: 'Heard "close tab"', status: 'done', durationMs: 300 },
          ...Array.from({ length: stages }, (_, n) => ({ id: `step-${n}`, label: `Stage ${n + 1}`, status: 'done' as const })),
          { id: 'working', label: 'Pressing keys…', status: 'working' },
        ],
      },
      {
        wingsuit: {
          ...SAMPLE_V13_WINGSUIT,
          attentionAgents: 0,
          bossDots: [],
          goal: undefined,
          runId: undefined,
          activeTask: undefined,
          steps: undefined,
          timeline: undefined,
          runStage: null,
          pendingConfirm: 'Press Ctrl+W?',
        },
      },
    );
    const count = (html: string, part: string): number => html.split(part).length - 1;

    it('shows the question once in the Control drawer, with Deny and Allow', () => {
      const drawer = renderApp(asking()).split('data-render-key="v13-now-box"')[1] ?? '';
      expect(count(drawer, 'Press Ctrl+W?')).toBe(1);
      expect(count(drawer, 'data-action="wingsuit-reject">Deny<')).toBe(1);
      expect(count(drawer, 'data-action="wingsuit-confirm">Allow<')).toBe(1);
    });

    it('offers to turn on accessibility only for an app that shows no buttons', () => {
      const offer = 'data-action="wingsuit-accessibility"';
      const shows = (accessibilityOn: boolean | null | undefined, extra: Partial<View> = {}): string => {
        const view = asking();
        return renderApp({
          ...view,
          ...extra,
          state: { ...view.state, wingsuit: { ...view.state.wingsuit!, accessibilityOn } },
        });
      };
      const surfaces: Partial<View>[] = [
        {},
        { v13ContextCard: { kind: 'alert' } },
        { v13DrawerTab: 'alerts', v13AlertsOpen: true, v13AlertsFilter: 'actions' },
      ];
      for (const extra of surfaces) {
        expect(count(shows(false, extra), offer)).toBe(1);
        expect(shows(false, extra)).toContain('Control cannot see the buttons in this app.');
        // It is on. What is open already has to start again.
        expect(count(shows(true, extra), offer)).toBe(0);
        expect(shows(true, extra)).toContain('restart this app');
        for (const other of [null, undefined]) {
          expect(shows(other, extra)).not.toContain(offer);
          expect(shows(other, extra)).not.toContain('restart this app');
        }
      }
      const height = (accessibilityOn: boolean | null): number => {
        const view = asking();
        return estimateV13CardHeight({
          ...view,
          v13ContextCard: { kind: 'alert' },
          state: { ...view.state, wingsuit: { ...view.state.wingsuit!, accessibilityOn } },
        });
      };
      expect(height(false)).toBeGreaterThan(height(null));
    });

    it('has room for an answer of several lines', () => {
      const height = (answer: string, dismissed = false): number => {
        const view = asking();
        const ws = view.state.wingsuit!;
        const task = { ...SAMPLE_V13_WINGSUIT.recentTasks[0], id: 'ws-9', answer };
        return estimateV13CardHeight({
          ...view,
          v13DrawerTab: 'control',
          wingsuitReplyDismissedId: dismissed ? 'ws-9' : null,
          state: { ...view.state, wingsuit: { ...ws, pendingConfirm: null, recentTasks: [task] } },
        });
      };
      const long = 'This app is black to Control. '.repeat(6);
      expect(height(long)).toBeGreaterThan(height('Done.') + 30);
      expect(height(long, true)).toBe(height('Done.'));
      expect(height(long.repeat(9)), 'it ends somewhere').toBeLessThan(height('Done.') + 130);
    });

    it('says what it waits for instead of claiming to work', () => {
      expect(currentWorkingStep(asking())).toBe('Press Ctrl+W?');
      expect(renderApp(asking())).not.toContain('>working<');
    });

    it('keeps the newest step and the question in sight after a long run', () => {
      const drawer = renderApp(asking(8)).split('data-render-key="v13-now-box"')[1] ?? '';
      expect(drawer).toContain('Pressing keys…');
      expect(drawer).toContain('data-action="wingsuit-confirm"');
    });
  });

  it('asks for consent in the strip while a drawer is open, so a typed order or reply is never lost', () => {
    const allow = 'data-action="ws-accept-disclosure"';
    const wingsuit = { ...SAMPLE_V13_WINGSUIT, attentionAgents: 0, disclosureAccepted: false };
    const order = v13View({ hdExpanded: true, v13DrawerTab: 'control', barMode: 'wingsuit' }, { wingsuit });
    expect(renderApp(order)).toContain('id="bar-ws-input"');
    expect(renderApp(order)).not.toContain(allow);
    expect(gateWingsuitUtterance(order, 'close tab')).toBe(false);
    expect(renderApp(order)).toContain(allow);

    const reply = v13View({ hdExpanded: true, v13DrawerTab: 'alerts', barMode: 'alert' }, { wingsuit });
    expect(gateWatchtowerReply(reply, 'session-1', 'Approve')).toBe(false);
    expect(renderApp(reply)).toContain(allow);
  });

  describe('says only what Mini really does', () => {
    const control = (mode: WingsuitState['mode'], platform: MiniState['platform'] = 'windows'): string => renderApp(v13View(
      { hdExpanded: true, v13DrawerTab: 'control' },
      { platform, wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 0, bossDots: [], mode } },
    ));
    const lit = (html: string): string[] =>
      [...html.matchAll(/aria-pressed="true" data-action="wingsuit-mode" data-value="(\w+)"/gu)].map((m) => m[1]);

    it('lights the mode it is in, and none for Guide, where a fresh install starts', () => {
      expect(lit(control('guide'))).toEqual([]);
      expect(control('guide')).toContain('Shows you where, you click');
      expect(lit(control('background'))).toEqual(['background']);
      expect(lit(control('drive'))).toEqual(['drive']);
    });

    it.each([
      ['windows', 'Your mouse stays free', 'Clicks move your mouse'],
      ['macos', 'Clicks move your mouse', 'Your mouse stays free'],
      ['linux', 'Clicks move your mouse', 'Your mouse stays free'],
    ] as const)('says what Background does with the mouse on %s', (platform, said, not) => {
      const state = { ...BOARDS.Wingsuit.state, platform, wingsuit: { ...SAMPLE_V13_WINGSUIT, mode: 'background' as const } };
      for (const html of [control('background', platform), renderWingsuit(state)]) {
        expect(html).toContain(said);
        expect(html).not.toContain(not);
      }
    });

    it.each([true, false])('shows "Confirm risky clicks" as always on, not as a switch (official: %s)', (official) => {
      const html = renderApp(v13View({ hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'ai-voice' }, { official }));
      const row = html.split('<strong>Confirm risky clicks</strong>')[1]?.split('class="v13-set-row"')[0] ?? '';
      expect(row).toContain('Always on');
      expect(row).not.toContain('role="switch"');
    });

    it('keeps an AI in sight when a reply did not reach it, with the typed words', () => {
      const undelivered: WingsuitTaskItem = {
        id: 'ws-1',
        utterance: 'Reply to payments-api: Approve',
        mode: 'background',
        usedInstant: true,
        usedRoutine: null,
        stepCount: 0,
        totalMs: 1,
        answer: 'Open Claude and answer there.',
        awaitingConfirm: null,
        completed: false,
      };
      const monitor = (): View => v13View(
        { hdExpanded: true, v13AlertsOpen: true, v13DrawerTab: 'alerts' },
        { wingsuit: SAMPLE_V13_WINGSUIT },
      );

      const pressed = monitor();
      expect(showUndeliveredReply(pressed, 'claude-payments', 'Approve', undelivered)).toBe(true);
      expect(renderApp(pressed)).toContain('data-render-key="v13-ctx-alert"');
      expect(renderApp(pressed)).toContain('role="status" aria-live="polite">Open Claude and answer there.</div>');
      expect(renderApp(pressed)).toContain('data-session="claude-payments" value=""');
      const quiet = v13View({ v13ContextCard: pressed.v13ContextCard }, { wingsuit: SAMPLE_V13_WINGSUIT });
      expect(computeBarSize(pressed).height).toBeGreaterThan(computeBarSize(quiet).height);

      const typed = monitor();
      expect(showUndeliveredReply(typed, 'claude-payments', 'Use the staging database', undelivered)).toBe(true);
      expect(renderApp(typed)).toContain('value="Use the staging database"');
      expect(renderApp(typed)).toContain('data-render-key="v13-reply:claude-payments"');
      // Claude got its answer in its own app: the next AI on the card gets neither the note nor the words.
      typed.state = {
        ...typed.state,
        wingsuit: {
          ...SAMPLE_V13_WINGSUIT,
          bossDots: SAMPLE_V13_WINGSUIT.bossDots.map((dot) => dot.sessionId === 'claude-payments'
            ? { ...dot, state: 'working' as const }
            : { ...dot, state: 'blocked' as const }),
        },
      };
      expect(renderApp(typed)).toContain('data-render-key="v13-ctx-alert"');
      expect(renderApp(typed)).not.toContain('Open Claude and answer there.');
      expect(renderApp(typed)).not.toContain('Use the staging database');
      // Its own key makes it a new field, so what the page still holds for Claude goes too.
      expect(renderApp(typed)).toContain('data-render-key="v13-reply:codex-web-docs"');

      const sent = monitor();
      expect(showUndeliveredReply(sent, 'claude-payments', 'Approve', { ...undelivered, completed: true })).toBe(false);
      expect(showUndeliveredReply(sent, 'claude-payments', 'Approve', { ...undelivered, awaitingConfirm: 'Sure?' })).toBe(false);
      expect(showUndeliveredReply(sent, 'claude-payments', 'Approve', undefined)).toBe(false);
      expect(sent.v13ContextCard).toBeUndefined();

      // The older bars have no such card: they say it above the AIs that wait.
      const older = monitor();
      older.v13AlertsOpen = false;
      older.hdExpanded = false;
      older.barPopover = 'watchtower';
      older.state = { ...older.state, settings: { ...older.state.settings, barLayout: 'hybrid' } };
      expect(showUndeliveredReply(older, 'claude-payments', 'Approve', undelivered)).toBe(true);
      expect(renderApp(older)).toContain('>Open Claude and answer there.</span>');
      expect(renderApp(older)).toContain('payments-api');
    });

    it('marks the last order as done only when it was', () => {
      const last = (completed: boolean, awaitingConfirm: string | null = null): string => renderApp(v13View(
        { hdExpanded: true, v13DrawerTab: 'control' },
        {
          wingsuit: {
            ...SAMPLE_V13_WINGSUIT,
            attentionAgents: 0,
            bossDots: [],
            recentTasks: [{
              id: 'ws-9',
              utterance: 'open github.com',
              mode: 'guide',
              usedInstant: true,
              usedRoutine: null,
              stepCount: 1,
              totalMs: 1,
              answer: null,
              awaitingConfirm,
              completed,
            }],
          },
        },
      )).split('class="v13-recent-run"')[1] ?? '';
      expect(last(true)).toContain('1 step · Completed</span>');
      expect(last(true)).toContain('>Done<');
      expect(last(false, 'Press Ctrl+W?')).toContain('1 step · Paused</span>');
      expect(last(false)).toContain('1 step · Not done</span>');
      expect(last(false)).not.toContain('>Done<');
    });
  });

  it('gates the always-visible bottom Super Admin Developer Tools dock strictly to Official superadmin accounts and reflects real-time provider/model', () => {
    // 1. Fail-closed for normal users, non-superadmin admins, signed-out users, and Community builds
    const normalUser = v13View({}, {
      official: true,
      wingsuit: {
        ...SAMPLE_V13_WINGSUIT,
        attentionAgents: 0,
        hosted: { ...SAMPLE_V13_WINGSUIT.hosted!, connected: true, role: 'user', isSuperAdmin: false },
      },
    });
    expect(isSuperAdminDevVisible(normalUser)).toBe(false);
    expect(superAdminDevDockHeight(normalUser)).toBe(0);
    expect(renderApp(normalUser)).not.toContain('v13-dev-dock');
    expect(computeBarSize(normalUser).height).toBe(52);

    const regularAdmin = v13View({}, {
      official: true,
      wingsuit: {
        ...SAMPLE_V13_WINGSUIT,
        attentionAgents: 0,
        hosted: { ...SAMPLE_V13_WINGSUIT.hosted!, connected: true, role: 'admin', isSuperAdmin: false },
      },
    });
    expect(isSuperAdminDevVisible(regularAdmin)).toBe(false);
    expect(renderApp(regularAdmin)).not.toContain('v13-dev-dock');

    const communityEvenIfFlagged = v13View({}, {
      official: false,
      wingsuit: {
        ...SAMPLE_V13_WINGSUIT,
        attentionAgents: 0,
        hosted: { ...SAMPLE_V13_WINGSUIT.hosted!, connected: true, role: 'superadmin', isSuperAdmin: true },
      },
    });
    expect(isSuperAdminDevVisible(communityEvenIfFlagged)).toBe(false);
    expect(renderApp(communityEvenIfFlagged)).not.toContain('v13-dev-dock');

    // 2. Visible at the bottom for Official superadmin, expands bar height cleanly, updates live telemetry
    const superIdle = v13View({}, {
      official: true,
      wingsuit: {
        ...SAMPLE_V13_WINGSUIT,
        attentionAgents: 0,
        providerSpec: 'automater:fast',
        hosted: {
          ...SAMPLE_V13_WINGSUIT.hosted!,
          connected: true,
          role: 'superadmin',
          isSuperAdmin: true,
          lastProvider: 'api.automater.ai',
          lastModel: 'automater-fast',
          lastModelMs: 218,
        },
      },
    });
    expect(isSuperAdminDevVisible(superIdle)).toBe(true);
    expect(superAdminDevDockHeight(superIdle)).toBe(35);
    expect(computeBarSize(superIdle).height).toBe(52 + 35);
    const superIdleHtml = renderApp(superIdle);
    expect(superIdleHtml).toContain('data-render-key="v13-dev-dock"');
    expect(superIdleHtml).toContain('api.automater.ai');
    expect(superIdleHtml).toContain('automater-fast');
    expect(superIdleHtml).toContain('218ms');

    // Expanded telemetry drawer adds 188px total dock height including 7px floating separation gap (356px with deep hosted traces)
    const superOpen = v13View({ v13DevExpanded: true }, superIdle.state);
    expect(superAdminDevDockHeight(superOpen)).toBe(188);
    expect(computeBarSize(superOpen).height).toBe(52 + 188);
    const superOpenHtml = renderApp(superOpen);
    expect(superOpenHtml).toContain('data-render-key="v13-dev-detail"');
    for (const label of ['STATE', 'BRAIN', 'API URL', 'LIVE', 'LOCAL', 'CORE', 'ROUTER']) {
      expect(superOpenHtml).toContain(`<span>${label}</span>`);
    }

    // Deep Automater Fast inspection: real upstream provider/model/URL, route table, and failover call trace
    const superDeep = v13View({ v13DevExpanded: true }, {
      official: true,
      wingsuit: {
        ...SAMPLE_V13_WINGSUIT,
        attentionAgents: 0,
        providerSpec: 'automater:fast',
        hosted: {
          ...SAMPLE_V13_WINGSUIT.hosted!,
          connected: true,
          role: 'superadmin',
          isSuperAdmin: true,
          lastProvider: 'openai',
          lastModel: 'gpt-5.4-mini',
          lastProtocol: 'openai_compatible',
          lastEndpoint: 'https://api.openai.com/v1/chat/completions',
          lastCredentialRef: 'oa-fast-main',
          lastBillingMode: 'payg',
          lastPolicyVersion: 14,
          lastModelMs: 265,
          configuredFastRoutes: [
            {
              provider: 'openai',
              model: 'gpt-5.4-mini',
              protocol: 'openai_compatible',
              endpoint: 'https://api.openai.com/v1/chat/completions',
              credentialRef: 'oa-fast-main',
              billingMode: 'payg',
              weight: 100,
              quarantined: false,
            },
          ],
          configuredVoiceRoute: {
            provider: 'openai',
            model: 'gpt-realtime-2.1-mini',
            protocol: 'openai_realtime_ws',
            endpoint: 'wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1-mini',
            credentialRef: 'oa-voice-prod',
            billingMode: 'payg',
            quarantined: false,
          },
          recentTraces: [
            {
              atMs: FIXTURE_NOW - 10_000,
              op: 'PLAN',
              hostedEndpoint: '/api/hosted-ai/v1/chat/completions',
              requestedModel: 'automater-fast',
              provider: 'openai',
              model: 'gpt-5.4-mini',
              protocol: 'openai_compatible',
              endpoint: 'https://api.openai.com/v1/chat/completions',
              credentialRef: 'oa-fast-main',
              billingMode: 'payg',
              ttftMs: 148,
              durationMs: 265,
              inputTokens: 312,
              outputTokens: 44,
              attempts: [
                {
                  attempt: 1,
                  legRole: 'primary',
                  provider: 'groq',
                  model: 'llama-4-scout',
                  endpoint: 'https://api.groq.com/openai/v1/chat/completions',
                  status: 'failed',
                  durationMs: 92,
                  errorCode: 'http_429',
                },
                {
                  attempt: 2,
                  legRole: 'failover',
                  provider: 'openai',
                  model: 'gpt-5.4-mini',
                  endpoint: 'https://api.openai.com/v1/chat/completions',
                  status: 'succeeded',
                  durationMs: 265,
                  errorCode: null,
                },
              ],
            },
          ],
        },
      },
    });
    expect(superAdminDevDockHeight(superDeep)).toBe(356);
    const superDeepHtml = renderApp(superDeep);
    expect(superDeepHtml).toContain('fast→openai');
    expect(superDeepHtml).toContain('gpt-5.4-mini');
    expect(superDeepHtml).toContain('Via Automater Hosted → openai');
    expect(superDeepHtml).toContain('AUTOMATER SERVER ROUTE TABLE');
    expect(superDeepHtml).toContain('CALLS VIA AUTOMATER HOSTED');
    expect(superDeepHtml).toContain('https://api.openai.com/v1/chat/completions');
    expect(superDeepHtml).toContain('wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1-mini');
    expect(superDeepHtml).toContain('#1 groq/llama-4-scout http_429');

    // Hosted Direct Voice switches live NET/MDL to voice→openai / gpt-realtime-2.1-mini
    // and clearly marks local Parakeet/Kokoro as bypassed (never implying dual STT!).
    const directVoiceView = v13View({ v13DevExpanded: true }, {
      ...superDeep.state,
      wingsuit: {
        ...superDeep.state.wingsuit!,
        livePhase: 'listening',
        liveProviderLabel: 'Automater · Direct voice',
      },
    });
    const directVoiceTel = resolveDevTelemetry(directVoiceView);
    expect(directVoiceTel.primaryProvider).toBe('voice→openai');
    expect(directVoiceTel.primaryModel).toBe('gpt-realtime-2.1-mini');
    expect(directVoiceTel.primaryEndpoint).toBe('wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1-mini');
    expect(directVoiceTel.liveActive).toBe(true);
    expect(directVoiceTel.localSpeechActive).toBe(false);
    expect(directVoiceTel.liveDisplay).toBe('ACTIVE (listening) · voice→openai · gpt-realtime-2.1-mini');
    expect(directVoiceTel.speechSummary).toContain('Bypassed during Direct Live');
    const directVoiceHtml = renderApp(directVoiceView);
    expect(directVoiceHtml).toContain('<span>LIVE</span>');
    expect(directVoiceHtml).toContain('<span>LOCAL</span>');
    expect(directVoiceHtml).toContain('ACTIVE (listening) · voice→openai · gpt-realtime-2.1-mini');
    expect(directVoiceHtml).toContain('Bypassed during Direct Live');

    // Idle state clearly labels LIVE as Standby and LOCAL as Dictate/Talk Back only
    const idleTel = resolveDevTelemetry(superDeep);
    expect(idleTel.liveActive).toBe(false);
    expect(idleTel.liveDisplay).toBe('Standby · voice→openai · gpt-realtime-2.1-mini');
    expect(idleTel.speechSummary).toContain('Idle (Dictate/Talk Back only)');

    // Real-time provider/model updates across Live Mode, Dictation, and Talkback
    const liveTel = resolveDevTelemetry(v13View({}, {
      ...superIdle.state,
      wingsuit: {
        ...superIdle.state.wingsuit!,
        livePhase: 'listening',
        liveProviderLabel: 'Live · Gemini 1',
      },
    }));
    expect(liveTel.activeState).toBe('LIVE · LISTENING');
    expect(liveTel.primaryProvider).toBe('generativelanguage.googleapis.com');
    expect(liveTel.primaryModel).toBe('gemini-live-1');

    const sttTel = resolveDevTelemetry(v13View({}, {
      ...superIdle.state,
      phase: 'listening',
    }));
    expect(sttTel.activeState).toBe('STT · LISTENING');
    expect(sttTel.primaryProvider).toContain('local');
    expect(sttTel.primaryModel).toContain('parakeet');

    const ttsTel = resolveDevTelemetry(v13View({}, {
      ...superIdle.state,
      bar: {
        content: 'agent',
        stage: 'press',
        countdown: null,
        fading: false,
        agent: { text: 'Ready.', durationMs: 1800, kind: 'agent' },
      },
    }));
    expect(ttsTel.activeState).toBe('TTS · SPEAKING');
    expect(ttsTel.primaryProvider).toBe('local (kokoro)');
    expect(ttsTel.primaryModel).toContain('kokoro/');
  });

  it('switches top-hat corners cleanly between Subtle (15px) and Pronounced (24px), and caret collapse closes Control/Monitor/Search every time', () => {
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    expect(css).toContain('--v13-r-strip: 15px;');
    expect(css).toContain('--v13-r-strip-min: 11px;');
    expect(css).toContain(":root[data-mini-corners='pronounced'] {\n  --v13-r-strip: 24px;\n  --v13-r-strip-min: 16px;\n  --v13-r-pill: 999px;");
    expect(css).toContain('border-radius: var(--v13-r-strip, 15px);');
    expect(css).toContain('border-radius: var(--v13-r-strip-min, 11px);');

    // Control expanded (barMode === 'wingsuit'): caret collapse must clear barMode so resolveBarSurface does not re-open it
    const ctrlView = v13View({ barMode: 'wingsuit', hdExpanded: true, hdManualExpanded: true, v13DrawerTab: 'control' });
    expect(isV13SurfaceExpanded(ctrlView, resolveBarSurface(ctrlView))).toBe(true);
    const ctrlRes = toggleV13Expand(ctrlView, {
      currentAmbientSlide: 'jobs',
      surfaceKind: resolveBarSurface(ctrlView).kind,
      isOpen: true,
    });
    expect(ctrlRes).toBe('closed');
    expect(ctrlView.barMode).toBe('ticker');
    expect(isV13SurfaceExpanded(ctrlView, resolveBarSurface(ctrlView))).toBe(false);

    // Monitor expanded (v13AlertsOpen === true): caret collapse must clear v13AlertsOpen
    const monView = v13View({ barMode: 'ticker', hdExpanded: true, hdManualExpanded: true, v13AlertsOpen: true, v13DrawerTab: 'alerts' });
    expect(isV13SurfaceExpanded(monView, resolveBarSurface(monView))).toBe(true);
    const monRes = toggleV13Expand(monView, {
      currentAmbientSlide: 'jobs',
      surfaceKind: resolveBarSurface(monView).kind,
      isOpen: true,
    });
    expect(monRes).toBe('closed');
    expect(monView.v13AlertsOpen).toBe(false);
    expect(isV13SurfaceExpanded(monView, resolveBarSurface(monView))).toBe(false);

    // Search expanded with query: caret collapse must exit search cleanly
    const searchView = v13View({ barMode: 'search', searchQuery: 'invoice', hdExpanded: true, hdManualExpanded: true, v13DrawerTab: 'search' });
    expect(isV13SurfaceExpanded(searchView, resolveBarSurface(searchView))).toBe(true);
    const searchRes = toggleV13Expand(searchView, {
      currentAmbientSlide: 'jobs',
      surfaceKind: resolveBarSurface(searchView).kind,
      isOpen: true,
    });
    expect(searchRes).toBe('closed');
    expect(searchView.barMode).toBe('ticker');
    expect(searchView.searchQuery).toBe('');
    expect(isV13SurfaceExpanded(searchView, resolveBarSurface(searchView))).toBe(false);

    // Header nav style setting exposes Soft Wash (default), Underline, and Minimal Dot with frameless CSS
    expect(css).toContain(":root[data-mini-subnav-style='underline']");
    expect(css).toContain(":root[data-mini-subnav-style='minimal-dot']");
    expect(css).toContain('.v13-subnav-head .v13-big-x.is-nav-x');
    const settingsHtml = renderApp(v13View({ windowKind: 'settings', controlsTab: 'mini' }, { bar: null }));
    expect(settingsHtml).toContain('data-action="set-subnav-style" data-value="soft-wash"');
    expect(settingsHtml).toContain('data-action="set-subnav-style" data-value="underline"');
    expect(settingsHtml).toContain('data-action="set-subnav-style" data-value="minimal-dot"');
    expect(settingsHtml).toContain('class="sp-seg-btn is-active" aria-pressed="true" data-action="set-subnav-style" data-value="soft-wash"');
  });

  it('supports minimized Control Ask input, minimized Monitor ring/status rotation, inline drawer Settings, Super Admin Dev gate, and Two Editions', () => {
    // 1. Minimized Control shows inline Ask Control input at 444x52 without expanding
    const minCtrl = v13View({ barMode: 'wingsuit-input', v13DrawerTab: 'control', hdExpanded: false });
    expect(computeBarSize(minCtrl)).toEqual({ width: 444, height: 52 });
    const minCtrlHtml = renderApp(minCtrl);
    expect(minCtrlHtml).toContain('id="bar-ws-input"');
    expect(minCtrlHtml).toContain('placeholder="Ask Control to do something…"');
    expect(minCtrlHtml).not.toContain('data-render-key="v13-drawer"');

    // 2. Minimized Monitor stays collapsed at 444x52 and toggles between Usage Rings & Status
    const minMonRings = v13View(
      { barMode: 'ticker', v13AlertsOpen: true, hdExpanded: false, v13MonitorSlide: 0 },
      { usage: SAMPLE_V13_USAGE },
    );
    expect(computeBarSize(minMonRings)).toEqual({ width: 444, height: 52 });
    const minMonRingsHtml = renderApp(minMonRings);
    expect(minMonRingsHtml).toContain('class="v13-rings-cluster"');
    expect(minMonRingsHtml).toContain('data-action="v13-ambient-next"');
    expect(minMonRingsHtml).not.toContain('data-render-key="v13-drawer"');

    const minMonStatus = v13View(
      { barMode: 'ticker', v13AlertsOpen: true, hdExpanded: false, v13MonitorSlide: 1 },
      { usage: SAMPLE_V13_USAGE },
    );
    expect(computeBarSize(minMonStatus)).toEqual({ width: 444, height: 52 });
    const minMonStatusHtml = renderApp(minMonStatus);
    expect(minMonStatusHtml).toContain('All clear');
    expect(minMonStatusHtml).not.toContain('data-render-key="v13-drawer"');

    // 3. Inline Drawer Settings renders inside cohesive drawer with Idle pill setting (Small icons default | Color bars)
    const setGeneral = v13View({ hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'general', v13SettingsReturnTab: 'control' });
    expect(isV13SurfaceExpanded(setGeneral, resolveBarSurface(setGeneral))).toBe(true);
    const setGeneralHtml = renderApp(setGeneral);
    expect(setGeneralHtml).toContain('data-render-key="v13-inline-settings"');
    expect(setGeneralHtml).toContain('<strong>Settings</strong> · General');
    expect(setGeneralHtml).toContain('data-action="set-idle-pill-style" data-value="small-icons"');
    expect(setGeneralHtml).toContain('data-action="set-idle-pill-style" data-value="color-bars"');
    // Non-superadmin NEVER sees Dev tab!
    expect(setGeneralHtml).not.toContain('data-action="v13-settings-tab" data-value="dev"');

    // Non-superadmin forced to v13SettingsTab: 'dev' cleanly falls back to General!
    const nonSuperDev = v13View({ hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'dev' });
    expect(renderApp(nonSuperDev)).not.toContain('data-render-key="v13-settings-dev"');

    // Server-verified Super Admin on Official build sees Dev tab & experimental bar layout switcher
    const superDev = v13View(
      { hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'dev', v13SettingsReturnTab: 'alerts' },
      {
        wingsuit: {
          ...SAMPLE_V13_WINGSUIT,
          hosted: { ...SAMPLE_V13_WINGSUIT.hosted!, connected: true, isSuperAdmin: true, role: 'superadmin' },
        },
      },
    );
    const superDevHtml = renderApp(superDev);
    expect(superDevHtml).toContain('data-action="v13-settings-tab" data-value="dev"');
    expect(superDevHtml).toContain('data-render-key="v13-settings-dev"');
    expect(superDevHtml).toContain('data-action="set-bar-layout-select"');
    expect(superDevHtml).toContain('data-action="v13-dev-bar-visibility"');
    expect(superDevHtml).toContain('data-render-key="v13-dev-dock"');

    // Hiding the bottom Dev Status Bar removes the dock while keeping Settings -> Dev accessible
    const superDevHidden = renderApp({ ...superDev, devBarHidden: true });
    expect(superDevHidden).not.toContain('data-render-key="v13-dev-dock"');
    expect(superDevHidden).toContain('data-render-key="v13-settings-dev"');

    // 4. Community Open-Source Edition inline Settings -> AI & Voice: BYOK-first, Automater Cloud listed neutrally, zero credit promos or Dev tab
    const commAi = v13View(
      { hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'ai-voice' },
      { official: false },
    );
    const commAiHtml = renderApp(commAi);
    expect(commAiHtml).toContain('Automater Cloud');
    expect(commAiHtml).toContain('Zero Cloud Lock-In');
    expect(commAiHtml).not.toContain('Free Starter Credits');
    expect(commAiHtml).not.toContain('Free credits');
    expect(commAiHtml).not.toContain('Token Plan');
    expect(commAiHtml).not.toContain('data-action="v13-settings-tab" data-value="apps"');
    expect(commAiHtml).not.toContain('data-action="v13-settings-tab" data-value="dev"');
  });

  it('implements v0.1.21 Satin Mist default, smart 3-dot/sibling auto-tuck, hover cog left of mic, permanent footer light/dark toggle, and sharp Light Mode rings', () => {
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');

    // 1. Default Satin Mist palette tokens + top-bar-only active border + neutral drawer + Option 1 Clean Emerald Rim
    expect(css).toContain(":root[data-mini-color-style='satin-mist']");
    expect(css).toContain(":root[data-mini-mode='light'][data-mini-color-style='satin-mist']");
    expect(css).toContain(":root[data-mini-color-style='satin-mist'] .v13-card.is-green");
    expect(css).toContain(":root[data-mini-color-style='satin-mist'] .v13-live-action-card");
    expect(css).toContain(":root[data-mini-mode='light'] .v13-lite-ring[data-provider='codex']");
    expect(css).toContain(":root[data-mini-mode='light'] .v13-lite-ring[data-provider='grok']");

    // Inline Settings exposes Navy as default palette + Balanced spacing + Normal text + Subtle corners + Soft Wash + Small icons + Chimes ON + Start with Windows ON
    const setGenHtml = renderApp(v13View(
      { hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'general' },
      {
        platform: 'windows',
        settings: {
          ...v13View().state.settings,
          colorStyle: undefined,
          density: undefined,
          fontSize: undefined,
          cornerStyle: undefined,
          subnavStyle: undefined,
          idlePillStyle: undefined,
        },
      },
    ));
    expect(setGenHtml).toContain('aria-pressed="true" data-action="set-theme" data-value="dark"');
    expect(setGenHtml).toContain('aria-pressed="true" data-action="set-color-style" data-value="deep-navy"');
    expect(setGenHtml).toContain('aria-pressed="true" data-action="set-density" data-value="balanced"');
    expect(setGenHtml).toContain('aria-pressed="true" data-action="set-font-size" data-value="medium"');
    expect(setGenHtml).toContain('aria-pressed="true" data-action="set-corner-style" data-value="subtle"');
    expect(setGenHtml).toContain('aria-pressed="true" data-action="set-subnav-style" data-value="soft-wash"');
    expect(setGenHtml).toContain('aria-pressed="true" data-action="set-idle-pill-style" data-value="small-icons"');
    expect(setGenHtml).toContain('aria-checked="true" aria-label="Audio chimes"');
    expect(setGenHtml).toContain('aria-checked="true" aria-label="Start with Windows"');
    expect(setGenHtml).toContain('data-action="set-color-style" data-value="satin-mist"');
    expect(setGenHtml).toContain('data-action="set-color-style" data-value="matte-charcoal"');
    expect(setGenHtml).toContain('data-action="set-color-style" data-value="lite-blue"');
    expect(setGenHtml).toContain('data-action="set-color-style" data-value="deep-navy"');
    expect(setGenHtml).toContain('class="v13-theme-circ" data-action="v13-toggle-theme"');

    // 2. Smart Pill Auto-Tuck State Machine
    // 2a. Resting initial: 3 subtle monochrome icons (is-small-icons)
    const restInitial = renderApp(v13View({ v13IdleTucked: false }));
    expect(restInitial).toContain('class="v13-tp-wrap is-telescoping is-idle is-small-icons"');
    expect(restInitial).not.toContain('v13-three-dots');

    // 2b. Resting after idle timeout: single neutral 3-dot slot (• • •, NOT colored slits)
    const restTucked = renderApp(v13View({ v13IdleTucked: true }));
    expect(restTucked).toContain('class="v13-tp-wrap is-telescoping is-idle"');
    expect(restTucked).toContain('class="v13-tp-idle is-dots"');
    expect(restTucked).toContain('class="v13-three-dots"');
    expect(restTucked).not.toContain('v13-tri-slits');

    // 2c. Active mode before sibling tuck: is-expanded-nav keeps 2 sibling icons visible
    const ctrlFresh = renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'control', v13SiblingsTucked: false }));
    expect(ctrlFresh).toContain('class="v13-tp-wrap is-telescoping is-expanded-nav"');
    // 2d. Active mode after sibling tuck: pulls 2 inactive icons back behind active pill until hovered
    const ctrlTucked = renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'control', v13SiblingsTucked: true }));
    expect(ctrlTucked).toContain('class="v13-tp-wrap is-telescoping"');
    expect(ctrlTucked).not.toContain('is-expanded-nav');

    // 3. Hover ⚙ cog shortcut directly left of Mic on Search and non-live Control
    const searchHtml = renderApp(v13View({ barMode: 'search', hdExpanded: true, v13DrawerTab: 'search' }));
    expect(searchHtml).toContain('class="v13-hover-cog" data-action="bar-popover-controls"');
    expect(searchHtml.indexOf('class="v13-hover-cog"')).toBeLessThan(searchHtml.indexOf('class="v13-input-mic'));
    expect(searchHtml).toContain('class="v13-theme-circ" data-action="v13-toggle-theme"');

    const controlMinHtml = renderApp(v13View({ barMode: 'wingsuit-input', v13DrawerTab: 'control', hdExpanded: false }));
    expect(controlMinHtml).toContain('class="v13-hover-cog" data-action="bar-popover-controls"');
    expect(controlMinHtml.indexOf('class="v13-hover-cog"')).toBeLessThan(controlMinHtml.indexOf('class="v13-input-mic'));

    // 4. Permanent footer ◐ Light/Dark circle toggle across Control, Monitor, Provider Detail & News cards
    expect(ctrlFresh).toContain('class="v13-theme-circ" data-action="v13-toggle-theme"');
    const monAllHtml = renderApp(v13View({ hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsOpen: true }));
    expect(monAllHtml).toContain('class="v13-theme-circ" data-action="v13-toggle-theme"');
    const provCardHtml = renderApp(v13View({ v13ContextCard: { kind: 'usage-provider', provider: 'claude' } }, { usage: SAMPLE_V13_USAGE }));
    expect(provCardHtml).toContain('class="v13-theme-circ" data-action="v13-toggle-theme"');
    const newsCardHtml = renderApp(v13View({ v13ContextCard: { kind: 'news' } }));
    expect(newsCardHtml).toContain('class="v13-theme-circ" data-action="v13-toggle-theme"');

    // 5. Passive Monitor display (no approval pending) stays calm resting edge (is-v13-info); approval highlights Amber
    const passiveMon = renderApp(v13View({ barMode: 'ticker', v13AlertsOpen: true, hdExpanded: false, v13MonitorSlide: 0 }, { usage: SAMPLE_V13_USAGE }));
    expect(passiveMon).toContain('is-v13-info');
    expect(passiveMon).toContain('data-provider="codex"');
    expect(passiveMon).toContain('data-provider="grok"');
    const approvalMon = renderApp(v13View({ barMode: 'ticker', v13AlertsOpen: true, hdExpanded: false }, { wingsuit: SAMPLE_V13_WINGSUIT }));
    expect(approvalMon).toContain('is-v13-amber');
  });

  it('implements v0.1.22 backend spacing density (compact|balanced|airy), Figtree font, ALL CAPS nav, grounded A shadow, detached dev dock, and Lite search rows', () => {
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');

    // 1. Offline bundled Figtree font, grounded A shadow (Dark & Light), ALL CAPS nav, detached Dev Bar
    expect(css).toContain("font-family: 'Figtree';");
    expect(css).toContain('./assets/figtree-variable-latin.woff2');
    expect(css).toContain("filter: drop-shadow(0 2.5px 4.5px rgba(0, 0, 0, 0.62))");
    expect(css).toContain(":root[data-mini-mode='light'] .v13-brand.is-hero-a");
    expect(css).toContain(":root[data-mini-density='compact']");
    expect(css).toContain(":root[data-mini-density='balanced']");
    expect(css).toContain(":root[data-mini-density='airy']");
    expect(css).toContain('margin: 7px auto 0;');

    // 2. Backend spacing density dynamically adjusts collapsed strip height AND expanded drawer height
    const compactView = v13View({}, { settings: { ...BOARDS.StripV13.state.settings, density: 'compact' } });
    const balancedView = v13View({}, { settings: { ...BOARDS.StripV13.state.settings, density: 'balanced' } });
    const airyView = v13View({}, { settings: { ...BOARDS.StripV13.state.settings, density: 'airy' } });
    expect(computeBarSize(compactView)).toEqual({ width: 444, height: 48 });
    expect(computeBarSize(balancedView)).toEqual({ width: 444, height: 52 });
    expect(computeBarSize(airyView)).toEqual({ width: 444, height: 54 });

    const expCompact = computeBarSize(v13View({ hdExpanded: true, v13DrawerTab: 'alerts' }, { settings: { ...BOARDS.StripV13.state.settings, density: 'compact' } }));
    const expBalanced = computeBarSize(v13View({ hdExpanded: true, v13DrawerTab: 'alerts' }, { settings: { ...BOARDS.StripV13.state.settings, density: 'balanced' } }));
    const expAiry = computeBarSize(v13View({ hdExpanded: true, v13DrawerTab: 'alerts' }, { settings: { ...BOARDS.StripV13.state.settings, density: 'airy' } }));
    expect(expCompact.height).toBeLessThan(expBalanced.height);
    expect(expBalanced.height).toBeLessThan(expAiry.height);

    // 3. Inline Settings exposes Spacing (Compact | Balanced | Airy) and trims repetitive toggle sub-lines
    const setGenHtml = renderApp(v13View({ hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'general' }));
    expect(setGenHtml).toContain('data-action="set-density" data-value="compact"');
    expect(setGenHtml).toContain('data-action="set-density" data-value="balanced"');
    expect(setGenHtml).toContain('data-action="set-density" data-value="airy"');
    expect(setGenHtml).not.toContain('Start, done &amp; alert sounds');
    expect(setGenHtml).not.toContain('Keep voice hotkey over Lite');

    // 4. Search matches render Automater Lite 1:1 conversation rows (provider mark + title + time + indented 2-line snippet)
    const searchHitsHtml = renderApp(v13View({
      hdExpanded: true,
      barMode: 'search',
      v13DrawerTab: 'search',
      searchQuery: 'invoice',
      searchResults: [
        {
          kind: 'chat',
          id: 'chat:1',
          badge: 'Chat',
          title: 'Q4 client invoice breakdown',
          subtitle: 'Claude · Updated the PDF totals for Acme',
          sessionId: 'claude-code:1',
          providerLabel: 'Claude',
          age: '18m',
        },
      ],
    }));
    expect(searchHitsHtml).toContain('class="v13-hit-head"');
    expect(searchHitsHtml).toContain('data-provider="claude"');
    expect(searchHitsHtml).toContain('class="v13-hit-snippet"');
    expect(searchHitsHtml).toContain('1 match');
  });

  it('implements v0.1.24 tray hide button, single-pill left-arrow shortcut slide, site-matched Apps cards, concentric pill corners, +10% dropdown text size, and Search recent chats', () => {
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');

    // 1. Subtle hide-to-tray × control present in right controls across strip states
    const restingHtml = renderApp(v13View());
    expect(restingHtml).toContain('class="v13-tray-hide" data-action="close"');
    expect(restingHtml).toContain('aria-label="Hide to tray"');

    // 2. Shortcut slide omits duplicate left nav pill, places mode selector left of ←, and keycaps right of ←
    const hkView = v13View({ v13AmbientIndex: 4 });
    const hkHtml = renderApp(hkView);
    expect(hkHtml).toContain('data-render-key="v13-slide-hotkey"');
    expect(hkHtml).not.toContain('data-render-key="v13-left-pill"');
    const segIdx = hkHtml.indexOf('class="v13-hk-seg"');
    const arrIdx = hkHtml.indexOf('<span class="v13-hk-arr" aria-hidden="true">←</span>');
    const keysIdx = hkHtml.indexOf('class="v13-hk-keys"');
    expect(segIdx).toBeGreaterThan(-1);
    expect(arrIdx).toBeGreaterThan(segIdx);
    expect(keysIdx).toBeGreaterThan(arrIdx);

    // 3. Automater Apps page renders all 4 product-switcher style cards in a 2x2 grid + live Automater Core detection strip
    const appsHtml = renderApp(v13View(
      { hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'apps' },
      {
        corePresence: {
          state: 'running',
          pid: 103316,
          port: 52298,
          protocolVersion: '1.0.0',
          capabilitiesCount: 48,
          hasComputerControl: true,
          hasArchive: true,
          hasUsage: true,
          hasVoiceEngine: true,
        },
      },
    ));
    expect(appsHtml).toContain('class="v13-apps-grid"');
    for (const id of ['mini', 'lite', 'desktop', 'mobile']) {
      expect(appsHtml).toContain(`/apps/automater-logo-120-${id}.webp`);
      expect(appsHtml).toContain(`/apps/${id}.webp`);
    }
    expect(appsHtml).toContain('Control &amp; voice');
    expect(appsHtml).toContain('Agent activity');
    expect(appsHtml).toContain('AI workspace');
    expect(appsHtml).toContain('Remote access');
    expect(appsHtml).toContain('data-render-key="v13-core-strip"');
    expect(appsHtml).toContain('Automater Core');
    expect(appsHtml).toContain('PID 103316');
    expect(appsHtml).toContain('48 capabilities');

    // Community edition must never leak Automater Core strip or Official Apps tab
    const commHtml = renderApp(v13View(
      { hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'apps' },
      {
        official: false,
        corePresence: {
          state: 'running',
          pid: 103316,
          port: 52298,
          protocolVersion: '1.0.0',
          capabilitiesCount: 48,
          hasComputerControl: true,
          hasArchive: true,
          hasUsage: true,
          hasVoiceEngine: true,
        },
      },
    ));
    expect(commHtml).not.toContain('v13-core-strip');
    expect(commHtml).not.toContain('v13-apps-grid');

    // Super Admin Dev Panel reports live Automater Core status cleanly
    const devWithCore = renderApp(v13View(
      { hdExpanded: true, v13DrawerTab: 'control', v13DevExpanded: true },
      {
        corePresence: {
          state: 'running',
          pid: 103316,
          port: 52298,
          protocolVersion: '1.0.0',
          capabilitiesCount: 48,
          hasComputerControl: true,
          hasArchive: true,
          hasUsage: true,
          hasVoiceEngine: true,
        },
        wingsuit: {
          ...SAMPLE_V13_WINGSUIT,
          hosted: { ...SAMPLE_V13_WINGSUIT.hosted!, connected: true, isSuperAdmin: true, role: 'superadmin' },
        },
      },
    ));
    expect(devWithCore).toContain('<span>CORE</span>');
    expect(devWithCore).toContain('Connected · PID 103316 · :52298 · 48 caps');

    // 4. Left menu pill corner radius tracks parent bar Subtle (10px) vs Pronounced (999px)
    expect(css).toContain('--v13-r-pill: 10px;');
    expect(css).toContain('--v13-r-pill-item: 7.5px;');
    expect(css).toContain('border-radius: var(--v13-r-pill, 10px);');
    expect(css).toContain('border-radius: var(--v13-r-pill-item, 7.5px);');

    // 5. Dropdown Text size (small=1.00, medium=1.12, large=1.28) in Settings -> General & CSS
    expect(css).toContain(":root[data-mini-font-size='small']");
    expect(css).toContain('--v13-font-scale: 1.12;');
    expect(css).toContain('--v13-font-scale: 1.28;');
    expect(css).toContain('.v13-subnav-head .v13-subnav-pills .v13-fpill');
    expect(css).toContain('padding: var(--v13-action-pad-y, 14px) var(--v13-action-pad-x, 15px);');
    const setGenHtml = renderApp(v13View({ hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'general' }));
    expect(setGenHtml).toContain('data-action="set-font-size" data-value="small"');
    expect(setGenHtml).toContain('data-action="set-font-size" data-value="medium"');
    expect(setGenHtml).toContain('data-action="set-font-size" data-value="large"');

    const smallDrawer = computeBarSize(v13View({ hdExpanded: true, v13DrawerTab: 'alerts' }, { settings: { ...BOARDS.StripV13.state.settings, fontSize: 'small' } }));
    const medDrawer = computeBarSize(v13View({ hdExpanded: true, v13DrawerTab: 'alerts' }, { settings: { ...BOARDS.StripV13.state.settings, fontSize: 'medium' } }));
    const lgDrawer = computeBarSize(v13View({ hdExpanded: true, v13DrawerTab: 'alerts' }, { settings: { ...BOARDS.StripV13.state.settings, fontSize: 'large' } }));
    expect(smallDrawer.height).toBeLessThan(medDrawer.height);
    expect(medDrawer.height).toBeLessThan(lgDrawer.height);

    // 6. Search tab displays loaded local conversations cleanly & lets user open inline peek directly
    const recentSearchHtml = renderApp(v13View({
      hdExpanded: true,
      barMode: 'search',
      v13DrawerTab: 'search',
      searchQuery: '',
      chats: {
        query: '',
        provider: 'all',
        hits: [
          {
            sessionId: 'claude-code:sess-9',
            provider: 'claude-code',
            providerLabel: 'Claude Code',
            title: 'Live voice echo gate fix',
            ask: 'Investigated self-echo barge-in on OpenAI Realtime',
            project: 'automater',
            lastAt: new Date(FIXTURE_NOW - 120_000).toISOString(),
            messageCount: 14,
          },
        ],
        loading: false,
        nextCursor: null,
        detail: null,
        detailLoading: false,
      },
    }));
    expect(recentSearchHtml).toContain('data-action="v13-recent-chat-open"');
    expect(recentSearchHtml).toContain('data-session="claude-code:sess-9"');
    expect(recentSearchHtml).toContain('Live voice echo gate fix');

    // 8. Structured Q&A alert renders Answer pill (not Approve), full question, lettered options, Recommended badge & multi-question pager
    const qaDot = {
      sessionId: 'claude:frosty-cohen',
      provider: 'claude',
      title: 'frosty-cohen-8e9e12',
      workspace: '/repo/automater',
      state: 'waiting' as const,
      prompt: '(1/2) Switch white text on coloured buttons to dark text?',
      promptKind: 'question' as const,
      questions: [
        {
          id: 'Dark themes',
          header: 'Dark themes',
          question: 'Automater Lite, dark mode, seven colour themes: switch white text on coloured buttons to dark text?',
          multiSelect: false,
          options: [
            { label: 'Dark text', description: 'Contrast goes from 1.8-2.9 to 4.7-8.6.', recommended: true },
            { label: 'Keep white text', description: 'Nothing changes.', recommended: false },
          ],
        },
        {
          id: 'Brand blue',
          header: 'Brand blue',
          question: 'Deepen brand blue?',
          multiSelect: false,
          options: [{ label: 'Deeper blue', description: 'White text stays.', recommended: true }],
        },
      ],
      targetHost: null,
      updatedAtMs: FIXTURE_NOW,
    };
    const qaBarHtml = renderApp(v13View(
      {},
      { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 1, bossDots: [qaDot] } },
    ));
    expect(qaBarHtml).toContain('data-action="v13-open-alert-card"');
    expect(qaBarHtml).toContain('Answer 2');
    expect(qaBarHtml).not.toContain('>Approve</button>');

    const qaCardHtml = renderApp(v13View(
      {
        v13ContextCard: { kind: 'alert', sessionId: 'claude:frosty-cohen' },
        v13QaIndex: 0,
        v13QaAnswers: { 'claude:frosty-cohen': { 'Dark themes': ['Dark text'] } },
      },
      { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 1, bossDots: [qaDot] } },
    ));
    expect(qaCardHtml).toContain('Claude · Needs input');
    expect(qaCardHtml).toContain('Automater Lite, dark mode, seven colour themes: switch white text on coloured buttons to dark text?');
    expect(qaCardHtml).toContain('class="v13-qa-rec">Recommended</span>');
    expect(qaCardHtml).toContain('1 of 2');
    // Partial multi-question answers guide the user to the remaining question before final Submit
    expect(qaCardHtml).toContain('Next (1/2) →');
    expect(qaCardHtml).toContain('data-action="v13-qa-next-unanswered"');
    expect(qaCardHtml).toContain('data-action="v13-qa-pick"');
    expect(qaCardHtml).toContain('data-action="v13-qa-skip"');
    expect(qaCardHtml).not.toContain('>Deny</button>');

    // Once all questions are answered, primary CTA turns into Submit (2/2) and renders honest delivery notice if needed
    const qaReadyHtml = renderApp(v13View(
      {
        v13ContextCard: { kind: 'alert', sessionId: 'claude:frosty-cohen' },
        v13QaIndex: 1,
        v13QaAnswers: {
          'claude:frosty-cohen': {
            'Dark themes': ['Dark text'],
            'Brand blue': ['Deeper blue'],
          },
        },
        v13QaNotice: 'Focused Claude — switch to this chat tab and click Submit again.',
      },
      { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 1, bossDots: [qaDot] } },
    ));
    expect(qaReadyHtml).toContain('Submit (2/2)');
    expect(qaReadyHtml).toContain('data-action="v13-qa-submit"');
    expect(qaReadyHtml).toContain('class="v13-qa-notice"');
    expect(qaReadyHtml).toContain('Focused Claude');

    const payload = buildQaAnswerPayload(
      v13View(
        {
          v13QaAnswers: {
            'claude:frosty-cohen': { 'Dark themes': ['Dark text'] },
          },
          v13QaCustom: {
            'claude:frosty-cohen': { 'Brand blue': 'Keep current shade' },
          },
        },
        { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 1, bossDots: [qaDot] } },
      ),
      qaDot,
    );
    expect(payload).toEqual([
      {
        questionId: 'Dark themes',
        questionText: 'Automater Lite, dark mode, seven colour themes: switch white text on coloured buttons to dark text?',
        selectedOptions: ['Dark text'],
        customText: null,
      },
      {
        questionId: 'Brand blue',
        questionText: 'Deepen brand blue?',
        selectedOptions: [],
        customText: 'Keep current shade',
      },
    ]);

    // Monitor -> Actions with an active Q&A card and 0 actively running jobs omits the empty "Running in Background (0)" box
    // and uses the inline Q&A footer (no negative-margin overlap).
    const actionsQaNoRunning = renderApp(v13View(
      { hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'actions' },
      { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 1, bossDots: [qaDot] } },
    ));
    expect(actionsQaNoRunning).toContain('class="v13-qa-foot is-inline"');
    expect(actionsQaNoRunning).not.toContain('No background AI jobs running.');

    // Codex usage row never hardcodes invisible white text so Light Mode stays high-contrast
    const allMonitorHtml = renderApp(v13View(
      { hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'all' },
      { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 1, bossDots: [qaDot] } },
    ));
    expect(allMonitorHtml).not.toContain('style="color:#e8ecef;"');

    // Non-preview Q&A card keeps standard 444px expanded width
    const nonPreviewQaView = v13View(
      { v13ContextCard: { kind: 'alert', sessionId: 'claude:frosty-cohen' }, v13QaIndex: 0 },
      { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 1, bossDots: [qaDot] } },
    );
    expect(activeV13QuestionHasPreview(nonPreviewQaView)).toBe(false);
    expect(computeBarSize(nonPreviewQaView).width).toBe(BAR_STANDARD_SIZE.width);

    // 2-Column Split-Preview Q&A Card (Claude AskUserQuestion options with `preview`)
    const splitPreviewDot = {
      sessionId: 'claude:sidebar-audit',
      provider: 'claude',
      title: 'Desktop app full spectrum audit',
      workspace: null,
      state: 'waiting' as const,
      prompt: '(1/4) Which icons should a new person\'s sidebar show?',
      promptKind: 'question' as const,
      questions: [
        {
          id: 'Sidebar',
          header: 'Sidebar',
          question: 'Which icons should a new person\'s sidebar show? People who already use the app keep theirs.',
          multiSelect: false,
          options: [
            {
              label: 'Eight icons',
              description: 'Automate joins once it is installed.',
              recommended: false,
              preview: 'Icons only, 51 px wide\n\n[icon] Chat\n[icon] Browser\n  +    Add',
            },
            {
              label: 'Nine, with names',
              description: 'The same eight plus Automate, with a name under each icon.',
              recommended: false,
              preview: 'Icons + names, 72 px wide\n\n[icon] Chat\n[icon] Automate',
            },
          ],
        },
        {
          id: 'Rollout',
          header: 'Rollout',
          question: 'Ship behind feature flag first?',
          multiSelect: false,
          options: [{ label: 'Yes', description: 'Staged rollout.', recommended: true }],
        },
      ],
      targetHost: null,
      updatedAtMs: FIXTURE_NOW,
    };

    expect(splitOptionPreviewText(splitPreviewDot.questions[0].options[0].preview, 'Eight icons')).toEqual({
      head: 'Icons only, 51 px wide',
      body: '[icon] Chat\n[icon] Browser\n  +    Add',
    });

    const splitPreviewView = v13View(
      {
        v13ContextCard: { kind: 'alert', sessionId: 'claude:sidebar-audit' },
        v13QaIndex: 0,
        v13QaAnswers: { 'claude:sidebar-audit': { Sidebar: ['Nine, with names'] } },
      },
      { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 1, bossDots: [splitPreviewDot] } },
    );
    expect(activeV13QuestionHasPreview(splitPreviewView)).toBe(true);
    expect(computeBarSize(splitPreviewView).width).toBe(656);

    const splitHtml = renderApp(splitPreviewView);
    expect(splitHtml).toContain('class="v13-qa-split"');
    expect(splitHtml).toContain('class="v13-qa-preview-pane"');
    expect(splitHtml).toContain('Icons + names, 72 px wide');
    expect(splitHtml).toContain('[icon] Automate');
    expect(splitHtml).toContain('data-preview-label="Eight icons"');

    // Advancing to Question 2 (which has no `preview`) cleanly snaps window width back to 444px
    const page2NoPreviewView = { ...splitPreviewView, v13QaIndex: 1 };
    expect(activeV13QuestionHasPreview(page2NoPreviewView)).toBe(false);
    expect(computeBarSize(page2NoPreviewView).width).toBe(BAR_STANDARD_SIZE.width);

    // Tray-hide (`X`) regression lock: TauriBar::hide clears WindowFlags::VISIBLE via window.hide()
    // BEFORE set_always_on_top/set_focusable and guards hidden_to_tray; main.ts locks live V13/V18
    // against `state.bar === null` / `barActivity('open')` legacy V1 drawer fallbacks.
    const barRs = readFileSync(new URL('../src-tauri/src/bar.rs', import.meta.url), 'utf8');
    expect(barRs).toContain('hidden_to_tray: bool');
    expect(barRs).toContain('let _ = window.hide();\n        hide_inactive(window);\n        if compact {\n            let _ = window.set_always_on_top(false);');
    const mainSrc = readFileSync(new URL('./main.ts', import.meta.url), 'utf8');
    expect(mainSrc).toContain('function ensureLiveV13BarState');
    expect(mainSrc).toContain("if (kind === 'open' && isV13ShellLayout(resolveBarLayout(view))) return;");
  });

  describe('shows what Control works in', () => {
    const picture = (source: 'app' | 'screen', targetLabel: string) =>
      ({ dataUrl: 'data:image/jpeg;base64,/9j/4AAQ', width: 640, height: 240, source, targetLabel });
    const stage = (wingsuit: Partial<WingsuitState>, view: Partial<View> = {}): string => {
      const html = renderApp(v13View(
        { hdExpanded: true, barMode: 'wingsuit', v13DrawerTab: 'control', ...view },
        { activeApp: SAMPLE_ACTIVE_APPS.slack, wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 0, bossDots: [], ...wingsuit } },
      ));
      return html.slice(html.indexOf('data-render-key="v13-control-stage"'), html.indexOf('v13-live-action-card'));
    };
    const oneApp = { mode: 'background', targetScope: 'private-app', privateApp: 'mousepad', privateAppLabel: 'Mousepad' } as const;
    const desktop = { mode: 'drive', targetScope: 'screen', privateApp: null } as const;

    it('with one switch: no second one, and nothing to refresh', () => {
      for (const html of [stage(oneApp), stage(desktop)]) {
        expect(html).not.toMatch(/v13-control-preview|wingsuit-target|refresh/u);
      }
    });

    it('is the one app in Background, not another one in front', () => {
      const html = stage(oneApp, { v13ControlPreview: picture('app', 'Mousepad') });
      expect(html).toContain('</i>One app</em>');
      expect(html).toContain('>Mousepad</strong>');
      expect(html).toContain('alt="Picture of Mousepad"');
      expect(html).toContain('data-action="wingsuit-choose-app" data-value="on"');
      expect(html).not.toContain('Slack');
    });

    it('is everything in Drive', () => {
      const html = stage(desktop, { v13ControlPreview: picture('screen', 'Primary display') });
      expect(html).toContain('</i>Full desktop</em><strong>Everything you see</strong>');
      expect(html).toContain('alt="Picture of your desktop"');
      expect(html).not.toContain('wingsuit-choose-app');
    });

    it('never shows a picture of something else', () => {
      expect(stage(oneApp, { v13ControlPreview: picture('screen', 'Primary display') })).not.toContain('<img');
      expect(stage(desktop, { v13ControlPreview: picture('app', 'Mousepad') })).not.toContain('<img');
      expect(stage(oneApp)).toContain('One moment…');
    });

    it('waits for a click on another window, and can be told to stay', () => {
      const html = stage({ ...oneApp, choosingApp: true });
      expect(html).toContain('Click the window you want');
      expect(html).toMatch(/data-action="wingsuit-choose-app" data-value="off"[^>]*>Keep</u);
    });

    it('says what to do without an app, or when it is closed', () => {
      const none = stage({ ...oneApp, privateApp: null, privateAppLabel: null }, { v13ControlPreviewError: 'wingsuit_no_app_yet' });
      expect(none).toContain('No app yet');
      expect(none).toContain('Open an app first.');
      expect(none).not.toContain('wingsuit-choose-app');
      expect(stage(oneApp, { v13ControlPreviewError: 'wingsuit_app_target_unavailable' })).toContain('That app is closed or hidden.');
    });
  });

  it('wraps Q&A prompt and choices in .v13-qa-scroll while pinning .v13-qa-foot and exposes multi-AI switcher across Claude, Codex, and Antigravity', () => {
    const multiDots = [
      {
        sessionId: 'claude:vm-checkpoints',
        provider: 'claude',
        title: 'Mobile app wireless debugging',
        state: 'waiting' as const,
        promptKind: 'question' as const,
        prompt: "Lite 0.1.66's Windows test can't start: Hyper-V has 50 checkpoints.",
        questions: [{
          id: 'vm',
          header: 'TEST VM',
          question: "Lite 0.1.66's Windows test can't start: the test VM already has Hyper-V's maximum of 50 checkpoints, and a release needs 2 free slots. Which old checkpoints may I permanently delete?",
          multiSelect: false,
          options: [
            { label: 'Delete these 3', description: 'Frees about 44 GB on F: and leaves one spare slot.', recommended: true },
            { label: 'Delete 6', description: 'Frees about 78 GB and leaves room for the next release or two.', recommended: false },
            { label: 'Delete none', description: 'Nothing is deleted.', recommended: false },
          ],
        }],
        updatedAtMs: FIXTURE_NOW - 2_000,
      },
      {
        sessionId: 'codex:mkt-release',
        provider: 'codex',
        title: 'Marketing video deployment',
        state: 'waiting' as const,
        promptKind: 'question' as const,
        prompt: 'Approve a one-time marketing cadence override?',
        questions: [{
          id: 'mkt',
          header: 'CADENCE',
          question: 'Approve a one-time marketing cadence override to deploy B with the video?',
          multiSelect: false,
          options: [
            { label: 'Approve this marketing release now', recommended: true },
            { label: 'Hold until 5 commits', recommended: false },
          ],
        }],
        updatedAtMs: FIXTURE_NOW - 4_000,
      },
      {
        sessionId: 'antigravity:5b0dd5e2',
        provider: 'antigravity',
        title: 'Telemetry cleanup plan',
        state: 'waiting' as const,
        promptKind: 'question' as const,
        prompt: 'How should the Telemetry page handle internal surfaces?',
        questions: [{
          id: 'tel',
          header: 'TELEMETRY',
          question: 'How should the Telemetry page handle internal/test-only surfaces?',
          multiSelect: false,
          options: [
            { label: 'Remove Internal testing card', recommended: true },
            { label: 'Keep fallback panels', recommended: false },
          ],
        }],
        updatedAtMs: FIXTURE_NOW - 6_000,
      },
    ];

    const qaCardHtml = renderApp(v13View(
      { v13ContextCard: { kind: 'alert', sessionId: 'claude:vm-checkpoints' } },
      {
        settings: { ...v13View().state.settings, density: 'airy', fontSize: 'large' },
        wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 3, bossDots: multiDots },
      },
    ));

    // Scrollable Q&A body wraps prompt + options, while footer (`Skip` + `Send Answer`) is pinned outside `.v13-qa-scroll`.
    const scrollStart = qaCardHtml.indexOf('class="v13-qa-scroll"');
    const footStart = qaCardHtml.indexOf('class="v13-card-foot v13-qa-foot"');
    expect(scrollStart).toBeGreaterThan(0);
    expect(footStart).toBeGreaterThan(scrollStart);
    expect(qaCardHtml).toContain('data-action="v13-qa-skip"');
    expect(qaCardHtml).toContain('>Send Answer</button>');

    // Multi-AI header switcher allows flipping directly between Claude (1/3), Codex (2/3), and Antigravity (3/3).
    expect(qaCardHtml).toContain('class="v13-alert-switcher"');
    expect(qaCardHtml).toContain('data-action="v13-alert-prev"');
    expect(qaCardHtml).toContain('data-action="v13-alert-next"');
    expect(qaCardHtml).toContain('>1/3</span>');

    // Monitor -> All lists all 3 waiting AIs (Claude, Codex, Antigravity) under Actionable Now.
    const monitorAllHtml = renderApp(v13View(
      { hdExpanded: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'all' },
      { wingsuit: { ...SAMPLE_V13_WINGSUIT, attentionAgents: 3, bossDots: multiDots } },
    ));
    expect(monitorAllHtml).toContain('Mobile app wireless debugging');
    expect(monitorAllHtml).toContain('Marketing video deployment');
    expect(monitorAllHtml).toContain('Telemetry cleanup plan');
    expect(monitorAllHtml).toContain('Codex · Approve a one-time marketing cadence override?');
    expect(monitorAllHtml).toContain('Antigravity · How should the Telemetry page handle internal surfaces?');
  });
});
