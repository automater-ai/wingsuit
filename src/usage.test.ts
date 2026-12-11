// SPDX-License-Identifier: MPL-2.0
import { describe, expect, it } from 'vitest';
import type { MiniState, MiniUsage, UsageReading } from './contracts/ipc';
import { BOARDS, FIXTURE_NOW } from './fixtures';
import { renderApp, type View } from './ui/app';
import { usageFooter, usageSettings, usageTone } from './ui/usage';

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
  it('disables unticked rows once two are picked and says Lite shows them all', () => {
    const state: MiniState = {
      ...BOARDS.SettingsUsage.state,
      settings: { ...BOARDS.SettingsUsage.state.settings, usageProviders: ['claude', 'codex'] },
      usage: TWO,
    };
    const html = usageSettings(state);
    expect(html).toContain('data-value="claude" checked');
    expect(html).toContain('data-value="codex" checked');
    expect(html).toMatch(/data-value="kimi"(?! checked) disabled/);
    expect(html).toMatch(/data-value="zai"(?! checked) disabled/);
    expect(html).toContain('Lite shows them all');
  });

  it('shows Needs Lite on a refused Claude row', () => {
    const html = usageSettings({
      ...BOARDS.SettingsUsageNeedsLite.state,
    });
    expect(html).toContain('Needs Lite');
    expect(html).toContain('Claude only answers its own app. Usage comes from Automater Lite.');
  });

  it('describes the source from the readings, including mixed', () => {
    const base = { ...BOARDS.SettingsUsage.state, usage: TWO };
    expect(usageSettings(base)).toContain('Checked by Mini');
    expect(usageSettings({
      ...base,
      usage: { ...TWO, liteRunning: true },
    })).toContain('Checked by Mini');
    expect(usageSettings({
      ...base,
      usage: {
        ...TWO,
        liteRunning: false,
        readings: TWO.readings.map((row) => ({ ...row, source: 'lite' as const })),
      },
    })).toContain('Numbers from Automater Lite');
    const mixed = usageSettings({
      ...base,
      usage: {
        ...TWO,
        liteRunning: true,
        readings: [
          { ...TWO.readings[0], source: 'lite' },
          { ...TWO.readings[1], source: 'mini' },
        ],
      },
    });
    expect(mixed).toContain('Lite and Mini');
    expect(mixed).not.toContain('Numbers from Automater Lite');
    expect(mixed).not.toContain('Checked by Mini');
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
  it('shows only selected readings when the strip is idle', () => {
    expect(render('StripHome')).not.toContain('data-action="usage-ring"');
    const html = render('StripUsage');
    expect(html.match(/data-action="usage-ring"/g)).toHaveLength(2);
    expect(html).toContain('aria-label="Claude 42% of 5-hour limit used"');
    expect(html).toContain('aria-label="Codex 78% of Weekly limit used"');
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
    expect(html).toContain('checked by Mini');
    expect(html).toContain('See every provider in Automater Lite');
  });

  it('SettingsUsage lists the four providers', () => {
    const html = render('SettingsUsage');
    expect(html).toContain('Claude Code');
    expect(html).toContain('Kimi Code');
    expect(html).toContain('Z.ai GLM');
    expect(html).toContain('Get Lite');
    expect(html).toContain('Checked by Mini');
  });
});
