// SPDX-License-Identifier: MPL-2.0
// One state per approved comp board, for the dev preview (`?board=Main`) and
// the tests. Values are the comp's; sizes are the model catalog's.

import { DEFAULT_SETTINGS_VERSION, isSettingsVersion, type SettingsVersion } from './contracts/ipc';
import type { ActiveAppContext, AgentLine, ChatSearchHit, ChatSessionDetail, ChatsSummary, JevDecision, MiniState, MiniUsage, ModelFileState, ModelSpeedRow, Settings, Take, TakeLatency, TickerNewsItem, UsageProviderId, UsageReading, VoiceLens, WingsuitReceipt, WingsuitState } from './contracts/ipc';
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

export const SAMPLE_ACTIVE_APPS: Record<'vscode' | 'slack' | 'browser' | 'terminal', ActiveAppContext> = {
  vscode: {
    process: 'Code.exe',
    label: 'VS Code',
    suggestedLens: 'code',
    quickAction: '⚡ Explain error',
    quickPrompt: 'Explain the highlighted error in VS Code and suggest a fix.',
  },
  slack: {
    process: 'slack.exe',
    label: 'Slack',
    suggestedLens: 'clean',
    quickAction: '✦ Draft reply',
    quickPrompt: 'Draft a crisp, helpful reply to the visible Slack thread.',
  },
  browser: {
    process: 'chrome.exe',
    label: 'Browser',
    suggestedLens: 'bullets',
    quickAction: '✦ Summarize tab',
    quickPrompt: 'Summarize the key takeaways from the active browser tab.',
  },
  terminal: {
    process: 'WindowsTerminal.exe',
    label: 'Terminal',
    suggestedLens: 'code',
    quickAction: '⚡ Diagnose failure',
    quickPrompt: 'Diagnose the latest command error visible in the terminal.',
  },
};

export const SAMPLE_SNIPPET_TAKE: Take = {
  id: 'take-snippet-1',
  text: 'https://cal.com/alex/30m',
  rawText: 'my booking link',
  dictionaryText: 'https://cal.com/alex/30m',
  snippetTriggered: 'my booking link',
  lens: 'raw',
  at: ago(1),
  engine: 'local',
  model: 'parakeet-tdt-0.6b-v3',
  inserted: true,
};

export const SAMPLE_RECENT_TAKES: Take[] = TAKES.slice(0, 5);

export const SAMPLE_APP_VOICE_PROFILES: Record<string, VoiceLens> = {
  slack: 'clean',
  windowsterminal: 'code',
};

export const SAMPLE_TAKE_LATENCY: TakeLatency = {
  micOpenMs: 28,
  firstPartialMs: 145,
  transcribeMs: 210,
  pasteMs: 29,
  totalMs: 412,
  coldModel: false,
  hint: null,
};

export const SAMPLE_JEV_DECISION: JevDecision = {
  seat: 'router',
  verdict: 'local-fast',
  confidence: 0.96,
  latencyMs: 94,
  atMs: FIXTURE_NOW - 90_000,
};

export const SAMPLE_WINGSUIT_RECEIPTS: WingsuitReceipt[] = [
  {
    id: 'rcpt-1',
    summary: 'Scrolled down in VS Code',
    targetApp: 'VS Code',
    atMs: FIXTURE_NOW - 2 * 60_000,
    reversible: true,
    route: 'local-fast',
  },
  {
    id: 'rcpt-2',
    summary: 'Routed check to payments-api',
    targetApp: 'Terminal',
    atMs: FIXTURE_NOW - 8 * 60_000,
    reversible: false,
    route: 'jev-router',
    jevLatencyMs: 94,
  },
  {
    id: 'rcpt-3',
    summary: 'Blocked destructive git reset',
    targetApp: 'Terminal',
    atMs: FIXTURE_NOW - 14 * 60_000,
    reversible: false,
    route: 'planner',
    jevLatencyMs: 88,
    jevVetoed: true,
  },
];

