// SPDX-License-Identifier: MPL-2.0
import { describe, expect, it } from 'vitest';
import type { HotkeyState } from './contracts/ipc';
import { BOARDS, FIXTURE_NOW, KOKORO_BYTES, type Board, type BoardName } from './fixtures';
import { drawerPages, renderApp, TABS, type View } from './ui/app';
import { bytesProgress, countdownRing, errorSentence, escapeHtml, formatElapsed, relativeTime } from './ui/parts';
import { shortPath } from './ui/settings';
import { liveWords } from './ui/voice';

function render(name: BoardName, overrides: Partial<View> = {}): string {
  const board: Board = BOARDS[name];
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
    chats: board.chats,
    palette: board.palette,
    ...overrides,
  });
}

/** Text content, tags stripped, whitespace collapsed. */
function text(html: string): string {
  return html.replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ');
}

const KEY_COPY: Record<BoardName, string[]> = {
  StripHome: ['payments-api', 'Allow cargo test?'],
  StripV13: ['payments-api', 'Approve'],
  StripUsage: ['payments-api', 'Allow cargo test?'],
  StripAgent: ['The payment tests passed.'],
  StripNeedsYou: ['Allow the requested operation?'],
  Main: [
    'Dictation',
    'Ready',
    'Press once to start, again to finish.',
    'Last takes',
    'Voice activity',
    'explain why the payments test is flaky',
    '12 min ago',
    '34 min ago',
    '1 hr ago',
  ],
  VoiceListening: [
    'Listening',
    '0:04',
    'open the settings file and change the default model to',
    'Stop pastes the take where your cursor is. Cancel throws it away.',
  ],
  BarPress: [
    'open the settings file and change the default',
  ],
  BarDone: [
    'Pasted 13 words',
    'Copy',
  ],
  VoiceResult: [
    'Pasted',
    'open the settings file and change the default model to the small one',
    'Pasted where your cursor was.',
    'Just now',
  ],
  FirstRun: [
    'Getting your models',
    'Downloading',
    'It downloads them once, 716 MB in all, then dictation turns on.',
    '312 MB of 716 MB',
    '44%',
    'Parakeet TDT 0.6b v3',
    '266 of 670 MB',
    '44 MB done',
    '2 MB done',
    'Hears where speech starts and stops',
    'Automater Lite uses the same folder, so nothing downloads twice.',
    'Pause',
  ],
  HandledByLite: [
    'Standby',
    'Dictation is handled by Automater Lite',
    'Mini is standing by with its hotkey off, so only one app listens at a time.',
    'Take over',
    'Last takes in Mini',
    'Yesterday',
  ],
  History: [
    'Voice activity',
    'Clear activity',
    'Parakeet',
    'Pasted',
    '4.8 s',
    'af_heart',
    '2.1 s',
    'draft a reply saying the build is green',
    '3 hr ago',
  ],
  Agents: [
    'Agents talk back',
    'af_heart',
    'Test speak',
    'Voice and answers for Claude Code',
    'shop-frontend',
    '3 hooks added',
    'Add a project folder',
    'Listening on',
    '127.0.0.1:45733',
    'This computer only',
  ],
  Settings: ['V3', 'Dictation', 'Microphone', 'Appearance', 'Start at login', 'About'],
  SettingsV3: ['V3', 'Shortcut ready', 'Default microphone', 'Dark · Mint', 'Start at login', 'About'],
  SettingsV2: [
    'Settings layout',
    'V1 list · V2 overview · V3 compact',
    'Account',
    'On this computer',
    'Mini works without an account.',
    'Appearance',
    'Mini default',
    'Dark · Mint accent',
    'Dictation',
    'Shortcut ready',
    'Speech models',
    'Agent talk-back',
    'Voice activity',
    'Startup',
    'Stable channel · Mini v0.1.0',
    'Ctrl+Alt+Shift+Space',
  ],
  SettingsV1: [
    'Hotkey',
    'Microphone',
    'Default microphone',
    'Headset microphone',
    'Models folder',
    'Automater/voice-models',
    'DirectML',
    'CUDA',
    'Windows pill',
    'Show the pill for hotkey takes when the floating strip is closed.',
    'Start with Windows',

  ],
  UsageRings: [
    'Dictation',
    'Claude',
    '42%',
    'Codex',
    '78%',
  ],
  UsagePopover: [
    'Codex',
    'from Automater Lite',
    'Weekly limit',
    'See every provider in Automater Lite',
  ],
  UsageFirst: [
    'Dictation',
    'Show usage',
    'words dictated',
  ],
  SettingsUsage: [
    'Usage',
    'Show in the strip and footer (up to 6)',
    'Claude Code',
    'Codex',
    'Kimi Code',
    'Z.ai GLM',
    'Numbers from Automater Lite',
    'Get Lite',
  ],
  SettingsUsageNeedsLite: [
    'Needs Lite',
    'Streams locally from free Automater Lite. Mini never reads your AI login tokens.',
    'Available from Lite',
  ],
  SettingsUsageLite: [
    'Numbers from Automater Lite',
    'Get Lite',
  ],
  Chats: [
    'Chats',
    '3 local',
    'Fix webhook retry backoff in payments-api',
    'Async shader compilation stall',
    'Nightly release verification',
    'Core 5 local index',
  ],
  ChatDetail: [
    'Chats',
    'Fix webhook retry backoff in payments-api',
    'Copy all',
    'Open folder',
    'Why did the Stripe webhook retry loop time out in CI?',
    'Raised the webhook timeout to 15 seconds',
  ],
  Wingsuit: [
    'Wingsuit',
    'Tap to talk',
    'Guide',
    'Control',
    'Your AI Sessions',
    'payments-api',
    'Allow cargo test?',
    'Recent actions',
    'scroll down',
  ],
  WingsuitFirstRun: [
    'Wingsuit',
    'What leaves your computer',
    'Try Offline Demo',
    'Got it — continue',
  ],
  SearchPalette: [
    'Chats',
    'Dictations',
    'Agent speech',
    'Actions',
    'Fix webhook retry backoff in payments-api',
    'explain why the payments test is flaky',
    'The payment tests passed.',
    'Ctrl+K',
  ],
};

