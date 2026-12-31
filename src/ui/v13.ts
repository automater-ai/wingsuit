// SPDX-License-Identifier: MPL-2.0
// V18 Telescoping Pill (3-Pillar: Control · Search · Monitor) &
// V17 Accordion Pill (4-Pillar: Control · Search · Speak · Monitor)
// Permanent Color-Matched V12 Ringless Automater A + Left Pill Nav + Spinning Caret
// + Direct Context Expansions + Unified Monochrome-Inactive Drawer + Monitor Voice History.
// Pure: View in, escaped HTML out.

import {
  askOf,
  barLayoutIncludesSpeakPill,
  currentWorkingStep,
  currentWorkingTitle,
  filterSearchHits,
  isWingsuitWorking,
  noteBeside,
  replyDraft,
  resolveEffectiveLens,
  resolveHorizonSteps,
  sortWatchtowerDots,
} from '../bar-logic';
import type {
  AgentLine,
  DefaultHotkeyAction,
  MiniState,
  ModelSpeedPoint,
  ModelSpeedRow,
  QaQuestionAnswer,
  Take,
  UsageProviderId,
  UsageReading,
  VoiceLens,
  WingsuitAgentDot,
  WingsuitAsk,
  WingsuitLiveVoiceMode,
  WingsuitQuestionItem,
  WingsuitState,
} from '../contracts/ipc';
import { shortcutParts } from '../shortcut';
import {
  activeAgentSpeech,
  activeWingsuitReply,
  attentionBossDots,
  backgroundMouse,
  bossAlertDot,
  horizonModeHelper,
  isMinimalMode,
  normalizeHorizonMode,
  renderPadArmedPill,
  renderPrivateModePill,
  resolveBarLayout,
  resolveBarWidth,
  type HorizonSearchFilter,
  type ResolvedBarSurface,
  type SearchChatPreview,
  type SearchPeekMessage,
  type V13AlertsFilter,
  type V13AmbientSlideKind,
  type V13DrawerTab,
  type View,
} from './app';
import { askAi, askButtons, askHurry, askLinesShown, renderAskText } from './ask';
import { errorSentence, escapeHtml, formatElapsed, highlightMatches, renderAccessibilityOffer } from './parts';
import { boundAppDisplayName, renderCatchPadHeader } from './popovers';
import { fullerWindow } from './usage';
import {
  estimateV13SettingsHeight,
  inlineSettingsTabLabel,
  isSuperAdminEligible,
  renderV13InlineSettings,
  resolveV13SettingsTab,
} from './inline-settings';
import { liveWords } from './voice';

const v13Svg = (size: number, body: string, extra = 'stroke="currentColor" stroke-width="2"') =>
  `<svg viewBox="0 0 24 24" width="${size}" height="${size}" fill="none" ${extra} stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;

// Optically centered 24×24 icon paths (bounding boxes centered cleanly around y=12.0)
const SEARCH_PATH = '<circle cx="10.5" cy="10.5" r="6"></circle><path d="m19.5 19.5-4.5-4.5"></path>';
const WS_PATH = '<path d="M2.5 13 12 6l9.5 7-4.6 1.35L12 11.1l-4.9 3.25Z"></path><path d="M12 11.1V19"></path>';
const MIC_PATH = '<rect x="9" y="3.5" width="6" height="10.5" rx="3"></rect><path d="M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V20.5"></path>';
const BELL_PATH = '<path d="M6.5 9a5.5 5.5 0 0 1 11 0c0 6 2.5 8 2.5 8H4s2.5-2 2.5-8"></path><path d="M10.3 20.5a1.85 1.85 0 0 0 3.4 0"></path>';
const MONITOR_PATH = '<path d="M3 12h4l2.5-6 4 12 2.5-6H21"></path>';
const SPEAKER_PATH = '<path d="M4.5 9.5H7.2L11 6v12l-3.8-3.5H4.5a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1z"></path><path d="M14.8 8.6a4.8 4.8 0 0 1 0 6.8"></path><path d="M17.4 6a8.4 8.4 0 0 1 0 12"></path>';
const SPEAKER_OFF_PATH = '<path d="M4.5 9.5H7.2L11 6v12l-3.8-3.5H4.5a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1z"></path><path d="M15 9l5 6M20 9l-5 6"></path>';

export const V13_ICONS = {
  // Crisp icons for V18 Telescoping Pill, V17 Accordion Pill & Drawer Tabs
  ws: v13Svg(15.5, WS_PATH, 'stroke="currentColor" stroke-width="2.05"'),
  wsNav: v13Svg(17, WS_PATH, 'stroke="currentColor" stroke-width="2.05"'),
  wsLg: v13Svg(22, WS_PATH, 'stroke="currentColor" stroke-width="2.1"'),
  search: v13Svg(14.5, SEARCH_PATH, 'stroke="currentColor" stroke-width="2.1"'),
  searchNav: v13Svg(17, SEARCH_PATH, 'stroke="currentColor" stroke-width="2.1"'),
  searchBox: v13Svg(12.5, SEARCH_PATH, 'stroke="currentColor" stroke-width="2.05"'),
  searchLg: v13Svg(21, SEARCH_PATH, 'stroke="currentColor" stroke-width="2.2"'),
  mic: v13Svg(14.5, MIC_PATH, 'stroke="currentColor" stroke-width="2.05"'),
  micNav: v13Svg(17, MIC_PATH, 'stroke="currentColor" stroke-width="2.05"'),
  micInput: v13Svg(14.5, MIC_PATH, 'stroke="currentColor" stroke-width="2.1"'),
  micLg: v13Svg(22, MIC_PATH, 'stroke="currentColor" stroke-width="2.1"'),
  bell: v13Svg(14.5, BELL_PATH, 'stroke="currentColor" stroke-width="2.05"'),
  bellNav: v13Svg(17, BELL_PATH, 'stroke="currentColor" stroke-width="2.05"'),
  monitor: v13Svg(15, MONITOR_PATH, 'stroke="currentColor" stroke-width="2.15"'),
  monitorNav: v13Svg(17, MONITOR_PATH, 'stroke="currentColor" stroke-width="2.1"'),
  triSlits: '<svg class="v13-tri-slits" viewBox="0 0 14 14" width="15.5" height="15.5" fill="none" aria-hidden="true"><rect x="2.2" y="2.2" width="2.2" height="9.6" rx="1.1" fill="#10b981"></rect><rect x="5.9" y="2.2" width="2.2" height="9.6" rx="1.1" fill="#4da3ff"></rect><rect x="9.6" y="2.2" width="2.2" height="9.6" rx="1.1" fill="#eab308"></rect></svg>',
  threeDots: '<svg class="v13-three-dots" viewBox="0 0 18 14" width="17" height="15" fill="currentColor" aria-hidden="true"><circle cx="3" cy="7" r="1.75"></circle><circle cx="9" cy="7" r="1.75"></circle><circle cx="15" cy="7" r="1.75"></circle></svg>',
  themeCircle: '<svg class="v13-theme-circ-svg" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M12 3.5a8.5 8.5 0 0 1 0 17Z" fill="currentColor" stroke="none"></path></svg>',
  play: v13Svg(11, '<polygon points="6.5 4.5 19.5 12 6.5 19.5 6.5 4.5" fill="currentColor" stroke="none"></polygon>', 'stroke="none"'),
  speaker: v13Svg(13.5, SPEAKER_PATH),
  speakerOff: v13Svg(13.5, SPEAKER_OFF_PATH),
  speakerLg: v13Svg(22, SPEAKER_PATH, 'stroke="currentColor" stroke-width="2.05"'),
  chev: v13Svg(19.5, '<path d="m5.5 8.75 6.5 6.5 6.5-6.5"></path>', 'stroke="currentColor" stroke-width="2.65"'),
  chevL: v13Svg(13.5, '<path d="M14.5 5.5 8 12l6.5 6.5"></path>', 'stroke="currentColor" stroke-width="2.2"'),
  chevR: v13Svg(13.5, '<path d="M9.5 5.5 16 12l-6.5 6.5"></path>', 'stroke="currentColor" stroke-width="2.2"'),
  closeSm: v13Svg(8.5, '<path d="M6.5 6.5l11 11M17.5 6.5l-11 11"></path>', 'stroke="currentColor" stroke-width="2.5"'),
  closeMed: v13Svg(12.5, '<path d="M6 6l12 12M18 6 6 18"></path>', 'stroke="currentColor" stroke-width="2.4"'),
  closeBig: v13Svg(12.5, '<path d="M6 6l12 12M18 6 6 18"></path>', 'stroke="currentColor" stroke-width="2.4"'),
  stopSqNav: '<svg viewBox="0 0 24 24" width="11.5" height="11.5" fill="currentColor" aria-hidden="true"><rect x="4.5" y="4.5" width="15" height="15" rx="3"></rect></svg>',
  newsInline: v13Svg(14, '<path d="M4 5.5A1.5 1.5 0 0 1 5.5 4h10A1.5 1.5 0 0 1 17 5.5V18a2 2 0 0 0 2 2H6a2 2 0 0 1-2-2V5.5Z"></path><path d="M17 9h2a1 1 0 0 1 1 1v8a2 2 0 0 1-2 2"></path><path d="M7.5 8.5h6M7.5 12h6M7.5 15.5h4"></path>', 'stroke="currentColor" stroke-width="1.85"'),
  bolt: v13Svg(14, '<path d="M13 2 4 14h7l-1 8 9-12h-7l1-8z"></path>', 'stroke="currentColor" stroke-width="2"'),
  spark: v13Svg(14, '<path d="M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9Z"></path>', 'stroke="currentColor" stroke-width="1.9"'),
  gear: v13Svg(13.5, '<circle cx="12" cy="12" r="3"></circle><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51h.01a1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.01a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"></path>', 'stroke="currentColor" stroke-width="1.8"'),
  gearSolid: '<svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor" aria-hidden="true"><path fill-rule="evenodd" clip-rule="evenodd" d="M10.17 2.4a1.5 1.5 0 0 1 1.48-1.27h.7a1.5 1.5 0 0 1 1.48 1.27l.26 1.62c.54.17 1.06.38 1.55.64l1.33-.96a1.5 1.5 0 0 1 1.94.15l.5.5a1.5 1.5 0 0 1 .15 1.94l-.96 1.33c.26.49.47 1.01.64 1.55l1.62.26a1.5 1.5 0 0 1 1.27 1.48v.7a1.5 1.5 0 0 1-1.27 1.48l-1.62.26a7.7 7.7 0 0 1-.64 1.55l.96 1.33a1.5 1.5 0 0 1-.15 1.94l-.5.5a1.5 1.5 0 0 1-1.94.15l-1.33-.96a7.7 7.7 0 0 1-1.55.64l-.26 1.62a1.5 1.5 0 0 1-1.48 1.27h-.7a1.5 1.5 0 0 1-1.48-1.27l-.26-1.62a7.7 7.7 0 0 1-1.55-.64l-1.33.96a1.5 1.5 0 0 1-1.94-.15l-.5-.5a1.5 1.5 0 0 1-.15-1.94l.96-1.33a7.7 7.7 0 0 1-.64-1.55l-1.62-.26A1.5 1.5 0 0 1 1.13 12.35v-.7a1.5 1.5 0 0 1 1.27-1.48l1.62-.26c.17-.54.38-1.06.64-1.55l-.96-1.33a1.5 1.5 0 0 1 .15-1.94l.5-.5a1.5 1.5 0 0 1 1.94-.15l1.33.96c.49-.26 1.01-.47 1.55-.64l.26-1.62ZM12 8.6a3.4 3.4 0 1 0 0 6.8 3.4 3.4 0 0 0 0-6.8Z"></path></svg>',
  refresh: v13Svg(12, '<path d="M20 11a8 8 0 0 0-14.5-4.5M4 4v4h4M4 13a8 8 0 0 0 14.5 4.5M20 20v-4h-4"></path>', 'stroke="currentColor" stroke-width="2"'),
  clock: v13Svg(12, '<circle cx="12" cy="12" r="8.5"></circle><path d="M12 7.5V12l3 2"></path>', 'stroke="currentColor" stroke-width="1.9"'),
  check: v13Svg(10, '<path d="M5 12.5 9.5 17 19 7.5"></path>', 'stroke="currentColor" stroke-width="2.6"'),
  copy: v13Svg(12.5, '<rect x="9" y="9" width="11" height="11" rx="2"></rect><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path>', 'stroke="currentColor" stroke-width="2"'),
  chat: v13Svg(13, '<path d="M21 12a8 8 0 0 1-8 8H6l-3 2 1.2-3.6A8 8 0 1 1 21 12z"></path>', 'stroke="currentColor" stroke-width="2"'),
  // Neutral geometric community monogram (strictly zero Automater A branding)
  communityMono: '<svg viewBox="0 0 24 24" width="22" height="22" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polygon points="12 3 20 7.5 20 16.5 12 21 4 16.5 4 7.5"></polygon><circle cx="12" cy="12" r="2.6" fill="currentColor" stroke="none"></circle></svg>',
  codexMark: '<svg viewBox="0 0 24 24" width="12" height="12" fill="currentColor" aria-hidden="true"><text x="12" y="19" font-size="20" font-weight="700" text-anchor="middle">X</text></svg>',
  kimiMark: '<svg viewBox="0 0 24 24" width="11.5" height="11.5" fill="currentColor" aria-hidden="true"><text x="12" y="19" font-size="20" font-weight="700" text-anchor="middle">K</text></svg>',
  grokMark: '<svg viewBox="0 0 24 24" width="11.5" height="11.5" fill="currentColor" aria-hidden="true"><text x="12" y="19" font-size="20" font-weight="700" text-anchor="middle">G</text></svg>',
  zaiMark: '<svg viewBox="0 0 24 24" width="11.5" height="11.5" fill="currentColor" aria-hidden="true"><text x="12" y="19" font-size="20" font-weight="700" text-anchor="middle">Z</text></svg>',
};

interface ProviderVisual {
  id: UsageProviderId;
  shortName: string;
  fullName: string;
  color: string;
  sparkColor: string;
  tintRgb: string;
  icon: (size: number) => string;
}

const PROVIDER_RING_ORDER: readonly UsageProviderId[] = [
  'claude',
  'codex',
  'kimi',
  'grok',
  'grok-bot',
  'antigravity',
];

const PROVIDER_BLEND_ORDER: readonly UsageProviderId[] = [
  'antigravity',
  'codex',
  'grok',
  'grok-bot',
  'claude',
  'kimi',
];

const PROVIDER_VISUALS: Record<UsageProviderId, ProviderVisual> = {
  claude: {
    id: 'claude',
    shortName: 'Claude',
    fullName: 'Claude',
    color: '#d97757',
    sparkColor: '#d97757',
    tintRgb: '217, 119, 87',
    icon: (size) => `<svg viewBox="0 0 24 24" width="${size}" height="${size}" fill="currentColor" aria-hidden="true"><text x="12" y="19" font-size="20" font-weight="700" text-anchor="middle">C</text></svg>`,
  },
  codex: {
    id: 'codex',
    shortName: 'Codex',
    fullName: 'Codex',
    color: '#e8ecef',
    sparkColor: '#34d399',
    tintRgb: '226, 232, 240',
    icon: (size) => V13_ICONS.codexMark.replace(/width="12" height="12"/u, `width="${size}" height="${size}"`),
  },
  kimi: {
    id: 'kimi',
    shortName: 'Kimi',
    fullName: 'Kimi',
    color: '#4a81fa',
    sparkColor: '#4a81fa',
    tintRgb: '74, 129, 250',
    icon: (size) => V13_ICONS.kimiMark.replace(/width="11\.5" height="11\.5"/u, `width="${size}" height="${size}"`),
  },
  grok: {
    id: 'grok',
    shortName: 'Grok',
    fullName: 'Grok',
    color: '#d4d4d8',
    sparkColor: '#d4d4d8',
    tintRgb: '212, 212, 216',
    icon: (size) => V13_ICONS.grokMark.replace(/width="11\.5" height="11\.5"/u, `width="${size}" height="${size}"`),
  },
  'grok-bot': {
    id: 'grok-bot',
    shortName: 'Grok Bot',
    fullName: 'Grok Bot',
    color: '#d4d4d8',
    sparkColor: '#f59e0b',
    tintRgb: '245, 158, 11',
    icon: (size) => `<svg viewBox="0 0 24 24" width="${size}" height="${size}" fill="currentColor" aria-hidden="true"><text x="12" y="19" font-size="20" font-weight="700" text-anchor="middle">B</text></svg>`,
  },
  antigravity: {
    id: 'antigravity',
    shortName: 'AGY',
    fullName: 'Antigravity',
    color: '#4285f4',
    sparkColor: '#4285f4',
    tintRgb: '66, 133, 244',
    icon: (size) => `<svg viewBox="0 0 24 24" width="${size}" height="${size}" fill="currentColor" aria-hidden="true"><text x="12" y="19" font-size="20" font-weight="700" text-anchor="middle">A</text></svg>`,
  },
  zai: {
    id: 'zai',
    shortName: 'Z.ai',
    fullName: 'Z.ai GLM',
    color: '#38bdf8',
    sparkColor: '#38bdf8',
    tintRgb: '56, 189, 248',
    icon: (size) => V13_ICONS.zaiMark.replace(/width="11\.5" height="11\.5"/u, `width="${size}" height="${size}"`),
  },
};

export function providerVisual(id: UsageProviderId): ProviderVisual {
  return PROVIDER_VISUALS[id] ?? PROVIDER_VISUALS.claude;
}

export function matchSpeedRowForProvider(
  speeds: readonly ModelSpeedRow[] | undefined,
  providerId: UsageProviderId,
): ModelSpeedRow | undefined {
  if (!speeds?.length) return undefined;
  const direct = speeds.find((r) => r.usageProviderId === providerId);
  if (direct) return direct;
  const aliases: Record<UsageProviderId, string[]> = {
    antigravity: ['antigravity', 'agy', 'gemini'],
    codex: ['codex', 'openai'],
    grok: ['grok', 'xai'],
    'grok-bot': ['grok-bot', 'grok bot', 'grokbot'],
    claude: ['claude', 'anthropic'],
    kimi: ['kimi', 'moonshot'],
    zai: ['zai', 'z.ai', 'zhipu'],
  };
  const keys = aliases[providerId] ?? [providerId];
  return speeds.find((r) => {
    const norm = r.provider.trim().toLowerCase();
    return keys.some((k) => norm === k || (k.length >= 4 && norm.includes(k)));
  });
}

function shortAgeCompact(at: string | null | undefined, now: number): string {
  if (!at) return '';
  const then = Date.parse(at);
  if (Number.isNaN(then)) return '';
  const min = Math.max(0, Math.floor((now - then) / 60_000));
  if (min < 1) return 'now';
  if (min < 60) return `${min}m`;
  const hr = Math.floor(min / 60);
  if (hr < 24) return `${hr}h`;
  const startOfToday = new Date(now).setHours(0, 0, 0, 0);
  if (then >= startOfToday - 86_400_000) return 'Yesterday';
  return new Date(then).toLocaleDateString([], { month: 'short', day: 'numeric' });
}

function formatResetCountdown(resetsAt: string | null, now: number): string {
  if (!resetsAt) return '';
  const then = Date.parse(resetsAt);
  if (Number.isNaN(then)) return '';
  const diffMs = then - now;
  if (diffMs > 0 && diffMs < 12 * 3_600_000) {
    const mins = Math.max(1, Math.round(diffMs / 60_000));
    const hrs = Math.floor(mins / 60);
    const rem = mins % 60;
    return hrs > 0 ? `Resets in ${hrs}h ${rem}m` : `Resets in ${rem}m`;
  }
  const d = new Date(then);
  const startOfToday = new Date(now).setHours(0, 0, 0, 0);
  if (then >= startOfToday && then < startOfToday + 86_400_000) {
    return `Resets ${d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}`;
  }
  return `Resets ${d.toLocaleDateString([], { weekday: 'short' })} ${d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}`;
}

function formatFirstTokenSec(ms: number | null | undefined): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms <= 0) return '';
  return `${(ms / 1000).toFixed(1)}s`;
}

export function renderSparklineSvg(color: string, history?: readonly ModelSpeedPoint[], w = 36): string {
  if (!history || history.length < 2) return '';
  const vals = history.map((p) => p.tokensPerSecond);
  const min = Math.min(...vals);
  const max = Math.max(...vals);
  const span = Math.max(1, max - min);
  const pts = vals.map((v, i) => {
    const x = 2 + (i / (vals.length - 1)) * 32;
    const y = 12 - ((v - min) / span) * 10;
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  }).join(' ');
  return `<svg viewBox="0 0 36 14" width="${w}" height="14" class="v13-spark" aria-hidden="true"><polyline fill="none" stroke="${color}" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round" points="${pts}"/></svg>`;
}

/** Resolve which drawer tab should be active whenever the V18/V17 drawer is open. */
export function resolveV13DrawerTab(view: View): V13DrawerTab {
  const includeSpeak = barLayoutIncludesSpeakPill(view);
  if (view.v13DrawerTab) {
    if (!includeSpeak && view.v13DrawerTab === 'dictate') return 'alerts';
    return view.v13DrawerTab;
  }
  if (view.barMode === 'search') return 'search';
  if (view.barMode === 'dictate' || view.state.phase === 'listening' || view.state.phase === 'transcribing') {
    return includeSpeak ? 'dictate' : 'alerts';
  }
  if (view.v13AlertsOpen || view.barMode === 'alert') return 'alerts';
  if (
    isWingsuitWorking(view)
    || view.barMode === 'wingsuit'
    || view.barMode === 'wingsuit-input'
    || view.tab === 'wingsuit'
  ) {
    return 'control';
  }
  return 'control';
}

/** Which of the 4 pillars is currently active on the Option A v13 strip/drawer. */
export function resolveV13ActiveMode(view: View, surface: ResolvedBarSurface): V13DrawerTab | null {
  if (view.v13SettingsOpen) return null;
  if (activeAgentSpeech(view) && !view.editorProtectsSurface) return 'alerts';
  if (view.v13ContextCard?.kind === 'alert') return 'alerts';
  if (view.v13ContextCard) return null;
  if (view.hdExpanded || surface.kind === 'expanded-idle') {
    return resolveV13DrawerTab(view);
  }
  if (surface.kind === 'search') return 'search';
  if (surface.kind === 'dictate') return 'dictate';
  if (
    surface.kind === 'working'
    || surface.kind === 'wingsuit-voice'
    || surface.kind === 'wingsuit-input'
    || (surface.kind === 'ticker' && view.barMode === 'wingsuit')
  ) {
    return 'control';
  }
  if (surface.kind === 'alert' || view.v13AlertsOpen) return 'alerts';
  return null;
}

/** Whether any V13 expanded surface (Inline Settings, Direct Context Card, 4-Tab Drawer, Search Tray, or Popover) is currently open. */
export function isV13SurfaceExpanded(view: View, surface: ResolvedBarSurface): boolean {
  if (view.v13SettingsOpen) return true;
  if (view.v13ContextCard) return true;
  if (view.hdExpanded || surface.kind === 'expanded-idle') return true;
  if (surface.kind === 'working' && surface.expanded) return true;
  if (surface.kind === 'search' && surface.hasTray) return true;
  if (surface.kind === 'popover') return true;
  return false;
}

/** Resolve ordered available Ambient Info Cycle slides (Jobs, optional Alerts, Usage, News, Speeds, Hotkey, Last AI). */
export function availableV13AmbientSlides(view: View): V13AmbientSlideKind[] {
  const { state } = view;
  const ws = state.wingsuit;
  const dismissed = view.v13AmbientSlideDismissed ?? {};
  const slides: V13AmbientSlideKind[] = ['jobs'];

  if (attentionBossDots(ws).length > 0 || Boolean(ws?.pendingConfirm)) {
    slides.push('alerts');
  }
  if (state.usage.readings.length > 0) {
    slides.push('usage');
  }
  if (state.official && (state.newsHeadlines?.length ?? 0) > 0 && !dismissed.news) {
    slides.push('news');
  }
  if (
    state.official
    && !state.wingsuit?.localOnly
    && (state.modelSpeeds?.some((r) => typeof r.tokensPerSecond === 'number' && r.tokensPerSecond > 0) ?? false)
    && !dismissed.speeds
  ) {
    slides.push('speeds');
  }
  slides.push('hotkey');
  if (collectAiSummaries(view).length > 0) {
    slides.push('last-ai');
  }
  return slides;
}

