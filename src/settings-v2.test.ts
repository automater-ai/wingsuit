// SPDX-License-Identifier: MPL-2.0
// Layout selection, settings navigation, and host-reported values across all three menus.
import { afterEach, describe, expect, it } from 'vitest';
import { BOARDS, FIXTURE_NOW, previewSettingsLayout, type BoardName } from './fixtures';
import { renderApp, type View } from './ui/app';
import { resetSharedLookForTest, setSharedLookForTest } from './shared-look';

function render(name: BoardName, overrides: Partial<View> = {}): string {
  const board = BOARDS[name];
  return renderApp({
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
  });
}

/** Text content, tags stripped, whitespace collapsed. */
function text(html: string): string {
  return html.replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ');
}

function sectionButton(html: string, section: 'dictation' | 'appearance'): string {
  return html.match(new RegExp(`<button[^>]* id="mini-open-${section}"[^>]*>[\\s\\S]*?</button>`))?.[0] ?? '';
}

const overview = () => render('SettingsV2');
const withState = (state: Partial<View['state']>) =>
  render('SettingsV2', { state: { ...BOARDS.SettingsV2.state, ...state } });

describe('the layout switch', () => {
  it('is in the Overview and in the list', () => {
    for (const html of [render('Settings'), overview(), render('SettingsV1')]) {
      expect(html).toContain('role="group" aria-label="Settings layout"');
      expect(html).toContain('data-action="settings-version" data-value="v1"');
      expect(html).toContain('data-action="settings-version" data-value="v2"');
      expect(html).toContain('data-action="settings-version" data-value="v3"');
    }
  });

  it('marks the layout that is on', () => {
    expect(render('Settings')).toContain('aria-pressed="true" data-action="settings-version" data-value="v3"');
    expect(overview()).toContain('aria-pressed="true" data-action="settings-version" data-value="v2"');
    expect(render('SettingsV1')).toContain('aria-pressed="true" data-action="settings-version" data-value="v1"');
  });

  it('opens the V1 list or V2 overview from a preview URL and preserves the sample settings', () => {
    const sample = BOARDS.SettingsV2.state;
    const url = new URL('http://localhost/?board=Settings&layout=v1');
    const v1 = previewSettingsLayout(sample, url.searchParams);
    expect(render('SettingsV2', { state: v1 })).toContain('id="mini-mic"');
    expect(v1.settings).toEqual({ ...sample.settings, settingsVersion: 'v1' });
    expect(sample.settings.settingsVersion).toBe('v2');
    url.searchParams.set('layout', 'v2');
    expect(render('SettingsV2', { state: previewSettingsLayout(v1, url.searchParams) })).toContain('class="overview-summaries"');
  });

  it('opens the named V1 board when the preview URL omits a valid layout', () => {
    for (const query of ['board=SettingsV1', 'board=SettingsV1&layout=other']) {
      const sample = BOARDS.SettingsV1.state;
      expect(previewSettingsLayout(sample, new URLSearchParams(query))).toBe(sample);
    }
  });

  it('opens V3 for an older native payload with no layout field', () => {
    const settings = { ...BOARDS.SettingsV2.state.settings };
    Reflect.deleteProperty(settings, 'settingsVersion');
    expect(withState({ settings })).toContain('aria-pressed="true" data-action="settings-version" data-value="v3"');
  });

  it('distinguishes a ready shortcut from a recording microphone', () => {
    expect(text(withState({ phase: 'idle', hotkeyState: 'armed' }))).toContain('Shortcut ready');
    expect(text(withState({ phase: 'listening' }))).toContain('Recording');
    expect(text(withState({ phase: 'transcribing' }))).toContain('Transcribing');
  });

  it('keeps every row the list always had', () => {
    const shown = text(render('SettingsV1'));
    for (const row of [
      'Hotkey',
      'Microphone',
      'Models folder',
      'Engine',
      'Dictionary',
      'Learn from corrections',
      'Windows pill',
      'Start with Windows',
    ]) {
      expect(shown).toContain(row);
    }
  });
});

