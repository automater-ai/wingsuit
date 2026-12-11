// SPDX-License-Identifier: MPL-2.0
// One state per approved comp board, for the dev preview (`?board=Main`) and
// the tests. Values are the comp's; sizes are the model catalog's.

import { DEFAULT_SETTINGS_VERSION, isSettingsVersion, type SettingsVersion } from './contracts/ipc';
import type { AgentLine, ChatSearchHit, ChatSessionDetail, ChatsSummary, MiniState, MiniUsage, ModelFileState, Settings, Take, UsageProviderId, UsageReading } from './contracts/ipc';
import type { Tab } from './ui/app';
import type { ChatsViewState } from './ui/chats';
import { DEFAULT_PALETTE_ACTIONS, type PaletteState } from './ui/palette';
import type { SettingsSection } from './ui/settings';

export interface Board {
  state: MiniState;
  history: Take[];
  agents?: AgentLine[];
  tab: Tab;
  settingsSection?: SettingsSection;
  usagePopover?: UsageProviderId;
  chats?: ChatsViewState;
  palette?: PaletteState;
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
  settingsVersion: DEFAULT_SETTINGS_VERSION,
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
  accent: 'mint',
  talkBackEnabled: false,
  talkBackVoice: 'af_heart',
  talkBackProjects: [],
  usageProviders: [],
};

const EMPTY_USAGE: MiniUsage = { available: [], readings: [], liteRunning: false };

const SAMPLE_CHAT_HITS: ChatSearchHit[] = [
  {
    sessionId: 'claude-code:demo-payments',
    provider: 'claude-code',
    providerLabel: 'Claude Code',
    project: 'payments-api',
    projectRaw: 'D:\\code\\payments-api',
    title: 'Fix webhook retry backoff in payments-api',
    lastAt: ago(18),
    turns: 14,
    isSubagent: false,
    ask: 'Why did the Stripe webhook retry loop time out in CI?',
    evidence: {
      ordinal: 4,
      matchText: 'Raised the webhook timeout to 15 seconds and switched to exponential backoff.',
      reply: null,
    },
  },
  {
    sessionId: 'gemini:shader-perf',
    provider: 'gemini',
    providerLabel: 'Gemini CLI',
    project: 'render-kit',
    projectRaw: 'D:\\code\\render-kit',
    title: 'Async shader compilation stall',
    lastAt: ago(95),
    turns: 6,
    isSubagent: false,
    ask: 'Why did pipeline compilation block the UI thread?',
    evidence: null,
  },
  {
    sessionId: 'grok-bot:nightly-ops',
    provider: 'grok-bot',
    providerLabel: 'Grok Bot',
    project: 'Deploy Bot',
    projectRaw: null,
    title: 'Nightly release verification',
    lastAt: ago(220),
    turns: 8,
    isSubagent: false,
    ask: 'Summarize the nightly staging health check.',
    evidence: null,
  },
];

const SAMPLE_CHAT_DETAIL: ChatSessionDetail = {
  sessionId: 'claude-code:demo-payments',
  provider: 'claude-code',
  providerLabel: 'Claude Code',
  project: 'payments-api',
  projectRaw: 'D:\\code\\payments-api',
  title: 'Fix webhook retry backoff in payments-api',
  startedAt: ago(32),
  lastAt: ago(18),
  turns: 2,
  isSubagent: false,
  level: 'full',
  messages: [
    { ordinal: 0, role: 'user', text: 'Why did the Stripe webhook retry loop time out in CI?', at: ago(32) },
    { ordinal: 1, role: 'assistant', text: 'Raised the webhook timeout to 15 seconds and added jittered backoff.', at: ago(18) },
  ],
  firstOrdinal: 0,
  lastOrdinal: 1,
  truncatedBefore: false,
  truncatedAfter: false,
  nextCursor: null,
};

const EMPTY_CHATS_SUMMARY: ChatsSummary = {
  ready: true,
  indexing: false,
  totalSessions: 0,
  byProvider: {},
  lastRefreshedAt: null,
  incompleteCount: 0,
};