/** Active ambient slide currently visible on the resting V13 strip. */
export function currentV13AmbientSlide(view: View): V13AmbientSlideKind {
  if (view.v13ContextCard?.kind === 'usage-provider') return 'usage';
  if (view.v13ContextCard?.kind === 'news') return 'news';
  const slides = availableV13AmbientSlides(view);
  const idx = ((view.v13AmbientIndex ?? 0) % slides.length + slides.length) % slides.length;
  return slides[idx] ?? 'jobs';
}

export function collectAiSummaries(view: View): { label: string; text: string }[] {
  const out: { label: string; text: string }[] = [];
  const seen = new Set<string>();
  for (const agent of view.agents ?? []) {
    const clean = agent?.text?.replace(/\s+/gu, ' ').trim();
    if (!clean || seen.has(clean)) continue;
    seen.add(clean);
    out.push({ label: 'AI', text: clean });
    if (out.length >= 4) return out;
  }
  for (const task of view.state.wingsuit?.recentTasks ?? []) {
    const clean = task?.answer?.replace(/\s+/gu, ' ').trim();
    if (!clean || seen.has(clean)) continue;
    seen.add(clean);
    out.push({ label: 'Control', text: clean });
    if (out.length >= 4) return out;
  }
  return out;
}

function readingLeftPct(reading: UsageReading | undefined): number | null {
  if (!reading || (reading.state !== 'ok' && reading.state !== 'error')) return null;
  const win = fullerWindow(reading.windows);
  if (!win) return null;
  return Math.max(0, Math.min(100, 100 - Math.round(win.usedPercent)));
}

function orderedRingReadings(state: MiniState): { id: UsageProviderId; reading?: UsageReading; leftPct: number }[] {
  const out: { id: UsageProviderId; reading?: UsageReading; leftPct: number }[] = [];
  const seen = new Set<UsageProviderId>();
  for (const id of PROVIDER_RING_ORDER) {
    const r = state.usage.readings.find((row) => row.provider === id);
    if (!r) continue;
    seen.add(id);
    out.push({ id, reading: r, leftPct: readingLeftPct(r) ?? 0 });
  }
  for (const r of state.usage.readings) {
    if (seen.has(r.provider)) continue;
    seen.add(r.provider);
    out.push({ id: r.provider, reading: r, leftPct: readingLeftPct(r) ?? 0 });
  }
  return out.slice(0, 6);
}

function renderSixUsageRings(view: View, selectedProvider: UsageProviderId | null = null, pillExpanded = false): string {
  const allItems = orderedRingReadings(view.state);
  if (allItems.length === 0) return '';
  const minimal = isMinimalMode(view);
  const isAccordion = resolveBarLayout(view) === 'accordion-pill';
  const tightAccordion = isAccordion && pillExpanded;
  const size = minimal ? (isAccordion ? 18.5 : 19.5) : (tightAccordion ? 21 : isAccordion ? 23 : 24.5);
  const iconSize = minimal ? 9 : (tightAccordion ? 9.5 : isAccordion ? 10.5 : 11);
  // Cap visible rings cleanly to the available center strip width so rings NEVER clip or collide
  // with the left pill or right caret even when V17 Monitor pill is expanded or the bar is narrowed.
  const barW = resolveBarWidth(view);
  const step = minimal ? 21 : (tightAccordion ? 24.5 : isAccordion ? 26.5 : 28);
  const fixedChrome = minimal
    ? (tightAccordion ? 196 : isAccordion ? 154 : 132)
    : (tightAccordion ? 290 : isAccordion ? 218 : 178);
  const maxRings = Math.max(2, Math.min(6, Math.floor((barW - fixedChrome) / step)));
  let items = allItems.slice(0, maxRings);
  if (selectedProvider && !items.some((item) => item.id === selectedProvider)) {
    const selectedItem = allItems.find((item) => item.id === selectedProvider);
    if (selectedItem) {
      items = [...items.slice(0, Math.max(0, maxRings - 1)), selectedItem];
    }
  }
  const ringsHtml = items.map(({ id, leftPct, reading }) => {
    const vis = providerVisual(id);
    const selected = selectedProvider === id;
    const empty = leftPct <= 0;
    const pctLabel = reading && reading.state === 'ok' ? `${leftPct}% left` : reading?.state ?? 'usage';
    return `<button type="button" class="v13-lite-ring${selected ? ' is-selected' : ''}${empty ? ' is-empty' : ''}" data-provider="${id}" style="--g-size:${size}px;--g-pct:${leftPct};--g-arc:${vis.color};" data-action="v13-open-usage-provider" data-value="${id}" aria-pressed="${selected}" title="${escapeHtml(`${vis.fullName} · ${pctLabel} — click for details`)}" aria-label="${escapeHtml(`${vis.fullName} usage: ${pctLabel}`)}">
      <span class="v13-lite-ring-track" aria-hidden="true"></span>
      <span class="v13-lite-ring-center" style="color:${vis.color};" aria-hidden="true">${vis.icon(iconSize)}</span>
    </button>`;
  }).join('');
  return `<div class="v13-rings-cluster" role="group" aria-label="Provider usage rings">${ringsHtml}</div>`;
}

function renderTimedClose(slide: 'news' | 'speeds', remainingPct = 56, size = 19): string {
  const r = 9.4;
  const c = 2 * Math.PI * r;
  const clamped = Math.max(0, Math.min(100, remainingPct));
  const dashOffset = c * (1 - clamped / 100);
  return `<button type="button" class="v13-timed-x" style="width:${size}px;height:${size}px;" data-action="v13-ambient-dismiss" data-value="${slide}" title="Dismiss slide" aria-label="Dismiss slide">
    <svg class="v13-timed-x-ring" viewBox="0 0 24 24" width="${size}" height="${size}" aria-hidden="true">
      <circle class="v13-timed-x-arc" cx="12" cy="12" r="${r}" fill="none" stroke="rgba(126, 142, 166, 0.62)" stroke-width="2.1" stroke-linecap="round" stroke-dasharray="${c.toFixed(2)}" stroke-dashoffset="${dashOffset.toFixed(2)}" transform="rotate(-90 12 12)"></circle>
    </svg>
    <span class="v13-timed-x-ico" aria-hidden="true">${V13_ICONS.closeSm}</span>
  </button>`;
}

function renderV13Wave(tone: 'green' | 'rose' | 'amber', level = 0.65): string {
  const clamped = Math.max(0.18, Math.min(1, Number.isFinite(level) ? level : 0.65));
  const weights = [0.55, 1.0, 0.78, 0.48];
  const bars = weights.map((w, i) => {
    const px = Math.max(4, Math.round(5 + clamped * w * 11));
    return `<i style="height:${px}px;animation-delay:-${i * 150}ms"></i>`;
  }).join('');
  return `<span class="v13-wave is-${tone}" aria-hidden="true">${bars}</span>`;
}

function renderSpinningCaret(view: View, isOpen: boolean): string {
  const rawDeg = view.caretSpinDeg;
  const deg = typeof rawDeg === 'number' && Number.isFinite(rawDeg)
    ? rawDeg
    : (isOpen ? 180 : 0);
  const label = isOpen ? 'Collapse card' : 'Expand card';
  return `<button type="button" class="v13-chev${isOpen ? ' is-open' : ''}" aria-expanded="${isOpen}" data-action="hd-toggle-expand" title="${isOpen ? 'Collapse drawer (Esc)' : 'Expand drawer'}" aria-label="${label}">
    <span class="v13-chev-svg" style="transform:rotate(${deg}deg)" aria-hidden="true">${V13_ICONS.chev}</span>
  </button>`;
}

/** Subtle hide-to-tray × control: tucks Mini into the system tray without quitting (global shortcut pops it right back out). */
function renderTrayHideButton(): string {
  return `<button type="button" class="v13-tray-hide" data-action="close" title="Hide to tray (shortcut pops it back out)" aria-label="Hide to tray">${V13_ICONS.closeSm}</button>`;
}

/** True when the resting top bar is currently showing the Master Shortcut slide (hides duplicate left nav pill). */
function isRestingHotkeySlide(view: View, surface: ResolvedBarSurface): boolean {
  if (view.v13SettingsOpen || view.v13ContextCard) return false;
  if (activeAgentSpeech(view) && !view.editorProtectsSurface) return false;
  if (resolveV13ActiveMode(view, surface) !== null) return false;
  if (surface.kind !== 'ticker') return false;
  return currentV13AmbientSlide(view) === 'hotkey';
}

/** Left-side pill navigation right beside the permanent color-matched Automater A logo.
 *  - V18 Telescoping Pill (`ambient-dock`): 3 pillars (`Control · Search · Monitor`) — Speak removed.
 *    Inactive icons hide inside the active pill (or compact idle chip) and shoot out in slot order on hover.
 *  - V17 Accordion Pill (`accordion-pill`): 4 pillars (`Control · Search · Speak · Monitor`) — always-visible
 *    monochrome slate capsule where only the hovered or active slot reveals color.
 */
function renderV18LeftPill(view: View, activeMode: V13DrawerTab | null, isExpanded: boolean): string {
  const ws = view.state.wingsuit;
  const includeSpeak = barLayoutIncludesSpeakPill(view);
  const attnCount = attentionBossDots(ws).length + (ws?.pendingConfirm ? 1 : 0);
  const hasAttention = attnCount > 0;
  const isWorking = isWingsuitWorking(view) || ws?.voicePhase === 'listening' || ws?.voicePhase === 'transcribing';
  const isRecording = view.state.phase === 'listening' || view.state.phase === 'transcribing';

  // When global dictation shortcut fires in V18 (Speak removed from menu), show a clean rose Speak pill beside rose A.
  if (!includeSpeak && activeMode === 'dictate') {
    return `<div class="v13-tp-wrap is-rose-hero" data-render-key="v13-left-pill" role="group" aria-label="Dictation active">
      <button type="button" class="v13-tp-it is-d is-active" aria-pressed="true" data-action="v13-nav-mode" data-value="dictate" title="${isRecording ? 'Speak active — click to stop' : 'Speak active — click to exit'}" aria-label="${isRecording ? 'Speak active — click to stop' : 'Speak active — click to exit'}">
        <span class="v13-tp-ico" aria-hidden="true">${V13_ICONS.micNav}</span><span class="v13-tp-lbl">Speak</span>
      </button>
    </div>`;
  }

  const mk = (
    id: V13DrawerTab,
    cls: string,
    icon: string,
    label: string,
    idleTitle: string,
    activeTitle: string,
    badge = 0,
    pip = false,
  ) => {
    const isAct = activeMode === id;
    const title = isAct ? activeTitle : idleTitle;
    return `<button type="button" class="v13-tp-it ${cls}${isAct ? ' is-active' : ''}" aria-pressed="${isAct}" data-action="v13-nav-mode" data-value="${id}" title="${escapeHtml(title)}" aria-label="${escapeHtml(title)}">
      <span class="v13-tp-ico" aria-hidden="true">${icon}</span><span class="v13-tp-lbl">${label}</span>${badge > 0 ? `<em class="v13-tp-cnt">${badge}</em>` : ''}${pip && !isAct ? '<i class="v13-tp-pip" aria-hidden="true"></i>' : ''}
    </button>`;
  };

  const itemsHtml = [
    mk('control', 'is-c', V13_ICONS.wsNav, 'Control', 'Control · Type or speak command', isWorking ? 'Control active — click to stop' : 'Control active — click to exit'),
    mk('search', 'is-s', V13_ICONS.searchNav, 'Search', 'Search chats, voice & AIs (Ctrl+K)', 'Search active — click to exit'),
    ...(includeSpeak
      ? [mk('dictate', 'is-d', V13_ICONS.micNav, 'Speak', 'Speak · Switch to dictation mode', isRecording ? 'Speak active — click to stop' : 'Speak active — click to exit')]
      : []),
    mk('alerts', 'is-a', V13_ICONS.monitorNav, 'Monitor', 'Monitor · Approvals, Usage, Speeds & Voice', 'Monitor active — click to exit', attnCount, hasAttention),
  ].join('');

  const variantCls = includeSpeak ? 'is-accordion' : 'is-telescoping';
  const idleCls = activeMode === null ? ' is-idle' : '';
  const idlePillStyle = view.state.settings.idlePillStyle ?? 'small-icons';
  const showColorBars = !includeSpeak && activeMode === null && !isExpanded && idlePillStyle === 'color-bars';
  const showIdleDots = !includeSpeak && activeMode === null && !isExpanded && idlePillStyle !== 'color-bars' && view.v13IdleTucked === true;
  const smallIconsCls = !includeSpeak && activeMode === null && !isExpanded && !showColorBars && !showIdleDots ? ' is-small-icons' : '';
  // When a mode is active (collapsed OR expanded), show the 2 inactive sibling icons briefly (~3.5s) then pull them back behind the active pill until hovered again.
  // When in Inline Settings (activeMode === null && isExpanded), keep all 3 subtle icons visible as quick exits.
  const keepSiblingsVisible = !includeSpeak && (
    (activeMode === null && isExpanded)
    || (activeMode !== null && view.v13SiblingsTucked !== true)
  );
  const expandedNavCls = keepSiblingsVisible ? ' is-expanded-nav' : '';
  const idleChip = showColorBars
    ? `<span class="v13-tp-idle" aria-hidden="true">${V13_ICONS.triSlits}${hasAttention ? '<i class="v13-tp-pip"></i>' : ''}</span>`
    : showIdleDots
      ? `<span class="v13-tp-idle is-dots" aria-hidden="true">${V13_ICONS.threeDots}${hasAttention ? '<i class="v13-tp-pip"></i>' : ''}</span>`
      : '';

  return `<div class="v13-tp-wrap ${variantCls}${idleCls}${expandedNavCls}${smallIconsCls}" data-render-key="v13-left-pill" role="group" aria-label="Mode controls">
    ${idleChip}${itemsHtml}
  </div>`;
}

/** 1. Left Brand + Left Pill Slot — Permanent Color-Matched Automater A + V18/V17 Pill (omits duplicate menu on Shortcut slide). */
export function renderV13LeftSlot(view: View, surface: ResolvedBarSurface): string {
  const speech = activeAgentSpeech(view);
  const activeMode = resolveV13ActiveMode(view, surface);
  const isExpanded = isV13SurfaceExpanded(view, surface);
  const hideNavPill = isRestingHotkeySlide(view, surface);
  const pillHtml = hideNavPill ? '' : renderV18LeftPill(view, activeMode, isExpanded);

  if (speech && !view.editorProtectsSurface) {
    return `<button type="button" class="v13-brand is-amber is-speaker" data-render-key="v13-brand" data-action="v13-talkback-stop" title="Click to silence spoken alert" aria-label="Silence spoken alert">${V13_ICONS.speakerLg}</button>${pillHtml}`;
  }

  let aColor = 'var(--v13-logo-info, #165eb3)';
  let toneCls = '';
  let aria = 'Cycle Mini mode';

  if (view.v13SettingsOpen) {
    if (resolveV13SettingsTab(view) === 'dev') {
      aColor = 'var(--v13-logo-amber, #ad720b)';
      toneCls = ' is-amber-a';
      aria = 'Developer Settings open';
    } else {
      aColor = 'var(--v13-logo-info, #165eb3)';
      toneCls = '';
      aria = 'Settings open';
    }
  } else if (activeMode === 'control') {
    aColor = 'var(--v13-logo-green, #0c855d)';
    toneCls = ' is-green';
    aria = 'Control active — click to cycle mode';
  } else if (activeMode === 'search') {
    aColor = 'var(--v13-logo-search, #2e78cf)';
    toneCls = ' is-pale-blue';
    aria = 'Search active — click to cycle mode';
  } else if (activeMode === 'dictate') {
    aColor = 'var(--v13-logo-rose, #ae223e)';
    toneCls = ' is-rose';
    aria = 'Dictation active — click to cycle mode';
  } else if (activeMode === 'alerts' || surface.kind === 'alert' || view.v13ContextCard?.kind === 'alert') {
    aColor = 'var(--v13-logo-amber, #ad720b)';
    toneCls = ' is-amber-a';
    aria = 'Monitor active — click to cycle mode';
  }

  const brandHtml = view.state.official
    ? `<button type="button" class="v13-brand is-hero-a${toneCls}" data-render-key="v13-brand" data-action="v13-mode-cycle" title="Click to cycle mode (Tab)" aria-label="${aria}">
        <span class="v13-hero-a-glyph" style="background:${aColor};" aria-hidden="true"></span>
      </button>`
    : `<button type="button" class="v13-brand is-community-mono${toneCls}" style="color:${aColor};" data-render-key="v13-brand" data-action="v13-mode-cycle" title="Click to cycle mode (Tab)" aria-label="${aria}">
        ${V13_ICONS.communityMono}
      </button>`;

  return `${brandHtml}${pillHtml}`;
}

/** Strip tone class for Option A v13 matching active mode / border color.
 *  Passive Monitor display (no pending approval/alert) stays calm resting edge (is-v13-info);
 *  active Search (Blue), Control/Live (Green), Dictate (Red), and Approval Alert (Amber) highlight the top bar only. */
export function resolveV13StripTone(view: View, surface: ResolvedBarSurface): string {
  if (view.v13SettingsOpen) {
    return resolveV13SettingsTab(view) === 'dev' ? 'is-v13-amber' : 'is-v13-info';
  }
  if (activeAgentSpeech(view) && !view.editorProtectsSurface) return 'is-v13-amber';
  if (view.v13ContextCard?.kind === 'alert') return 'is-v13-amber';
  if (view.v13ContextCard) return 'is-v13-info';
  const activeMode = resolveV13ActiveMode(view, surface);
  switch (activeMode) {
    case 'search': return 'is-v13-search';
    case 'control': return 'is-v13-green';
    case 'dictate': return 'is-v13-rose';
    case 'alerts': {
      const ws = view.state.wingsuit;
      const hasApproval = Boolean(ws && (ws.attentionAgents > 0 || ws.pendingConfirm || attentionBossDots(ws).length > 0));
      return (hasApproval || surface.kind === 'alert') ? 'is-v13-amber' : 'is-v13-info';
    }
    default:
      if (surface.kind === 'alert' || surface.kind === 'inline-error' || (surface.kind === 'setup' && surface.banner !== 'models')) {
        return 'is-v13-amber';
      }
      return 'is-v13-info';
  }
}

function renderHotkeyTogglerSlide(view: View): string {
  const { state } = view;
  // Every key and the active label are always here: `.v13-hk-row` in styles.css
  // drops the extras by the room the strip really has.
  const parts = shortcutParts(state.settings.hotkey);
  const keycaps = parts
    .map((p) => `<span class="v13-kcap">${escapeHtml(p)}</span>`)
    .join('<span class="v13-kplus">+</span>');
  const activeAction: DefaultHotkeyAction = state.settings.defaultHotkeyAction ?? 'dictate';
  const opt = (id: DefaultHotkeyAction, cls: string, icon: string, label: string) => {
    const on = activeAction === id;
    return `<button type="button" class="v13-hk-opt${on ? ` ${cls}` : ''}" aria-pressed="${on}" data-action="v13-set-default-hotkey" data-value="${id}" title="Set global hotkey default to ${label}" aria-label="Default hotkey: ${label}">
      ${icon}${on ? `<span class="v13-hk-lbl">${label}</span>` : ''}
    </button>`;
  };
  // Clean single-menu Shortcut slide: active default selector on the left, left-pointing arrow `←`, and shortcut keycaps on the right.
  return `<div class="v13-hk-row" data-render-key="v13-slide-hotkey">
    <div class="v13-hk-seg" role="group" aria-label="Master default hotkey action">
      ${opt('control', 'is-c-on', V13_ICONS.wsNav, 'Control')}
      ${opt('search', 'is-s-on', V13_ICONS.searchNav, 'Search')}
      ${opt('dictate', 'is-d-on', V13_ICONS.micNav, 'Dictate')}
    </div>
    <span class="v13-hk-arr" aria-hidden="true">←</span>
    <button type="button" class="v13-hk-keys" data-action="bar-popover-controls" title="Global shortcut ${escapeHtml(state.settings.hotkey)} — click to rebind in Settings" aria-label="Global hotkey ${escapeHtml(state.settings.hotkey)}">${keycaps}</button>
  </div>`;
}

function renderAmbientSlideCenter(view: View, slide: V13AmbientSlideKind): { html: string; key: string } {
  const { state } = view;
  const ws = state.wingsuit;

  switch (slide) {
    case 'alerts': {
      const attn = attentionBossDots(ws);
      const count = attn.length + (ws?.pendingConfirm ? 1 : 0);
      const top = attn[0];
      const text = ws?.pendingConfirm
        ? ws.pendingConfirm
        : top
          ? `${top.title}${top.prompt ? ` · ${top.prompt}` : ''}`
          : 'Approvals waiting';
      if (count > 0) {
        return {
          key: 'v13-slide-alerts',
          html: `<div class="v13-center is-alert" data-tauri-drag-region>
            <span class="v13-dot-a" aria-hidden="true"></span>
            <button type="button" class="v13-info-btn" data-action="v13-open-alerts-hub" title="${escapeHtml(text)}"><strong>${count} ${count === 1 ? 'alert' : 'alerts'}</strong> · ${escapeHtml(text)}</button>
          </div>`,
        };
      }
      break;
    }

    case 'usage': {
      const selected = view.v13ContextCard?.kind === 'usage-provider' ? view.v13ContextCard.provider : null;
      const rings = renderSixUsageRings(view, selected);
      if (rings) {
        return { key: 'v13-slide-usage', html: rings };
      }
      break;
    }

    case 'news': {
      const headlines = state.newsHeadlines ?? [];
      if (headlines.length > 0) {
        const idx = ((view.newsIndex ?? 0) % headlines.length + headlines.length) % headlines.length;
        const item = headlines[idx];
        return {
          key: 'v13-slide-news',
          html: `<div class="v13-center is-news" data-tauri-drag-region>
            <span class="v13-bare-ico" aria-hidden="true">${V13_ICONS.newsInline}</span>
            <button type="button" class="v13-info-btn" data-action="bar-ticker-news" data-index="${idx}" title="${escapeHtml(`${item.source}: ${item.title}`)}">${escapeHtml(item.title)}</button>
          </div>`,
        };
      }
      break;
    }

    case 'speeds': {
      const top = [...(state.modelSpeeds ?? [])]
        .filter((r) => typeof r.tokensPerSecond === 'number' && r.tokensPerSecond > 0)
        .sort((a, b) => (b.tokensPerSecond ?? 0) - (a.tokensPerSecond ?? 0))
        .slice(0, 3);
      if (top.length > 0) {
        const parts = top.map((r) => {
          const short = r.usageProviderId ? providerVisual(r.usageProviderId).shortName : r.provider;
          return `<strong>${Math.round(r.tokensPerSecond!)} t/s</strong> ${escapeHtml(short)}`;
        }).join(' <span class="v13-sep">·</span> ');
        return {
          key: 'v13-slide-speeds',
          html: `<div class="v13-center is-speeds" data-tauri-drag-region>
            <span class="v13-bare-ico is-amber" aria-hidden="true">${V13_ICONS.bolt}</span>
            <button type="button" class="v13-info-btn" data-action="v13-open-usage-speeds" title="View live model speeds &amp; quota">${parts}</button>
          </div>`,
        };
      }
      break;
    }

    case 'hotkey': {
      return {
        key: 'v13-slide-hotkey',
        html: renderHotkeyTogglerSlide(view),
      };
    }

    case 'last-ai': {
      const summaries = collectAiSummaries(view);
      if (summaries.length > 0) {
        const idx = ((view.v13LastAiIndex ?? 0) % summaries.length + summaries.length) % summaries.length;
        const latest = summaries[idx];
        return {
          key: 'v13-slide-last-ai',
          html: `<div class="v13-center is-last-ai" data-tauri-drag-region>
            <span class="v13-bare-ico" aria-hidden="true">${V13_ICONS.spark}</span>
            <button type="button" class="v13-info-btn" data-action="v13-open-alerts-hub" title="${escapeHtml(latest.text)}">${escapeHtml(latest.text)}</button>
          </div>`,
        };
      }
      break;
    }

    case 'jobs':
    default:
      break;
  }

  const dots = sortWatchtowerDots(ws?.bossDots ?? []);
  const activeCount = dots.length;
  const topDot = dots[0];
  const metaPills = `${renderPrivateModePill(state)}${renderPadArmedPill(state)}`;
  if (activeCount > 0 && topDot) {
    return {
      key: 'v13-slide-jobs',
      html: `<div class="v13-center" data-tauri-drag-region>
        <span class="v13-dot-g" aria-hidden="true"></span>
        <button type="button" class="v13-info-btn" data-action="v13-open-alerts-hub" title="${escapeHtml(`${activeCount} active · ${topDot.title}`)}"><strong>${activeCount} ${activeCount === 1 ? 'AI' : 'AIs'} active</strong> · ${escapeHtml(topDot.title)}</button>
        ${metaPills}
      </div>`,
    };
  }
  return {
    key: 'v13-slide-ready',
    html: `<div class="v13-center" data-tauri-drag-region>
      <span class="v13-dot-g is-idle" aria-hidden="true"></span>
      <button type="button" class="v13-info-btn" data-action="bar-mode-search" title="Click to search (Ctrl+K)"><strong>Ready</strong> · Ask or control</button>
      ${metaPills}
    </div>`,
  };
}