describe('the compact menu', () => {
  it('shows four rows in order with inline microphone and startup controls', () => {
    const html = render('Settings');
    const rows = html.slice(html.indexOf('class="compact-settings-rows"'), html.indexOf('class="link-button compact-about"'));
    expect(Array.from(rows.matchAll(/data-action="([^"]+)"/g), match => match[1]))
      .toEqual(['settings-section', 'set-select', 'settings-section', 'toggle-autostart']);
    expect(text(sectionButton(html, 'dictation'))).toContain('Dictation Ctrl+Alt+Shift+Space Shortcut ready');
    expect(text(sectionButton(html, 'appearance'))).toContain('Appearance Dark · Mint');
    expect(html).toContain('id="mini-open-updates"');
    expect(html).not.toContain('id="mini-open-talkback"');
    expect(html).not.toContain('id="mini-open-activity"');
  });

  it('shows a required model download on the main Dictation row', () => {
    const base = BOARDS.Settings.state;
    const state = { ...base, models: { ...base.models, ready: false, files: [], paused: false } };
    expect(text(sectionButton(render('Settings', { state }), 'dictation'))).toContain('Download needed');
    const downloading = { ...base, models: BOARDS.FirstRun.state.models };
    expect(text(sectionButton(render('Settings', { state: downloading }), 'dictation'))).toContain('Downloading');
  });

  it('keeps engine selection in Speech models and provider selection under Appearance', () => {
    const dictation = render('Settings', { settingsSection: 'dictation' });
    expect(dictation).toContain('id="mini-open-models"');
    expect(dictation).toContain('data-action="dictionary-open"');
    expect(dictation).not.toContain('aria-label="Engine"');
    expect(dictation).not.toContain('id="mini-mic"');
    const models = render('Settings', { settingsSection: 'models' });
    expect(models).toContain('aria-label="Engine"');
    expect(models).toContain('aria-description="Dictation"');
    expect(render('Settings', { settingsSection: 'appearance' })).toContain('id="mini-open-usage"');
    expect(render('Settings', { settingsSection: 'usage' })).toContain('aria-description="Appearance"');
    const about = render('Settings', { settingsSection: 'updates' });
    expect(about).toContain('Mini works without an account.');
    expect(about).toContain('Release channel');
    expect(about).not.toContain('data-action="toggle-autostart"');
  });

  it('retains the chosen preview version and the other current preferences', () => {
    const state = BOARDS.SettingsV1.state;
    const updated = previewSettingsLayout(state, new URLSearchParams('layout=v3'));
    expect(updated.settings).toEqual({ ...state.settings, settingsVersion: 'v3' });
    expect(state.settings.settingsVersion).toBe('v1');
    expect(render('SettingsV1', { state: updated })).toContain('compact-settings-rows');
  });

  it('keeps clearing history behind confirmation on the Activity tab', () => {
    expect(render('History')).toContain('data-action="settings-ask-clear"');
    expect(render('History')).not.toContain('data-action="activity-clear"');
    expect(render('History', { confirmSettingsAction: 'clear-activity' })).toContain('data-action="activity-clear"');
  });
});

describe('the Overview', () => {
  it('shows three current values', () => {
    const html = overview();
    expect(html).toContain('class="overview-summaries"');
    const shown = text(html);
    expect(shown).toContain('On this computer');
    expect(shown).toContain('Mini works without an account.');
    expect(shown).toContain('Mini default');
    expect(shown).toContain('Dark · Mint accent');
    expect(html).toContain('<div class="overview-summary">');
    expect(html.match(/<button[^>]*class="overview-summary"/g)).toHaveLength(2);
  });

  it('renders each settings destination once', () => {
    const destinations = Array.from(overview().matchAll(/data-action="settings-section" data-value="([^"]+)"/g), match => match[1]);
    expect(destinations).toEqual(['appearance', 'dictation', 'models', 'talkback', 'activity', 'usage', 'updates', 'core', 'apps']);
  });

  it('opens all nine settings sections', () => {
    const html = overview();
    const destinations = ['dictation', 'models', 'talkback', 'activity', 'usage', 'appearance', 'updates', 'core', 'apps'] as const;
    for (const destination of destinations) {
      expect(html).toContain(`id="mini-open-${destination}" data-action="settings-section" data-value="${destination}"`);
      const page = render('SettingsV2', { settingsSection: destination });
      expect(page).toContain(`data-mini-settings-page="${destination}"`);
      expect(page.match(/data-action="settings-back"/g)).toHaveLength(1);
      expect(page).toContain('aria-label="Settings layout"');
      expect(page).toContain('<h3');
    }
  });

  it('claims no account and no healthy host it cannot see', () => {
    const shown = text(overview());
    expect(shown).not.toContain('Signed in');
    expect(shown).not.toContain('signed in');
    expect(shown).not.toContain('Up to date');
  });
});

describe('the sections', () => {
  it('opens the rows that own the value', () => {
    const dictation = render('SettingsV2', { settingsSection: 'dictation' });
    expect(dictation).toContain('data-action="hotkey-change"');
    expect(dictation).toContain('data-action="set-select" data-key="micDeviceId"');
    expect(dictation).toContain('data-action="dictionary-open"');
    expect(dictation).toContain('data-action="settings-back"');

    const models = render('SettingsV2', { settingsSection: 'models' });
    expect(models).toContain('data-action="models-folder"');
    expect(models).not.toContain('data-action="models-start"');
    const state = BOARDS.SettingsV2.state;
    const missing = render('SettingsV2', { settingsSection: 'models', state: { ...state, models: { ...state.models, ready: false } } });
    expect(missing).toContain('data-action="models-start"');

    const updates = render('SettingsV2', { settingsSection: 'updates' });
    expect(updates).toContain('data-action="toggle-autostart"');
  });

  it('uses the working agent controls inside Settings and confirms clearing recorded activity', () => {
    const talk = render('SettingsV2', { settingsSection: 'talkback' });
    for (const action of ['talkback-toggle', 'talkback-voice', 'talkback-test', 'hooks-add']) {
      expect(talk).toContain(`data-action="${action}"`);
    }
    const withTakes = { tab: 'settings', settingsSection: 'activity' } as const;
    const activity = render('History', withTakes);
    expect(activity).toContain('data-action="copy"');
    expect(activity).toContain('data-action="activity-replay"');
    expect(activity).toContain('data-action="settings-ask-clear"');
    expect(activity).not.toContain('data-action="activity-clear"');
    const asked = render('History', { ...withTakes, confirmSettingsAction: 'clear-activity' });
    expect(asked).toContain('data-action="settings-keep-activity"');
    expect(asked).toContain('data-action="activity-clear"');
    expect(render('SettingsV2', { settingsSection: 'activity' })).not.toContain('data-action="settings-ask-clear"');
  });

  it('keeps the real release-channel preference and only offers tray checks on supported builds', () => {
    const state = BOARDS.SettingsV2.state;
    const updates = render('SettingsV2', { settingsSection: 'updates', state: {
      ...state, updatesAvailable: false, settings: { ...state.settings, updateChannel: 'beta' },
    } });
    expect(updates).toContain('aria-pressed="true" data-action="set" data-key="updateChannel" data-value="beta"');
    expect(text(updates)).not.toContain('Check from the tray');
    expect(text(render('SettingsV2', { settingsSection: 'updates', state: { ...state, updatesAvailable: true } }))).toContain('Check from the tray');
  });

  it('keeps the nested Dictionary and takeover action anchored to Dictation', () => {
    const dict = render('SettingsV2', { settingsSection: 'dictation', page: 'dictionary' });
    expect(dict).toContain('data-mini-settings-page="dictionary"');
    expect(dict).toContain('data-action="dictionary-back" aria-description="Dictation"');
    expect(dict).toContain('id="dictionary-form"');
    const foreign = { ...BOARDS.SettingsV2.state, owner: { owner: 'foreign' as const, ownerLabel: 'Automater Lite', canTakeOver: true } };
    const page = render('SettingsV2', { state: foreign, settingsSection: 'dictation' });
    expect(page).toContain('data-action="settings-ask-owner"');
    expect(page).not.toContain('data-action="owner-take-over"');
    const authorized = render('SettingsV2', { state: foreign, settingsSection: 'dictation', confirmSettingsAction: 'take-over' });
    expect(authorized).toContain('data-action="owner-take-over"');
    const denied = render('SettingsV2', { state: { ...foreign, owner: { ...foreign.owner, canTakeOver: false } }, settingsSection: 'dictation' });
    expect(denied).not.toContain('data-action="settings-ask-owner"');
  });

  it('keeps device facts and fixed destinations in their owning pages', () => {
    const apps = render('SettingsV2', { settingsSection: 'apps' });
    for (const app of ['desktop', 'lite', 'mobile']) {
      expect(apps).toContain(`data-action="destination" data-value="${app}"`);
    }
    expect(text(render('SettingsV2', { settingsSection: 'core' }))).toContain('No shared appearance report');
  });

  it('keeps the Windows pill and the corrections behind their gates', () => {
    const linux = render('SettingsV2', {
      settingsSection: 'appearance',
      state: { ...BOARDS.SettingsV2.state, platform: 'linux' },
    });
    expect(text(linux)).not.toContain('Windows pill');
    expect(text(linux)).toContain("Follow this computer's look");

    const unsupported = render('SettingsV2', {
      settingsSection: 'dictation',
      state: { ...BOARDS.SettingsV2.state, correctionLearningSupported: false },
    });
    expect(text(unsupported)).toContain('Available in supported Windows apps.');
    expect(unsupported).toContain('aria-describedby="correction-learning-note" disabled');
  });

  it('offers the navigation preference in Appearance and in the V1 list', () => {
    const appearance = render('SettingsV2', { settingsSection: 'appearance' });
    const legacy = BOARDS.SettingsV1.state;
    const withIcons = render('SettingsV1', {
      state: { ...legacy, settings: { ...legacy.settings, navigationStyle: 'icons' } },
    });
    expect(appearance).toContain('aria-pressed="true" data-action="set" data-key="navigationStyle" data-value="labels"');
    expect(withIcons).toContain('aria-pressed="true" data-action="set" data-key="navigationStyle" data-value="icons"');
  });
});

describe('the status each tile reads', () => {
  it('follows the dictation owner', () => {
    const foreign = withState({ owner: { owner: 'foreign', ownerLabel: 'Automater Lite', canTakeOver: true } });
    expect(text(foreign)).toContain('Automater Lite has dictation');
    expect(text(foreign)).not.toContain('Mini is listening');
    expect(text(foreign)).not.toContain('Mini owns the shortcut');
  });

  it('follows the hotkey state', () => {
    expect(text(withState({ hotkeyState: 'refused' }))).toContain('The system refused the shortcut');
    expect(text(withState({ hotkeyState: 'shared' }))).toContain('The shortcut is shared');
    expect(text(withState({ hotkeyState: 'standby' }))).toContain('Mini is standing by');
  });

  it('follows the models the host reports', () => {
    const base = BOARDS.SettingsV2.state.models;
    const missing = withState({
      models: { ...base, ready: false, files: base.files.map((file) => ({ ...file, state: 'missing' as const })) },
    });
    expect(text(missing)).toContain('Not downloaded');
    expect(text(overview())).toContain('Ready');
  });

  it('follows the talk-back and the retained activity', () => {
    const on = withState({
      talkBack: {
        ...BOARDS.SettingsV2.state.talkBack,
        enabled: true,
        endpoint: { listening: true, address: null },
        voiceModel: { state: 'ready', totalBytes: 1, doneBytes: 1 },
      },
    });
    expect(text(on)).toContain('Speaks replies on this computer.');
    const waiting = withState({
      talkBack: {
        ...BOARDS.SettingsV2.state.talkBack, enabled: true, endpoint: { listening: false, address: null },
        voiceModel: { state: 'ready', totalBytes: 1, doneBytes: 1 },
      },
    });
    expect(text(waiting)).toContain('Waiting for the talk-back listener.');
    const off = withState({
      talkBack: { ...BOARDS.SettingsV2.state.talkBack, enabled: false },
    });
    expect(text(off)).toContain('Agent replies stay on screen.');
  });

  it('escapes what the host sends', () => {
    const hostile = withState({ owner: { owner: 'foreign', ownerLabel: '<img src=x onerror=1>', canTakeOver: false } });
    expect(hostile).not.toContain('<img src=x');
    expect(hostile).toContain('&lt;img src=x');
  });
});

describe('the computer look opt-in', () => {
  afterEach(() => resetSharedLookForTest());

  const appearancePage = () => render('SettingsV2', { settingsSection: 'appearance' });
  const appsPage = () => render('SettingsV2', { settingsSection: 'apps' });
  const followOnState = {
    ...BOARDS.SettingsV2.state,
    settings: { ...BOARDS.SettingsV2.state.settings, followCoreLook: true },
  };

  it('is a row in the V2 Appearance section and in the V1 list', () => {
    for (const html of [appearancePage(), render('SettingsV1')]) {
      expect(html).toContain('data-action="toggle-core-look"');
      expect(html).toContain("Follow this computer's look");
    }
  });

  it('stays off with the honest default copy until the user opts in', () => {
    expect(text(appearancePage())).toContain('Off. Mini keeps its own dark look.');
    expect(text(overview())).toContain('Mini default');
    expect(text(overview())).toContain('Dark · Mint accent');
  });

  it('offers the accent swatches in both layouts, Mint chosen by default', () => {
    for (const html of [appearancePage(), render('SettingsV1')]) {
      expect(html).toContain('role="group" aria-label="Accent color"');
      for (const id of ['mint', 'blue', 'purple', 'orange', 'pink', 'steel']) {
        expect(html).toContain(`data-action="set" data-key="accent" data-value="${id}"`);
      }
      expect(html).toContain('aria-pressed="true" data-action="set" data-key="accent" data-value="mint"');
    }
  });

  it('marks and names a saved accent, and says a followed look wins over it', () => {
    const blue = { ...BOARDS.SettingsV2.state, settings: { ...BOARDS.SettingsV2.state.settings, accent: 'blue' as const } };
    expect(render('SettingsV2', { state: blue, settingsSection: 'appearance' }))
      .toContain('aria-pressed="true" data-action="set" data-key="accent" data-value="blue"');
    expect(text(render('SettingsV2', { state: blue }))).toContain('Dark · Blue accent');
    setSharedLookForTest({ status: 'report', mode: 'dark', accent: 'purple', accentHex: '#b08cff' }, true);
    const followed = { ...blue, settings: { ...blue.settings, followCoreLook: true } };
    expect(text(render('SettingsV2', { state: followed, settingsSection: 'appearance' })))
      .toContain("Blue · This computer's look is used while you follow it.");
  });

  it('marks the switch on when the saved choice is on', () => {
    const html = render('SettingsV2', { state: followOnState, settingsSection: 'appearance' });
    expect(html).toContain('data-action="toggle-core-look"');
    expect(html).toContain('aria-checked="true"');
  });

  it('says what the last Core report held, without claiming Core runs', () => {
    setSharedLookForTest({ status: 'report', mode: 'light', accent: 'teal', accentHex: '#3ed1c2' }, true);
    const page = text(render('SettingsV2', { state: followOnState, settingsSection: 'appearance' }));
    expect(page).toContain('Last look saved by Core · Light · Tide');
    expect(page).toContain('Last look saved by Core');
    expect(page).not.toContain('Core is running');
    expect(page).toContain('Change it in Desktop or Lite');
    const summary = text(render('SettingsV2', { state: followOnState }));
    expect(summary).toContain('Computer look');
    expect(summary).toContain('Light · Tide · Managed in Automater Core');
  });

  it('keeps the dark look copy when the report is missing or unreadable', () => {
    setSharedLookForTest({ status: 'missing' });
    expect(text(render('SettingsV2', { state: followOnState, settingsSection: 'appearance' }))).toContain(
      'no Core look was found on this computer',
    );
    setSharedLookForTest({ status: 'invalid' });
    expect(text(render('SettingsV2', { state: followOnState, settingsSection: 'appearance' }))).toContain('unreadable');
    expect(text(render('SettingsV2', { state: followOnState }))).toContain('Computer appearance could not be read');
  });

  it('shows the active look and window status on the same Appearance button', () => {
    const state = BOARDS.SettingsV2.state;
    const windows = sectionButton(overview(), 'appearance');
    expect(text(windows)).toContain('Appearance Mini default Dark · Mint accent Pill on');
    expect(windows).toContain('data-status="healthy"');

    const off = sectionButton(withState({ settings: { ...state.settings, hudEnabled: false } }), 'appearance');
    expect(text(off)).toContain('Pill off');
    expect(off).toContain('data-status="elective-off"');

    const linux = text(sectionButton(withState({ platform: 'linux' }), 'appearance'));
    expect(linux).toContain('Dark · Mint accent Built-in window');
    expect(linux).not.toContain('Pill');
  });

  it('names Core in the apps directory only when a saved report exists', () => {
    expect(text(appsPage())).not.toContain('Automater Core');
    setSharedLookForTest({ status: 'report', mode: 'dark', accent: 'steel', accentHex: '#8a9bae' });
    const page = text(appsPage());
    expect(page).toContain('Automater Core');
    expect(page).toContain('Saved a shared look on this computer.');
    expect(page).toContain("Manage it from Core’s own settings.");
  });
});

it('marks real dictation states, keeps the shortcut neutral, and exposes one section Back', () => {
  const settings = { ...BOARDS.SettingsV2.state.settings, hotkey: 'Ctrl+Shift+K' };
  for (const [hotkeyState, status, label] of [
    ['armed', 'healthy', 'Shortcut ready'],
    ['standby', 'elective-off', 'Mini is standing by'],
    ['refused', 'broken', 'The system refused the shortcut'],
    ['shared', 'attention', 'The shortcut is shared'],
  ] as const) {
    const html = withState({ settings, hotkeyState, phase: 'idle', owner: { owner: 'none', ownerLabel: null, canTakeOver: false } });
    const button = sectionButton(html, 'dictation');
    expect(text(button)).toContain(`Dictation Ctrl+Shift+K ${label}`);
    expect(button).toContain('class="overview-value" data-status="reported">Ctrl+Shift+K</strong>');
    expect(button).toContain(`class="overview-detail" data-status="${status}"`);
  }
  const section = render('SettingsV2', { settingsSection: 'dictation' });
  expect(section.match(/data-action="settings-back"/g)).toHaveLength(1);
  expect(section).toContain('aria-description="Settings overview"');
  expect(render('SettingsV1')).not.toContain('class="status-mark"');
});