const SAMPLE_CHATS_SUMMARY: ChatsSummary = {
  ready: true,
  indexing: false,
  totalSessions: 3,
  byProvider: { 'claude-code': 1, gemini: 1, 'grok-bot': 1 },
  lastRefreshedAt: ago(2),
  incompleteCount: 0,
};

function usageReading(provider: UsageProviderId, label: string, windows: UsageReading['windows'], extra: Partial<UsageReading> = {}): UsageReading {
  return {
    provider, label, source: 'mini', state: 'ok', windows,
    checkedAt: '2026-11-11T14:58:00Z',
    ...extra,
  };
}

const SIGNED_IN = [
  { provider: 'claude' as const, label: 'Claude', signedIn: true, needsLite: false },
  { provider: 'codex' as const, label: 'Codex', signedIn: true, needsLite: false },
  { provider: 'kimi' as const, label: 'Kimi', signedIn: true, needsLite: false },
  { provider: 'zai' as const, label: 'Z.ai', signedIn: true, needsLite: false },
];

const USAGE_TWO: MiniUsage = {
  available: SIGNED_IN,
  readings: [
    usageReading('claude', 'Claude', [
      { id: 'five_hour', label: '5-hour', usedPercent: 42, resetsAt: '2026-11-11T21:10:00Z' },
      { id: 'weekly', label: 'Weekly', usedPercent: 31, resetsAt: null },
    ]),
    usageReading('codex', 'Codex', [
      { id: 'five_hour', label: '5-hour', usedPercent: 22, resetsAt: null },
      { id: 'weekly', label: 'Weekly', usedPercent: 78, resetsAt: '2026-11-16T00:00:00Z' },
    ]),
  ],
  liteRunning: false,
};

const USAGE_NEEDS: MiniUsage = {
  available: [
    { provider: 'claude', label: 'Claude', signedIn: true, needsLite: true },
    { provider: 'codex', label: 'Codex', signedIn: true, needsLite: false },
    { provider: 'kimi', label: 'Kimi', signedIn: true, needsLite: false },
    { provider: 'zai', label: 'Z.ai', signedIn: true, needsLite: false },
  ],
  readings: [
    usageReading('claude', 'Claude', [], { state: 'needs-lite' }),
    usageReading('codex', 'Codex', [
      { id: 'five_hour', label: '5-hour', usedPercent: 22, resetsAt: null },
      { id: 'weekly', label: 'Weekly', usedPercent: 78, resetsAt: '2026-11-16T00:00:00Z' },
    ]),
  ],
  liteRunning: false,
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
    usage: EMPTY_USAGE,
    chats: EMPTY_CHATS_SUMMARY,
    ...overrides,
  };
}

const RESULT = take('take-new', 'open the settings file and change the default model to the small one', 0);

/** A fresh settings file: Hold, the pill off (so the bar shows hotkey takes). */
const FRESH: Settings = { ...SETTINGS, hotkeyMode: 'hold', hudEnabled: false };

function settingsBoard(settingsVersion: SettingsVersion): Board {
  return {
    state: state({
      mics: [{ id: 'headset', label: 'Headset microphone' }],
      settings: { ...SETTINGS, settingsVersion },
    }),
    history: [],
    tab: 'settings',
  };
}