/** 2. Center Slot for Option A v13 strip across all active/ambient states. */
export function renderV13CenterSlot(view: View, surface: ResolvedBarSurface): { html: string; key: string; extra?: string } {
  const { state } = view;
  const ws = state.wingsuit;
  const activeMode = resolveV13ActiveMode(view, surface);

  if (view.v13SettingsOpen) {
    const sTab = resolveV13SettingsTab(view);
    return {
      key: `v13-settings-title-${sTab}`,
      html: `<div class="v13-center" data-tauri-drag-region>
        <span class="v13-info-txt"><strong>Settings</strong> · ${escapeHtml(inlineSettingsTabLabel(sTab))}</span>
      </div>`,
    };
  }

  // Speaking AI Alert preemption
  const speech = activeAgentSpeech(view);
  if (speech && !view.editorProtectsSurface) {
    return {
      key: 'v13-agent-speech',
      html: `<div class="v13-center is-speaking" data-tauri-drag-region>
        ${renderV13Wave('amber', 0.8)}
        <span class="v13-info-txt" title="${escapeHtml(speech.text)}">${escapeHtml(speech.text)}</span>
      </div>`,
    };
  }

  // Legacy popovers (Catch Pad, Watchtower, Clipboard, Flight Rack, Usage, Receipts)
  if (surface.kind === 'popover') {
    if (surface.popover === 'catch-pad') {
      return { key: 'v13-pop-pad', html: renderCatchPadHeader(view) };
    }
    return {
      key: `v13-pop-${surface.popover}`,
      html: `<div class="v13-center" data-tauri-drag-region>
        <button type="button" class="v13-info-btn" data-action="bar-mode-search" title="Search conversations (Ctrl+K)">Search or ask…</button>
        ${renderPrivateModePill(state)}${renderPadArmedPill(state)}
      </div>`,
    };
  }

  // Direct Context Expansion: Usage Ring selected
  if (view.v13ContextCard?.kind === 'usage-provider') {
    const rings = renderSixUsageRings(view, view.v13ContextCard.provider);
    if (rings) return { key: 'v13-ctx-usage', html: rings };
  }

  // Direct Context Expansion: News expanded
  if (view.v13ContextCard?.kind === 'news') {
    return renderAmbientSlideCenter(view, 'news');
  }

  // Direct Context Expansion: Alert expanded OR collapsed Live Alert preemption
  if (view.v13ContextCard?.kind === 'alert' || (surface.kind === 'alert' && !view.hdExpanded && !view.v13AlertsOpen)) {
    const alertSid = view.v13ContextCard?.kind === 'alert' ? view.v13ContextCard.sessionId : undefined;
    const attn = attentionBossDots(ws);
    const pagedDot = attn.length > 0
      ? attn[((view.v13AlertIndex ?? 0) % attn.length + attn.length) % attn.length]
      : undefined;
    const dot = (alertSid
      ? ws?.bossDots?.find((d) => d.sessionId === alertSid)
      : pagedDot) ?? bossAlertDot(ws);
    const title = dot ? dot.title : 'AI session waiting';
    const prompt = dot?.prompt?.trim() ?? '';
    return {
      key: 'v13-live-alert',
      html: `<div class="v13-center is-alert" data-tauri-drag-region>
        <span class="v13-dot-a" aria-hidden="true"></span>
        <button type="button" class="v13-info-btn" data-action="hd-toggle-expand" title="${escapeHtml(prompt ? `${title} · ${prompt}` : title)}"><strong>${escapeHtml(title)}</strong>${prompt ? ` · ${escapeHtml(prompt)}` : ''}</button>
      </div>`,
    };
  }

  // Active Search (collapsed or drawer Tab 1)
  if (activeMode === 'search') {
    const voiceListening = Boolean(view.searchVoiceActive);
    return {
      key: 'v13-search',
      html: `<div class="hd-search-inline${voiceListening ? ' is-voice-active' : ''}" data-render-key="v13-search-inline">
        ${voiceListening ? renderV13Wave('green', ws?.voiceLevel ?? 0.65) : ''}
        <input id="bar-search-input" class="hd-search-input" type="search" placeholder="${voiceListening ? 'Listening for search…' : 'Search chats, voice & AIs…'}" aria-label="Search chats, voice takes, and AIs" value="${escapeHtml(view.searchQuery ?? '')}" autocomplete="off" />
      </div>`,
    };
  }

  // Active Dictation (collapsed or drawer Tab 3)
  if (activeMode === 'dictate') {
    if (state.phase === 'listening' || state.phase === 'transcribing') {
      const recording = state.phase === 'listening';
      const spoken = liveWords(state);
      const fallback = state.errorMessage
        ? escapeHtml(errorSentence(state.errorMessage))
        : recording
          ? `Listening…<span class="v13-tabnum">${formatElapsed(state.elapsedMs)}</span>`
          : 'Finishing take…';
      return {
        key: `v13-dictate-${state.phase}`,
        html: `<div class="v13-center is-dictate" data-tauri-drag-region>
          ${recording ? renderV13Wave('rose', 0.72) : '<span class="v13-spin is-rose" aria-hidden="true"></span>'}
          <span class="v13-info-txt is-bright${spoken ? ' follows-speech' : ''}">${spoken || fallback}</span>
          ${renderPrivateModePill(state)}${renderPadArmedPill(state)}
          ${recording ? '<button type="button" class="v13-stop-pill is-rose" data-action="dictation-stop" title="Stop dictation" aria-label="Stop dictation">Stop</button>' : ''}
        </div>`,
      };
    }
    if (state.phase === 'error') {
      const err = errorSentence(state.errorMessage ?? 'take_failed');
      return {
        key: 'v13-dictate-error',
        html: `<div class="v13-center" role="alert" data-tauri-drag-region>
          <span class="v13-dot-a" aria-hidden="true"></span>
          <span class="v13-info-txt" title="${escapeHtml(err)}">${escapeHtml(err)}</span>
        </div>`,
      };
    }
    const take = state.lastResult;
    if (state.bar?.stage === 'done' && take) {
      const wordCount = take.text.trim() ? (take.text.trim().match(/\S+/gu)?.length ?? 0) : 0;
      const doneLabel = take.routedToPad
        ? 'Saved to Pad'
        : take.inserted
          ? `Pasted ${wordCount} ${wordCount === 1 ? 'word' : 'words'}`
          : 'Ready to copy';
      const copied = view.copiedFeedback === take.id || view.copiedFeedback === 'copy-last-take';
      const rail = state.bar.countdown && state.bar.countdown.totalMs > 0
        ? `<span class="hd-drain-rail" aria-hidden="true"><i style="animation-duration:${state.bar.countdown.totalMs}ms;animation-delay:-${Math.max(0, state.bar.countdown.totalMs - state.bar.countdown.leftMs)}ms"></i></span>`
        : '';
      return {
        key: 'v13-dictate-done',
        html: `<div class="v13-center" data-tauri-drag-region>
          <span class="v13-info-txt is-bright" title="${escapeHtml(take.text)}"><strong>${escapeHtml(doneLabel)}</strong></span>
          <button type="button" class="v13-mini-pill${copied ? ' is-copied' : ''}" data-action="copy-last-take" data-take="${escapeHtml(take.id)}">${copied ? 'Copied ✓' : 'Copy'}</button>
        </div>`,
        extra: rail,
      };
    }
    if (!view.dictateReadyMode && !view.hdExpanded && (view.dictationStarting || state.bar?.stage === 'press')) {
      return {
        key: 'v13-dictate-starting',
        html: `<div class="v13-center is-dictate" data-tauri-drag-region>
          <span class="v13-spin is-rose" aria-hidden="true"></span>
          <span class="v13-info-txt is-bright">Starting mic…</span>
          ${renderPrivateModePill(state)}${renderPadArmedPill(state)}
          <button type="button" class="v13-stop-pill is-rose" data-action="dictation-cancel" title="Cancel dictation" aria-label="Cancel dictation">Cancel</button>
        </div>`,
      };
    }
    return {
      key: 'v13-dictate-ready',
      html: `<div class="v13-center" data-tauri-drag-region>
        <button type="button" class="v13-info-btn" data-action="dictation-toggle"><strong>Dictate</strong> · Tap to start speaking</button>
        ${renderPrivateModePill(state)}${renderPadArmedPill(state)}
        <button type="button" class="v13-stop-pill is-start" data-action="dictation-toggle" title="Start dictation" aria-label="Start dictation">Start</button>
      </div>`,
    };
  }

  // Active Control (Live Mode, working, wingsuit-voice, wingsuit-input, or drawer Tab 2)
  if (activeMode === 'control') {
    const liveActive = Boolean(ws && ws.livePhase !== 'off');
    if (liveActive && ws) {
      const heard = ws.voiceTranscript?.trim();
      const liveWave = ws.livePhase === 'listening' || ws.livePhase === 'speaking';
      const label = ws.livePhase === 'connecting'
        ? 'Connecting live…'
        : ws.livePhase === 'speaking'
          ? (heard || 'Speaking…')
          : ws.livePhase === 'acting'
            ? currentWorkingStep(view)
            : (heard ? `“${heard}”` : 'Listening live…');
      return {
        key: `v13-live-${ws.livePhase}`,
        html: `<div class="v13-center is-live-run" data-tauri-drag-region>
          ${liveWave ? renderV13Wave('green', ws.livePhase === 'speaking' ? 0.85 : (ws.voiceLevel ?? 0.65)) : '<span class="v13-spin" aria-hidden="true"></span>'}
          <span class="v13-info-txt is-bright" title="${escapeHtml(label)}"><strong>${escapeHtml(label)}</strong></span>
        </div>`,
      };
    }
    if (ws && (ws.voicePhase === 'listening' || ws.voicePhase === 'transcribing')) {
      const listening = ws.voicePhase === 'listening';
      const heard = ws.voiceTranscript?.trim();
      const text = heard ? `“${heard}”` : listening ? 'Listening…' : 'Planning…';
      return {
        key: 'v13-ws-voice',
        html: `<div class="v13-center" data-tauri-drag-region>
          ${listening ? renderV13Wave('green', ws.voiceLevel ?? 0.68) : '<span class="v13-spin" aria-hidden="true"></span>'}
          <span class="v13-info-txt is-bright" title="${escapeHtml(text)}">${escapeHtml(text)}</span>
          <button type="button" class="v13-stop-pill is-green" data-action="wingsuit-voice-cancel" title="Cancel voice command">Stop</button>
        </div>`,
      };
    }
    if (isWingsuitWorking(view)) {
      const liveStep = currentWorkingStep(view);
      return {
        key: 'v13-working-step',
        html: `<div class="v13-center" data-tauri-drag-region>
          <span class="v13-spin" aria-hidden="true"></span>
          <span class="v13-info-txt is-bright" title="${escapeHtml(liveStep)}"><strong>${escapeHtml(liveStep)}</strong></span>
          <button type="button" class="v13-stop-pill is-green" data-action="wingsuit-stop" title="Stop Control run">Stop</button>
        </div>`,
      };
    }
    return {
      key: 'v13-ws-input',
      html: `<div class="hd-search-inline is-wingsuit-inline" data-render-key="hd-ws-inline">
        <input id="bar-ws-input" class="hd-search-input" type="text" placeholder="Ask Control to do something…" aria-label="Ask Control to do something" value="${escapeHtml(view.wingsuitDraft ?? '')}" autocomplete="off" />
      </div>`,
    };
  }

  // Active Alerts / Monitor (minimized rotates cleanly between Usage Rings & Status; expanded shows selected sub-tab)
  if (activeMode === 'alerts') {
    const filter = view.v13AlertsFilter ?? 'all';
    if (!view.hdExpanded) {
      const hasRings = state.usage.readings.length > 0;
      const slide = ((view.v13MonitorSlide ?? 0) % 2 + 2) % 2;
      if (hasRings && slide === 0) {
        const rings = renderSixUsageRings(view, null, true);
        if (rings) return { key: 'v13-monitor-rings', html: rings };
      }
    }
    if (view.hdExpanded && filter === 'usage-speeds') {
      const rings = renderSixUsageRings(view, null, true);
      if (rings) return { key: 'v13-alerts-rings', html: rings };
    }
    if (view.hdExpanded && filter === 'actions') {
      const dot = bossAlertDot(ws);
      if (dot) {
        return {
          key: 'v13-alerts-top-action',
          html: `<div class="v13-center" data-tauri-drag-region>
            <span class="v13-dot-a" aria-hidden="true"></span>
            <span class="v13-info-txt"><strong>${escapeHtml(dot.title)}</strong>${dot.prompt ? ` · ${escapeHtml(dot.prompt)}` : ''}</span>
          </div>`,
        };
      }
    }
    const attnCount = attentionBossDots(ws).length + (ws?.pendingConfirm ? 1 : 0);
    const aiCount = ws?.bossDots?.length ?? 0;
    const provCount = state.usage.readings.length;
    const summaryParts: string[] = [];
    if (attnCount > 0) summaryParts.push(`<strong>${attnCount} ${attnCount === 1 ? 'approval' : 'approvals'}</strong>`);
    else summaryParts.push('<strong>All clear</strong>');
    if (aiCount > 0) summaryParts.push(`${aiCount} ${aiCount === 1 ? 'AI' : 'AIs'}`);
    if (provCount > 0) summaryParts.push(`${provCount} providers`);
    return {
      key: 'v13-alerts-summary',
      html: `<div class="v13-center" data-tauri-drag-region>
        <span class="v13-dot-a" aria-hidden="true"></span>
        <span class="v13-info-txt">${summaryParts.join(' · ')}</span>
      </div>`,
    };
  }

  if (surface.kind === 'inline-error') {
    const msg = view.barInlineError ?? 'Something went wrong. Try again.';
    return {
      key: 'v13-error',
      html: `<div class="v13-center" role="alert" data-tauri-drag-region>
        <span class="v13-dot-a" aria-hidden="true"></span>
        <span class="v13-info-txt" title="${escapeHtml(msg)}">${escapeHtml(msg)}</span>
        <button type="button" class="hd-micro-x" data-action="bar-error-dismiss" aria-label="Dismiss error">×</button>
      </div>`,
    };
  }

  if (surface.kind === 'disclosure') {
    const pending = view.pendingWingsuitUtterance?.trim() || view.pendingWatchtowerReply?.reply?.trim();
    const label = state.wingsuit?.providerSpec === 'automater:fast' && state.official
      ? 'Share visible labels with Automater?'
      : pending
        ? `Allow Wingsuit for “${pending}”?`
        : 'Wingsuit sees screen when active';
    return {
      key: 'v13-disclosure',
      html: `<div class="v13-center" data-tauri-drag-region>
        <span class="v13-info-txt" title="${escapeHtml(label)}">${escapeHtml(label)}</span>
        <button type="button" class="v13-mini-pill is-azure" data-action="ws-accept-disclosure">Allow</button>
      </div>`,
    };
  }

  if (surface.kind === 'setup') {
    if (surface.banner === 'models') {
      const dl = state.models.files.some((f) => f.state === 'downloading');
      const pct = state.models.totalBytes > 0 ? Math.min(100, Math.round((state.models.doneBytes / state.models.totalBytes) * 100)) : 0;
      const label = dl
        ? `Downloading · ${pct}%`
        : state.models.paused
          ? `Paused · ${pct}%`
          : resolveBarWidth(view) < 350
            ? 'Voice'
            : 'Voice models';
      const fullTip = dl
        ? `Downloading models · ${pct}%`
        : state.models.paused
          ? `Model download paused · ${pct}%`
          : 'Download local speech models';
      return {
        key: 'v13-setup-models',
        html: `<div class="v13-center" data-tauri-drag-region>
          <span class="v13-info-txt" title="${escapeHtml(fullTip)}">${escapeHtml(label)}</span>
          <button type="button" class="v13-mini-pill is-azure" data-action="${dl ? 'models-pause' : 'download-start'}">${dl ? 'Pause' : state.models.paused ? 'Resume' : 'Download'}</button>
        </div>`,
      };
    }
    if (surface.banner === 'hotkey') {
      return {
        key: 'v13-setup-hotkey',
        html: `<div class="v13-center" data-tauri-drag-region>
          <span class="v13-dot-a" aria-hidden="true"></span>
          <span class="v13-info-txt">Hotkey refused</span>
          <button type="button" class="v13-gold-pill" data-action="bar-rebind-hotkey">Rebind</button>
        </div>`,
      };
    }
    return {
      key: 'v13-setup-owner',
      html: `<div class="v13-center" data-tauri-drag-region>
        <span class="v13-dot-a" aria-hidden="true"></span>
        <span class="v13-info-txt">Dictation held by ${escapeHtml(state.owner.ownerLabel ?? 'another app')}</span>
        <button type="button" class="v13-gold-pill" data-action="owner-takeover">Take over</button>
      </div>`,
    };
  }

  // Resting Ambient Info Cycle
  const slide = currentV13AmbientSlide(view);
  return renderAmbientSlideCenter(view, slide);
}

function resolveControlLiveAction(view: View): { action: string; liveActive: boolean; muted: boolean; tip: string } {
  const { state } = view;
  const ws = state.wingsuit;
  const liveActive = Boolean(ws && ws.livePhase !== 'off');
  const isHostedFast = Boolean(ws?.hosted && ws.providerSpec === 'automater:fast');
  const wantsHandsFree = ws?.liveVoiceMode === 'hands-free';
  const hostedDirectReady = Boolean(
    isHostedFast && !wantsHandsFree && ws?.hosted?.connected && ws.hosted.audioAllowed && (ws.hosted.credits ?? 0) >= 20,
  );
  if (liveActive) {
    return {
      action: 'wingsuit-toggle-live',
      liveActive: true,
      muted: false,
      tip: `End Live Mode${ws?.liveProviderLabel ? ` (${ws.liveProviderLabel})` : ''}`,
    };
  }
  if (ws?.localOnly) {
    return {
      action: 'wingsuit-toggle-live',
      liveActive: false,
      muted: true,
      tip: 'Switch Brain from Local-only in Settings to enable Live',
    };
  }
  const action = hostedDirectReady ? 'mini-hosted-direct' : 'wingsuit-toggle-live';
  const tip = ws?.liveEffectiveLabel
    ? `Go Live · ${ws.liveEffectiveLabel}`
    : 'Go Live (continuous hands-free voice)';
  return { action, liveActive: false, muted: false, tip };
}

function renderAmbientHoverPager(): string {
  return `<span class="v13-pager-pair v13-ambient-pager" role="group" aria-label="Browse messages and slides">
    <button type="button" class="v13-bare-arrow" data-action="v13-ambient-prev" title="Previous message or slide" aria-label="Previous message or slide">${V13_ICONS.chevL}</button>
    <button type="button" class="v13-bare-arrow" data-action="v13-ambient-next" title="Next message or slide" aria-label="Next message or slide">${V13_ICONS.chevR}</button>
  </span>`;
}

export function isQuestionDot(dot?: WingsuitAgentDot | null): boolean {
  if (!dot) return false;
  return dot.promptKind === 'question' || Boolean(dot.questions && dot.questions.length > 0);
}

function qaQuestionAnswer(view: View, sessionId: string, q: WingsuitQuestionItem): string {
  const custom = (view.v13QaCustom?.[sessionId]?.[q.id] ?? '').trim();
  const picked = view.v13QaAnswers?.[sessionId]?.[q.id] ?? [];
  if (q.multiSelect) {
    const all = [...picked];
    if (custom) all.push(custom);
    return all.join(', ');
  }
  return custom || picked[0] || '';
}

export function countQaAnswered(view: View, dot: WingsuitAgentDot): number {
  const qs = dot.questions ?? [];
  let n = 0;
  for (const q of qs) {
    if (qaQuestionAnswer(view, dot.sessionId, q)) n += 1;
  }
  return n;
}

export function buildQaAnswerPayload(view: View, dot: WingsuitAgentDot): QaQuestionAnswer[] {
  const qs = dot.questions ?? [];
  const out: QaQuestionAnswer[] = [];
  for (const q of qs) {
    const picked = (view.v13QaAnswers?.[dot.sessionId]?.[q.id] ?? []).filter((s) => s.trim().length > 0);
    const custom = (view.v13QaCustom?.[dot.sessionId]?.[q.id] ?? '').trim();
    if (picked.length === 0 && !custom) continue;
    out.push({
      questionId: q.id,
      questionText: q.question,
      selectedOptions: picked,
      customText: custom ? custom : null,
    });
  }
  return out;
}

export function formatQaSubmission(view: View, dot: WingsuitAgentDot): string {
  const qs = dot.questions ?? [];
  if (qs.length === 0) {
    return replyDraft(view, dot.sessionId).trim();
  }
  if (qs.length === 1) {
    return qaQuestionAnswer(view, dot.sessionId, qs[0]);
  }
  const lines: string[] = [];
  qs.forEach((q, idx) => {
    const ans = qaQuestionAnswer(view, dot.sessionId, q);
    if (!ans) return;
    const label = q.header?.trim() || `Q${idx + 1}`;
    lines.push(`${idx + 1}. ${label}: ${ans}`);
  });
  return lines.join('\n');
}

export function formatDotProviderName(provider: string | undefined): string {
  const raw = (provider ?? '').trim();
  if (!raw) return 'AI';
  switch (raw.toLowerCase()) {
    case 'claude':
    case 'claude-code':
      return 'Claude';
    case 'codex':
      return 'Codex';
    case 'antigravity':
    case 'antigravity-desktop':
    case 'agy':
      return 'Antigravity';
    case 'gemini':
      return 'Gemini';
    case 'grok-bot':
      return 'Grok Bot';
    case 'grok':
      return 'Grok';
    default:
      return raw.charAt(0).toUpperCase() + raw.slice(1);
  }
}

/** What was said about a reply to this AI, next to what it asks by now. */
function replyNoticeFor(view: View, dot: WingsuitAgentDot | undefined): View['v13ReplyNotice'] {
  const notice = view.v13ReplyNotice;
  if (!dot || notice?.sessionId !== dot.sessionId) return null;
  const ask = askOf(view.state.wingsuit, dot.sessionId);
  // "Open Claude and answer there" does not hold for a question that can be answered here.
  return ask && notice.askId === undefined ? null : noteBeside(ask, notice);
}

/** What was said about an answer to a question that is gone: nothing is left to press for this AI. */
function goneNotice(view: View, sessionId: string | undefined): View['v13ReplyNotice'] {
  const notice = view.v13ReplyNotice;
  return notice?.askId
    && notice.sessionId === sessionId
    && !attentionBossDots(view.state.wingsuit).some((dot) => dot.sessionId === sessionId)
    ? noteBeside(undefined, notice)
    : null;
}

