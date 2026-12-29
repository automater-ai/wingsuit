// SPDX-License-Identifier: MPL-2.0
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { MiniState, MiniUsage, UsageProviderId, UsageReading } from './contracts/ipc';
import { BOARDS, FIXTURE_NOW } from './fixtures';
import { renderApp, type View } from './ui/app';
import { MAX_USAGE_PICKS, toggleUsagePick, USAGE_PROVIDERS, usageFooter, usageSettings, usageTone } from './ui/usage';

function viewOf(name: keyof typeof BOARDS, overrides: Partial<View> = {}): View {
  const board = BOARDS[name];
  return {
    state: board.state,
    history: board.history,
    agents: board.agents ?? [],
    tab: board.tab,
    now: FIXTURE_NOW,
    failure: null,
    capturingHotkey: false,
    settingsSection: board.settingsSection,
    usagePopover: board.usagePopover,
    ...overrides,
  };
}

function render(name: keyof typeof BOARDS, overrides: Partial<View> = {}): string {
  return renderApp(viewOf(name, overrides));
}

function wordsHtml(count: number): string {
  return `<span>${count} ${count === 1 ? 'word' : 'words'} dictated</span>`;
}

function reading(partial: Partial<UsageReading> & Pick<UsageReading, 'provider'>): UsageReading {
  return {
    label: partial.provider === 'codex' ? 'Codex' : 'Claude',
    source: 'mini',
    state: 'ok',
    windows: [],
    checkedAt: '2026-11-11T14:58:00Z',
    ...partial,
  };
}

const TWO: MiniUsage = {
  available: [
    { provider: 'claude', label: 'Claude', signedIn: true, needsLite: false },
    { provider: 'codex', label: 'Codex', signedIn: true, needsLite: false },
    { provider: 'kimi', label: 'Kimi', signedIn: true, needsLite: false },
    { provider: 'zai', label: 'Z.ai', signedIn: true, needsLite: false },
  ],
  readings: [
    reading({
      provider: 'claude',
      windows: [
        { id: 'five_hour', label: '5-hour', usedPercent: 42, resetsAt: '2026-11-11T21:10:00Z' },
        { id: 'weekly', label: 'Weekly', usedPercent: 31, resetsAt: null },
      ],
    }),
    reading({
      provider: 'codex',
      windows: [
        { id: 'five_hour', label: '5-hour', usedPercent: 22, resetsAt: null },
        { id: 'weekly', label: 'Weekly', usedPercent: 78, resetsAt: '2026-11-16T00:00:00Z' },
      ],
    }),
  ],
  liteRunning: false,
};

/** As many providers as a person can pick. */
const FULL: UsageProviderId[] = USAGE_PROVIDERS.slice(0, MAX_USAGE_PICKS).map((row) => row.id);

describe('picking usage providers', () => {
  it('offers every provider Mini knows, under the same limit as the host', () => {
    const host = readFileSync(new URL('../src-tauri/src/usage.rs', import.meta.url), 'utf8');
    expect(host).toContain(`MAX_USAGE_PROVIDERS: usize = ${MAX_USAGE_PICKS};`);
    expect(USAGE_PROVIDERS.map((row) => row.id)).toEqual([
      'claude', 'codex', 'kimi', 'grok', 'grok-bot', 'antigravity', 'zai',
    ]);
  });

  it('adds a third pick, takes one off again and ignores one too many', () => {
    expect(toggleUsagePick(['claude', 'codex'], 'kimi')).toEqual(['claude', 'codex', 'kimi']);
    expect(toggleUsagePick(FULL, 'codex')).toEqual(FULL.filter((id) => id !== 'codex'));
    expect(toggleUsagePick(FULL, 'zai')).toEqual(FULL);
  });

  it('says the real limit and only locks the chips once it is reached', () => {
    const chip = (html: string, id: UsageProviderId) =>
      new RegExp(`<button[^>]*data-action="usage-toggle-chip" data-value="${id}"`, 'u').exec(html)?.[0] ?? '';
    const surfaces: Partial<View>[] = [
      { windowKind: 'settings', controlsTab: 'mini' },
      { barMode: 'ticker', barPopover: 'usage' },
    ];
    for (const surface of surfaces) {
      const withPicks = (usageProviders: UsageProviderId[]) => render('StripUsage', {
        ...surface,
        state: { ...BOARDS.StripUsage.state, settings: { ...BOARDS.StripUsage.state.settings, usageProviders } },
      });
      const two = withPicks(['claude', 'codex']);
      expect(two).toContain('sage providers (up to 6)');
      expect(two).not.toContain('2 max');
      expect(chip(two, 'kimi')).not.toBe('');
      expect(chip(two, 'kimi')).not.toContain('disabled');
      expect(chip(withPicks(FULL), 'zai')).toContain('disabled');
    }
  });

  it('keeps all seven chips inside the settings card', () => {
    const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
    // Without a limit the control is as wide as all chips on one line and runs past the edge.
    expect(css).toMatch(/\.sp-row\.is-wrap > \.sp-row-ctrl \{\s*max-width: 100%;\s*\}/u);
    expect(css).toMatch(/\.sp-chip-row \{[^}]*flex-wrap: wrap;/u);
  });
});

