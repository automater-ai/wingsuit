// SPDX-License-Identifier: MPL-2.0
// One state per approved comp board, for the dev preview (`?board=Main`) and
// the tests. Values are the comp's; sizes are the model catalog's.

import type { AgentLine, MiniState, ModelFileState, Settings, Take } from './contracts/ipc';
import type { Tab } from './ui/app';

export interface Board {
  state: MiniState;
  history: Take[];
  agents?: AgentLine[];
  tab: Tab;
}

/** The boards' clock: relative times are measured from here. */
export const FIXTURE_NOW = Date.parse('2026-11-11T15:00:00Z');

const ago = (minutes: number) => new Date(FIXTURE_NOW - minutes * 60_000).toISOString();

function take(id: string, text: string, minutesAgo: number): Take {
  return { id, text, at: ago(minutesAgo), engine: 'local', model: 'parakeet-tdt-0.6b-v3', inserted: true };
}

const AGENT: AgentLine = {
  id: 'agent-1', text: 'The payment tests passed.', at: ago(11),
  voice: 'af_heart', durationMs: 2100, volume: 1,
};

const TEXTS = [
  'explain why the payments test is flaky',
  'open a pull request for the cart fix and ask for review',
  'rename the helper and run the tests again',
  'summarize what changed in the last three commits',
  'draft a reply saying the build is green',
];
const MINUTES = [12, 34, 60, 120, 180];
const TAKES = TEXTS.map((text, index) => take(`take-${index + 1}`, text, MINUTES[index]));

const SETTINGS: Settings = {
  settingsVersion: 'v2',
  navigationStyle: 'labels',
  hotkey: 'Ctrl+Alt+Shift+Space',
  hotkeyMode: 'toggle',
  micDeviceId: null,
  modelsDir: null,
  engineProvider: 'auto',
  hudEnabled: true,
  autostart: false,
  updateChannel: 'stable',
  note: '',
  correctionLearning: true,
  followCoreLook: false,
  talkBackEnabled: false,
  talkBackVoice: 'af_heart',
  talkBackProjects: [],
};

/** The Kokoro archive, as the catalog sizes it. */
export const KOKORO_BYTES = 349_886_476;

function model(id: string, name: string, purpose: string, totalBytes: number, doneBytes = totalBytes): ModelFileState {
  return { id, name, purpose, totalBytes, doneBytes, state: doneBytes === totalBytes ? 'ready' : 'downloading' };
}

function models(parakeetDoneBytes = 670_478_772): MiniState['models'] {
  const files = [
    model('parakeet-tdt-0.6b-v3', 'Parakeet TDT 0.6b v3', 'Turns your speech into text', 670_478_772, parakeetDoneBytes),
    model('streaming-zipformer-en-20m', 'Streaming Zipformer', 'Shows live words while you speak', 43_649_301),
    model('silero-vad-v5', 'Silero VAD', 'Hears where speech starts and stops', 2_327_524),
  ];
  return {
    ready: files.every((file) => file.state === 'ready'),
    modelsDir: 'C:\\Users\\you\\AppData\\Local\\Automater\\voice-models',
    totalBytes: files.reduce((sum, file) => sum + file.totalBytes, 0),
    doneBytes: files.reduce((sum, file) => sum + file.doneBytes, 0),
    paused: false,
    files,
  };
}

function state(overrides: Partial<MiniState> = {}): MiniState {
  return {
    version: '0.1.0',
    official: true,
    phase: 'idle',
    liveText: '',
    liveTentative: '',
    willPaste: false,
    elapsedMs: 0,
    lastResult: null,
    errorMessage: null,
    owner: { owner: 'none', ownerLabel: null, canTakeOver: false },
    models: models(),
    settings: SETTINGS,
    talkBack: {
      enabled: false,
      voice: 'af_heart',
      voices: ['af_heart', 'af_bella', 'am_michael'],
      endpoint: { listening: false, address: null },
      projects: [],
      voiceModel: { state: 'missing', totalBytes: KOKORO_BYTES, doneBytes: 0 },
    },
    mics: [],
    platform: 'windows',
    hotkeyState: 'armed',
    bar: null,
    activityRevision: 0,
    dictionary: [],
    correctionLearningSupported: true,
    ...overrides,
  };
}