/** An AI whose question can only be read and answered in its card. */
function asksInCard(view: View, dot: WingsuitAgentDot): boolean {
  return isQuestionDot(dot) || Boolean(askOf(view.state.wingsuit, dot.sessionId));
}

/** A question held open for Mini: all of it, and what answers it. */
function renderAskBody(view: View, dot: WingsuitAgentDot, ask: WingsuitAsk, inMonitorActions: boolean): string {
  const ai = askAi(ask);
  const busy = view.v13QaBusy === true;
  const notice = replyNoticeFor(view, dot);
  const said = busy ? 'Sending your answer…' : notice?.text ?? '';
  const actions = askButtons(ask, 'v13-ghost-pill', 'v13-gold-solid', busy);
  const bodyContent = `${renderAskText(ask, dot)}
    <input id="v13-alert-reply-input" data-render-key="v13-reply:${escapeHtml(dot.sessionId)}" class="v13-reply-input" type="text" autocomplete="off" placeholder="Or tell ${ai} what to do instead…" aria-label="Tell ${ai} what to do instead" data-session="${escapeHtml(dot.sessionId)}" data-ask="${escapeHtml(ask.askId)}" value="${escapeHtml(replyDraft(view, dot.sessionId))}" />
    ${said ? `<div class="v13-qa-notice${busy ? ' is-busy' : ''}" role="status" aria-live="polite">${escapeHtml(said)}</div>` : ''}`;
  return inMonitorActions
    ? `${bodyContent}<div class="v13-foot-actions is-end">${actions}</div>`
    : `<div class="v13-card-scroll">${bodyContent}</div>
      <div class="v13-card-foot">
        <button type="button" class="v13-lite-link" data-action="v13-open-alerts-hub">Open Monitor →</button>
        <div class="v13-foot-actions">${actions}</div>
      </div>`;
}

/** Splits an option `preview` string into a clean summary header line + preserved ASCII/layout body. */
export function splitOptionPreviewText(
  raw: string | null | undefined,
  fallbackLabel: string,
): { head: string; body: string } {
  const norm = (raw ?? '').replace(/\r\n?/g, '\n').trim();
  if (!norm) {
    return { head: fallbackLabel ? `Preview · ${fallbackLabel}` : 'Preview', body: 'No preview for this choice.' };
  }
  const dbl = norm.indexOf('\n\n');
  if (dbl > 0) {
    const firstBlock = norm.slice(0, dbl).trim();
    const restBlock = norm.slice(dbl + 2).replace(/^\n+/, '');
    if (!firstBlock.includes('\n') && firstBlock.length <= 96 && restBlock.trim().length > 0) {
      return { head: firstBlock, body: restBlock };
    }
  }
  return { head: fallbackLabel ? `Preview · ${fallbackLabel}` : 'Preview', body: norm };
}

/** True when the currently expanded Q&A card's active question includes side-by-side option previews. */
export function activeV13QuestionHasPreview(view: View): boolean {
  if (view.v13SettingsOpen) return false;
  const ws = view.state.wingsuit;
  if (ws?.pendingConfirm) return false;
  const ctx = view.v13ContextCard;
  let dot: WingsuitAgentDot | undefined;
  if (ctx?.kind === 'alert') {
    const attn = attentionBossDots(ws);
    dot = (ctx.sessionId ? attn.find((d) => d.sessionId === ctx.sessionId) : undefined) ?? attn[0] ?? bossAlertDot(ws);
  } else if (!ctx && (view.hdExpanded || view.barMode === 'wingsuit')) {
    if (resolveV13DrawerTab(view) === 'alerts' && (view.v13AlertsFilter ?? 'all') === 'actions') {
      dot = attentionBossDots(ws)[0];
    }
  }
  if (!isQuestionDot(dot) || !dot?.questions?.length) return false;
  const idx = Math.max(0, Math.min(view.v13QaIndex ?? 0, dot.questions.length - 1));
  return dot.questions[idx].options.some((o) => Boolean(o.preview?.trim()));
}

function renderQuestionCardBody(view: View, dot: WingsuitAgentDot, inMonitorActions: boolean): string {
  const qs = dot.questions ?? [];
  const total = qs.length;
  const provName = formatDotProviderName(dot.provider);
  if (total === 0) {
    const isBusy = view.v13QaBusy === true;
    const noticeText = isBusy
      ? `Sending reply to ${provName}…`
      : (view.v13QaNotice?.trim() || '');
    const noticeHtml = noticeText
      ? `<div class="v13-qa-notice${isBusy ? ' is-busy' : ''}" role="status" aria-live="polite">${escapeHtml(noticeText)}</div>`
      : '';
    return `<div class="v13-qa-wrap" data-render-key="v13-qa-wrap-${escapeHtml(dot.sessionId)}-free">
      <div class="v13-qa-scroll">
        <div class="v13-qa-prompt">${escapeHtml(dot.prompt || 'Waiting for your answer')}</div>
        <input id="v13-alert-reply-input" data-render-key="v13-reply:${escapeHtml(dot.sessionId)}" class="v13-reply-input" type="text" autocomplete="off" placeholder="Answer ${escapeHtml(provName)}…" aria-label="Answer ${escapeHtml(provName)}" data-session="${escapeHtml(dot.sessionId)}" value="${escapeHtml(replyDraft(view, dot.sessionId))}" />
        ${noticeHtml}
      </div>
      <div class="${inMonitorActions ? 'v13-qa-foot is-inline' : 'v13-card-foot v13-qa-foot'}">
        ${inMonitorActions ? '<span></span>' : '<button type="button" class="v13-lite-link" data-action="v13-open-alerts-hub">Open Monitor →</button>'}
        <div class="v13-foot-actions">
          <button type="button" class="v13-ghost-pill" data-action="v13-qa-skip" data-session="${escapeHtml(dot.sessionId)}"${isBusy ? ' disabled' : ''}>Skip</button>
          <button type="button" class="v13-gold-solid" data-action="v13-qa-submit" data-session="${escapeHtml(dot.sessionId)}"${isBusy ? ' disabled' : ''}>${isBusy ? 'Sending…' : 'Send Answer'}</button>
        </div>
      </div>
    </div>`;
  }

  const idx = Math.max(0, Math.min(view.v13QaIndex ?? 0, total - 1));
  const q = qs[idx];
  const picked = view.v13QaAnswers?.[dot.sessionId]?.[q.id] ?? [];
  const custom = view.v13QaCustom?.[dot.sessionId]?.[q.id] ?? '';
  const answeredCount = countQaAnswered(view, dot);

  const hasPreview = q.options.some((o) => Boolean(o.preview?.trim()));
  const activePreviewOpt = hasPreview
    ? (q.options.find((o) => picked.includes(o.label) && Boolean(o.preview?.trim()))
      ?? q.options.find((o) => Boolean(o.preview?.trim()))
      ?? q.options[0])
    : undefined;

  const letters = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ';
  const optsHtml = q.options.map((opt, oi) => {
    const selected = picked.includes(opt.label);
    const isPreviewActive = hasPreview && activePreviewOpt?.label === opt.label;
    const letter = letters[oi] ?? String(oi + 1);
    const recBadge = opt.recommended ? '<span class="v13-qa-rec">Recommended</span>' : '';
    const descHtml = opt.description
      ? `<span class="v13-qa-opt-desc">${escapeHtml(opt.description)}</span>`
      : '';
    const previewAttrs = hasPreview
      ? ` data-preview-label="${escapeHtml(opt.label)}" data-preview="${escapeHtml(opt.preview ?? '')}"`
      : '';
    return `<button type="button" class="v13-qa-opt${selected ? ' is-selected' : ''}${isPreviewActive ? ' is-preview-active' : ''}" aria-pressed="${selected}" data-action="v13-qa-pick" data-session="${escapeHtml(dot.sessionId)}" data-qid="${escapeHtml(q.id)}" data-value="${escapeHtml(opt.label)}"${previewAttrs}>
      <span class="v13-qa-letter${selected ? ' is-selected' : ''}" aria-hidden="true">${selected ? '✓' : letter}</span>
      <span class="v13-qa-opt-copy">
        <span class="v13-qa-opt-top"><strong>${escapeHtml(opt.label)}</strong>${recBadge}</span>
        ${descHtml}
      </span>
    </button>`;
  }).join('');

  const otherLetter = letters[q.options.length] ?? String(q.options.length + 1);
  const otherRow = `<div class="v13-qa-other${custom.trim() ? ' is-filled' : ''}">
    <span class="v13-qa-letter" aria-hidden="true">${otherLetter}</span>
    <input id="v13-qa-other-input" class="v13-qa-other-inp" type="text" autocomplete="off" placeholder="Something else…" aria-label="Custom answer for ${escapeHtml(q.header || 'question')}" data-session="${escapeHtml(dot.sessionId)}" data-qid="${escapeHtml(q.id)}" value="${escapeHtml(custom)}" />
  </div>`;

  const choicesBlock = hasPreview && activePreviewOpt
    ? (() => {
        const splitPrev = splitOptionPreviewText(activePreviewOpt.preview, activePreviewOpt.label);
        return `<div class="v13-qa-split" data-qa-default-label="${escapeHtml(activePreviewOpt.label)}" data-qa-default-preview="${escapeHtml(activePreviewOpt.preview ?? '')}">
          <div class="v13-qa-opts" role="group" aria-label="Answer choices">${optsHtml}${otherRow}</div>
          <aside class="v13-qa-preview-pane" data-qa-preview-pane aria-label="Preview: ${escapeHtml(activePreviewOpt.label)}">
            <div class="v13-qa-preview-head" data-qa-preview-head>${escapeHtml(splitPrev.head)}</div>
            <pre class="v13-qa-preview-pre" data-qa-preview-body>${escapeHtml(splitPrev.body)}</pre>
          </aside>
        </div>`;
      })()
    : `<div class="v13-qa-opts" role="group" aria-label="Answer choices">${optsHtml}${otherRow}</div>`;

  const topicChip = `<div class="v13-qa-meta-row">
    <div class="v13-qa-badges">
      ${!inMonitorActions ? `<span class="v13-amber-badge">${escapeHtml(`${provName} · Needs input`)}</span>` : ''}
      ${q.header ? `<span class="v13-qa-topic">${escapeHtml(q.header)}</span>` : ''}
    </div>
    ${q.multiSelect ? '<span class="v13-qa-hint">Select all that apply</span>' : ''}
  </div>`;

  const pagerHtml = total > 1
    ? `<div class="v13-qa-pager" role="group" aria-label="Question ${idx + 1} of ${total}">
        <button type="button" class="v13-qa-nav" data-action="v13-qa-prev" data-session="${escapeHtml(dot.sessionId)}"${idx === 0 ? ' disabled' : ''} aria-label="Previous question">${V13_ICONS.chevL}</button>
        <span class="v13-qa-count">${idx + 1} of ${total}</span>
        <button type="button" class="v13-qa-nav" data-action="v13-qa-next" data-session="${escapeHtml(dot.sessionId)}"${idx >= total - 1 ? ' disabled' : ''} aria-label="Next question">${V13_ICONS.chevR}</button>
      </div>`
    : (inMonitorActions
      ? '<span class="v13-qa-hint">Needs your input</span>'
      : '<button type="button" class="v13-lite-link" data-action="v13-open-alerts-hub">Open Monitor →</button>');

  const isBusy = view.v13QaBusy === true;
  const noticeText = isBusy
    ? `Sending answers to ${provName}…`
    : (view.v13QaNotice?.trim() || replyNoticeFor(view, dot)?.text || '');
  const noticeHtml = noticeText
    ? `<div class="v13-qa-notice${isBusy ? ' is-busy' : ''}" role="status" aria-live="polite">${escapeHtml(noticeText)}</div>`
    : '';

  const needsMore = total > 1 && answeredCount > 0 && answeredCount < total;
  const primaryAction = needsMore ? 'v13-qa-next-unanswered' : 'v13-qa-submit';
  const primaryLabel = isBusy
    ? 'Sending…'
    : needsMore
      ? `Next (${answeredCount}/${total}) →`
      : total > 1
        ? (answeredCount > 0 ? `Submit (${answeredCount}/${total})` : 'Submit')
        : 'Send Answer';
  const primaryDisabled = isBusy || (!needsMore && answeredCount === 0);

  return `<div class="v13-qa-wrap${hasPreview ? ' is-split' : ''}" data-render-key="v13-qa-wrap-${escapeHtml(dot.sessionId)}-${idx}">
    <div class="v13-qa-scroll" data-render-key="v13-qa-scroll-${escapeHtml(dot.sessionId)}-${idx}">
      ${topicChip}
      <div class="v13-qa-prompt">${escapeHtml(q.question)}</div>
      ${choicesBlock}
      ${askHurry(askOf(view.state.wingsuit, dot.sessionId))}
      ${noticeHtml}
    </div>
    <div class="${inMonitorActions ? 'v13-qa-foot is-inline' : 'v13-card-foot v13-qa-foot'}">
      ${pagerHtml}
      <div class="v13-foot-actions">
        <button type="button" class="v13-ghost-pill" data-action="v13-qa-skip" data-session="${escapeHtml(dot.sessionId)}"${isBusy ? ' disabled' : ''}>Skip</button>
        <button type="button" class="v13-gold-solid" data-action="${primaryAction}" data-session="${escapeHtml(dot.sessionId)}"${primaryDisabled ? ' disabled' : ''}>${escapeHtml(primaryLabel)}</button>
      </div>
    </div>
  </div>`;
}

/** 3. Right Controls Cluster — Control [Live]+[Mic] or Search [Mic] + Hover ‹ › on ALL idle/alert/message states + Timed × + Spinning Caret + Hide-to-tray ×. */
export function renderV13RightControls(view: View, surface: ResolvedBarSurface): string {
  const isOpen = isV13SurfaceExpanded(view, surface);
  const caret = renderSpinningCaret(view, isOpen);
  const hideBtn = renderTrayHideButton();
  const activeMode = resolveV13ActiveMode(view, surface);
  const ws = view.state.wingsuit;

  if (view.v13SettingsOpen) {
    return `<div class="hd-controls v13-ctrls" data-render-key="v13-controls" role="toolbar" aria-label="Settings controls">
      ${caret}${hideBtn}
    </div>`;
  }

  // Expanded AI News Context Card -> [‹ ›] [timed ×] [⌃] [×]
  if (view.v13ContextCard?.kind === 'news') {
    const pager = `<span class="v13-pager-pair" role="group" aria-label="Browse news headlines">
      <button type="button" class="v13-bare-arrow" data-action="v13-news-prev" title="Previous headline" aria-label="Previous headline">${V13_ICONS.chevL}</button>
      <button type="button" class="v13-bare-arrow" data-action="v13-news-next" title="Next headline" aria-label="Next headline">${V13_ICONS.chevR}</button>
    </span>`;
    return `<div class="hd-controls v13-ctrls" data-render-key="v13-controls" role="toolbar" aria-label="News controls">
      ${pager}${renderTimedClose('news', view.v13AmbientProgress ?? 46)}${caret}${hideBtn}
    </div>`;
  }

  // Speaking AI Alert -> hover [‹ ›] + [⌄] + [×] so you can browse past spoken alerts too
  if (activeAgentSpeech(view) && !view.editorProtectsSurface) {
    return `<div class="hd-controls v13-ctrls" data-render-key="v13-controls" role="toolbar" aria-label="Alert speech controls">
      ${renderAmbientHoverPager()}${caret}${hideBtn}
    </div>`;
  }

  // Live Approval Alert (collapsed preemption or Direct Alert Inspect card) -> hover [‹ ›] + [Approve] + [⌄/⌃] + [×]
  if (view.v13ContextCard?.kind === 'alert' || (surface.kind === 'alert' && !view.hdExpanded && !view.v13AlertsOpen)) {
    const alertSid = view.v13ContextCard?.kind === 'alert' ? view.v13ContextCard.sessionId : undefined;
    const attn = attentionBossDots(ws);
    const pagedDot = attn.length > 0
      ? attn[((view.v13AlertIndex ?? 0) % attn.length + attn.length) % attn.length]
      : undefined;
    const dot = (alertSid
      ? ws?.bossDots?.find((d) => d.sessionId === alertSid)
      : pagedDot) ?? bossAlertDot(ws);
    const approveBtn = ws?.pendingConfirm
      ? '<button type="button" class="v13-gold-pill" data-action="wingsuit-confirm">Approve</button>'
      : dot && (asksInCard(view, dot) || goneNotice(view, dot.sessionId))
        ? (view.v13ContextCard?.kind === 'alert'
          ? ''
          : `<button type="button" class="v13-gold-pill" data-action="v13-open-alert-card" data-session="${escapeHtml(dot.sessionId)}">${(dot.questions?.length ?? 0) > 1 ? `Answer ${dot.questions!.length}` : 'Answer'}</button>`)
        : dot
          ? `<button type="button" class="v13-gold-pill" data-action="watchtower-quick-reply" data-session="${escapeHtml(dot.sessionId)}" data-value="Approve">Approve</button>`
          : '';
    const hoverPager = view.v13ContextCard ? '' : renderAmbientHoverPager();
    return `<div class="hd-controls v13-ctrls" data-render-key="v13-controls" role="toolbar" aria-label="Alert controls">
      ${hoverPager}${approveBtn}${caret}${hideBtn}
    </div>`;
  }

  // Control active -> red pulsing [● Live] only while live; hover ⚙ shortcut left of mic; crisp mic + caret + hide
  if (activeMode === 'control') {
    const live = resolveControlLiveAction(view);
    const wsListening = ws?.voicePhase === 'listening' || ws?.voicePhase === 'transcribing';
    const topLiveBtn = live.liveActive
      ? `<button type="button" class="v13-top-live is-live" aria-pressed="true" data-action="${live.action}" title="${escapeHtml(live.tip)}" aria-label="End Live Mode"><i class="v13-live-dot" aria-hidden="true"></i><span>Live</span></button>`
      : '';
    const hoverCog = !live.liveActive
      ? `<button type="button" class="v13-hover-cog" data-action="bar-popover-controls" title="Open Settings" aria-label="Open Settings">${V13_ICONS.gear}</button>`
      : '';
    const micBtn = `<button type="button" class="v13-input-mic is-green${wsListening ? ' is-listening' : ''}" data-action="wingsuit-voice-toggle" aria-pressed="${wsListening}" title="${wsListening ? 'Stop voice command' : 'Speak command to Control'}" aria-label="${wsListening ? 'Stop voice command' : 'Speak command to Control'}">${V13_ICONS.micInput}</button>`;
    return `<div class="hd-controls v13-ctrls" data-render-key="v13-controls" role="toolbar" aria-label="Control controls">
      ${topLiveBtn}${hoverCog}${micBtn}${caret}${hideBtn}
    </div>`;
  }

  // Search active -> hover ⚙ shortcut directly to the left of the bare microphone button + caret + hide
  if (activeMode === 'search') {
    const voiceListening = Boolean(view.searchVoiceActive);
    const hoverCog = `<button type="button" class="v13-hover-cog" data-action="bar-popover-controls" title="Open Settings" aria-label="Open Settings">${V13_ICONS.gearSolid}</button>`;
    const inputMic = `<button type="button" class="v13-input-mic${voiceListening ? ' is-listening' : ''}" data-action="search-voice-toggle" aria-pressed="${voiceListening}" title="${voiceListening ? 'Stop voice search' : 'Speak to search — pastes and searches automatically'}" aria-label="${voiceListening ? 'Stop voice search' : 'Speak to search'}">${V13_ICONS.micInput}</button>`;
    return `<div class="hd-controls v13-ctrls" data-render-key="v13-controls" role="toolbar" aria-label="Search controls">
      ${hoverCog}${inputMic}${caret}${hideBtn}
    </div>`;
  }

  // Minimized Monitor -> hover ‹ › arrows flip between Usage Rings & Status while staying minimized
  if (activeMode === 'alerts' && !isOpen) {
    const hoverPager = (view.state.usage.readings.length > 0) ? renderAmbientHoverPager() : '';
    return `<div class="hd-controls v13-ctrls" data-render-key="v13-controls" role="toolbar" aria-label="Monitor controls">
      ${hoverPager}${caret}${hideBtn}
    </div>`;
  }

  // Resting / Idle ambient rotation -> subtle hover ‹ › arrows on ALL slides + optional timed × on News/Speeds + caret + hide
  let ambientPager = '';
  let timedX = '';
  if (activeMode === null && !view.v13ContextCard && surface.kind === 'ticker') {
    ambientPager = renderAmbientHoverPager();
    const slide = currentV13AmbientSlide(view);
    if (slide === 'news' || slide === 'speeds') {
      timedX = renderTimedClose(slide, view.v13AmbientProgress ?? 56);
    }
  }

  return `<div class="hd-controls v13-ctrls" data-render-key="v13-controls" role="toolbar" aria-label="Mini controls">
    ${ambientPager}${timedX}${caret}${hideBtn}
  </div>`;
}