describe('usageFooter', () => {
  it('shows Show usage and no ring when nothing is picked', () => {
    const html = usageFooter({ available: [], readings: [], liteRunning: false }, [], wordsHtml(27), undefined, FIXTURE_NOW);
    expect(html).toContain('Show usage');
    expect(html).toContain('data-action="show-usage"');
    expect(html).not.toContain('class="usage-ring');
    expect(html).toContain('27 words dictated');
  });

  it('draws two rings with the fuller window in the aria-label', () => {
    const html = usageFooter(TWO, ['claude', 'codex'], wordsHtml(27), undefined, FIXTURE_NOW);
    expect(html).toContain('aria-label="Claude 42% of 5-hour limit used"');
    expect(html).toContain('aria-label="Codex 78% of Weekly limit used"');
    expect(html).not.toContain('Show usage');
    expect(html).not.toContain('dictated');
  });

  it('colours rings blue below 65, amber from 65, orange from 85', () => {
    expect(usageTone(64.9)).toBe('blue');
    expect(usageTone(65)).toBe('amber');
    expect(usageTone(84.9)).toBe('amber');
    expect(usageTone(85)).toBe('orange');
    const html = usageFooter(TWO, ['claude', 'codex'], wordsHtml(27), undefined, FIXTURE_NOW);
    expect(html).toContain('data-tone="blue"');
    expect(html).toContain('stroke="currentColor"');
    expect(html).toContain('data-tone="amber"');
    expect(html).toContain('stroke="#f4c86a"');
    const orange = usageFooter(
      {
        ...TWO,
        readings: [reading({
          provider: 'claude',
          windows: [{ id: 'weekly', label: 'Weekly', usedPercent: 91, resetsAt: null }],
        })],
      },
      ['claude'],
      wordsHtml(1),
      undefined,
      FIXTURE_NOW,
    );
    expect(orange).toContain('data-tone="orange"');
    expect(orange).toContain('stroke="#ff9b6a"');
  });

  it('renders a dashed ring for needs-lite', () => {
    const html = usageFooter(
      {
        ...TWO,
        readings: [reading({ provider: 'claude', state: 'needs-lite', windows: [] })],
      },
      ['claude'],
      wordsHtml(3),
      undefined,
      FIXTURE_NOW,
    );
    expect(html).toContain('class="usage-ring needs"');
    expect(html).toContain('stroke-dasharray="3 3"');
    expect(html).toContain('>Lite</span>');
  });

  it('greys the last value and says Couldn\'t check on error', () => {
    const html = usageFooter(
      {
        ...TWO,
        readings: [reading({
          provider: 'claude',
          state: 'error',
          windows: [
            { id: 'five_hour', label: '5-hour', usedPercent: 42, resetsAt: null },
          ],
        })],
      },
      ['claude'],
      wordsHtml(3),
      'claude',
      FIXTURE_NOW,
    );
    expect(html).toContain('class="usage-ring is-stale"');
    expect(html).toContain("Couldn't check");
    expect(html).toContain('last 42% of 5-hour limit used');
    expect(html).toContain('>42%</span>');
  });

  it('shows Sign in again in Claude Code on the sign-in ring', () => {
    const html = usageFooter(
      {
        ...TWO,
        readings: [reading({ provider: 'claude', state: 'signin', windows: [] })],
      },
      ['claude'],
      wordsHtml(3),
      'claude',
      FIXTURE_NOW,
    );
    expect(html).toContain('Sign in again in Claude Code');
    expect(html).toContain('stroke-dasharray="3 3"');
    expect(html).toContain('>In</span>');
  });
});