const RESULT = take('take-new', 'open the settings file and change the default model to the small one', 0);

/** A fresh settings file: Hold, the pill off (so the bar shows hotkey takes). */
const FRESH: Settings = { ...SETTINGS, hotkeyMode: 'hold', hudEnabled: false };

export const BOARDS = {
  Main: { state: state(), history: TAKES.slice(0, 3), tab: 'voice' },
  VoiceListening: {
    state: state({
      phase: 'listening',
      elapsedMs: 4_000,
      liveText: 'open the settings file and change the default',
      liveTentative: 'model to',
      willPaste: true,
    }),
    history: TAKES.slice(0, 2),
    tab: 'voice',
  },
  VoiceResult: {
    state: state({ phase: 'result', lastResult: RESULT }),
    history: [RESULT, TAKES[0]],
    tab: 'voice',
  },
  BarPress: {
    state: state({
      phase: 'listening',
      elapsedMs: 3_000,
      liveText: 'open the settings file and change',
      liveTentative: 'the default',
      willPaste: true,
      settings: FRESH,
      bar: { content: 'take', stage: 'press', countdown: null, fading: false },
    }),
    history: TAKES.slice(0, 2),
    tab: 'voice',
  },
  BarDone: {
    state: state({
      phase: 'result',
      lastResult: RESULT,
      settings: FRESH,
      bar: { content: 'take', stage: 'done', countdown: { leftMs: 5_000, totalMs: 5_000 }, fading: false },
    }),
    history: [RESULT, TAKES[0]],
    tab: 'voice',
  },
  FirstRun: { state: state({ models: models(266_000_000) }), history: [], tab: 'voice' },
  HandledByLite: {
    state: state({ owner: { owner: 'foreign', ownerLabel: 'Automater Lite', canTakeOver: true } }),
    history: [take('take-y1', TEXTS[0], 1_450), take('take-y2', TEXTS[1], 1_460)],
    tab: 'voice',
  },
  History: {
    state: state(),
    agents: [AGENT],
    history: Array.from({ length: 14 }, (_, index) => ({
      ...take(`take-${index + 1}`, TEXTS[index % TEXTS.length], index < 5 ? MINUTES[index] : 60 * (index - 1)),
      ...(index === 0 ? { durationMs: 4800 } : {}),
    })),
    tab: 'history',
  },
  Agents: {
    state: state({
      talkBack: {
        enabled: true,
        voice: 'af_heart',
        voices: ['af_heart', 'af_bella', 'am_michael'],
        endpoint: { listening: true, address: '127.0.0.1:45733' },
        projects: [{ path: 'D:\\code\\shop-frontend', name: 'shop-frontend', hooksInstalled: 3 }],
        voiceModel: { state: 'ready', totalBytes: KOKORO_BYTES, doneBytes: KOKORO_BYTES },
      },
    }),
    history: [],
    tab: 'agents',
  },
  Settings: {
    state: state({ mics: [{ id: 'headset', label: 'Headset microphone' }] }),
    history: [],
    tab: 'settings',
  },
  SettingsV1: {
    state: state({
      mics: [{ id: 'headset', label: 'Headset microphone' }],
      settings: { ...SETTINGS, settingsVersion: 'v1' },
    }),
    history: [],
    tab: 'settings',
  },
} satisfies Record<string, Board>;

export type BoardName = keyof typeof BOARDS;

export function isBoardName(name: string | null): name is BoardName {
  return name !== null && Object.hasOwn(BOARDS, name);
}