describe('comp boards', () => {
  for (const name of Object.keys(BOARDS) as BoardName[]) {
    it(`${name} renders its key copy`, () => {
      const html = render(name);
      const bar = BOARDS[name].state.bar !== null;
      expect(html.startsWith(bar ? '<div class="mini is-bar">' : '<div class="mini is-drawer">')).toBe(true);
      const shown = text(html);
      expect(html.includes('class="status quick-footer"')).toBe(!bar);
      for (const copy of KEY_COPY[name]) expect(shown).toContain(copy);
    });
  }

  it('shows the Windows pill board as native-only, not in the webview', () => {
    expect(Object.keys(BOARDS)).not.toContain('HudPill');
  });

  it('opens the tab each board is drawn on', () => {
    expect(render('History')).toMatch(/id="tab-history"[^>]+aria-selected="true"/);
    expect(render('Settings')).toMatch(/id="tab-settings"[^>]+aria-selected="true"/);
  });
});

describe('sections taller than a display', () => {
  it('uses a single full-height page whenever the contents fit', () => {
    expect(drawerPages(713, 900, [120, 410])).toEqual([{ top: 0, height: 713 }]);
  });

  it('starts a new page at an activity row and keeps the full last row', () => {
    expect(drawerPages(890, 500, [20, 240, 445, 650])).toEqual([
      { top: 0, height: 445 }, { top: 445, height: 445 },
    ]);
  });

  it('keeps every line of an unusually long transcript reachable', () => {
    expect(drawerPages(1080, 400, [])).toEqual([
      { top: 0, height: 400 }, { top: 372, height: 400 }, { top: 744, height: 336 },
    ]);
  });

  it('uses the scrollable surface only for Chats and its conversation detail', () => {
    for (const board of ['Chats', 'ChatDetail'] as const) {
      expect(render(board)).toContain('class="main-panel is-chat"');
    }
    for (const board of ['Main', 'Agents', 'History', 'Settings'] as const) {
      expect(render(board)).toContain('class="main-panel"');
    }
  });
});

describe('the navigation style', () => {
  it('keeps the same menu, grip and section controls above an open section', () => {
    const menu = render('StripHome', { stripMenu: true });
    const drawer = render('Main');
    for (const html of [menu, drawer]) {
      expect(html.match(/<header class="strip"/g)).toHaveLength(1);
      expect(html).toContain('class="window-grip" data-tauri-drag-region');
      expect(html).not.toContain('window-title');
      expect(text(html)).not.toContain('Automater Mini');
      for (const { tab, label, icon } of TABS) {
        expect(html).toContain(`id="tab-${tab}"`);
        expect(html).toContain(icon);
        expect(html).toContain(`<span class="nav-label">${label}</span>`);
      }
    }
    expect(menu).not.toContain('class="drawer"');
    expect(drawer).toContain('class="drawer"');
  });

  it('honors the icons preference in both sizes with accessible section names', () => {
    for (const board of ['StripHome', 'Main'] as const) {
      const state = BOARDS[board].state;
      const html = render(board, { stripMenu: true, state: { ...state, settings: { ...state.settings, navigationStyle: 'icons' } } });
      expect(html).not.toContain('class="nav-label"');
      for (const { tab, label } of TABS) {
        expect(html).toContain(`aria-label="${label}" data-action="tab" data-tab="${tab}"`);
      }
    }
  });
});