describe('usageSettings', () => {
  it('disables unticked rows only once six are picked and says Lite shows them all', () => {
    const withPicks = (usageProviders: UsageProviderId[]): MiniState => ({
      ...BOARDS.SettingsUsage.state,
      settings: { ...BOARDS.SettingsUsage.state.settings, usageProviders },
      usage: TWO,
    });
    const two = usageSettings(withPicks(['claude', 'codex']));
    expect(two).toContain('data-value="claude" checked');
    expect(two).toContain('data-value="codex" checked');
    expect(two).toMatch(/data-value="kimi">/);
    expect(two).toContain('Available from Lite · pick up to 6.');
    expect(usageSettings(withPicks(FULL))).toMatch(/data-value="zai"(?! checked) disabled/);
  });

  it('shows Needs Lite on a refused Claude row', () => {
    const html = usageSettings({
      ...BOARDS.SettingsUsageNeedsLite.state,
    });
    expect(html).toContain('Needs Lite');
    expect(html).toContain('Streams locally from free Automater Lite. Mini never reads your AI login tokens.');
  });

  it('describes Automater Lite as the local usage source and offers a dismissible install card when absent', () => {
    const base = { ...BOARDS.SettingsUsage.state, usage: TWO };
    expect(usageSettings(base)).toContain('Numbers from Automater Lite');
    const empty = usageSettings({
      ...BOARDS.SettingsUsage.state,
      usage: { available: [], readings: [], liteRunning: false },
    });
    expect(empty).toContain('Powered by Automater Lite (free)');
    expect(empty).toContain('data-action="open-lite-download"');
    expect(empty).toContain('data-action="hide-lite-preview"');
    const dismissed = usageSettings({
      ...BOARDS.SettingsUsage.state,
      settings: { ...BOARDS.SettingsUsage.state.settings, hideLitePreview: true },
      usage: { available: [], readings: [], liteRunning: false },
    });
    expect(dismissed).not.toContain('data-action="open-lite-download"');
  });

  it('renders a dismissible Lite companion bridge card in V13 Monitor when no readings exist, and hides it when dismissed', () => {
    const emptyView = {
      hdExpanded: true,
      v13DrawerTab: 'alerts' as const,
      v13AlertsFilter: 'usage-speeds' as const,
      state: {
        ...BOARDS.StripUsage.state,
        modelSpeeds: [],
        usage: { available: [], readings: [], liteRunning: false },
      },
    };
    const emptyHtml = render('StripUsage', emptyView);
    expect(emptyHtml).toContain('data-lite-usage-bridge');
    expect(emptyHtml).toContain('data-action="open-lite-download"');
    expect(emptyHtml).toContain('data-action="hide-lite-preview"');

    const dismissedHtml = render('StripUsage', {
      ...emptyView,
      state: {
        ...emptyView.state,
        settings: { ...emptyView.state.settings, hideLitePreview: true },
      },
    });
    expect(dismissedHtml).not.toContain('data-lite-usage-bridge');
    expect(dismissedHtml).not.toContain('data-action="open-lite-download"');
  });

  it('escapes every provider string', () => {
    const html = usageFooter(
      {
        available: [],
        readings: [reading({
          provider: 'claude',
          label: 'Claude <img>',
          windows: [{ id: 'five_hour', label: '5-hour <x>', usedPercent: 10, resetsAt: null }],
        })],
        liteRunning: false,
      },
      ['claude'],
      wordsHtml(1),
      'claude',
      FIXTURE_NOW,
    );
    expect(html).toContain('Claude &lt;img&gt;');
    expect(html).toContain('5-hour &lt;x&gt;');
    expect(html).not.toContain('Claude <img>');
  });
});