/** 4. Band 2 — Direct Context Expansions ("Expand What You're Looking At" · Matching 10px Big ×). */
export function renderV13ContextCard(view: View): string {
  const ctx = view.v13ContextCard;
  if (!ctx) return '';
  const { state } = view;

  if (ctx.kind === 'usage-provider') {
    const vis = providerVisual(ctx.provider);
    const reading = state.usage.readings.find((r) => r.provider === ctx.provider);
    const speed = state.official && !state.wingsuit?.localOnly
      ? matchSpeedRowForProvider(state.modelSpeeds, ctx.provider)
      : undefined;
    const spdParts: string[] = [];
    if (speed && typeof speed.tokensPerSecond === 'number' && speed.tokensPerSecond > 0) {
      spdParts.push(`${Math.round(speed.tokensPerSecond)} t/s`);
    }
    const ttft = formatFirstTokenSec(speed?.firstTokenMs);
    if (ttft) spdParts.push(ttft);
    const speedBadge = spdParts.length > 0
      ? `<span class="v13-spd-badge">${escapeHtml(spdParts.join(' · '))}</span>`
      : '';

    const subParts: string[] = [];
    if (reading?.plan) subParts.push(reading.plan);
    if (reading?.emailMasked) subParts.push(reading.emailMasked);
    if (reading?.checkedAt) {
      const ago = shortAgeCompact(reading.checkedAt, view.now);
      subParts.push(ago === 'now' ? 'Updated just now' : `Updated ${ago} ago`);
    } else {
      subParts.push(state.official ? 'From Automater Lite' : 'Shared local cache');
    }

    let bodyHtml = '';
    if (!reading || reading.state === 'checking') {
      bodyHtml = '<div class="v13-empty">Checking live quota…</div>';
    } else if (reading.state === 'needs-lite') {
      bodyHtml = renderLiteUsageBridgeCard(state);
    } else if (reading.state === 'signin') {
      bodyHtml = `<div class="v13-empty">Sign in again in ${escapeHtml(vis.fullName)} to refresh quota.</div>`;
    } else if (reading.state === 'unavailable') {
      bodyHtml = '<div class="v13-empty">Quota reading unavailable on this device.</div>';
    } else if (reading.windows.length === 0) {
      bodyHtml = '<div class="v13-empty">No active quota windows reported yet.</div>';
    } else {
      const meters = reading.windows.map((w) => {
        const leftPct = Math.max(0, Math.min(100, 100 - Math.round(w.usedPercent)));
        const reset = formatResetCountdown(w.resetsAt, view.now);
        const barColor = leftPct <= 15 ? '#f43f5e' : leftPct <= 30 ? '#f59e0b' : vis.color;
        return `<div class="v13-meter">
          <div class="v13-meter-top">
            <strong>${escapeHtml(w.label)}</strong>
            <span>${leftPct}% left${reset ? ` · ${escapeHtml(reset)}` : ''}</span>
          </div>
          <div class="v13-meter-bar" aria-hidden="true"><i style="width:${leftPct}%;background:${barColor};"></i></div>
        </div>`;
      }).join('');
      bodyHtml = `<div class="v13-meter-list">${meters}</div>`;
    }

    const liteLink = state.official && !state.settings.hideLitePreview
      ? '<button type="button" class="v13-lite-link" data-action="bar-lite-portal" data-tab="usage">Open in Lite ↗</button>'
      : '';

    return `<section class="v13-card is-provider" style="--v13-prov-rgb:${vis.tintRgb};" role="region" aria-label="${escapeHtml(vis.fullName)} usage details" data-render-key="v13-ctx-provider-${ctx.provider}">
      <div class="v13-card-head">
        <div class="v13-card-title-wrap">
          <span class="v13-prov-mark" data-provider="${ctx.provider}" style="color:${vis.color};" aria-hidden="true">${vis.icon(22)}</span>
          <div class="v13-prov-copy">
            <div class="v13-card-title-row">
              <strong class="v13-card-title">${escapeHtml(reading?.label || vis.fullName)}</strong>
              ${speedBadge}
            </div>
            <div class="v13-card-sub">${escapeHtml(subParts.join(' · '))}</div>
          </div>
        </div>
        <button type="button" class="v13-big-x" data-action="v13-context-close" title="Close (Esc)" aria-label="Close provider card">${V13_ICONS.closeBig}</button>
      </div>
      <div class="v13-card-scroll">${bodyHtml}</div>
      <div class="v13-card-foot">
        <div class="v13-foot-tools">
          <button type="button" class="v13-util-btn" data-action="v13-usage-speeds-refresh">${V13_ICONS.refresh}<span>Refresh usage</span></button>
          ${renderThemeCircleBtn(view)}
        </div>
        ${liteLink}
      </div>
    </section>`;
  }

  if (ctx.kind === 'alert') {
    const ws = state.wingsuit;
    const attn = attentionBossDots(ws);
    const isPendingConfirm = Boolean(ws?.pendingConfirm);
    const gone = isPendingConfirm ? null : goneNotice(view, ctx.sessionId);
    if (gone) {
      return `<section class="v13-card is-amber" role="region" aria-label="What became of your answer" data-render-key="v13-ctx-alert">
        <div class="v13-card-head">
          <strong class="v13-card-title">${escapeHtml(ws?.bossDots.find((d) => d.sessionId === ctx.sessionId)?.title ?? 'Your answer')}</strong>
          <button type="button" class="v13-big-x" data-action="v13-context-close" title="Close (Esc)" aria-label="Close">${V13_ICONS.closeBig}</button>
        </div>
        <div class="v13-qa-notice" role="status" aria-live="polite">${escapeHtml(gone.text)}</div>
      </section>`;
    }
    const dot = (ctx.sessionId ? attn.find((d) => d.sessionId === ctx.sessionId) : undefined) ?? attn[0] ?? bossAlertDot(ws);
    const ask = isPendingConfirm ? undefined : askOf(ws, dot?.sessionId);
    const title = isPendingConfirm ? (ws?.goal?.trim() || 'Control Safety Check') : (dot?.title || 'AI Approval');
    const providerName = isPendingConfirm ? 'Control' : formatDotProviderName(dot?.provider);
    const queueIdx = dot ? Math.max(1, attn.findIndex((d) => d.sessionId === dot.sessionId) + 1) : 1;
    const queueTotal = Math.max(1, attn.length + (isPendingConfirm ? 1 : 0));
    const isQa = !isPendingConfirm && isQuestionDot(dot);
    const badge = isQa
      ? `${providerName} · Needs input`
      : `${providerName} · ${queueIdx}/${queueTotal}`;
    const multiAiSwitcher = !isPendingConfirm && attn.length > 1
      ? `<span class="v13-alert-switcher" role="group" aria-label="Switch waiting AI (${queueIdx} of ${attn.length})">
          <button type="button" class="v13-qa-nav is-xs" data-action="v13-alert-prev" title="Previous waiting AI" aria-label="Previous waiting AI">${V13_ICONS.chevL}</button>
          <span class="v13-qa-count">${queueIdx}/${attn.length}</span>
          <button type="button" class="v13-qa-nav is-xs" data-action="v13-alert-next" title="Next waiting AI" aria-label="Next waiting AI">${V13_ICONS.chevR}</button>
        </span>`
      : '';
    const headActions = `<div class="v13-card-head-end">${multiAiSwitcher}<button type="button" class="v13-big-x" data-action="v13-context-close" title="Close (Esc)" aria-label="Close ${isQa ? 'question' : 'alert'} card">${V13_ICONS.closeBig}</button></div>`;
    if (isQa && dot) {
      return `<section class="v13-card is-amber is-qa" role="region" aria-label="Answer ${escapeHtml(providerName)} question" data-render-key="v13-ctx-alert">
        <div class="v13-card-head">
          <div class="v13-card-title-wrap">
            <span class="v13-dot-a" aria-hidden="true"></span>
            <strong class="v13-card-title" title="${escapeHtml(title)}">${escapeHtml(title)}</strong>
          </div>
          ${headActions}
        </div>
        ${renderQuestionCardBody(view, dot, false)}
      </section>`;
    }
    if (ask && dot) {
      return `<section class="v13-card is-amber" role="region" aria-label="What ${escapeHtml(providerName)} asks" data-render-key="v13-ctx-alert">
        <div class="v13-card-head">
          <div class="v13-card-title-wrap">
            <span class="v13-dot-a" aria-hidden="true"></span>
            <strong class="v13-card-title" title="${escapeHtml(title)}">${escapeHtml(title)}</strong>
            <span class="v13-amber-badge">${escapeHtml(badge)}</span>
          </div>
          ${headActions}
        </div>
        ${renderAskBody(view, dot, ask, false)}
      </section>`;
    }
    const cmdText = isPendingConfirm
      ? ws!.pendingConfirm!
      : (dot?.prompt?.trim() || 'Approval required to continue');
    const subline = isPendingConfirm
      ? 'Pause before sensitive action'
      : `${dot?.workspace || dot?.title || 'Active session'} · Needs approval to continue`;
    const sessionId = dot?.sessionId ?? '';
    const notice = isPendingConfirm ? null : replyNoticeFor(view, dot);

    return `<section class="v13-card is-amber" role="region" aria-label="Inspect AI alert" data-render-key="v13-ctx-alert">
      <div class="v13-card-head">
        <div class="v13-card-title-wrap">
          <span class="v13-dot-a" aria-hidden="true"></span>
          <strong class="v13-card-title">${escapeHtml(title)}</strong>
          <span class="v13-amber-badge">${escapeHtml(badge)}</span>
        </div>
        ${headActions}
      </div>
      <div class="v13-card-scroll">
        <div class="v13-cmd-code">${escapeHtml(cmdText)}<small>${escapeHtml(subline)}</small></div>
        ${renderAccessibilityOffer(ws)}
        ${!isPendingConfirm && sessionId
          ? `<input id="v13-alert-reply-input" data-render-key="v13-reply:${escapeHtml(sessionId)}" class="v13-reply-input" type="text" autocomplete="off" placeholder="Reply to ${escapeHtml(providerName)} instead of approving…" aria-label="Reply to ${escapeHtml(providerName)}" data-session="${escapeHtml(sessionId)}" value="${escapeHtml(replyDraft(view, sessionId))}" />`
          : ''}
        ${notice ? `<div class="v13-qa-notice" role="status" aria-live="polite">${escapeHtml(notice.text)}</div>` : ''}
      </div>
      <div class="v13-card-foot">
        <button type="button" class="v13-lite-link" data-action="v13-open-alerts-hub">Open Monitor →</button>
        <div class="v13-foot-actions">
          ${isPendingConfirm
            ? '<button type="button" class="v13-ghost-pill" data-action="wingsuit-reject">Deny</button><button type="button" class="v13-gold-solid" data-action="wingsuit-confirm">Approve</button>'
            : sessionId
              ? `<button type="button" class="v13-ghost-pill" data-action="watchtower-quick-reply" data-session="${escapeHtml(sessionId)}" data-value="Deny">Deny</button><button type="button" class="v13-gold-solid" data-action="watchtower-quick-reply" data-session="${escapeHtml(sessionId)}" data-value="Approve">Approve</button>`
              : ''}
        </div>
      </div>
    </section>`;
  }

  // Direct Context Expansion: AI News & Releases Feed
  const headlines = state.newsHeadlines ?? [];
  const rowsHtml = headlines.length > 0
    ? headlines.slice(0, 5).map((item, idx) => `<button type="button" class="v13-news-item" data-action="bar-ticker-news" data-index="${idx}">
        <span class="v13-news-meta"><b>${escapeHtml(item.source)}</b><span>${escapeHtml(item.ageLabel || '')}</span></span>
        <span class="v13-news-hl">${escapeHtml(item.title)}</span>
      </button>`).join('')
    : '<div class="v13-empty">No headlines loaded yet.</div>';

  const allIntelLink = state.official && !state.settings.hideLitePreview
    ? '<button type="button" class="v13-lite-link" data-action="bar-lite-portal" data-tab="home">All intel ↗</button>'
    : '';

  return `<section class="v13-card" role="region" aria-label="AI News and Releases" data-render-key="v13-ctx-news">
    <div class="v13-card-head">
      <div class="v13-prov-copy">
        <strong class="v13-card-title">AI News &amp; Releases</strong>
        <div class="v13-card-sub">Click any story to open in browser</div>
      </div>
      <button type="button" class="v13-big-x" data-action="v13-context-close" title="Close (Esc)" aria-label="Close news feed">${V13_ICONS.closeBig}</button>
    </div>
    <div class="v13-card-scroll"><div class="v13-news-list">${rowsHtml}</div></div>
    <div class="v13-card-foot">
      <div class="v13-foot-tools">
        <button type="button" class="v13-util-btn" data-action="v13-news-refresh">${V13_ICONS.refresh}<span>Refresh feed</span></button>
        ${renderThemeCircleBtn(view)}
      </div>
      ${allIntelLink}
    </div>
  </section>`;
}

/**
 * Promoted Section Sub-Menu Header — Top bar pill IS the primary navigation when expanded
 * (Control · Search · Monitor stay visible in the hat bar), so the top row of the flush
 * drawer body directly hosts each section's own sub-menu or primary switcher beside Big ×.
 */
function renderDrawerSubnavHeader(view: View, activeTab: V13DrawerTab, alertCount: number): string {
  const { state } = view;
  let leftHtml = '';

  if (activeTab === 'alerts') {
    const filter: V13AlertsFilter = view.v13AlertsFilter ?? 'all';
    const subFilterBtn = (id: V13AlertsFilter, label: string) => {
      const on = filter === id;
      return `<button type="button" class="v13-fpill${on ? ' is-active-a' : ''}" aria-pressed="${on}" data-action="v13-alerts-filter" data-value="${id}">${escapeHtml(label)}</button>`;
    };
    leftHtml = `<div class="v13-subnav-pills" role="group" aria-label="Monitor sections">
      ${subFilterBtn('all', 'All')}
      ${subFilterBtn('actions', alertCount > 0 ? `Actions (${alertCount})` : 'Actions')}
      ${subFilterBtn('usage-speeds', 'Usage & Speeds')}
      ${subFilterBtn('voice', 'Voice')}
      ${subFilterBtn('news', 'News')}
    </div>`;
  } else if (activeTab === 'control') {
    // Guide has no button of its own here, so neither is lit until one is picked.
    const activeMode = normalizeHorizonMode(state.wingsuit?.mode);
    const cueArrows = `<span class="v13-mode-cue" aria-hidden="true">
      <span class="v13-mode-stack"><span>Select</span><span>Mode</span></span>
      <svg class="v13-cue-arr is-right" width="11" height="11" viewBox="0 0 12 12" fill="none"><path d="M2 6h7.5M6.8 3.2L9.6 6 6.8 8.8" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/></svg>
    </span>`;
    leftHtml = `${cueArrows}<div class="v13-seg v13-subnav-seg" role="group" aria-label="Control execution mode">
      <button type="button" class="v13-seg-btn${activeMode === 'background' ? ' is-active-g' : ''}" aria-pressed="${activeMode === 'background'}" data-action="wingsuit-mode" data-value="background"><span class="v13-seg-two"><b>Background</b><small>One app</small></span></button>
      <button type="button" class="v13-seg-btn${activeMode === 'drive' ? ' is-active-g' : ''}" aria-pressed="${activeMode === 'drive'}" data-action="wingsuit-mode" data-value="drive"><span class="v13-seg-two"><b>Drive</b><small>Full desktop</small></span></button>
    </div>`;
  } else if (activeTab === 'search') {
    const activeFilter: HorizonSearchFilter = view.searchFilter ?? 'all';
    const recency = view.v13SearchRecency ?? '7d';
    const filters: readonly { id: HorizonSearchFilter; label: string }[] = [
      { id: 'all', label: 'All' },
      { id: 'chats', label: 'Chats' },
      { id: 'voice', label: 'Voice' },
      { id: 'ais', label: 'AIs' },
    ];
    const filterPills = filters.map(({ id, label }) => {
      const active = activeFilter === id;
      return `<button type="button" class="v13-fpill${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="bar-search-filter" data-value="${id}">${label}</button>`;
    }).join('');
    leftHtml = `<div class="v13-subnav-pills" role="group" aria-label="Search scope">
      ${filterPills}
      <button type="button" class="v13-fpill is-recency" data-action="v13-search-recency" title="Toggle search timeframe">${recency === '7d' ? 'Last 7d ▾' : 'All time ▾'}</button>
    </div>`;
  } else {
    // Speak (V17 Accordion Pill)
    const activeLens = resolveEffectiveLens(state);
    const lenses: readonly { id: VoiceLens; label: string }[] = [
      { id: 'raw', label: 'Raw' },
      { id: 'clean', label: 'Clean' },
      { id: 'bullets', label: 'Bullets' },
      { id: 'email', label: 'Email' },
    ];
    const lensButtons = lenses.map(({ id, label }) => {
      const on = activeLens === id;
      return `<button type="button" class="v13-seg-btn${on ? ' is-active-r' : ''}" aria-pressed="${on}" data-action="voice-lens" data-value="${id}">${label}</button>`;
    }).join('');
    leftHtml = `<div class="v13-seg is-4 v13-subnav-seg" role="group" aria-label="Voice format lens">${lensButtons}</div>`;
  }

  return `<div class="v13-tabs-head v13-subnav-head${activeTab === 'control' ? ' is-control-mode' : ''}">
    ${leftHtml}
    <button type="button" class="v13-big-x is-nav-x" data-action="v13-drawer-close" title="Close drawer (Esc)" aria-label="Close drawer">${V13_ICONS.closeBig}</button>
  </div>`;
}

function renderThemeCircleBtn(view: View): string {
  const isLight = view.themePref === 'light';
  const tip = isLight ? 'Switch to Dark mode' : 'Switch to Light mode';
  return `<button type="button" class="v13-theme-circ" data-action="v13-toggle-theme" title="${tip}" aria-label="${tip}">${V13_ICONS.themeCircle}</button>`;
}

function renderDrawerFooterTools(view: View, soundLabel: string): string {
  const soundOn = view.state.settings.audioAlerts !== false;
  return `<div class="v13-foot-tools">
    <button type="button" class="v13-util-btn${soundOn ? '' : ' is-muted'}" aria-pressed="${soundOn}" data-action="toggle-audio-alerts" title="${soundOn ? 'Mute audio alerts' : 'Unmute audio alerts'}">${soundOn ? V13_ICONS.speaker : V13_ICONS.speakerOff}<span>${escapeHtml(soundOn ? soundLabel : 'Muted')}</span></button>
    <button type="button" class="v13-util-btn${view.settingsWindowOpen || view.v13SettingsOpen ? ' is-active' : ''}" data-action="bar-popover-controls" title="Open Mini Settings" aria-label="Open Mini Settings">${V13_ICONS.gear}<span>Settings</span></button>
    ${renderThemeCircleBtn(view)}
  </div>`;
}

function renderDrawerSearchPeek(view: View, peek: SearchChatPreview): string {
  const query = (view.searchQuery ?? '').trim();
  const copied = view.copiedFeedback === `chat-preview:${peek.sessionId}`;
  const copiedThread = view.copiedFeedback === `chat-thread:${peek.sessionId}`;
  const messages: SearchPeekMessage[] = peek.messages && peek.messages.length > 0
    ? peek.messages
    : [{ role: 'assistant', label: peek.providerLabel || 'Chat', text: peek.snippet, meta: 'Matched snippet', matched: true }];
  const bubbles = messages.map((m) => `<div class="hd-peek-msg is-${m.role}${m.matched ? ' is-matched' : ''}">
    <div class="hd-peek-msg-head"><span class="hd-peek-role">${escapeHtml(m.label)}</span>${m.meta ? `<span class="hd-peek-meta">${escapeHtml(m.meta)}</span>` : ''}</div>
    <p class="hd-peek-text">${highlightMatches(m.text, query)}</p>
  </div>`).join('');
  const primary = view.state.official
    ? `<button type="button" class="v13-util-btn is-blue" data-action="bar-search-open-lite" data-session="${escapeHtml(peek.sessionId)}">Open in Lite ↗</button>`
    : `<button type="button" class="v13-util-btn is-blue" data-action="bar-search-copy-thread" data-session="${escapeHtml(peek.sessionId)}">${copiedThread ? 'Copied thread ✓' : 'Copy full thread'}</button>`;

  return `<div class="v13-peek-wrap" data-render-key="v13-search-peek">
    <div class="hd-peek-head">
      <button type="button" class="hd-peek-back" data-action="bar-search-preview-back">‹ Back</button>
      <strong class="hd-peek-title" title="${escapeHtml(peek.title)}">${escapeHtml(peek.title)}</strong>
      ${peek.age ? `<span class="hd-peek-age">${escapeHtml(peek.age)}</span>` : ''}
    </div>
    <div class="hd-peek-body">${bubbles}</div>
    <div class="v13-card-foot">
      <button type="button" class="v13-util-btn" data-action="bar-search-preview-copy">${V13_ICONS.copy}<span>${copied ? 'Copied ✓' : 'Copy reply'}</span></button>
      ${primary}
    </div>
  </div>`;
}

function resolveProviderIdFromHint(hint?: string | null): UsageProviderId | null {
  const norm = (hint ?? '').trim().toLowerCase();
  if (!norm) return null;
  if (norm.includes('grok-bot') || norm.includes('grok bot') || norm.includes('grokbot')) return 'grok-bot';
  if (norm.includes('grok') || norm.includes('xai')) return 'grok';
  if (norm.includes('claude') || norm.includes('anthropic')) return 'claude';
  if (norm.includes('codex') || norm.includes('openai')) return 'codex';
  if (norm.includes('kimi') || norm.includes('moonshot')) return 'kimi';
  if (norm.includes('antigravity') || norm.includes('gemini') || norm === 'agy') return 'antigravity';
  if (norm.includes('zai') || norm.includes('z.ai') || norm.includes('zhipu')) return 'zai';
  return null;
}

function renderLiteSearchMark(kind: string, providerHint?: string | null, sessionId?: string | null): { html: string; provId: UsageProviderId | null } {
  const provId = resolveProviderIdFromHint(providerHint) ?? resolveProviderIdFromHint(sessionId);
  if (provId) {
    const vis = providerVisual(provId);
    const monoCls = provId === 'codex' || provId === 'grok' ? ' is-mono' : '';
    return {
      provId,
      html: `<span class="v13-hit-prov${monoCls}" data-provider="${provId}" style="color:${vis.color};" aria-hidden="true">${vis.icon(14)}</span>`,
    };
  }
  if (kind === 'take' || kind === 'agent') {
    return { provId: null, html: `<span class="v13-hit-prov is-take" aria-hidden="true">${V13_ICONS.mic}</span>` };
  }
  if (kind === 'ai') {
    return { provId: null, html: `<span class="v13-hit-prov is-ai" aria-hidden="true">${V13_ICONS.spark}</span>` };
  }
  return { provId: null, html: `<span class="v13-hit-prov is-chat" aria-hidden="true">${V13_ICONS.chat}</span>` };
}

function stripLeadingProviderPrefix(subtitle: string, providerLabel?: string): string {
  const trimmed = subtitle.trim();
  if (!trimmed || !providerLabel) return trimmed;
  const escaped = providerLabel.trim().replace(/[.*+?^${}()|[\]\\]/gu, '\\$&');
  return trimmed.replace(new RegExp(`^${escaped}\\s*[·•\\-]\\s*`, 'iu'), '').trim() || trimmed;
}