describe('the bar', () => {
  it('leaves a native drag surface next to the live words and dictation controls', () => {
    // Default V18 Telescoping Pill layout keeps permanent color-matched ringless hero A
    const html = render('BarPress');
    expect(html).toContain('class="v13-brand is-hero-a is-rose"');
    expect(html).toContain('class="v13-center is-dictate" data-tauri-drag-region');
    expect(html).toContain('aria-label="Stop dictation"');
    expect(html).not.toMatch(/<button[^>]+data-tauri-drag-region/);
    expect(text(html)).not.toContain('Last takes');
    expect(html).not.toContain('class="countdown"');
    expect(html).not.toContain('class="status');

    // Legacy Hybrid layout still preserves drag surface + Stop/Cancel controls
    const hybridHtml = render('BarPress', {
      state: { ...BOARDS.BarPress.state, settings: { ...BOARDS.BarPress.state.settings, barLayout: 'hybrid' } },
    });
    expect(hybridHtml).toContain('class="hd-brand is-dictate"');
    expect(hybridHtml).toContain('class="hd-center is-dictate" data-tauri-drag-region');
    expect(hybridHtml).toContain('class="hd-act-btn is-stop"');
    expect(hybridHtml).toContain('data-action="dictation-cancel"');
  });

  it('keeps the latest words visible whatever tab the window was left on', () => {
    const html = render('BarPress', { tab: 'settings' });
    expect(html).toContain('<span class="live-tentative">the default</span>');
    expect(text(html)).not.toContain('Windows pill');
  });

  it('shows Voice Done confirmation with word count, Copy pill, and 2px azure drain rail', () => {
    const html = render('BarDone');
    expect(text(html)).not.toContain(BOARDS.BarDone.history[1].text);
    expect(html).toContain('Pasted 13 words');
    expect(html).toContain(`data-action="copy-last-take" data-take="${BOARDS.BarDone.state.lastResult!.id}"`);
    expect(html).not.toContain('class="takes-head"');
    expect(html).toContain('class="hd-drain-rail"');
  });

  it('drains the ring from where the host clock is, with the whole seconds left inside', () => {
    expect(countdownRing(null)).toBe('');
    const ring = countdownRing({ leftMs: 1_200, totalMs: 5_000 });
    expect(ring).toContain('<span class="countdown-digit">2</span>');
    expect(ring).toContain('animation-duration:5000ms;animation-delay:-3800ms');
    expect(ring).toContain('stroke-dashoffset:38.20');
    expect(ring).toContain('aria-hidden="true"');
  });

  it('drops the drain rail once stopped and fades the whole bar out', () => {
    const bar = BOARDS.BarDone.state.bar!;
    const stopped = render('BarDone', { state: { ...BOARDS.BarDone.state, bar: { ...bar, countdown: null } } });
    expect(stopped).not.toContain('class="hd-drain-rail"');
    expect(text(stopped)).toContain('Copy');
    const fading = render('BarDone', { state: { ...BOARDS.BarDone.state, bar: { ...bar, countdown: null, fading: true } } });
    expect(fading.startsWith('<div class="mini is-bar is-fading">')).toBe(true);
  });

  it('says why a failed take or a refused press stopped, on the strip', () => {
    const state = { ...BOARDS.BarDone.state, phase: 'error' as const, lastResult: null, errorMessage: 'mic_unavailable' };
    const shown = text(render('BarDone', { state }));
    expect(shown).toContain('No microphone found.');
    expect(shown).not.toContain('Pasted');
  });

  it('shows the drawer below the menu once the host opens a section', () => {
    const html = render('BarDone', { state: { ...BOARDS.BarDone.state, bar: null } });
    expect(html).toContain('<div id="mini-drawer" class="drawer">');
    expect(text(html)).toContain('words dictated');
  });
});