describe('the compact bar', () => {
  it('reserves the whole strip for live words even with two providers selected', () => {
    const html = render('BarPress', {
      state: {
        ...BOARDS.BarPress.state,
        settings: { ...BOARDS.BarPress.state.settings, usageProviders: ['claude', 'codex'] },
        usage: TWO,
      },
    });
    expect(html).toContain('class="mini is-bar"');
    expect(html).not.toContain('class="usage-ring');
    expect(html).not.toContain('Show usage');
  });
  it('shows only selected readings with full provider labels on the expanded deck (no CL/CX abbreviations)', () => {
    expect(render('StripHome')).not.toContain('CL 42%');
    expect(render('StripHome')).not.toContain('CX 78%');
    // Option A v13 Alerts -> Usage & Speeds renders full provider names (no CL/CX abbreviations)
    const v13Expanded = render('StripUsage', {
      hdExpanded: true,
      v13DrawerTab: 'alerts',
      v13AlertsFilter: 'usage-speeds',
    });
    expect(v13Expanded).toContain('data-action="v13-open-usage-provider" data-value="claude"');
    expect(v13Expanded).toContain('Claude');
    expect(v13Expanded).toContain('58%');
    expect(v13Expanded).toContain('Codex');
    expect(v13Expanded).toContain('22%');
    expect(v13Expanded).not.toContain('CL 42%');
    expect(v13Expanded).not.toContain('CX 78%');

    // Legacy Hybrid expanded idle split deck renders full-label remaining headroom (58% left, 22% left)
    const expanded = render('StripUsage', {
      hdExpanded: true,
      state: { ...BOARDS.StripUsage.state, settings: { ...BOARDS.StripUsage.state.settings, barLayout: 'hybrid' } },
    });
    expect(expanded).toContain('data-action="bar-popover-usage"');
    expect(expanded).toContain('Claude');
    expect(expanded).toContain('58% left');
    expect(expanded).toContain('Codex');
    expect(expanded).toContain('22% left');
    expect(expanded).not.toContain('CL 42%');
    expect(expanded).not.toContain('CX 78%');
  });

  it('lists every pick on the expanded deck of the older layouts too', () => {
    const html = render('StripUsage', {
      hdExpanded: true,
      state: {
        ...BOARDS.StripUsage.state,
        settings: { ...BOARDS.StripUsage.state.settings, barLayout: 'hybrid', usageProviders: ['claude', 'codex', 'kimi', 'antigravity'] },
      },
    });
    const names = [...html.matchAll(/class="hd-usage-name">([^<]+)</gu)].map((match) => match[1]);
    expect(names).toEqual(['Claude', 'Codex', 'Kimi', 'Antigravity']);
  });
});

describe('fixture boards', () => {
  it('UsageRings shows both percents', () => {
    const html = render('UsageRings');
    expect(html).toContain('aria-label="Claude 42% of 5-hour limit used"');
    expect(html).toContain('aria-label="Codex 78% of Weekly limit used"');
  });

  it('UsageFirst shows the chip', () => {
    expect(render('UsageFirst')).toContain('Show usage');
  });

  it('UsagePopover names Codex and Lite', () => {
    const html = render('UsagePopover');
    expect(html).toContain('aria-label="Codex usage"');
    expect(html).toContain('from Automater Lite');
    expect(html).toContain('See every provider in Automater Lite');
  });

  it('SettingsUsage lists the providers', () => {
    const html = render('SettingsUsage');
    expect(html).toContain('Claude Code');
    expect(html).toContain('Kimi Code');
    expect(html).toContain('Antigravity');
    expect(html).toContain('Z.ai GLM');
    expect(html).toContain('Get Lite');
    expect(html).toContain('Numbers from Automater Lite');
  });
});