/** Tab 1 — Search (Lite Blue): Automater Lite 1:1 Conversation Rows (provider mark + title + time, indented 2-line snippet) */
function renderTabSearch(view: View): string {
  const peek = view.searchPeek ?? view.searchChatPreview;
  if (peek) {
    return renderDrawerSearchPeek(view, peek);
  }
  const query = (view.searchQuery ?? '').trim();
  const activeFilter: HorizonSearchFilter = view.searchFilter ?? 'all';

  let listHtml = '';
  if (query) {
    const filtered = filterSearchHits(view.searchResults ?? [], activeFilter);
    const visible = filtered.slice(0, 4);
    const selected = Math.max(0, Math.min(view.searchSelected ?? 0, Math.max(0, visible.length - 1)));
    const rows = visible.length > 0
      ? visible.map((hit, idx) => {
        const active = idx === selected;
        const providerLabel = 'providerLabel' in hit ? hit.providerLabel : undefined;
        const sessionId = 'sessionId' in hit ? hit.sessionId : undefined;
        const { html: markHtml, provId } = renderLiteSearchMark(hit.kind, providerLabel, sessionId);
        const snippet = provId ? stripLeadingProviderPrefix(hit.subtitle, providerLabel) : hit.subtitle;
        return `<button type="button" role="option" class="v13-hit-row${active ? ' is-active' : ''}" aria-selected="${active}" data-action="bar-search-select" data-index="${idx}">
          <span class="v13-hit-head">
            ${markHtml}
            <span class="v13-hit-title">${highlightMatches(hit.title, query)}</span>
            ${hit.age ? `<small class="v13-hit-age">${escapeHtml(hit.age)}</small>` : ''}
          </span>
          ${snippet ? `<p class="v13-hit-snippet">${highlightMatches(snippet, query)}</p>` : ''}
        </button>`;
      }).join('')
      : `<div class="v13-empty">No ${activeFilter === 'all' ? 'matching results' : activeFilter} for “${escapeHtml(query)}”</div>`;
    const askRow = `<button type="button" class="v13-ask-row" data-action="bar-search-wingsuit">
      <span class="v13-ask-copy"><span class="v13-ask-ico" aria-hidden="true">${V13_ICONS.ws}</span><span>Ask Control about <strong>“${escapeHtml(query)}”</strong></span></span>
      <span class="v13-kcap">Shift ↵</span>
    </button>`;
    listHtml = `<div class="v13-hist-list is-lite-results" role="listbox" aria-label="Search matches">${rows}</div>${askRow}`;
  } else {
    const recentChats = (view.chats?.hits ?? []).slice(0, 4);
    const recentTakes = collectDictationHistory(view).slice(0, 4);
    const activeDots = sortWatchtowerDots(view.state.wingsuit?.bossDots ?? []).slice(0, 4);
    const history = view.v13SearchHistory ?? [];
    if (activeFilter === 'voice') {
      if (recentTakes.length > 0) {
        const rows = recentTakes.map((t) => {
          const age = shortAgeCompact(t.at, view.now);
          return `<button type="button" class="v13-hit-row" data-action="copy" data-take="${escapeHtml(t.id)}">
            <span class="v13-hit-head">
              ${renderLiteSearchMark('take').html}
              <span class="v13-hit-title">${escapeHtml(t.text)}</span>
              ${age ? `<small class="v13-hit-age">${escapeHtml(age)}</small>` : ''}
            </span>
          </button>`;
        }).join('');
        listHtml = `<div class="v13-hist-list is-lite-results" role="list" aria-label="Recent voice takes">${rows}</div>`;
      } else {
        listHtml = '<div class="v13-empty">No recent voice takes yet.</div>';
      }
    } else if (activeFilter === 'ais') {
      if (activeDots.length > 0) {
        const rows = activeDots.map((dot) => `<button type="button" class="v13-hit-row" data-action="v13-open-alerts-hub">
          <span class="v13-hit-head">
            ${renderLiteSearchMark('ai', dot.provider, dot.sessionId).html}
            <span class="v13-hit-title">${escapeHtml(dot.title)}</span>
            <small class="v13-hit-age">${escapeHtml(dot.state)}</small>
          </span>
          ${dot.prompt ? `<p class="v13-hit-snippet">${escapeHtml(dot.prompt)}</p>` : ''}
        </button>`).join('');
        listHtml = `<div class="v13-hist-list is-lite-results" role="list" aria-label="Active AI sessions">${rows}</div>`;
      } else {
        listHtml = '<div class="v13-empty">No active AI sessions detected right now.</div>';
      }
    } else if (recentChats.length > 0) {
      const rows = recentChats.map((chat) => {
        const { html: markHtml } = renderLiteSearchMark('chat', chat.providerLabel, chat.provider);
        const age = shortAgeCompact(chat.lastAt, view.now);
        const snippet = (chat.ask ?? '').trim();
        return `<button type="button" class="v13-hit-row is-recent-chat" data-action="v13-recent-chat-open" data-session="${escapeHtml(chat.sessionId)}" data-value="${escapeHtml(chat.title)}">
          <span class="v13-hit-head">
            ${markHtml}
            <span class="v13-hit-title">${escapeHtml(chat.title || 'Untitled session')}</span>
            ${age ? `<small class="v13-hit-age">${escapeHtml(age)}</small>` : ''}
          </span>
          ${snippet ? `<p class="v13-hit-snippet">${escapeHtml(snippet)}</p>` : ''}
        </button>`;
      }).join('');
      listHtml = `<div class="v13-hist-list is-lite-results" role="list" aria-label="Recent conversations">${rows}</div>`;
    } else if (view.chats?.loading || view.state.chats?.indexing) {
      listHtml = '<div class="v13-empty">Loading local AI conversations…</div>';
    } else if (history.length > 0) {
      const rows = history.slice(0, 4).map((item) => {
        const age = shortAgeCompact(new Date(item.atMs).toISOString(), view.now);
        return `<button type="button" class="v13-hist-row" data-action="v13-search-history-pick" data-value="${escapeHtml(item.query)}">
          <span class="v13-hist-ico" aria-hidden="true">${V13_ICONS.clock}</span>
          <span class="v13-hist-tx">${escapeHtml(item.query)}</span>
          ${age ? `<small>${escapeHtml(age)}</small>` : ''}
        </button>`;
      }).join('');
      listHtml = `<div class="v13-hist-list is-lite-results" role="list" aria-label="Recent searches">${rows}</div>`;
    } else {
      listHtml = '<div class="v13-empty">No local conversations found yet. <button type="button" class="v13-set-btn" data-action="chats-refresh">Refresh</button></div>';
    }
  }

  const totalChats = (view.state.chats?.totalSessions || 0) || (view.chats?.hits?.length ?? 0);
  const footSummary = query
    ? (() => {
      const count = filterSearchHits(view.searchResults ?? [], activeFilter).length;
      return count === 1 ? '1 match' : `${count} matches`;
    })()
    : activeFilter === 'voice'
      ? `${collectDictationHistory(view).length} takes`
      : activeFilter === 'ais'
        ? `${view.state.wingsuit?.bossDots?.length ?? 0} active AIs`
        : totalChats > 0
          ? `${totalChats.toLocaleString()} conversations`
          : 'Type to search';

  return `${listHtml}
    <div class="v13-card-foot">
      ${renderDrawerFooterTools(view, 'Sound')}
      <span class="v13-foot-hint">${escapeHtml(footSummary)}</span>
    </div>`;
}

/** What Control works in, in a picture and in words: one app, or the whole desktop. */
function renderControlStage(view: View): string {
  const ws = view.state.wingsuit;
  const oneApp = ws?.targetScope === 'private-app';
  const frame = view.v13ControlPreview?.source === (oneApp ? 'app' : 'screen') ? view.v13ControlPreview : null;
  const name = oneApp ? frame?.targetLabel || boundAppDisplayName(view.state) : null;
  const why = view.v13ControlPreviewError;
  const shot = frame
    ? `<img class="v13-stage-img" src="${escapeHtml(frame.dataUrl)}" alt="Picture of ${escapeHtml(name ?? 'your desktop')}" draggable="false" />`
    : `<span class="v13-stage-none">${escapeHtml(why ? errorSentence(why) : 'One moment…')}</span>`;
  const button = (label: string, value: 'on' | 'off', help: string): string =>
    `<button type="button" class="v13-stage-change" data-action="wingsuit-choose-app" data-value="${value}" title="${help}">${label}</button>`;
  let says = '<strong>Everything you see</strong>';
  if (oneApp && ws.choosingApp) {
    says = `<strong>Click the window you want</strong>${name ? button('Keep', 'off', `Stay in ${escapeHtml(name)}`) : ''}`;
  } else if (oneApp) {
    // An older look can keep Drive to one app, and there "Change" does nothing.
    const change = name && normalizeHorizonMode(ws.mode) === 'background';
    says = `<strong title="${escapeHtml(name ?? '')}">${escapeHtml(name ?? 'No app yet')}</strong>${change ? button('Change', 'on', 'Work in another app') : ''}`;
  }
  return `<div class="v13-stage" data-render-key="v13-control-stage">
    <div class="v13-stage-shot">${shot}</div>
    <div class="v13-stage-says"><em><i class="v13-stage-dot" aria-hidden="true"></i>${oneApp ? 'One app' : 'Full desktop'}</em>${says}</div>
  </div>`;
}

/** Tab 2 — Control (Emerald): Background | Drive + what it works in + Go Live + Live Timeline / Recent Run */
function renderTabControl(view: View): string {
  const { state } = view;
  const ws = state.wingsuit;
  const activeMode = normalizeHorizonMode(ws?.mode);
  const liveActive = Boolean(ws && ws.livePhase !== 'off');
  const isHostedFast = Boolean(ws?.hosted && ws.providerSpec === 'automater:fast');
  const wantsHandsFree = ws?.liveVoiceMode === 'hands-free';
  const hostedDirectReady = Boolean(
    isHostedFast && !wantsHandsFree && ws?.hosted?.connected && ws.hosted.audioAllowed && (ws.hosted.credits ?? 0) >= 20,
  );
  const liveAction = liveActive ? 'wingsuit-toggle-live' : (hostedDirectReady ? 'mini-hosted-direct' : 'wingsuit-toggle-live');

  const liveBtn = (() => {
    if (ws?.localOnly && !liveActive) {
      return '<button type="button" class="v13-emerald-solid is-muted" data-action="wingsuit-toggle-live" title="Switch Brain from Local-only in Settings to enable Live"><span>Go Live</span><span class="v13-cta-arr" aria-hidden="true">→</span></button>';
    }
    if (isHostedFast && !ws?.hosted?.connected && !liveActive) {
      return '<button type="button" class="v13-emerald-solid" data-action="bar-popover-controls" data-tab="wingsuit" title="Sign in with email code for included Automater Fast credits"><span>Free credits</span><span class="v13-cta-arr" aria-hidden="true">→</span></button>';
    }
    const tip = ws?.liveEffectiveLabel
      ? `Start Live Mode · ${ws.liveEffectiveLabel}`
      : 'Start Live Mode';
    return `<button type="button" class="v13-emerald-solid" data-action="${liveAction}" title="${escapeHtml(tip)}"><span>Go Live</span><span class="v13-cta-arr" aria-hidden="true">→</span></button>`;
  })();

  const reply = activeWingsuitReply(view);
  const replyCopied = reply ? view.copiedFeedback === `ws-reply:${reply.id}` : false;
  const replyBanner = reply
    ? `<div class="hd-inline-reply${reply.tone === 'warn' ? ' is-warn' : ''}" role="status">
        <span class="hd-inline-reply-text" title="${escapeHtml(reply.text)}">${escapeHtml(reply.text)}</span>
        <div class="hd-inline-reply-actions">
          ${reply.copyable ? `<button type="button" class="v13-copy-tag${replyCopied ? ' is-copied' : ''}" data-action="bar-wingsuit-reply-copy" data-value="${escapeHtml(reply.id)}">${replyCopied ? 'Copied' : 'Copy'}</button>` : ''}
          <button type="button" class="hd-micro-x" data-action="bar-wingsuit-reply-dismiss" data-value="${escapeHtml(reply.id)}" aria-label="Dismiss notice">×</button>
        </div>
      </div>`
    : '';

  const liveErrorBanner = ws?.liveError
    ? `<div class="hd-inline-reply is-warn" role="status">
        <span class="hd-inline-reply-text" title="${escapeHtml(errorSentence(ws.liveError))}">${escapeHtml(errorSentence(ws.liveError))}</span>
      </div>`
    : '';

  const working = isWingsuitWorking(view);
  const confirmGate = ws?.pendingConfirm
    ? `<div class="v13-live-gate">
        <span>${escapeHtml(ws.pendingConfirm)}</span>
        <div class="v13-foot-actions">
          <button type="button" class="v13-ghost-pill is-xs" data-action="wingsuit-reject">Deny</button>
          <button type="button" class="v13-gold-solid is-xs" data-action="wingsuit-confirm">Allow</button>
        </div>
      </div>${renderAccessibilityOffer(ws)}`
    : '';
  let timelineHtml = '';
  if (liveActive && ws) {
    const providerTag = ws.liveProviderLabel || ws.liveEffectiveLabel || 'Live Mode';
    const phaseLabel = ws.livePhase === 'connecting'
      ? 'Connecting live voice…'
      : ws.livePhase === 'speaking'
        ? 'Speaking — interrupt anytime'
        : ws.livePhase === 'acting'
          ? currentWorkingStep(view)
          : 'Listening — speak naturally (Esc ×2 stop)';
    const transcript = ws.voiceTranscript?.trim();
    timelineHtml = `<div class="v13-live-panel" data-render-key="v13-live-panel">
      <div class="v13-card-head">
        <span class="v13-live-badge"><i class="v13-live-dot" aria-hidden="true"></i><strong>${escapeHtml(providerTag)}</strong></span>
        <button type="button" class="v13-stop-pill" data-action="wingsuit-toggle-live"><span class="v13-stop-sq" aria-hidden="true"></span><span>End Live</span></button>
      </div>
      <div class="v13-live-status">
        ${ws.livePhase === 'listening' || ws.livePhase === 'speaking' ? renderV13Wave('green', ws.livePhase === 'speaking' ? 0.85 : (ws.voiceLevel ?? 0.65)) : '<span class="v13-spin" aria-hidden="true"></span>'}
        <span>${escapeHtml(phaseLabel)}</span>
      </div>
      ${transcript ? `<div class="v13-live-transcript">“${escapeHtml(transcript)}”</div>` : ''}
      ${confirmGate}
    </div>`;
  } else if (working) {
    const steps = resolveHorizonSteps(view)
      .filter((step) => !(confirmGate && step.status === 'gated'))
      .slice(-5);
    const title = currentWorkingTitle(view);
    const items = steps.map((step) => {
      const node = step.status === 'done'
        ? `<span class="v13-node is-done" aria-hidden="true">${V13_ICONS.check}</span>`
        : step.status === 'working'
          ? '<span class="v13-node is-work" aria-hidden="true"></span>'
          : step.status === 'gated'
            ? '<span class="v13-node is-gate" aria-hidden="true"></span>'
            : '<span class="v13-node is-pend" aria-hidden="true"></span>';
      const right = step.status === 'done' && typeof step.durationMs === 'number'
        ? `<span class="v13-smeta">${(step.durationMs / 1000).toFixed(1)} s</span>`
        : step.status === 'working'
          ? '<span class="v13-smeta is-g">working</span>'
          : step.status === 'gated'
            ? '<span class="v13-smeta is-a">asks first</span>'
            : '';
      return `<li class="v13-step is-${step.status}">${node}<span class="v13-stxt">${escapeHtml(step.label)}</span>${right}</li>`;
    }).join('');
    timelineHtml = `<div class="v13-now-box" data-render-key="v13-now-box">
      <div class="v13-card-head">
        <strong class="v13-now-heading" title="${escapeHtml(title)}">${escapeHtml(title)}</strong>
        <button type="button" class="v13-stop-pill" data-action="wingsuit-stop"><span class="v13-stop-sq" aria-hidden="true"></span><span>Stop</span></button>
      </div>
      <ol class="v13-steps">${items}</ol>
      ${confirmGate}
    </div>`;
  } else {
    const activeLiveMode: WingsuitLiveVoiceMode = ws?.liveVoiceMode ?? 'auto';
    const liveModes: readonly { id: WingsuitLiveVoiceMode; label: string }[] = [
      { id: 'auto', label: isHostedFast ? 'Direct' : 'Auto' },
      { id: 'gemini-live', label: 'Gemini' },
      { id: 'openai-realtime', label: 'GPT' },
      { id: 'hands-free', label: 'Hands-Free' },
    ];
    const activeIdx = Math.max(0, liveModes.findIndex((m) => m.id === activeLiveMode));
    const currentEngine = liveModes[activeIdx] ?? liveModes[0];
    const nextEngine = liveModes[(activeIdx + 1) % liveModes.length] ?? liveModes[0];
    const engineChip = !ws?.localOnly
      ? ` · <button type="button" class="v13-eng-chip" data-action="wingsuit-live-voice-mode-btn" data-value="${nextEngine.id}" title="Live engine: ${escapeHtml(currentEngine.label)} — click to switch to ${escapeHtml(nextEngine.label)}" aria-label="Switch live voice engine (${escapeHtml(currentEngine.label)})">${escapeHtml(currentEngine.label)} ▾</button>`
      : '';
    const latest = ws?.recentTasks?.[0];
    const recentBlock = latest
      ? `<div class="v13-recent-run">
          <div class="v13-recent-copy">
            <strong>${escapeHtml(latest.utterance)}</strong>
            <span>${escapeHtml(latest.answer || `${latest.stepCount} ${latest.stepCount === 1 ? 'step' : 'steps'} · ${latest.completed ? 'Completed' : latest.awaitingConfirm ? 'Paused' : 'Not done'}`)}</span>
          </div>
          ${latest.reversible && (ws?.undoDepth ?? 0) > 0
            ? '<button type="button" class="v13-gold-pill is-xs" data-action="ws-undo">Undo</button>'
            : latest.completed ? '<span class="v13-smeta is-g">Done</span>' : ''}
        </div>`
      : '';
    const modeSummary = activeMode === 'drive'
      ? 'Uses your mouse &amp; keyboard'
      : activeMode === 'background'
        ? backgroundMouse(state)
        : 'Shows you where, you click';
    const liveHeroCard = `<div class="v13-live-action-card" data-render-key="v13-live-action-card">
      <div class="v13-live-action-top">
        <span class="v13-dot-g-live" aria-hidden="true"></span>
        <div class="v13-live-action-copy">
          <strong>Live Voice Control</strong>
          <span class="v13-live-sub-row" title="${escapeHtml(horizonModeHelper(activeMode, state))}">${modeSummary}${engineChip}</span>
        </div>
        ${liveBtn}
      </div>
    </div>`;
    timelineHtml = `<div class="v13-ctrl-prompt-wrap">
      ${liveHeroCard}
      ${recentBlock}
    </div>`;
  }

  const rawProvider = (!ws?.localOnly && ws?.liveEffectiveLabel?.trim())
    ? ws.liveEffectiveLabel.trim()
    : (ws?.providerLabel?.trim() || 'Local engine');
  const safeProvider = !state.official && /automater/iu.test(rawProvider)
    ? 'Local engine'
    : rawProvider;
  const readiness = ws?.ready === false
    ? 'Setup needed'
    : (!ws?.localOnly && ws?.liveEffectiveLabel?.trim() && state.official)
      ? safeProvider
      : `${safeProvider} ready`;

  const activeTopRow = working && !liveActive
    ? `<div class="v13-card-head is-compact-sub">
        <span class="v13-helper">${escapeHtml(horizonModeHelper(activeMode, state))}</span>
        ${liveBtn}
      </div>`
    : '';

  return `${activeTopRow}
    ${liveErrorBanner}
    ${replyBanner}
    ${renderControlStage(view)}
    ${timelineHtml}
    <div class="v13-card-foot">
      ${renderDrawerFooterTools(view, 'Sound on')}
      <span class="v13-foot-ready is-green">${escapeHtml(readiness)}</span>
    </div>`;
}

function collectDictationHistory(view: View): Take[] {
  const out: Take[] = [];
  const seen = new Set<string>();
  const add = (t: Take | null | undefined) => {
    if (!t || !t.text.trim() || seen.has(t.id)) return;
    seen.add(t.id);
    out.push(t);
  };
  add(view.state.lastResult);
  for (const t of view.state.recentTakes ?? []) add(t);
  for (const t of view.history) add(t);
  return out;
}

/** Tab 3 — Dictate (Rose Red): Live Streaming Transcript + 4-Way Format Lens + History */
function renderTabDictate(view: View): string {
  const { state } = view;
  const recording = state.phase === 'listening' || state.phase === 'transcribing';
  const takes = collectDictationHistory(view);
  const latest = takes[0] ?? null;

  let transcriptHtml = '';
  if (recording) {
    const liveHtml = liveWords(state);
    transcriptHtml = `<div class="v13-transcript-box is-live" role="status">
      ${liveHtml || '<span class="v13-dim-copy">Listening… speak naturally</span>'}<span class="v13-cursor-bar" aria-hidden="true"></span>
    </div>`;
  } else if (latest) {
    transcriptHtml = `<div class="v13-transcript-box">${escapeHtml(latest.text)}</div>`;
  } else {
    transcriptHtml = '<div class="v13-transcript-box is-empty">Tap the rose Dictate circle or press your hotkey to stream live words here.</div>';
  }

  const historyList = takes.slice(recording ? 0 : 1, recording ? 3 : 4);
  const histRows = (historyList.length > 0 ? historyList : takes.slice(0, 2)).map((take) => {
    const age = shortAgeCompact(take.at, view.now);
    const copied = view.copiedFeedback === take.id;
    return `<div class="v13-hist-row">
      <span class="v13-hist-tx" title="${escapeHtml(take.text)}">“${escapeHtml(take.text)}”</span>
      ${age ? `<small>${escapeHtml(age)}</small>` : ''}
      <button type="button" class="v13-copy-tag${copied ? ' is-copied' : ''}" data-action="copy" data-take="${escapeHtml(take.id)}">${copied ? 'Copied' : 'Copy'}</button>
    </div>`;
  }).join('');

  const engineTag = state.activeApp?.label
    ? `Parakeet Local · ${state.activeApp.label}`
    : 'Parakeet Local';

  return `${transcriptHtml}
    ${histRows ? `<div class="v13-hist-list" role="list" aria-label="Dictation history">${histRows}</div>` : ''}
    <div class="v13-card-foot">
      ${renderDrawerFooterTools(view, 'Sound')}
      <span class="v13-foot-ready is-rose">${escapeHtml(engineTag)}</span>
    </div>`;
}

function renderLiteUsageBridgeCard(state: MiniState): string {
  if (!state.official) {
    return '<div class="v13-empty">Usage streams locally from a desktop companion’s shared cache.</div>';
  }
  if (state.settings.hideLitePreview) {
    return '<div class="v13-empty">Connect Automater Lite to show live AI usage.</div>';
  }
  const primaryBtn = state.litePresence === 'running'
    ? '<button type="button" class="v13-acct-btn is-em is-primary" data-action="bar-lite-portal" data-tab="usage">Open Lite ↗</button>'
    : '<button type="button" class="v13-acct-btn is-em is-primary" data-action="open-lite-download">Install Lite (free) ↗</button>';
  return `<div class="v13-acct-card is-slate" data-lite-usage-bridge>
    <div class="v13-acct-hd">
      <strong>Live AI usage via Automater Lite</strong>
    </div>
    <p class="v13-acct-copy">Mini never reads your AI login tokens. Install free Automater Lite to stream live quota rings and usage bars here automatically.</p>
    <div class="v13-acct-acts">
      ${primaryBtn}
      <button type="button" class="v13-acct-btn is-gh" data-action="hide-lite-preview">Dismiss</button>
    </div>
  </div>`;
}

function renderBlendedProviderRows(view: View, limit?: number): string {
  const { state } = view;
  const speedsAllowed = state.official && !state.wingsuit?.localOnly;
  const rows: { id: UsageProviderId; reading?: UsageReading; speed?: ModelSpeedRow }[] = [];
  const seen = new Set<UsageProviderId>();

  for (const id of PROVIDER_BLEND_ORDER) {
    const reading = state.usage.readings.find((r) => r.provider === id);
    const speed = speedsAllowed ? matchSpeedRowForProvider(state.modelSpeeds, id) : undefined;
    if (!reading && !speed) continue;
    seen.add(id);
    rows.push({ id, reading, speed });
  }
  for (const r of state.usage.readings) {
    if (seen.has(r.provider)) continue;
    seen.add(r.provider);
    rows.push({
      id: r.provider,
      reading: r,
      speed: speedsAllowed ? matchSpeedRowForProvider(state.modelSpeeds, r.provider) : undefined,
    });
  }

  const sliced = typeof limit === 'number' ? rows.slice(0, limit) : rows;
  if (sliced.length === 0) {
    return renderLiteUsageBridgeCard(state);
  }

  return `<div class="v13-blend-list">${sliced.map(({ id, reading, speed }) => {
    const vis = providerVisual(id);
    const leftPct = readingLeftPct(reading);
    const pctNum = leftPct ?? 0;
    const lowWarn = leftPct !== null && leftPct <= 40;
    const critWarn = leftPct !== null && leftPct <= 15;
    const barColor = critWarn ? '#f43f5e' : lowWarn ? '#f59e0b' : vis.color;
    const barMonoCls = !critWarn && !lowWarn && (id === 'codex' || id === 'grok' || id === 'grok-bot') ? ' is-mono-bar' : '';
    const pctText = leftPct !== null ? `${leftPct}%` : '—';
    const tpsText = speed && typeof speed.tokensPerSecond === 'number' && speed.tokensPerSecond > 0
      ? `${Math.round(speed.tokensPerSecond)} t/s`
      : '—';
    const spark = renderSparklineSvg(lowWarn ? '#f59e0b' : vis.sparkColor, speed?.history);
    return `<button type="button" class="v13-blend-row" data-action="v13-open-usage-provider" data-value="${id}" title="Inspect ${escapeHtml(vis.fullName)} quota &amp; speed">
      <span class="v13-b-name" data-provider="${id}">${vis.icon(13)}<span>${escapeHtml(vis.shortName)}</span></span>
      <span class="v13-b-track" aria-hidden="true"><i class="${barMonoCls.trim()}" style="width:${pctNum}%;background:${barColor};"></i></span>
      <span class="v13-b-pct${lowWarn ? ' is-warn' : ''}">${pctText}</span>
      <span class="v13-b-div" aria-hidden="true"></span>
      <span class="v13-b-tps">${tpsText}</span>
      ${spark}
    </button>`;
  }).join('')}</div>`;
}

interface VoiceHistoryEntry {
  kind: 'in' | 'out';
  id: string;
  text: string;
  at: string;
  ts: number;
  meta: string;
}

function collectUnifiedVoiceHistory(view: View): VoiceHistoryEntry[] {
  const items: VoiceHistoryEntry[] = [];
  for (const take of collectDictationHistory(view)) {
    const parsed = take.ts ?? Date.parse(take.at);
    items.push({
      kind: 'in',
      id: take.id,
      text: take.text,
      at: take.at,
      ts: Number.isFinite(parsed) ? parsed : 0,
      meta: take.model || take.engine || 'Dictated',
    });
  }
  const seenAgent = new Set<string>();
  for (const line of view.agents ?? [] as AgentLine[]) {
    if (!line?.text?.trim() || seenAgent.has(line.id)) continue;
    seenAgent.add(line.id);
    const parsed = Date.parse(line.at);
    items.push({
      kind: 'out',
      id: line.id,
      text: line.text,
      at: line.at,
      ts: Number.isFinite(parsed) ? parsed : 0,
      meta: line.voice || 'Talkback',
    });
  }
  items.sort((a, b) => b.ts - a.ts);
  return items;
}