describe('safety and formats', () => {
  it('escapes markup in a take', () => {
    const hostile = { ...BOARDS.Main.history[0], text: '<img src=x onerror=alert(1)>' };
    const html = render('Main', { history: [hostile] });
    // The head's own mark is the only image; the take's tag must stay text.
    expect(html).not.toContain('<img src=x');
    expect(html.match(/<img/g)).toHaveLength(1);
    expect(html).toContain('&lt;img src=x onerror=alert(1)&gt;');
    expect(escapeHtml(`"a" & 'b'`)).toBe('&quot;a&quot; &amp; &#39;b&#39;');
  });

  it('prints the FirstRun progress as 312 MB of 716 MB', () => {
    const { models } = BOARDS.FirstRun.state;
    expect(bytesProgress(models.doneBytes, models.totalBytes)).toBe('312 MB of 716 MB');
  });

  it('formats elapsed time, relative time and the models folder', () => {
    expect(formatElapsed(4_000)).toBe('0:04');
    expect(formatElapsed(83_500)).toBe('1:23');
    expect(relativeTime(new Date(FIXTURE_NOW - 30_000).toISOString(), FIXTURE_NOW)).toBe('Just now');
    expect(relativeTime(new Date(FIXTURE_NOW - 125 * 60_000).toISOString(), FIXTURE_NOW)).toBe('2 hr ago');
    expect(shortPath('C:\\Users\\you\\AppData\\Local\\Automater\\voice-models')).toBe('Automater/voice-models');
    expect(shortPath('/var/data/Automater/voice-models/')).toBe('Automater/voice-models');
  });
});

describe('build flavour and failures', () => {
  it('names the community build and keeps the Automater mark out of it', () => {
    const community = { ...BOARDS.Main.state, official: false };
    const html = render('Main', { state: community });
    expect(html).toContain('aria-label="Mini (community build) v0.1.0"');
    expect(text(html)).not.toContain('Automater Mini');
    expect(html).toContain('<div class="logo" aria-hidden="true" data-tauri-drag-region></div>');
    expect(html).not.toContain('automater-mark');
    expect(render('Main')).toContain('<img class="logo-mark" src="/automater-mark.png"');
  });

  it('shows a failed command as one line above the status box, in plain words', () => {
    const html = render('Agents', { failure: errorSentence('not_implemented') });
    const failure = html.indexOf('class="status failure"');
    expect(failure).toBeGreaterThan(-1);
    expect(failure).toBeLessThan(html.lastIndexOf('class="status quick-footer"'));
    expect(text(html)).toContain('Not available in this build yet.');
    expect(text(html)).not.toContain('not_implemented');
  });

  it('hides the endpoint row while nothing listens', () => {
    const quiet = { ...BOARDS.Agents.state, talkBack: { ...BOARDS.Agents.state.talkBack, endpoint: { listening: false, address: null } } };
    expect(text(render('Agents', { state: quiet }))).not.toContain('Listening on');
  });

  it('records a hotkey in Settings', () => {
    const shown = text(render('SettingsV1', { capturingHotkey: true }));
    expect(shown).toContain('Press the key combination');
    expect(shown).toContain('Cancel');
  });
});