const SETTINGS: Settings = {
  settingsVersion: DEFAULT_SETTINGS_VERSION,
  navigationStyle: 'labels',
  hotkey: 'Ctrl+Alt+Shift+Space',
  hotkeyMode: 'toggle',
  alwaysOwnShortcut: false,
  micDeviceId: null,
  modelsDir: null,
  engineProvider: 'auto',
  hudEnabled: true,
  autostart: true,
  updateChannel: 'stable',
  note: '',
  correctionLearning: true,
  followCoreLook: false,
  accent: 'mint',
  colorStyle: 'deep-navy',
  cornerStyle: 'subtle',
  subnavStyle: 'soft-wash',
  idlePillStyle: 'small-icons',
  density: 'balanced',
  fontSize: 'medium',
  lessProminent: false,
  hideLitePreview: false,
  voiceLens: 'raw',
  appContextEnabled: true,
  appVoiceProfiles: SAMPLE_APP_VOICE_PROFILES,
  jevEnabled: false,
  talkBackEnabled: false,
  talkBackVoice: 'af_heart',
  talkBackProjects: [],
  usageProviders: [],
  audioAlerts: true,
  autoExpandWorking: true,
  summaryReceiver: 'auto',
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

const SAMPLE_WINGSUIT: WingsuitState = {
  protocol: 'wingsuit.v1',
  mode: 'background',
  targetScope: 'screen',
  privateApp: null,
  providerSpec: 'fake:demo',
  providerLabel: 'Offline Demo',
  egressRecipient: 'Local device only (zero network egress)',
  localOnly: true,
  disclosureAccepted: true,
  livePhase: 'off',
  owner: 'this-app',
  ownerLabel: 'Automater Mini',
  canTakeOver: false,
  detectedClis: { claude: true, codex: true, ollama: true },
  attentionAgents: 1,
  bossDots: [
    {
      sessionId: 'claude-payments',
      provider: 'claude',
      title: 'payments-api',
      workspace: 'payments-api',
      state: 'waiting',
      prompt: 'Allow cargo test?',
      targetHost: null,
      updatedAtMs: FIXTURE_NOW - 45_000,
    },
    {
      sessionId: 'codex-frontend',
      provider: 'codex',
      title: 'shop-frontend',
      workspace: 'shop-frontend',
      state: 'working',
      prompt: 'Running vite build',
      targetHost: null,
      updatedAtMs: FIXTURE_NOW - 12_000,
    },
  ],
  supervisorPolicy: 'notify-and-ask',
  recentTasks: [
    {
      id: 'ws-2',
      utterance: 'scroll down',
      mode: 'background',
      usedInstant: true,
      usedRoutine: null,
      stepCount: 1,
      totalMs: 0.4,
      answer: null,
      awaitingConfirm: null,
      completed: true,
      createdAtMs: FIXTURE_NOW - 2 * 60_000,
      reversible: true,
    },
    {
      id: 'ws-1',
      utterance: 'check Claude sessions',
      mode: 'guide',
      usedInstant: false,
      usedRoutine: null,
      stepCount: 1,
      totalMs: 14,
      answer: '1 session waiting: claude · payments-api asks "Allow cargo test?"',
      awaitingConfirm: null,
      completed: true,
      createdAtMs: FIXTURE_NOW - 8 * 60_000,
      reversible: false,
    },
  ],
  routines: [],
  undoDepth: 1,
  receipts: SAMPLE_WINGSUIT_RECEIPTS,
  hasJevKey: false,
  jevEnabled: false,
  jevModel: 'jev-1.16.0',
  jevLastDecision: SAMPLE_JEV_DECISION,
  ready: true,
  readinessProblems: [],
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

export const SAMPLE_V13_USAGE: MiniUsage = {
  available: [
    ...SIGNED_IN,
    { provider: 'grok', label: 'Grok', signedIn: true, needsLite: false },
    { provider: 'grok-bot', label: 'Grok Bot', signedIn: true, needsLite: false },
    { provider: 'antigravity', label: 'Antigravity', signedIn: true, needsLite: false },
  ],
  readings: [
    usageReading('claude', 'Claude', [
      { id: 'five_hour', label: '5-hour session', usedPercent: 22, resetsAt: '2026-11-11T17:14:00Z' },
      { id: 'weekly', label: '7-day weekly', usedPercent: 32, resetsAt: '2026-11-13T02:00:00Z' },
      { id: 'opus_weekly', label: 'Opus weekly', usedPercent: 8, resetsAt: '2026-11-13T02:00:00Z' },
    ], { source: 'lite', plan: 'Max 20x', emailMasked: 'r***@automater.ai' }),
    usageReading('codex', 'Codex', [
      { id: 'five_hour', label: '5-hour session', usedPercent: 18, resetsAt: '2026-11-11T18:30:00Z' },
      { id: 'weekly', label: '7-day weekly', usedPercent: 14, resetsAt: '2026-11-16T00:00:00Z' },
    ], { source: 'lite', plan: 'Pro', emailMasked: 'r***@automater.ai' }),
    usageReading('kimi', 'Kimi', [
      { id: 'five_hour', label: '5-hour session', usedPercent: 46, resetsAt: '2026-11-11T19:00:00Z' },
      { id: 'weekly', label: '7-day weekly', usedPercent: 39, resetsAt: '2026-11-16T00:00:00Z' },
    ], { source: 'lite', plan: 'Code Plus', emailMasked: 'r***@automater.ai' }),
    usageReading('grok', 'Grok', [
      { id: 'five_hour', label: '5-hour session', usedPercent: 9, resetsAt: '2026-11-11T19:45:00Z' },
      { id: 'weekly', label: '7-day weekly', usedPercent: 12, resetsAt: '2026-11-16T00:00:00Z' },
    ], { source: 'lite', plan: 'SuperGrok', emailMasked: 'r***@automater.ai' }),
    usageReading('grok-bot', 'Grok Bot', [
      { id: 'five_hour', label: '5-hour session', usedPercent: 62, resetsAt: '2026-11-11T16:40:00Z' },
      { id: 'weekly', label: '7-day weekly', usedPercent: 58, resetsAt: '2026-11-16T00:00:00Z' },
    ], { source: 'lite', plan: 'Fleet Bot', emailMasked: 'ops***@automater.ai' }),
    usageReading('antigravity', 'Antigravity', [
      { id: 'five_hour', label: '5-hour session', usedPercent: 24, resetsAt: '2026-11-11T18:10:00Z' },
      { id: 'weekly', label: '7-day weekly', usedPercent: 19, resetsAt: '2026-11-16T00:00:00Z' },
    ], { source: 'lite', plan: 'Ultra', emailMasked: 'r***@automater.ai' }),
  ],
  liteRunning: true,
};

function speedHist(vals: number[]): { atMs: number; tokensPerSecond: number }[] {
  return vals.map((tokensPerSecond, i) => ({
    atMs: FIXTURE_NOW - (vals.length - 1 - i) * 3_600_000,
    tokensPerSecond,
  }));
}

export const SAMPLE_V13_SPEEDS: ModelSpeedRow[] = [
  {
    provider: 'Antigravity',
    usageProviderId: 'antigravity',
    model: 'gemini-3-pro',
    firstTokenMs: 420,
    tokensPerSecond: 142,
    measuredAtMs: FIXTURE_NOW - 120_000,
    samples: 48,
    source: 'live',
    history: speedHist([112, 121, 129, 136, 142]),
  },
  {
    provider: 'Codex',
    usageProviderId: 'codex',
    model: 'gpt-5.4-codex',
    firstTokenMs: 510,
    tokensPerSecond: 118,
    measuredAtMs: FIXTURE_NOW - 180_000,
    samples: 34,
    source: 'live',
    history: speedHist([92, 106, 102, 113, 118]),
  },
  {
    provider: 'Grok',
    usageProviderId: 'grok',
    model: 'grok-4',
    firstTokenMs: 480,
    tokensPerSecond: 104,
    measuredAtMs: FIXTURE_NOW - 240_000,
    samples: 29,
    source: 'live',
    history: speedHist([88, 96, 95, 101, 104]),
  },
  {
    provider: 'Grok Bot',
    usageProviderId: 'grok-bot',
    model: 'grok-bot-fast',
    firstTokenMs: 540,
    tokensPerSecond: 98,
    measuredAtMs: FIXTURE_NOW - 300_000,
    samples: 22,
    source: 'live',
    history: speedHist([96, 92, 86, 95, 98]),
  },
  {
    provider: 'Claude',
    usageProviderId: 'claude',
    model: 'claude-sonnet-4.6',
    firstTokenMs: 600,
    tokensPerSecond: 94,
    measuredAtMs: FIXTURE_NOW - 90_000,
    samples: 41,
    source: 'live',
    history: speedHist([86, 82, 91, 89, 94]),
  },
  {
    provider: 'Kimi',
    usageProviderId: 'kimi',
    model: 'kimi-k2.5',
    firstTokenMs: 690,
    tokensPerSecond: 86,
    measuredAtMs: FIXTURE_NOW - 360_000,
    samples: 19,
    source: 'live',
    history: speedHist([74, 79, 83, 81, 86]),
  },
];

export const SAMPLE_V13_NEWS: TickerNewsItem[] = [
  {
    title: 'OpenAI ships Realtime 2.1 low-latency voice API with tool streaming',
    source: 'OpenAI',
    url: 'https://openai.com',
    ageLabel: '12m ago',
  },
  {
    title: 'Claude Code adds faster parallel subagent diff verification',
    source: 'Anthropic',
    url: 'https://anthropic.com',
    ageLabel: '48m ago',
  },
  {
    title: 'Gemini Live Duplex brings sub-250ms barge-in screen awareness',
    source: 'Google DeepMind',
    url: 'https://deepmind.google',
    ageLabel: '2h ago',
  },
];

export const SAMPLE_V13_WINGSUIT: WingsuitState = {
  ...SAMPLE_WINGSUIT,
  targetScope: 'private-app',
  privateApp: 'Cursor',
  localOnly: false,
  providerSpec: 'automater:fast',
  providerLabel: 'Automater Fast',
  egressRecipient: 'Automater Fast',
  attentionAgents: 1,
  bossDots: [
    {
      sessionId: 'claude-payments',
      provider: 'claude',
      title: 'payments-api',
      workspace: '~/projects/payments-api',
      state: 'waiting',
      prompt: 'cargo test --workspace --no-fail-fast',
      targetHost: null,
      updatedAtMs: FIXTURE_NOW - 45_000,
    },
    {
      sessionId: 'codex-web-docs',
      provider: 'codex',
      title: 'web-docs',
      workspace: '~/projects/web-docs',
      state: 'working',
      prompt: 'Building Astro preview…',
      targetHost: null,
      updatedAtMs: FIXTURE_NOW - 18_000,
    },
    {
      sessionId: 'claude-mobile-ios',
      provider: 'claude',
      title: 'mobile-ios',
      workspace: '~/projects/mobile-ios',
      state: 'working',
      prompt: 'Verifying Swift snapshot tests',
      targetHost: null,
      updatedAtMs: FIXTURE_NOW - 8_000,
    },
  ],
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
      codexAnswers: null,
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
    wingsuit: SAMPLE_WINGSUIT,
    recentTakes: SAMPLE_RECENT_TAKES,
    litePresence: 'absent',
    activeApp: null,
    padCaptureArmed: false,
    privateMode: false,
    effectiveLens: 'raw',
    lastLatency: SAMPLE_TAKE_LATENCY,
    shortcutStatus: { wingsuit: true, search: true, pad: true, clipboard: true },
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
  StripV13: {
    state: state({
      settings: { ...FRESH, barLayout: 'ambient-dock', defaultHotkeyAction: 'control', voiceLens: 'clean', usageProviders: ['claude', 'codex'] },
      usage: SAMPLE_V13_USAGE,
      modelSpeeds: SAMPLE_V13_SPEEDS,
      newsHeadlines: SAMPLE_V13_NEWS,
      wingsuit: SAMPLE_V13_WINGSUIT,
      litePresence: 'running',
      activeApp: { ...SAMPLE_ACTIVE_APPS.vscode, label: 'Cursor', process: 'Cursor.exe' },
      bar: { content: 'home', stage: 'press', countdown: null, fading: false },
    }),
    history: TAKES.slice(0, 4),
    agents: [AGENT],
    tab: 'voice',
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
        projects: [{ path: 'D:\\code\\shop-frontend', name: 'shop-frontend', hooksInstalled: 3, answersOn: true }],
        codexAnswers: null,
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
      detailRequest: null,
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
      detailRequest: null,
    },
  },
  Wingsuit: {
    state: state({ wingsuit: SAMPLE_WINGSUIT }),
    history: TAKES.slice(0, 2),
    tab: 'wingsuit',
  },
  WingsuitFirstRun: {
    state: state({
      wingsuit: {
        ...SAMPLE_WINGSUIT,
        disclosureAccepted: false,
        bossDots: [],
        attentionAgents: 0,
        recentTasks: [],
        undoDepth: 0,
      },
    }),
    history: [],
    tab: 'wingsuit',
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