/** Tab 4 — Monitor (Yellow Hub): Sub-menu promoted to top subnav; renders selected view body. */
function renderTabAlerts(view: View): string {
  const { state } = view;
  const ws = state.wingsuit;
  const filter: V13AlertsFilter = view.v13AlertsFilter ?? 'all';
  const attnDots = attentionBossDots(ws);
  const runningDots = (ws?.bossDots ?? []).filter((d) => d.state === 'working' || d.state === 'unread');
  const headlines = state.newsHeadlines ?? [];

  const liteLink = (label: string, tab: 'home' | 'usage' = 'home') =>
    state.official && !state.settings.hideLitePreview
      ? `<button type="button" class="v13-lite-link" data-action="bar-lite-portal" data-tab="${tab}">${escapeHtml(label)}</button>`
      : '';

  if (filter === 'voice') {
    const recording = state.phase === 'listening' || state.phase === 'transcribing';
    const entries = collectUnifiedVoiceHistory(view);
    const activeLens = resolveEffectiveLens(state);
    const lenses: readonly { id: VoiceLens; label: string }[] = [
      { id: 'raw', label: 'Raw' },
      { id: 'clean', label: 'Clean' },
      { id: 'bullets', label: 'Bullets' },
      { id: 'email', label: 'Email' },
    ];
    const lensButtons = lenses.map(({ id, label }) => {
      const on = activeLens === id;
      return `<button type="button" class="v13-seg-btn${on ? ' is-active-r' : ''}" aria-pressed="${on}" data-action="voice-lens" data-value="${id}">${label}</button>`;
    }).join('');

    const dictateBanner = recording
      ? `<div class="v13-voice-live" role="status">
          ${renderV13Wave('rose', 0.72)}
          <span class="v13-voice-live-tx">${liveWords(state) || 'Listening… speak naturally'}</span>
          <button type="button" class="v13-stop-pill is-rose" data-action="dictation-stop">Stop</button>
        </div>`
      : `<div class="v13-voice-cta-row">
          <div class="v13-voice-cta-copy">
            <strong>Dictation &amp; Voice History</strong>
            <span>Press ${escapeHtml(state.settings.hotkey)} anywhere or start below</span>
          </div>
          <button type="button" class="v13-voice-start-btn" data-action="dictation-toggle">${V13_ICONS.micNav}<span>Dictate</span></button>
        </div>`;

    const rowsHtml = entries.length > 0
      ? `<div class="v13-voice-list" role="list" aria-label="Incoming and outgoing voice history">${entries.slice(0, 6).map((entry) => {
        const age = shortAgeCompact(entry.at, view.now);
        const copied = entry.kind === 'in'
          ? view.copiedFeedback === entry.id
          : view.copiedFeedback === `agent:${entry.id}`;
        const copyAttrs = entry.kind === 'in'
          ? `data-action="copy" data-take="${escapeHtml(entry.id)}"`
          : `data-action="copy-agent" data-line="${escapeHtml(entry.id)}"`;
        const replayBtn = entry.kind === 'out'
          ? `<button type="button" class="v13-voice-act" data-action="activity-replay" data-line="${escapeHtml(entry.id)}" title="Replay spoken audio" aria-label="Replay spoken audio">${V13_ICONS.play}</button>`
          : '';
        return `<div class="v13-voice-row is-${entry.kind}" role="listitem">
          <span class="v13-dir-badge is-${entry.kind}">${entry.kind === 'in' ? 'IN' : 'OUT'}</span>
          <div class="v13-voice-copy">
            <span class="v13-voice-tx" title="${escapeHtml(entry.text)}">${escapeHtml(entry.text)}</span>
            <small class="v13-voice-meta">${escapeHtml(entry.meta)}${age ? ` · ${escapeHtml(age)}` : ''}</small>
          </div>
          <div class="v13-voice-acts">
            ${replayBtn}
            <button type="button" class="v13-copy-tag${copied ? ' is-copied' : ''}" ${copyAttrs}>${copied ? 'Copied' : 'Copy'}</button>
          </div>
        </div>`;
      }).join('')}</div>`
      : '<div class="v13-empty">No incoming dictation or outgoing voice talkback yet.</div>';

    const engineTag = state.activeApp?.label ? `Parakeet Local · ${state.activeApp.label}` : 'Parakeet Local';

    return `${dictateBanner}
      <div class="v13-seg is-4" role="group" aria-label="Voice format lens">${lensButtons}</div>
      <div class="v13-sec-hdr"><span>Incoming &amp; Outgoing (${entries.length})</span><span>IN Dictated · OUT Spoken</span></div>
      ${rowsHtml}
      <div class="v13-card-foot">
        ${renderDrawerFooterTools(view, 'Sound')}
        <span class="v13-foot-ready is-rose">${escapeHtml(engineTag)}</span>
      </div>`;
  }

  if (filter === 'usage-speeds') {
    return `<div class="v13-sec-hdr"><span>Provider Quota Left</span><span>24h Speed · 6h Trend</span></div>
      ${renderBlendedProviderRows(view)}
      <div class="v13-card-foot">
        <div class="v13-foot-tools">
          <button type="button" class="v13-util-btn" data-action="v13-usage-speeds-refresh">${V13_ICONS.refresh}<span>Refresh all</span></button>
          ${renderThemeCircleBtn(view)}
        </div>
        ${liteLink('Usage & Speeds in Lite ↗', 'usage')}
      </div>`;
  }

  if (filter === 'actions') {
    const topDot: WingsuitAgentDot | undefined = attnDots[0];
    const hasPending = Boolean(ws?.pendingConfirm);
    const topAsk = askOf(ws, topDot?.sessionId);
    let approvalBlock = '';
    if (hasPending) {
      approvalBlock = `<div class="v13-cmd-code">${escapeHtml(ws!.pendingConfirm!)}<small>${escapeHtml(ws?.goal || 'Control')} · Needs confirmation</small></div>
        ${renderAccessibilityOffer(ws)}
        <div class="v13-foot-actions is-end">
          <button type="button" class="v13-ghost-pill" data-action="wingsuit-reject">Deny</button>
          <button type="button" class="v13-gold-solid" data-action="wingsuit-confirm">Approve</button>
        </div>`;
    } else if (topDot && isQuestionDot(topDot)) {
      approvalBlock = renderQuestionCardBody(view, topDot, true);
    } else if (topDot && topAsk) {
      approvalBlock = renderAskBody(view, topDot, topAsk, true);
    } else if (topDot) {
      const provName = formatDotProviderName(topDot.provider);
      approvalBlock = `<div class="v13-cmd-code">${escapeHtml(topDot.prompt || 'Approval required')}<small>${escapeHtml(topDot.title)} · ${escapeHtml(provName)} · Needs approval</small></div>
        <input id="v13-alert-reply-input" data-render-key="v13-reply:${escapeHtml(topDot.sessionId)}" class="v13-reply-input" type="text" autocomplete="off" placeholder="Reply to ${escapeHtml(provName)} instead of approving…" aria-label="Reply to ${escapeHtml(provName)}" data-session="${escapeHtml(topDot.sessionId)}" value="${escapeHtml(replyDraft(view, topDot.sessionId))}" />
        <div class="v13-foot-actions is-end">
          <button type="button" class="v13-ghost-pill" data-action="watchtower-quick-reply" data-session="${escapeHtml(topDot.sessionId)}" data-value="Deny">Deny</button>
          <button type="button" class="v13-gold-solid" data-action="watchtower-quick-reply" data-session="${escapeHtml(topDot.sessionId)}" data-value="Approve">Approve</button>
        </div>`;
    } else {
      approvalBlock = '<div class="v13-empty">No approvals waiting right now.</div>';
    }

    const extraApprovals = attnDots.slice(hasPending ? 0 : 1, 3).map((d) => `<div class="v13-fleet-item is-action">
      <span class="v13-dot-a" aria-hidden="true"></span>
      <div class="v13-fleet-copy"><strong>${escapeHtml(d.title)}</strong><span>${escapeHtml(`${formatDotProviderName(d.provider)} · ${d.prompt || 'Waiting'}`)}</span></div>
      ${asksInCard(view, d)
        ? `<button type="button" class="v13-gold-solid is-xs" data-action="v13-open-alert-card" data-session="${escapeHtml(d.sessionId)}">Answer</button>`
        : `<button type="button" class="v13-gold-solid is-xs" data-action="watchtower-quick-reply" data-session="${escapeHtml(d.sessionId)}" data-value="Approve">Approve</button>`}
    </div>`).join('');

    const recentOtherDots = (ws?.bossDots ?? []).filter(
      (d) => d.state === 'done' && d.sessionId !== topDot?.sessionId,
    );
    const activeQaFocused = !hasPending && Boolean(topDot && asksInCard(view, topDot));

    let backgroundBlock = '';
    if (runningDots.length > 0) {
      const rows = runningDots.slice(0, 3).map((d) => `<div class="v13-fleet-item">
          <span class="v13-dot-g" aria-hidden="true"></span>
          <div class="v13-fleet-copy"><strong>${escapeHtml(d.title)}</strong><span>${escapeHtml(`${formatDotProviderName(d.provider)} · ${d.prompt || 'Running'}`)}</span></div>
          <span class="v13-active-tag">Running</span>
        </div>`).join('');
      backgroundBlock = `<div class="v13-sec-hdr"><span>Running in Background (${runningDots.length})</span><button type="button" class="v13-sec-link" data-action="wingsuit-refresh-watchtower">Auto-updates</button></div>
        <div class="v13-fleet-list">${rows}</div>`;
    } else if (!activeQaFocused && recentOtherDots.length > 0) {
      const rows = recentOtherDots.slice(0, 3).map((d) => `<div class="v13-fleet-item">
          <span class="v13-dot-g" aria-hidden="true"></span>
          <div class="v13-fleet-copy"><strong>${escapeHtml(d.title)}</strong><span>${escapeHtml(`${formatDotProviderName(d.provider)} · ${d.prompt || 'Ready'}`)}</span></div>
          <span class="v13-active-tag is-idle">Recent</span>
        </div>`).join('');
      backgroundBlock = `<div class="v13-sec-hdr"><span>Recent Sessions (${recentOtherDots.length})</span><button type="button" class="v13-sec-link" data-action="wingsuit-refresh-watchtower">Auto-updates</button></div>
        <div class="v13-fleet-list">${rows}</div>`;
    } else if (!activeQaFocused) {
      backgroundBlock = `<div class="v13-sec-hdr"><span>Running in Background (0)</span><button type="button" class="v13-sec-link" data-action="wingsuit-refresh-watchtower">Auto-updates</button></div>
        <div class="v13-empty">No background AI jobs running.</div>`;
    }

    return `${approvalBlock}
      ${extraApprovals ? `<div class="v13-fleet-list">${extraApprovals}</div>` : ''}
      ${backgroundBlock}
      <div class="v13-card-foot">
        ${renderDrawerFooterTools(view, 'Sound')}
        ${liteLink('Open Fleet in Lite ↗', 'home')}
      </div>`;
  }

  if (filter === 'news') {
    const items = headlines.length > 0
      ? headlines.slice(0, 5).map((item, idx) => `<button type="button" class="v13-news-item" data-action="bar-ticker-news" data-index="${idx}">
          <span class="v13-news-meta"><b>${escapeHtml(item.source)}</b><span>${escapeHtml(item.ageLabel || '')}</span></span>
          <span class="v13-news-hl">${escapeHtml(item.title)}</span>
        </button>`).join('')
      : '<div class="v13-empty">No AI news stories loaded yet.</div>';
    return `<div class="v13-news-list">${items}</div>
      <div class="v13-card-foot">
        <div class="v13-foot-tools">
          <button type="button" class="v13-util-btn" data-action="v13-news-refresh">${V13_ICONS.refresh}<span>Refresh feed</span></button>
          ${renderThemeCircleBtn(view)}
        </div>
        ${liteLink('All intel ↗', 'home')}
      </div>`;
  }

  // Default: 'all' (Unified Overview: Actionable Now + Top 3 Usage & Speeds + Latest News)
  const activeTotal = ws?.bossDots?.length ?? 0;
  const actionableRows: string[] = [];
  if (ws?.pendingConfirm) {
    actionableRows.push(`<div class="v13-fleet-item is-action">
      <span class="v13-dot-a" aria-hidden="true"></span>
      <div class="v13-fleet-copy"><strong>${escapeHtml(ws.goal || 'Control')}</strong><span>${escapeHtml(ws.pendingConfirm)}</span></div>
      <button type="button" class="v13-ghost-pill is-xs" data-action="wingsuit-reject">Deny</button>
      <button type="button" class="v13-gold-solid is-xs" data-action="wingsuit-confirm">Approve</button>
    </div>`);
  }
  for (const d of attnDots.slice(0, 4)) {
    if (asksInCard(view, d)) {
      const qCount = d.questions?.length ?? 0;
      actionableRows.push(`<div class="v13-fleet-item is-action">
        <span class="v13-dot-a" aria-hidden="true"></span>
        <div class="v13-fleet-copy"><strong>${escapeHtml(d.title)}</strong><span>${escapeHtml(`${formatDotProviderName(d.provider)} · ${d.prompt || 'Needs your input'}`)}</span></div>
        <button type="button" class="v13-gold-solid is-xs" data-action="v13-open-alert-card" data-session="${escapeHtml(d.sessionId)}">${qCount > 1 ? `Answer (${qCount})` : 'Answer'}</button>
      </div>`);
    } else {
      actionableRows.push(`<div class="v13-fleet-item is-action">
        <span class="v13-dot-a" aria-hidden="true"></span>
        <div class="v13-fleet-copy"><strong>${escapeHtml(d.title)}</strong><span>${escapeHtml(`${formatDotProviderName(d.provider)} · ${d.prompt || 'Approval required'}`)}</span></div>
        <button type="button" class="v13-ghost-pill is-xs" data-action="watchtower-quick-reply" data-session="${escapeHtml(d.sessionId)}" data-value="Deny">Deny</button>
        <button type="button" class="v13-gold-solid is-xs" data-action="watchtower-quick-reply" data-session="${escapeHtml(d.sessionId)}" data-value="Approve">Approve</button>
      </div>`);
    }
  }
  const actionableHtml = actionableRows.length > 0
    ? (actionableRows.length > 1 ? `<div class="v13-fleet-list">${actionableRows.join('')}</div>` : actionableRows[0])
    : `<div class="v13-fleet-item">
        <span class="v13-dot-g" aria-hidden="true"></span>
        <div class="v13-fleet-copy"><strong>All clear</strong><span>${activeTotal > 0 ? `${activeTotal} background ${activeTotal === 1 ? 'AI' : 'AIs'} running` : 'No approvals waiting'}</span></div>
      </div>`;

  const latestNews = headlines[0];
  const newsBlock = latestNews
    ? `<div class="v13-sec-hdr"><span>Latest News</span><button type="button" class="v13-sec-link" data-action="v13-alerts-filter" data-value="news">Feed →</button></div>
      <button type="button" class="v13-news-compact" data-action="bar-ticker-news" data-index="0">
        <b>${escapeHtml(latestNews.source)}</b>
        <span>${escapeHtml(latestNews.title)}</span>
        ${latestNews.ageLabel ? `<small>${escapeHtml(latestNews.ageLabel)}</small>` : ''}
      </button>`
    : '';

  const totalProviders = Math.max(state.usage.readings.length, (state.modelSpeeds ?? []).length);

  const activeSummaryLabel = runningDots.length > 0
    ? `${runningDots.length} running · ${activeTotal} ${activeTotal === 1 ? 'AI' : 'AIs'}`
    : `${activeTotal} ${activeTotal === 1 ? 'AI' : 'AIs'} tracked`;

  return `<div class="v13-sec-hdr is-amber"><span>Actionable Now</span><button type="button" class="v13-sec-link" data-action="v13-alerts-filter" data-value="actions">${escapeHtml(activeSummaryLabel)}</button></div>
    ${actionableHtml}
    <div class="v13-sec-hdr"><span>Usage &amp; Live Speeds (Click provider for detail)</span><button type="button" class="v13-sec-link" data-action="v13-alerts-filter" data-value="usage-speeds">All ${totalProviders || 6} →</button></div>
    ${renderBlendedProviderRows(view, 3)}
    ${newsBlock}
    <div class="v13-card-foot">
      ${renderDrawerFooterTools(view, 'Sound')}
      ${liteLink('Open in Lite ↗', 'home')}
    </div>`;
}

/** 5. Band 3 — Cohesive Flush Drawer (Top Hat Pill = Main Nav; Top Drawer Row = Section Sub-Menu + Big ×; or Inline Settings). */
export function renderV13Drawer(view: View): string {
  if (view.v13SettingsOpen) {
    return renderV13InlineSettings(view, V13_ICONS.closeBig);
  }
  const activeTab: V13DrawerTab = resolveV13DrawerTab(view);
  const ws = view.state.wingsuit;
  const alertCount = attentionBossDots(ws).length + (ws?.pendingConfirm ? 1 : 0);
  const cardTone = activeTab === 'search'
    ? 'is-pale'
    : activeTab === 'control'
      ? 'is-green'
      : activeTab === 'dictate'
        ? 'is-rose'
        : 'is-amber';

  let bodyHtml = '';
  switch (activeTab) {
    case 'search':
      bodyHtml = renderTabSearch(view);
      break;
    case 'control':
      bodyHtml = renderTabControl(view);
      break;
    case 'dictate':
      bodyHtml = renderTabDictate(view);
      break;
    case 'alerts':
      bodyHtml = renderTabAlerts(view);
      break;
  }

  return `<section id="v13-panel-${activeTab}" class="v13-card ${cardTone}" role="tabpanel" aria-label="${activeTab} panel" data-render-key="v13-drawer">
    ${renderDrawerSubnavHeader(view, activeTab, alertCount)}
    <div class="v13-drawer-body" data-render-key="v13-drawer-body-${activeTab}">${bodyHtml}</div>
  </section>`;
}

/** What the offer to turn accessibility on needs. */
function offerRoom(ws: WingsuitState | null | undefined): number {
  return renderAccessibilityOffer(ws) ? 56 : 0;
}

/** What a whole command needs beyond the one line of an ordinary alert. */
function askRoom(ask: WingsuitAsk | undefined): number {
  return ask && ask.kind !== 'question' ? 24 + askLinesShown(ask) * 16 : 0;
}

/** Estimate expanded card height for V18/V17 cohesive flush surfaces so Tauri window sizing never clips. */
/** Estimate expanded card height for V18/V17 cohesive flush surfaces, scaled cleanly by backend Spacing Density. */
/** The lines of the answer after its first one. */
function replyRoom(view: View): number {
  const lines = Math.ceil((activeWingsuitReply(view)?.text.length ?? 0) / 48);
  return (Math.max(1, Math.min(6, lines)) - 1) * 17;
}

export function estimateV13CardHeight(view: View): number {
  if (view.v13SettingsOpen) {
    return estimateV13SettingsHeight(view);
  }
  const density = view.state.settings.density ?? 'balanced';
  const densityScale = density === 'compact' ? 0.84 : density === 'balanced' ? 0.94 : 1.09;
  const fontSize = view.state.settings.fontSize ?? 'medium';
  const fontScale = fontSize === 'small' ? 0.96 : fontSize === 'large' ? 1.16 : 1.04;
  const scale = densityScale * fontScale;
  const ctx = view.v13ContextCard;
  let base = 296;
  if (ctx) {
    if (ctx.kind === 'usage-provider') {
      const reading = view.state.usage.readings.find((r) => r.provider === ctx.provider);
      const winCount = Math.max(1, reading?.windows.length ?? 2);
      base = 148 + winCount * 42;
    } else if (ctx.kind === 'alert') {
      const ws = view.state.wingsuit;
      const attn = attentionBossDots(ws);
      const dot = (ctx.sessionId ? attn.find((d) => d.sessionId === ctx.sessionId) : undefined) ?? attn[0] ?? bossAlertDot(ws);
      if (!ws?.pendingConfirm && isQuestionDot(dot) && dot?.questions?.length) {
        const idx = Math.max(0, Math.min(view.v13QaIndex ?? 0, dot.questions.length - 1));
        const q = dot.questions[idx];
        const hasPrev = q.options.some((o) => Boolean(o.preview?.trim()));
        const promptLinesExtra = Math.max(0, Math.ceil((q.question?.length ?? 0) / 46) - 2) * 20;
        const descExtra = q.options.reduce(
          (acc, o) => acc + (o.description ? Math.max(24, Math.ceil(o.description.length / 48) * 18) : 0),
          0,
        );
        const noticeExtra = (view.v13QaNotice || view.v13QaBusy) ? 38 : 0;
        base = Math.min(650, Math.max(hasPrev ? 432 : 0, 224 + promptLinesExtra + q.options.length * 46 + descExtra + noticeExtra));
      } else {
        base = (!ws?.pendingConfirm && replyNoticeFor(view, dot) ? 246 + 56 : 246) + askRoom(ws?.pendingConfirm ? undefined : askOf(ws, dot?.sessionId)) + offerRoom(ws);
      }
    } else if (ctx.kind === 'news') {
      const count = Math.max(1, Math.min(5, view.state.newsHeadlines?.length ?? 3));
      base = 138 + count * 64;
    }
  } else {
    const tab = resolveV13DrawerTab(view);
    if (tab === 'alerts') {
      const filter = view.v13AlertsFilter ?? 'all';
      const topAttn = attentionBossDots(view.state.wingsuit)[0];
      const actionsQaExtra = filter === 'actions' && isQuestionDot(topAttn)
        ? (activeV13QuestionHasPreview(view) ? 188 : 132)
        : 0;
      base = filter === 'usage-speeds'
        ? 382
        : filter === 'actions'
          ? 386 + actionsQaExtra + askRoom(askOf(view.state.wingsuit, topAttn?.sessionId)) + offerRoom(view.state.wingsuit)
          : filter === 'voice'
            ? 416
            : filter === 'news'
              ? 362
              : 416;
    } else if (tab === 'control') {
      const ws = view.state.wingsuit;
      if (ws && ws.livePhase !== 'off') base = ws.pendingConfirm ? 450 : 410;
      else base = isWingsuitWorking(view) ? 442 : 372;
      base += offerRoom(ws) + replyRoom(view);
    } else if (tab === 'dictate') {
      base = 296;
    } else if (view.searchPeek ?? view.searchChatPreview) {
      base = 316;
    } else {
      base = (view.searchQuery ?? '').trim() ? 356 : 308;
    }
  }
  return Math.round(base * scale);
}

/* ==========================================================================
   Super Admin Always-Visible Bottom Developer Tools Dock (Official + server-verified superadmin only)
   ========================================================================== */

export function isSuperAdminDevVisible(view: View): boolean {
  return isSuperAdminEligible(view) && view.devBarHidden !== true;
}

export function superAdminDevDockHeight(view: View): number {
  if (!isSuperAdminDevVisible(view)) return 0;
  // +7px floating gap separates the Dev Bar cleanly beneath the main app silhouette.
  if (!view.v13DevExpanded) return 35;
  const hosted = view.state.wingsuit?.hosted;
  const hasDeepHosted = Boolean(
    (hosted?.configuredFastRoutes?.length ?? 0) > 0
      || hosted?.configuredVoiceRoute
      || hosted?.activeVoiceTrace
      || (hosted?.recentTraces?.length ?? 0) > 0,
  );
  return hasDeepHosted ? 356 : 188;
}

export interface DevTelemetrySummary {
  activeState: string;
  isActiveNow: boolean;
  isHostedFast: boolean;
  primaryProvider: string;
  primaryModel: string;
  primaryEndpoint: string;
  primaryProtocol: string | null;
  primaryCredRef: string | null;
  primaryBillingMode: string | null;
  badge: string;
  brainProvider: string;
  brainModel: string;
  liveRoute: string;
  liveModel: string;
  liveDisplay: string;
  liveActive: boolean;
  brainActive: boolean;
  speechSummary: string;
  localSpeechActive: boolean;
  jevSummary: string;
  feedsSummary: string;
  coreRunning: boolean;
  coreSummary: string;
}