describe('error copy', () => {
  it('turns every host code into its sentence and anything else into one fallback', () => {
    const copy: Record<string, string> = {
      not_implemented: 'Not available in this build yet.',
      models_missing: 'The speech models are not downloaded yet.',
      engine_missing: 'The speech engine is missing from this build.',
      engine_failed: 'The speech engine stopped. Try again.',
      mic_unavailable: 'No microphone found.',
      mic_denied: 'Mini cannot use the microphone. Check your system privacy settings.',
      owner_foreign: 'Another app is handling dictation.',
      invalid_hotkey: 'That key combination cannot be used.',
      invalid_models_dir: 'That folder cannot be used.',
      settings_not_saved: 'Your settings could not be saved.',
      seat_unavailable: 'Dictation could not start. Try again.',
      take_failed: 'Dictation could not start. Try again.',
      invalid_mic_device_id: 'That microphone cannot be used.',
      settings_unavailable: 'Your settings could not be saved.',
      hotkey_unavailable: 'That hotkey is already used by another app.',
      download_failed: 'The download stopped. Check your connection and try again.',
      download_busy: 'Another Automater app is downloading this model.',
      talkback_port_unavailable: 'Mini could not open its local speech port.',
      voice_missing: 'The voice is not downloaded yet.',
      invalid_voice: 'That voice cannot be used.',
      hooks_not_installed: "Mini could not change that project's settings.",
      answers_port_unavailable: 'Mini could not open its local port for answers. Restart Mini to try again.',
      codex_hooks_not_changed: "That worked for Claude Code, but Mini could not change Codex's hook file.",
    };
    for (const [code, sentence] of Object.entries(copy)) expect(errorSentence(code)).toBe(sentence);
    expect(errorSentence('folder_not_chosen')).toBe('');
    expect(errorSentence('settings_not_saved: Permission denied (os error 13)')).toBe('Your settings could not be saved.');
    for (const unknown of ['', 'no_host', 'download', 'toString', 'Document is not focused.']) {
      expect(errorSentence(unknown)).toBe('Something went wrong.');
    }
  });

  it('shows a hotkey or download refusal as its sentence, never the code', () => {
    const html = render('Settings', { failure: errorSentence('hotkey_unavailable') });
    expect(text(html)).toContain('That hotkey is already used by another app.');
    expect(text(html)).not.toContain('hotkey_unavailable');
    const busy = text(render('FirstRun', { failure: errorSentence('download_busy') }));
    expect(busy).toContain('Another Automater app is downloading this model.');
    expect(text(render('FirstRun', { failure: errorSentence('download_failed') }))).toContain(
      'The download stopped. Check your connection and try again.',
    );
  });

  it('shows a failed take in plain words on the Voice card', () => {
    const failed = { ...BOARDS.Main.state, phase: 'error' as const, errorMessage: 'engine_failed' };
    const shown = text(render('Main', { state: failed }));
    expect(shown).toContain('Error');
    expect(shown).toContain('The speech engine stopped. Try again.');
    expect(shown).not.toContain('engine_failed');
  });

  it('says what to allow on a Mac within the one line that fits', () => {
    const sentence = errorSentence('wingsuit_needs_accessibility');
    expect(sentence.slice(0, 46)).toBe('Allow Mini in Privacy & Security > Accessibili');
    expect(sentence).toContain('System Settings');
  });

  it('says what to do about the app you picked within the one line that fits', () => {
    expect(errorSentence('wingsuit_app_out_of_reach').slice(0, 46)).toContain('Bring the app you picked to the front');
    expect(errorSentence('wingsuit_app_target_unavailable').slice(0, 46)).toContain('That app is closed or hidden. Open it');
    expect(errorSentence('wingsuit_mini_in_the_way').slice(0, 46)).toBe('Mini is in the way. Move it, then try again.');
  });

  it('says why it did not look at the screen within the one line that fits', () => {
    expect(errorSentence('wingsuit_picture_held').slice(0, 46)).toContain('Mini cannot tell if a password shows');
  });

  it('calls a stopped order stopped', () => {
    expect(errorSentence('wingsuit_stopped')).toBe('Stopped.');
  });

  it('names low memory instead of blaming the engine', () => {
    const sentence = 'Your computer is low on memory, so Mini could not load its speech model. Close some apps and try again.';
    expect(errorSentence('memory_low')).toBe(sentence);
    const failed = { ...BOARDS.Main.state, phase: 'error' as const, errorMessage: 'memory_low' };
    const shown = text(render('Main', { state: failed }));
    expect(shown).toContain(sentence);
    expect(shown).not.toContain('memory_low');
    expect(shown).not.toContain('The speech engine stopped.');
  });
});

describe('live take', () => {
  it('draws the not-yet-final tail grey after the final words', () => {
    const html = render('VoiceListening');
    expect(html).toContain('open the settings file and change the default <span class="live-tentative">model to</span>');
    const { state } = BOARDS.VoiceListening;
    expect(liveWords({ ...state, liveText: '', liveTentative: 'hello' })).toBe('<span class="live-tentative">hello</span>');
    expect(liveWords({ ...state, liveText: 'hello', liveTentative: '' })).toBe('hello');
    expect(liveWords({ ...state, liveText: 'a <b>', liveTentative: '<i>' })).toBe('a &lt;b&gt; <span class="live-tentative">&lt;i&gt;</span>');
  });

  it('says on the listening card at once when the final pass cannot load', () => {
    const low = { ...BOARDS.VoiceListening.state, errorMessage: 'memory_low' };
    const shown = text(render('VoiceListening', { state: low }));
    expect(shown).toContain('Your computer is low on memory, so Mini could not load its speech model. Close some apps and try again.');
    expect(shown).toContain('Listening');
    expect(shown).not.toContain('memory_low');
    expect(text(render('VoiceListening'))).not.toContain('low on memory');
  });

  it('says on the result card why it holds the live words', () => {
    const line = 'Mini saved the live words because the final pass failed.';
    const { state } = BOARDS.VoiceResult;
    const kept = { ...state, errorMessage: 'memory_low', lastResult: { ...state.lastResult!, inserted: false, kept: true } };
    const shown = text(render('VoiceResult', { state: kept }));
    expect(shown).toContain(line);
    expect(shown).toContain(state.lastResult!.text);
    expect(shown).not.toContain('Pasted where your cursor was.');
    expect(text(render('VoiceResult'))).not.toContain('Mini saved the live words');
  });

  it('says Stop pastes only when the take will paste', () => {
    const pastes = 'Stop pastes the take where your cursor is. Cancel throws it away.';
    const stays = 'Stop keeps the take here for you to copy. Cancel throws it away.';
    const hotkey = text(render('VoiceListening'));
    expect(hotkey).toContain(pastes);
    expect(hotkey).not.toContain(stays);
    // A mic button take, or any take on macOS and Linux.
    const here = text(render('VoiceListening', { state: { ...BOARDS.VoiceListening.state, willPaste: false } }));
    expect(here).toContain(stays);
    expect(here).not.toContain(pastes);
  });

  it('disables Stop and Cancel while the take is transcribing', () => {
    const listening = render('VoiceListening');
    expect(listening).toContain('data-action="dictation-stop">Stop</button>');
    expect(listening).toContain('data-action="dictation-cancel">Cancel</button>');
    const transcribing = render('VoiceListening', { state: { ...BOARDS.VoiceListening.state, phase: 'transcribing' } });
    expect(text(transcribing)).toContain('Transcribing');
    expect(transcribing).toContain('data-action="dictation-stop" disabled>Stop</button>');
    expect(transcribing).toContain('data-action="dictation-cancel" disabled>Cancel</button>');
  });

  it('starts a take from the mic on the idle and result cards', () => {
    expect(render('Main')).toContain('aria-label="Start dictation" data-action="dictation-start"');
    expect(render('VoiceResult')).toContain('data-action="dictation-start"');
    expect(render('VoiceListening')).not.toContain('data-action="dictation-start"');
  });
});