export const BOARDS = {
  StripHome: {
    state: state({ settings: FRESH, bar: { content: 'home', stage: 'press', countdown: null, fading: false } }),
    history: [], tab: 'voice',
  },
  StripUsage: {
    state: state({ settings: { ...FRESH, usageProviders: ['claude', 'codex'] }, usage: USAGE_TWO,
      bar: { content: 'home', stage: 'press', countdown: null, fading: false } }),
    history: [], tab: 'voice',
  },
  StripAgent: {
    state: state({ bar: { content: 'agent', stage: 'press', countdown: null, fading: false,
      agent: { text: 'The payment tests passed.', durationMs: 2100, kind: 'agent' } } }),
    history: [], tab: 'voice',
  },
  StripNeedsYou: {
    state: state({ bar: { content: 'agent', stage: 'press', countdown: null, fading: false,
      agent: { text: 'Allow the requested operation?', durationMs: 2100, kind: 'needs-you' } } }),
    history: [], tab: 'voice',
  },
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
  Settings: settingsBoard(DEFAULT_SETTINGS_VERSION),
  SettingsV1: settingsBoard('v1'),
  SettingsV2: settingsBoard('v2'),
  SettingsV3: settingsBoard('v3'),
  UsageRings: {
    state: state({ settings: { ...SETTINGS, usageProviders: ['claude', 'codex'] }, usage: USAGE_TWO }),
    history: TAKES.slice(0, 3),
    tab: 'voice',
  },
  UsagePopover: {
    state: state({ settings: { ...SETTINGS, usageProviders: ['claude', 'codex'] }, usage: USAGE_TWO }),
    history: TAKES.slice(0, 3),
    tab: 'voice',
    usagePopover: 'codex',
  },
  UsageFirst: {
    state: state(),
    history: TAKES.slice(0, 3),
    tab: 'voice',
  },
  SettingsUsage: {
    state: state({
      settings: { ...SETTINGS, usageProviders: ['claude', 'codex'] },
      usage: USAGE_TWO,
    }),
    history: [],
    tab: 'settings',
    settingsSection: 'usage',
  },
  SettingsUsageNeedsLite: {
    state: state({
      settings: { ...SETTINGS, usageProviders: ['codex'] },
      usage: USAGE_NEEDS,
    }),
    history: [],
    tab: 'settings',
    settingsSection: 'usage',
  },
  SettingsUsageLite: {
    state: state({
      settings: { ...SETTINGS, usageProviders: ['claude', 'codex'] },
      usage: { ...USAGE_TWO, liteRunning: true, readings: USAGE_TWO.readings.map((row) => ({ ...row, source: 'lite' as const })) },
    }),
    history: [],
    tab: 'settings',
    settingsSection: 'usage',
  },
  Chats: {
    state: state({ chats: SAMPLE_CHATS_SUMMARY }),
    history: TAKES.slice(0, 2),
    tab: 'chats',
    chats: {
      query: '',
      provider: 'all',
      hits: SAMPLE_CHAT_HITS,
      nextCursor: null,
      loading: false,
      detail: null,
      detailLoading: false,
    },
  },
  ChatDetail: {
    state: state({ chats: SAMPLE_CHATS_SUMMARY }),
    history: [],
    tab: 'chats',
    chats: {
      query: '',
      provider: 'all',
      hits: SAMPLE_CHAT_HITS,
      nextCursor: null,
      loading: false,
      detail: SAMPLE_CHAT_DETAIL,
      detailLoading: false,
    },
  },
  SearchPalette: {
    state: state({ chats: SAMPLE_CHATS_SUMMARY }),
    history: TAKES.slice(0, 2),
    agents: [AGENT],
    tab: 'voice',
    palette: {
      open: true,
      query: 'payment',
      scope: 'all',
      activeIndex: 0,
      loading: false,
      result: {
        query: 'payment',
        chats: [SAMPLE_CHAT_HITS[0]],
        takes: [TAKES[0]],
        agents: [AGENT],
        actions: DEFAULT_PALETTE_ACTIONS.slice(0, 2),
        indexing: false,
      },
    },
  },
} satisfies Record<string, Board>;

/** A browser layout choice applies to the current sample, including after a reload. */
export function previewSettingsLayout(state: MiniState, params: URLSearchParams): MiniState {
  const version = params.get('layout');
  if (!isSettingsVersion(version) || version === state.settings.settingsVersion) return state;
  return { ...state, settings: { ...state.settings, settingsVersion: version } };
}

export type BoardName = keyof typeof BOARDS;

export function isBoardName(name: string | null): name is BoardName {
  return name !== null && Object.hasOwn(BOARDS, name);
}
