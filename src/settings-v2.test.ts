// SPDX-License-Identifier: MPL-2.0
// The Settings Overview (V2) and the list it replaces (V1): the switch, the
// three current values, the tiles, the sections they lead to, and the status
// each tile reads from the host.
import { afterEach, describe, expect, it } from 'vitest';
import { BOARDS, FIXTURE_NOW, type BoardName } from './fixtures';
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

const overview = () => render('Settings');
const withState = (state: Partial<View['state']>) =>
  render('Settings', { state: { ...BOARDS.Settings.state, ...state } });

describe('the layout switch', () => {
  it('is in the Overview and in the list', () => {
    for (const html of [overview(), render('SettingsV1')]) {
      expect(html).toContain('role="group" aria-label="Settings layout"');
      expect(html).toContain('data-action="settings-version" data-value="v1"');
      expect(html).toContain('data-action="settings-version" data-value="v2"');
    }
  });

  it('marks the layout that is on', () => {
    expect(overview()).toContain('aria-pressed="true" data-action="settings-version" data-value="v2"');
    expect(render('SettingsV1')).toContain('aria-pressed="true" data-action="settings-version" data-value="v1"');
  });

  it('indicates V2 for an older native payload with no layout field', () => {
    const settings = { ...BOARDS.Settings.state.settings };
    Reflect.deleteProperty(settings, 'settingsVersion');
    expect(withState({ settings })).toContain('aria-pressed="true" data-action="settings-version" data-value="v2"');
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

describe('the Overview', () => {
  it('shows three current values', () => {
    const html = overview();
    expect(html).toContain('class="overview-summaries"');
    const shown = text(html);
    expect(shown).toContain('On this computer');
    expect(shown).toContain('Mini works without an account.');
    expect(shown).toContain('Mini default');
    expect(shown).toContain('Dark · Built-in appearance');
    expect(html.match(/class="overview-summary"/g)).toHaveLength(3);
  });

  it('shows one tile for each of the nine settings destinations', () => {
    const html = overview();
    expect(html).toContain('class="overview-tiles"');
    expect(html.match(/class="overview-tile"/g)).toHaveLength(9);
    expect(html).toContain('data-action="settings-section" data-value="apps"');
    expect(html).toContain('data-action="settings-section" data-value="usage"');
  });

  it('sends every tile to a destination that exists', () => {
    const html = overview();
    const destinations = ['dictation', 'models', 'talkback', 'activity', 'usage', 'appearance', 'updates', 'core', 'apps'] as const;
    for (const destination of destinations) {
      expect(html).toContain(`id="mini-open-${destination}" data-action="settings-section" data-value="${destination}"`);
      const page = render('Settings', { settingsSection: destination });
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
    const dictation = render('Settings', { settingsSection: 'dictation' });
    expect(dictation).toContain('data-action="hotkey-change"');
    expect(dictation).toContain('data-action="set-select" data-key="micDeviceId"');
    expect(dictation).toContain('data-action="dictionary-open"');
    expect(dictation).toContain('data-action="settings-back"');

    const models = render('Settings', { settingsSection: 'models' });
    expect(models).toContain('data-action="models-folder"');
    expect(models).not.toContain('data-action="models-start"');
    const state = BOARDS.Settings.state;
    const missing = render('Settings', { settingsSection: 'models', state: { ...state, models: { ...state.models, ready: false } } });
    expect(missing).toContain('data-action="models-start"');

    const updates = render('Settings', { settingsSection: 'updates' });
    expect(updates).toContain('data-action="toggle-autostart"');
  });

  it('uses the working agent controls inside Settings and confirms clearing recorded activity', () => {
    const talk = render('Settings', { settingsSection: 'talkback' });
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
    expect(render('Settings', { settingsSection: 'activity' })).not.toContain('data-action="settings-ask-clear"');
  });

  it('keeps the real release-channel preference and only offers tray checks on supported builds', () => {
    const state = BOARDS.Settings.state;
    const updates = render('Settings', { settingsSection: 'updates', state: {
      ...state, updatesAvailable: false, settings: { ...state.settings, updateChannel: 'beta' },
    } });
    expect(updates).toContain('aria-pressed="true" data-action="set" data-key="updateChannel" data-value="beta"');
    expect(text(updates)).not.toContain('Check from the tray');
    expect(text(render('Settings', { settingsSection: 'updates', state: { ...state, updatesAvailable: true } }))).toContain('Check from the tray');
  });

  it('keeps the nested Dictionary and takeover action anchored to Dictation', () => {
    const dict = render('Settings', { settingsSection: 'dictation', page: 'dictionary' });
    expect(dict).toContain('data-mini-settings-page="dictionary"');
    expect(dict).toContain('data-action="dictionary-back" aria-description="Dictation"');
    expect(dict).toContain('id="dictionary-form"');
    const foreign = { ...BOARDS.Settings.state, owner: { owner: 'foreign' as const, ownerLabel: 'Automater Lite', canTakeOver: true } };
    const page = render('Settings', { state: foreign, settingsSection: 'dictation' });
    expect(page).toContain('data-action="settings-ask-owner"');
    expect(page).not.toContain('data-action="owner-take-over"');
    const authorized = render('Settings', { state: foreign, settingsSection: 'dictation', confirmSettingsAction: 'take-over' });
    expect(authorized).toContain('data-action="owner-take-over"');
    const denied = render('Settings', { state: { ...foreign, owner: { ...foreign.owner, canTakeOver: false } }, settingsSection: 'dictation' });
    expect(denied).not.toContain('data-action="settings-ask-owner"');
  });

  it('keeps device facts and fixed destinations in their owning pages', () => {
    const apps = render('Settings', { settingsSection: 'apps' });
    for (const app of ['desktop', 'lite', 'mobile']) {
      expect(apps).toContain(`data-action="destination" data-value="${app}"`);
    }
    expect(text(render('Settings', { settingsSection: 'core' }))).toContain('No shared appearance report');
  });

  it('keeps the Windows pill and the corrections behind their gates', () => {
    const linux = render('Settings', {
      settingsSection: 'appearance',
      state: { ...BOARDS.Settings.state, platform: 'linux' },
    });
    expect(text(linux)).not.toContain('Windows pill');
    expect(text(linux)).toContain("Follow this computer's look");

    const unsupported = render('Settings', {
      settingsSection: 'dictation',
      state: { ...BOARDS.Settings.state, correctionLearningSupported: false },
    });
    expect(text(unsupported)).toContain('Available in supported Windows apps.');
    expect(unsupported).toContain('aria-describedby="correction-learning-note" disabled');
  });

  it('offers the navigation preference in Appearance and in the V1 list', () => {
    const appearance = render('Settings', { settingsSection: 'appearance' });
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
    const base = BOARDS.Settings.state.models;
    const missing = withState({
      models: { ...base, ready: false, files: base.files.map((file) => ({ ...file, state: 'missing' as const })) },
    });
    expect(text(missing)).toContain('Not downloaded');
    expect(text(overview())).toContain('Ready');
  });

  it('follows the talk-back and the retained activity', () => {
    const on = withState({
      talkBack: {
        ...BOARDS.Settings.state.talkBack,
        enabled: true,
        endpoint: { listening: true, address: null },
        voiceModel: { state: 'ready', totalBytes: 1, doneBytes: 1 },
      },
    });
    expect(text(on)).toContain('Speaks replies on this computer.');
    const waiting = withState({
      talkBack: {
        ...BOARDS.Settings.state.talkBack, enabled: true, endpoint: { listening: false, address: null },
        voiceModel: { state: 'ready', totalBytes: 1, doneBytes: 1 },
      },
    });
    expect(text(waiting)).toContain('Waiting for the talk-back listener.');
    const off = withState({
      talkBack: { ...BOARDS.Settings.state.talkBack, enabled: false },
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

  const appearancePage = () => render('Settings', { settingsSection: 'appearance' });
  const appsPage = () => render('Settings', { settingsSection: 'apps' });
  const followOnState = {
    ...BOARDS.Settings.state,
    settings: { ...BOARDS.Settings.state.settings, followCoreLook: true },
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
    expect(text(overview())).toContain('Dark · Built-in appearance');
  });

  it('marks the switch on when the saved choice is on', () => {
    const html = render('Settings', { state: followOnState, settingsSection: 'appearance' });
    expect(html).toContain('data-action="toggle-core-look"');
    expect(html).toContain('aria-checked="true"');
  });

  it('says what the last Core report held, without claiming Core runs', () => {
    setSharedLookForTest({ status: 'report', mode: 'light', accent: 'teal', accentHex: '#3ed1c2' }, true);
    const page = text(render('Settings', { state: followOnState, settingsSection: 'appearance' }));
    expect(page).toContain('Last look saved by Core · Light · Tide');
    expect(page).toContain('Last look saved by Core');
    expect(page).not.toContain('Core is running');
    expect(page).toContain('Change it in Desktop or Lite');
    const summary = text(render('Settings', { state: followOnState }));
    expect(summary).toContain('Computer look');
    expect(summary).toContain('Light · Tide · Managed in Automater Core');
  });

  it('keeps the dark look copy when the report is missing or unreadable', () => {
    setSharedLookForTest({ status: 'missing' });
    expect(text(render('Settings', { state: followOnState, settingsSection: 'appearance' }))).toContain(
      'no Core look was found on this computer',
    );
    setSharedLookForTest({ status: 'invalid' });
    expect(text(render('Settings', { state: followOnState, settingsSection: 'appearance' }))).toContain('unreadable');
    expect(text(render('Settings', { state: followOnState }))).toContain('Computer appearance could not be read');
  });

  it('links the Account, Appearance and Dictation summaries to real editors only', () => {
    const html = overview();
    expect(html).toContain(
      '<button type="button" class="overview-summary" id="mini-summary-appearance" data-action="settings-section" data-value="appearance"',
    );
    expect(html).toContain(
      '<button type="button" class="overview-summary" id="mini-summary-dictation" data-action="settings-section" data-value="dictation"',
    );
    // The Account card has no editor (Mini is account-free): plain, not a button.
    expect(html.match(/<button[^>]*class="overview-summary"/g)).toHaveLength(2);
    expect(html.match(/<div class="overview-summary">/g)).toHaveLength(1);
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
  for (const [hotkeyState, status] of [['armed', 'healthy'], ['standby', 'elective-off'], ['refused', 'broken']] as const) {
    const html = withState({ hotkeyState, phase: 'idle', owner: { owner: 'none', ownerLabel: null, canTakeOver: false } });
    expect(html).toContain(`class="overview-value" data-status="${status}"`);
    expect(html).toContain('class="overview-tile-value" data-status="reported"');
  }
  const section = render('Settings', { settingsSection: 'dictation' });
  expect(section.match(/data-action="settings-back"/g)).toHaveLength(1);
  expect(section).toContain('aria-description="Settings overview"');
  expect(render('SettingsV1')).not.toContain('class="status-mark"');
});