describe('first run downloads', () => {
  const { models } = BOARDS.FirstRun.state;
  const board = (files: typeof models.files, paused = false) => {
    const state = { ...BOARDS.FirstRun.state, models: { ...models, files, paused } };
    return render('FirstRun', { state });
  };
  const parakeet = (state: (typeof models.files)[number]['state']) => [{ ...models.files[0], state }, ...models.files.slice(1)];

  it('offers Pause while a model downloads', () => {
    const html = render('FirstRun');
    expect(text(html)).toContain('Downloading');
    expect(html).toContain('data-action="models-pause"');
    expect(html).not.toContain('data-action="models-start"');
  });

  it('offers Resume once paused, with the partial kept', () => {
    const html = board(parakeet('paused'), true);
    const shown = text(html);
    expect(shown).toContain('Paused');
    expect(shown).toContain('Resume');
    expect(shown).toContain('266 of 670 MB');
    expect(html).toContain('data-action="models-start"');
    expect(html).not.toContain('data-action="models-pause"');
  });

  it('offers Download before the first start and after a failed file', () => {
    const missing = models.files.map((file) => ({ ...file, state: 'missing' as const, doneBytes: 0 }));
    for (const html of [board(missing), board(parakeet('error'))]) {
      const shown = text(html);
      expect(shown).toContain('Download');
      expect(shown).not.toContain('Downloading');
      expect(shown).not.toContain('Paused');
      expect(html).toContain('data-action="models-start"');
    }
    expect(text(board(parakeet('error')))).toContain('266 of 670 MB');
  });
});