function parseBrainSpec(spec: string | undefined, hostedProvider?: string | null, hostedModel?: string | null): { provider: string; model: string; endpoint: string } {
  const raw = (spec ?? '').trim();
  if (!raw) return { provider: 'local', model: 'none', endpoint: 'local' };
  if (raw === 'automater:fast') {
    return {
      provider: hostedProvider?.trim() || 'api.automater.ai',
      model: hostedModel?.trim() || 'automater-fast',
      endpoint: 'https://api.automater.ai/api/hosted-ai/v1/chat/completions',
    };
  }
  const idx = raw.indexOf(':');
  if (idx < 0) return { provider: raw, model: raw, endpoint: raw };
  const head = raw.slice(0, idx).toLowerCase();
  const tail = raw.slice(idx + 1).trim() || head;
  switch (head) {
    case 'gemini': return { provider: 'generativelanguage.googleapis.com', model: tail, endpoint: `https://generativelanguage.googleapis.com/v1beta/models/${tail}:generateContent` };
    case 'openai': return { provider: 'api.openai.com', model: tail, endpoint: 'https://api.openai.com/v1/chat/completions' };
    case 'anthropic': return { provider: 'api.anthropic.com', model: tail, endpoint: 'https://api.anthropic.com/v1/messages' };
    case 'openrouter': return { provider: 'openrouter.ai', model: tail, endpoint: 'https://openrouter.ai/api/v1/chat/completions' };
    case 'ollama': return { provider: 'local · ollama', model: tail, endpoint: 'http://127.0.0.1:11434' };
    case 'lmstudio': return { provider: 'local · lmstudio', model: tail, endpoint: 'http://127.0.0.1:1234/v1' };
    case 'cli': return { provider: `local-cli · ${tail}`, model: tail, endpoint: `cli://${tail}` };
    default: return { provider: head, model: tail, endpoint: head };
  }
}

export function resolveDevTelemetry(view: View): DevTelemetrySummary {
  const { state } = view;
  const ws = state.wingsuit;
  const hosted = ws?.hosted;
  const isHostedFast = ws?.providerSpec === 'automater:fast';
  const latestPlanTrace = hosted?.recentTraces?.find((t) => t.op === 'PLAN') ?? hosted?.recentTraces?.[0];
  const primaryFastRoute = hosted?.configuredFastRoutes?.find((r) => !r.quarantined) ?? hosted?.configuredFastRoutes?.[0];

  const resolvedFastProvider = latestPlanTrace?.provider || hosted?.lastProvider || primaryFastRoute?.provider;
  const resolvedFastModel = latestPlanTrace?.model || hosted?.lastModel || primaryFastRoute?.model;
  const brain = parseBrainSpec(ws?.providerSpec, resolvedFastProvider, resolvedFastModel);
  const fastEndpoint = latestPlanTrace?.endpoint || hosted?.lastEndpoint || primaryFastRoute?.endpoint || brain.endpoint;
  const fastProtocol = latestPlanTrace?.protocol || hosted?.lastProtocol || primaryFastRoute?.protocol || null;
  const fastCredRef = latestPlanTrace?.credentialRef || hosted?.lastCredentialRef || primaryFastRoute?.credentialRef || null;
  const fastBilling = latestPlanTrace?.billingMode || hosted?.lastBillingMode || primaryFastRoute?.billingMode || null;

  let liveRoute = hosted?.configuredVoiceRoute
    ? `voice→${hosted.configuredVoiceRoute.provider}`
    : 'standby';
  let liveModel = hosted?.configuredVoiceRoute?.model || ws?.liveEffectiveLabel || ws?.liveVoiceMode || 'auto';
  let liveEndpoint = hosted?.configuredVoiceRoute?.endpoint || 'standby';
  let liveProtocol: string | null = hosted?.configuredVoiceRoute?.protocol ?? null;
  let liveCredRef: string | null = hosted?.configuredVoiceRoute?.credentialRef ?? null;
  let liveBilling: string | null = hosted?.configuredVoiceRoute?.billingMode ?? null;
  let liveActive = false;
  let isCloudDirectLive = false;
  let isHandsFreeLive = false;

  if (ws && ws.livePhase !== 'off') {
    liveActive = true;
    const lbl = ws.liveProviderLabel || '';
    if (hosted?.activeVoiceTrace || /direct voice/iu.test(lbl)) {
      isCloudDirectLive = true;
      const vt = hosted?.activeVoiceTrace;
      const vr = hosted?.configuredVoiceRoute;
      const voiceProv = vt?.provider || vr?.provider || 'openai';
      liveRoute = `voice→${voiceProv}`;
      liveModel = vt?.model || vr?.model || 'gpt-realtime-2.1-mini';
      liveEndpoint = vt?.endpoint || vr?.endpoint || 'wss://api.automater.ai/api/hosted-ai/v1/realtime';
      liveProtocol = vt?.protocol || vr?.protocol || 'openai_realtime_ws';
      liveCredRef = vt?.credentialRef || vr?.credentialRef || null;
      liveBilling = vt?.billingMode || vr?.billingMode || null;
    } else if (/duplex/iu.test(lbl)) {
      isCloudDirectLive = true;
      liveRoute = 'generativelanguage.googleapis.com';
      liveModel = 'gemini-live-duplex-1';
      liveEndpoint = 'wss://generativelanguage.googleapis.com/ws/...';
    } else if (/gemini/iu.test(lbl)) {
      isCloudDirectLive = true;
      liveRoute = 'generativelanguage.googleapis.com';
      liveModel = 'gemini-live-1';
      liveEndpoint = 'wss://generativelanguage.googleapis.com/ws/...';
    } else if (/gpt/iu.test(lbl)) {
      isCloudDirectLive = true;
      liveRoute = 'wss://api.openai.com';
      liveModel = 'gpt-realtime-2.1';
      liveEndpoint = 'wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1';
    } else {
      isHandsFreeLive = true;
      liveRoute = `${brain.provider} (hands-free)`;
      liveModel = brain.model;
      liveEndpoint = isHostedFast ? fastEndpoint : brain.endpoint;
    }
  }

  const liveDisplay = liveActive
    ? `ACTIVE (${ws?.livePhase ?? 'live'}) · ${liveRoute} · ${liveModel}`
    : liveRoute === 'standby'
      ? `Standby · ${liveModel}`
      : `Standby · ${liveRoute} · ${liveModel}`;

  const sttModel = state.lastResult?.model || 'parakeet-tdt-0.6b-v3';
  const sttEngine = state.settings.engineProvider || 'auto';
  const ttsVoice = state.talkBack?.voice || 'kokoro';
  const localSttActive =
    state.phase === 'listening'
    || state.phase === 'transcribing'
    || ws?.voicePhase === 'listening'
    || ws?.voicePhase === 'transcribing';
  const localTtsActive = Boolean(activeAgentSpeech(view));
  const localSpeechActive = isHandsFreeLive || localSttActive || localTtsActive;
  const speechSummary = isCloudDirectLive
    ? `Bypassed during Direct Live (local Dictate: ${sttModel} · Talk Back: kokoro/${ttsVoice})`
    : isHandsFreeLive
      ? `ACTIVE (hands-free) · STT ${sttModel} (${sttEngine}) · TTS kokoro/${ttsVoice}`
      : localSttActive
        ? `ACTIVE STT · ${sttModel} (${sttEngine}) · TTS kokoro/${ttsVoice} (idle)`
        : localTtsActive
          ? `ACTIVE TTS · kokoro/${ttsVoice} · STT ${sttModel} (idle)`
          : `Idle (Dictate/Talk Back only) · STT ${sttModel} (${sttEngine}) · TTS kokoro/${ttsVoice}`;

  const jevActive = Boolean(ws?.hasJevKey && (ws.jevEnabled ?? state.settings.jevEnabled) && !ws.localOnly);
  const jevLast = ws?.jevLastDecision;
  const jevSummary = jevActive
    ? `${ws?.jevModel || 'jev-1.16.0'}${jevLast ? ` · ${jevLast.seat}:${jevLast.verdict} (${jevLast.latencyMs}ms)` : ' · armed'}`
    : ws?.hasJevKey ? 'standby (off)' : 'no key';

  const feeds: string[] = [];
  if (hosted?.connected) feeds.push('hosted-ai');
  if (state.usage.readings.length > 0) feeds.push(`usage(${state.usage.readings.length})`);
  if ((state.modelSpeeds?.length ?? 0) > 0) feeds.push(`speeds(${state.modelSpeeds!.length})`);
  if ((state.newsHeadlines?.length ?? 0) > 0) feeds.push(`news(${state.newsHeadlines!.length})`);
  const feedsSummary = feeds.length > 0 ? feeds.join(' · ') : 'local only';

  const hostedCompactProvider = (rawProv: string): string => {
    const clean = rawProv.trim();
    if (!isHostedFast || !clean || clean === 'api.automater.ai') return clean || 'api.automater.ai';
    return clean.startsWith('fast→') || clean.startsWith('voice→') ? clean : `fast→${clean}`;
  };

  // Determine real-time active subsystem, provider, model, endpoint & latency right this instant
  let activeState = 'IDLE';
  let isActiveNow = false;
  let primaryProvider = isHostedFast ? hostedCompactProvider(brain.provider) : brain.provider;
  let primaryModel = brain.model;
  let primaryEndpoint = isHostedFast ? fastEndpoint : brain.endpoint;
  let primaryProtocol: string | null = isHostedFast ? fastProtocol : null;
  let primaryCredRef: string | null = isHostedFast ? fastCredRef : null;
  let primaryBillingMode: string | null = isHostedFast ? fastBilling : null;
  let badge = hosted?.lastModelMs ? `${hosted.lastModelMs}ms` : '';

  if (ws && ws.livePhase !== 'off') {
    activeState = `LIVE · ${ws.livePhase.toUpperCase()}`;
    isActiveNow = true;
    primaryProvider = liveRoute;
    primaryModel = liveModel;
    primaryEndpoint = liveEndpoint;
    primaryProtocol = liveProtocol;
    primaryCredRef = liveCredRef;
    primaryBillingMode = liveBilling;
    badge = hosted?.firstAudioMs ? `${hosted.firstAudioMs}ms` : ws.livePhase.toUpperCase();
  } else if (state.phase === 'listening' || state.phase === 'transcribing') {
    activeState = `STT · ${state.phase.toUpperCase()}`;
    isActiveNow = true;
    primaryProvider = `local (${sttEngine})`;
    primaryModel = sttModel;
    primaryEndpoint = 'local://parakeet-onnx';
    primaryProtocol = 'local';
    primaryCredRef = null;
    primaryBillingMode = null;
    badge = state.phase === 'listening' ? 'REC' : 'STT';
  } else if (ws && (ws.voicePhase === 'listening' || ws.voicePhase === 'transcribing')) {
    activeState = `CTRL-STT · ${ws.voicePhase.toUpperCase()}`;
    isActiveNow = true;
    primaryProvider = `local (${sttEngine}) → ${hostedCompactProvider(brain.provider)}`;
    primaryModel = sttModel;
    primaryEndpoint = isHostedFast ? fastEndpoint : brain.endpoint;
    primaryProtocol = isHostedFast ? fastProtocol : null;
    primaryCredRef = isHostedFast ? fastCredRef : null;
    primaryBillingMode = isHostedFast ? fastBilling : null;
    badge = ws.voicePhase === 'listening' ? 'MIC' : 'PLAN';
  } else if (activeAgentSpeech(view)) {
    activeState = 'TTS · SPEAKING';
    isActiveNow = true;
    primaryProvider = 'local (kokoro)';
    primaryModel = `kokoro/${ttsVoice}`;
    primaryEndpoint = 'local://kokoro-onnx';
    primaryProtocol = 'local';
    primaryCredRef = null;
    primaryBillingMode = null;
    badge = 'TTS';
  } else if (isWingsuitWorking(view)) {
    activeState = 'CONTROL · ACTING';
    isActiveNow = true;
    primaryProvider = isHostedFast ? hostedCompactProvider(brain.provider) : brain.provider;
    primaryModel = brain.model;
    primaryEndpoint = isHostedFast ? fastEndpoint : brain.endpoint;
    primaryProtocol = isHostedFast ? fastProtocol : null;
    primaryCredRef = isHostedFast ? fastCredRef : null;
    primaryBillingMode = isHostedFast ? fastBilling : null;
    badge = hosted?.lastModelMs ? `${hosted.lastModelMs}ms` : 'RUN';
  } else if (!badge && state.lastLatency?.totalMs) {
    badge = `${state.lastLatency.totalMs}ms`;
  }

  const brainActive = !isCloudDirectLive && (isWingsuitWorking(view) || ws?.voicePhase === 'transcribing' || isHandsFreeLive);
  const cp = state.corePresence;
  const coreRunning = cp?.state === 'running';
  const coreSummary = coreRunning
    ? `Connected · PID ${cp.pid ?? '—'} · :${cp.port ?? '—'} · ${cp.capabilitiesCount} caps`
    : cp?.state === 'installed'
      ? 'Installed (standby) · Mini standalone engine'
      : 'Not detected · Mini standalone engine';

  return {
    activeState,
    isActiveNow,
    isHostedFast,
    primaryProvider,
    primaryModel,
    primaryEndpoint,
    primaryProtocol,
    primaryCredRef,
    primaryBillingMode,
    badge,
    brainProvider: isHostedFast ? hostedCompactProvider(brain.provider) : brain.provider,
    brainModel: brain.model,
    liveRoute,
    liveModel,
    liveDisplay,
    liveActive,
    brainActive,
    speechSummary,
    localSpeechActive,
    jevSummary,
    feedsSummary,
    coreRunning,
    coreSummary,
  };
}

function compactDevProvider(raw: string): string {
  return raw
    .replace(/^wss?:\/\//iu, '')
    .replace(/^generativelanguage\.googleapis\.com$/iu, 'googleapis.com');
}

function formatMicroUsd(micro?: number | null): string {
  if (typeof micro !== 'number' || !Number.isFinite(micro) || micro <= 0) return '';
  const usd = micro / 1_000_000;
  return usd < 0.001 ? `$${usd.toFixed(5)}` : `$${usd.toFixed(4)}`;
}

export function renderSuperAdminDevDock(view: View): string {
  if (!isSuperAdminDevVisible(view)) return '';
  const tel = resolveDevTelemetry(view);
  const expanded = Boolean(view.v13DevExpanded);
  const compactNet = compactDevProvider(tel.primaryProvider);
  const hosted = view.state.wingsuit?.hosted;

  const metaBits = [
    tel.primaryProtocol,
    tel.primaryBillingMode,
    tel.primaryCredRef ? `ref:${tel.primaryCredRef}` : null,
    hosted?.lastPolicyVersion ? `p:v${hosted.lastPolicyVersion}` : null,
  ].filter(Boolean).join(' · ');

  let routesSection = '';
  const fastRoutes = hosted?.configuredFastRoutes ?? [];
  const voiceRoute = hosted?.configuredVoiceRoute ?? null;
  if (fastRoutes.length > 0 || voiceRoute) {
    const activeProv = hosted?.recentTraces?.[0]?.provider ?? hosted?.lastProvider;
    const activeMdl = hosted?.recentTraces?.[0]?.model ?? hosted?.lastModel;
    const fastRows = fastRoutes.slice(0, 4).map((r, i) => {
      const isWinner = activeProv === r.provider && activeMdl === r.model;
      const meta = [r.billingMode, r.credentialRef ? `ref:${r.credentialRef}` : null, r.quarantined ? 'QUARANTINED' : null].filter(Boolean).join(' · ');
      return `<div class="v13-dev-route${isWinner ? ' is-hit' : ''}${r.quarantined ? ' is-warn' : ''}">
        <div class="v13-dev-route-top">
          <span class="v13-dev-rank">#${i + 1}</span>
          <b>${escapeHtml(r.provider)} / ${escapeHtml(r.model)}</b>
          ${meta ? `<small>${escapeHtml(meta)}</small>` : ''}
        </div>
        <div class="v13-dev-url" title="${escapeHtml(r.endpoint)}">${escapeHtml(r.endpoint)}</div>
      </div>`;
    }).join('');
    const voiceRow = voiceRoute
      ? `<div class="v13-dev-route is-voice">
          <div class="v13-dev-route-top">
            <span class="v13-dev-rank">WS</span>
            <b>${escapeHtml(voiceRoute.provider)} / ${escapeHtml(voiceRoute.model)}</b>
            <small>${escapeHtml([voiceRoute.billingMode, voiceRoute.credentialRef ? `ref:${voiceRoute.credentialRef}` : null, voiceRoute.quarantined ? 'UNAVAILABLE' : 'direct-voice'].filter(Boolean).join(' · '))}</small>
          </div>
          <div class="v13-dev-url" title="${escapeHtml(voiceRoute.endpoint)}">${escapeHtml(voiceRoute.endpoint)}</div>
        </div>`
      : '';
    routesSection = `<div class="v13-dev-sec">
      <div class="v13-dev-sec-hd"><span>AUTOMATER SERVER ROUTE TABLE</span><em>${fastRoutes.length} plan${voiceRoute ? ' + 1 ws' : ''} · api.automater.ai</em></div>
      <div class="v13-dev-list">${fastRows}${voiceRow}</div>
    </div>`;
  }

  let tracesSection = '';
  const traces = hosted?.recentTraces ?? [];
  if (traces.length > 0) {
    const traceRows = traces.slice(0, 4).map((t) => {
      const age = t.atMs > 0 ? shortAgeCompact(new Date(t.atMs).toISOString(), view.now) : '';
      const msLabel = t.ttftMs && t.durationMs
        ? `${t.ttftMs}/${t.durationMs}ms`
        : t.durationMs
          ? `${t.durationMs}ms`
          : t.ttftMs
            ? `ttft ${t.ttftMs}ms`
            : '';
      const tokLabel = (t.inputTokens || t.outputTokens) ? `${t.inputTokens ?? 0}→${t.outputTokens ?? 0}t` : '';
      const costUp = formatMicroUsd(t.upstreamCostMicrousd);
      const costRet = formatMicroUsd(t.retailChargedMicrousd);
      const costLabel = costUp && costRet ? `${costUp}→${costRet}` : costUp || costRet;
      const stats = [msLabel, tokLabel, costLabel, age].filter(Boolean).join(' · ');
      const hopsHtml = (t.attempts && t.attempts.length > 1)
        ? `<div class="v13-dev-hops">${t.attempts.map((a) => `<span class="v13-dev-hop is-${a.status === 'succeeded' ? 'ok' : 'err'}">#${a.attempt} ${escapeHtml(a.provider)}/${escapeHtml(a.model)} ${a.status === 'succeeded' ? `${a.durationMs}ms` : escapeHtml(a.errorCode || a.status)}</span>`).join('')}</div>`
        : '';
      return `<div class="v13-dev-trace${t.errorCode ? ' is-err' : ''}">
        <div class="v13-dev-trace-top">
          <span class="v13-dev-op is-${t.op === 'DIRECT-VOICE' ? 'ws' : 'plan'}">${escapeHtml(t.op)}</span>
          <b>${escapeHtml(t.provider)} / ${escapeHtml(t.model)}</b>
          ${t.errorCode ? `<em class="v13-dev-err">${escapeHtml(t.errorCode)}</em>` : ''}
          ${stats ? `<small>${escapeHtml(stats)}</small>` : ''}
        </div>
        <div class="v13-dev-url" title="${escapeHtml(`${t.hostedEndpoint} → ${t.endpoint}`)}">${escapeHtml(t.endpoint)}${t.credentialRef ? ` · ref:${escapeHtml(t.credentialRef)}` : ''}</div>
        ${hopsHtml}
      </div>`;
    }).join('');
    tracesSection = `<div class="v13-dev-sec">
      <div class="v13-dev-sec-hd"><span>CALLS VIA AUTOMATER HOSTED</span><em>${traces.length} recent · via api.automater.ai</em></div>
      <div class="v13-dev-list">${traceRows}</div>
    </div>`;
  }

  const routePathLabel = tel.isHostedFast
    ? `Via Automater Hosted → ${tel.primaryProvider.replace(/^(fast|voice)→/u, '')}`
    : /^(local|cli)/iu.test(tel.primaryProvider)
      ? 'Local On-Device (No cloud API)'
      : 'Direct BYOK (Own API key · Not Hosted)';

  const brainDisplay = tel.liveActive && !tel.brainActive
    ? `${tel.brainProvider} · ${tel.brainModel} (standby — Direct Live active)`
    : `${tel.brainProvider} · ${tel.brainModel}`;

  const detail = expanded
    ? `<div class="v13-dev-detail" data-render-key="v13-dev-detail">
        <div class="v13-dev-grid">
          <div class="v13-dev-cell"><span>PATH</span><b title="${escapeHtml(routePathLabel)}">${escapeHtml(routePathLabel)}</b></div>
          <div class="v13-dev-cell${tel.isActiveNow ? ' is-live' : ''}"><span>STATE</span><b>${escapeHtml(tel.activeState)}</b></div>
          <div class="v13-dev-cell${tel.brainActive ? ' is-live' : tel.liveActive ? ' is-dim' : ''}"><span>BRAIN</span><b title="${escapeHtml(brainDisplay)}">${escapeHtml(brainDisplay)}</b></div>
          <div class="v13-dev-cell"><span>API URL</span><b title="${escapeHtml(tel.primaryEndpoint)}">${escapeHtml(tel.primaryEndpoint)}${metaBits ? ` (${escapeHtml(metaBits)})` : ''}</b></div>
          <div class="v13-dev-cell${tel.liveActive ? ' is-live' : ' is-dim'}"><span>LIVE</span><b title="${escapeHtml(tel.liveDisplay)}">${escapeHtml(tel.liveDisplay)}</b></div>
          <div class="v13-dev-cell${tel.localSpeechActive ? ' is-live' : ' is-dim'}"><span>LOCAL</span><b title="${escapeHtml(tel.speechSummary)}">${escapeHtml(tel.speechSummary)}</b></div>
          <div class="v13-dev-cell${tel.coreRunning ? ' is-live' : ' is-dim'}"><span>CORE</span><b title="${escapeHtml(tel.coreSummary)}">${escapeHtml(tel.coreSummary)}</b></div>
          <div class="v13-dev-cell"><span>ROUTER</span><b title="${escapeHtml(`${tel.jevSummary} · ${tel.feedsSummary}`)}">${escapeHtml(tel.jevSummary)} · ${escapeHtml(tel.feedsSummary)}</b></div>
        </div>
        ${tracesSection}
        ${routesSection}
      </div>`
    : '';

  return `<aside class="v13-dev-dock${expanded ? ' is-open' : ''}${tel.isActiveNow ? ' is-active' : ''}" data-render-key="v13-dev-dock" role="region" aria-label="Official Developer Diagnostics">
    <button type="button" class="v13-dev-bar" data-action="v13-dev-toggle" aria-expanded="${expanded}" title="Official Local Diagnostics (${escapeHtml(tel.activeState)}) · ${escapeHtml(tel.primaryEndpoint)} — click to ${expanded ? 'collapse' : 'expand'}">
      <span class="v13-dev-tag"><i class="v13-dev-led" aria-hidden="true"></i>DEV</span>
      <span class="v13-dev-kv"><em class="v13-dev-k">NET</em><b title="${escapeHtml(tel.primaryProvider)}">${escapeHtml(compactNet)}</b></span>
      <span class="v13-dev-sep" aria-hidden="true">·</span>
      <span class="v13-dev-kv"><em class="v13-dev-k">MDL</em><b title="${escapeHtml(tel.primaryModel)}">${escapeHtml(tel.primaryModel)}</b></span>
      ${tel.badge ? `<span class="v13-dev-stat">${escapeHtml(tel.badge)}</span>` : ''}
      <span class="v13-dev-chev" aria-hidden="true">${expanded ? '▴' : '▾'}</span>
    </button>
    ${detail}
  </aside>`;
}