describe('agents tab', () => {
  const agents = BOARDS.Agents.state;
  const withTalkBack = (talkBack: Partial<typeof agents.talkBack>) =>
    render('Agents', { state: { ...agents, talkBack: { ...agents.talkBack, ...talkBack } } });
  const normalHint = 'Your agent says a short line when a turn finishes, reads its notifications, and tells you when a subagent is done.';

  it('shows talk back off with the switch off and nothing listening', () => {
    const html = render('Agents', { state: BOARDS.Main.state, tab: 'agents' });
    expect(html).toContain('role="switch" class="switch" aria-checked="false" aria-label="Agents talk back"');
    expect(text(html)).toContain(normalHint);
    expect(text(html)).not.toContain('Listening on');
    expect(html).toContain('data-action="talkback-test">Test speak</button>');
  });

  it('shows talk back on and listening on the loopback address', () => {
    const html = render('Agents');
    expect(html).toContain('aria-checked="true" aria-label="Agents talk back"');
    expect(text(html)).toContain('Listening on 127.0.0.1:45733 This computer only');
    expect(html).toContain('data-action="talkback-test">Test speak</button>');
  });

  it('says how much of the voice has arrived and holds Test speak while it downloads', () => {
    const html = withTalkBack({ voiceModel: { state: 'downloading', totalBytes: KOKORO_BYTES, doneBytes: 120_400_000 } });
    expect(text(html)).toContain('Getting the voice: 120 MB of 350 MB.');
    expect(text(html)).not.toContain(normalHint);
    expect(html).toContain('data-action="talkback-test" disabled>Test speak</button>');
    // Paused (talk back went off) or failed: the usual line, and Test speak answers why.
    for (const state of ['paused', 'error', 'missing'] as const) {
      const quiet = withTalkBack({ voiceModel: { state, totalBytes: KOKORO_BYTES, doneBytes: 10_000_000 } });
      expect(text(quiet)).toContain(normalHint);
      expect(quiet).toContain('data-action="talkback-test">Test speak</button>');
    }
  });

  it('lists a project with all three hooks and one with fewer, each with Remove', () => {
    const html = withTalkBack({
      projects: [
        { path: 'D:\\code\\shop-frontend', name: 'shop-frontend', hooksInstalled: 3, answersOn: false },
        { path: '/work/api', name: 'api', hooksInstalled: 1, answersOn: false },
        { path: '/work/web', name: 'web', hooksInstalled: 2, answersOn: false },
      ],
    });
    const shown = text(html);
    expect(shown).toContain('shop-frontend 3 hooks added');
    expect(shown).toContain('api 1 hook added');
    expect(shown).toContain('web 2 hooks added');
    expect(html).toContain('data-action="hooks-remove" data-path="/work/api"');
    expect(html.match(/data-action="hooks-remove"/g)).toHaveLength(3);
    expect(html).toContain('data-action="hooks-add"');
  });

  it('says open chats need a restart, under the projects, only once one is listed', () => {
    const line = 'Chats that are already open pick this up after you restart them.';
    const shown = text(render('Agents'));
    expect(shown).toContain(line);
    expect(shown.indexOf('3 hooks added')).toBeLessThan(shown.indexOf(line));
    expect(shown.indexOf(line)).toBeLessThan(shown.indexOf('Add a project folder'));
    const none = { ...BOARDS.Agents.state, talkBack: { ...BOARDS.Agents.state.talkBack, projects: [] } };
    expect(text(render('Agents', { state: none }))).not.toContain(line);
  });

  it('escapes a project name and path', () => {
    const html = withTalkBack({ projects: [{ path: '/x/"><b>', name: '<b>bold</b>', hooksInstalled: 3, answersOn: false }] });
    expect(html).not.toContain('<b>');
    expect(html).toContain('data-path="/x/&quot;&gt;&lt;b&gt;"');
  });
});

describe('hotkey line', () => {
  const voiceRefused = 'That hotkey is already used by another app. Pick another one in Settings.';
  const settingsRefused = 'That hotkey is already used by another app.';
  const shared = 'Another app uses this hotkey too, so both react when you press it.';
  const on = (board: 'Main' | 'SettingsV1', hotkeyState: HotkeyState) =>
    render(board, { state: { ...BOARDS[board].state, hotkeyState } });

  it('says nothing while the hotkey is armed or standing by', () => {
    for (const hotkeyState of ['armed', 'standby'] as const) {
      for (const board of ['Main', 'SettingsV1'] as const) {
        const html = on(board, hotkeyState);
        expect(text(html)).not.toContain(settingsRefused);
        expect(text(html)).not.toContain(shared);
        expect(html).not.toContain('has-note');
      }
    }
  });

  it('says a refused hotkey is taken, under the voice bar and under the Hotkey row', () => {
    const voice = on('Main', 'refused');
    expect(text(voice)).toContain(voiceRefused);
    const line = voice.indexOf(voiceRefused);
    expect(line).toBeGreaterThan(voice.indexOf('class="voice-bar"'));
    expect(line).toBeLessThan(voice.indexOf('class="mode-row"'));
    const settings = on('SettingsV1', 'refused');
    expect(text(settings)).toContain(settingsRefused);
    expect(text(settings)).not.toContain('Pick another one in Settings.');
    expect(settings).toContain('<div class="setting-row has-note">');
    expect(settings.indexOf(settingsRefused)).toBeGreaterThan(settings.indexOf('Change hotkey'));
    expect(settings.indexOf(settingsRefused)).toBeLessThan(settings.indexOf('Microphone'));
  });

  it('says a shared hotkey makes both apps react, on both tabs', () => {
    for (const board of ['Main', 'SettingsV1'] as const) {
      const shown = text(on(board, 'shared'));
      expect(shown).toContain(shared);
      expect(shown).not.toContain(settingsRefused);
    }
  });
});

describe('platform rows', () => {
  const settingsOn = (platform: 'windows' | 'macos' | 'linux') =>
    text(render('SettingsV1', { state: { ...BOARDS.SettingsV1.state, platform } }));

  it('shows the Windows pill and Start with Windows on Windows only', () => {
    const windows = settingsOn('windows');
    expect(windows).toContain('Windows pill');
    expect(windows).toContain('Start with Windows');
    expect(windows).not.toContain('Start at login');
    for (const platform of ['macos', 'linux'] as const) {
      const shown = settingsOn(platform);
      expect(shown).not.toContain('Windows pill');
      expect(shown).not.toContain('Start with Windows');
      expect(shown).toContain('Start at login');
    }
    expect(render('SettingsV1', { state: { ...BOARDS.SettingsV1.state, platform: 'linux' } })).toContain('aria-label="Start at login"');
  });
});

describe('voice activity', () => {
  it('keeps empty Activity short and shows Clear once there is something to clear', () => {
    const html = render('History', { history: [], agents: [] });
    expect(text(html)).toContain('No voice activity yet.');
    expect(html).not.toContain('data-action="activity-clear"');
  });

  it('merges newest first and escapes text and replay ids', () => {
    const agent = { ...BOARDS.History.agents[0], text: '<img onerror=x>', id: '" onclick="x' };
    const html = render('History', { agents: [agent] });
    expect(html.indexOf('aria-label="Play agent line"')).toBeLessThan(html.indexOf('aria-label="Copy dictation"'));
    expect(html).toContain('&lt;img onerror=x&gt;');
    expect(html).toContain('data-line="&quot; onclick=&quot;x"');
    expect(html.match(/4\.8 s/g)).toHaveLength(1);
    expect(html).toContain('Clear activity');
  });

  it('renders the agent bar as one escaped line with speaker icon and dismiss button', () => {
    const state = { ...BOARDS.History.state, bar: {
      content: 'agent' as const, stage: 'done' as const, countdown: null, fading: false,
      agent: { text: '<script>agent</script>', durationMs: 2100 },
    } };
    // Default Option A v13 renders clickable amber speaker left morph (v13-talkback-stop)
    const html = render('History', { state });
    expect(html).toContain('class="v13-brand is-amber is-speaker"');
    expect(html).toContain('data-action="v13-talkback-stop"');
    expect(html).toContain('&lt;script&gt;agent&lt;/script&gt;');
    expect(html).not.toContain('<script>agent</script>');
    expect(html).not.toContain('role="tab"');
    expect(html).not.toContain('Clear activity');

    // Legacy Hybrid layout preserves inline speaker icon and bar-agent-dismiss
    const hybridHtml = render('History', {
      state: { ...state, settings: { ...state.settings, barLayout: 'hybrid' } },
    });
    expect(hybridHtml).toContain('class="hd-speaker-icon"');
    expect(hybridHtml).toContain('data-action="bar-agent-dismiss"');
  });
});

describe('Next Mini boards', () => {
  it('counts retained dictation words and exposes the quick actions disclosure', () => {
    const [take] = BOARDS.Main.history;
    const html = render('Main', {
      history: [{ ...take, text: '  two\nwords  ', kept: true, inserted: false }],
      quickOpen: true,
    });
    expect(text(html)).toContain('2 words dictated in retained dictation activity');
    expect(html).toContain('aria-expanded="true" aria-controls="quick-actions"');
    expect(html).toContain('data-action="destination" data-value="website"');
    expect(html).toContain('data-action="destination" data-value="account"');
    expect(text(render('Main', { history: [] }))).toContain('0 words dictated');
  });

  it('escapes the local note and dictionary values', () => {
    const note = render('Main', { page: 'note', noteDraft: '<em>Remember</em>' });
    expect(note).toContain('&lt;em&gt;Remember&lt;/em&gt;');
    expect(note).toContain('data-action="note-copy"');
    expect(note).toContain('data-action="note-clear"');

    const state = { ...BOARDS.Settings.state, dictionary: [
      { id: 'n1', preferred: 'Automater', spoken: 'automator', learned: true },
      { id: 'n2', preferred: '<tag>', spoken: '', learned: false },
    ] };
    const dictionary = render('Settings', { page: 'dictionary', state });
    expect(text(dictionary)).toContain('Learned');
    expect(text(dictionary)).toContain('Manual');
    expect(dictionary).toContain('&lt;tag&gt;');
    expect(dictionary).toContain('Spoken variant (optional)');
  });

  it('shows updates only when the tray action is available', () => {
    const state = { ...BOARDS.SettingsV1.state, updatesAvailable: true };
    expect(text(render('SettingsV1'))).not.toContain('Updates');
    expect(text(render('SettingsV1', { state }))).toContain('Updates Check from the tray');
  });

  it('describes support when correction learning is unavailable', () => {
    const state = { ...BOARDS.SettingsV1.state, correctionLearningSupported: false };
    const html = render('SettingsV1', { state });
    expect(text(html)).toContain('Available in supported Windows apps.');
    expect(html).toContain('aria-describedby="correction-learning-note" disabled');
  });
});
