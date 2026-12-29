// SPDX-License-Identifier: MPL-2.0
// Footer rings and Settings → Usage. Pure: state in, escaped HTML out.

import type { MiniState, MiniUsage, UsageProviderId, UsageReading, UsageWindow } from '../contracts/ipc';
import { escapeHtml, relativeTime, settingsGroup } from './parts';

/** How many providers a person can pick. The host keeps the same limit (`MAX_USAGE_PROVIDERS` in usage.rs). */
export const MAX_USAGE_PICKS = 6;

/** Every provider a person can pick, in the order the strip draws its rings. */
export const USAGE_PROVIDERS: readonly { id: UsageProviderId; label: string; name: string; app: string }[] = [
  { id: 'claude', label: 'Claude', name: 'Claude Code', app: 'Claude Code' },
  { id: 'codex', label: 'Codex', name: 'Codex', app: 'Codex' },
  { id: 'kimi', label: 'Kimi', name: 'Kimi Code', app: 'Kimi Code' },
  { id: 'grok', label: 'Grok', name: 'Grok', app: 'Grok' },
  { id: 'grok-bot', label: 'Grok Bot', name: 'Grok Bot', app: 'Grok Bot' },
  { id: 'antigravity', label: 'Antigravity', name: 'Antigravity', app: 'Antigravity' },
  { id: 'zai', label: 'Z.ai', name: 'Z.ai GLM', app: 'Z.ai GLM' },
];

/** The picks after a tap on one provider: off if it was on, otherwise added while there is room. */
export function toggleUsagePick(picks: readonly UsageProviderId[], id: UsageProviderId): UsageProviderId[] {
  if (picks.includes(id)) return picks.filter((pick) => pick !== id);
  return picks.length < MAX_USAGE_PICKS ? [...picks, id] : [...picks];
}

const TONE_COLOR = {
  // The low tone follows the accent (`.usage-ring-svg` in styles.css).
  blue: 'currentColor',
  amber: '#f4c86a',
  orange: '#ff9b6a',
} as const;

export type UsageTone = keyof typeof TONE_COLOR;

/** blue < 65 ≤ amber < 85 ≤ orange */
export function usageTone(percent: number): UsageTone {
  if (percent >= 85) return 'orange';
  if (percent >= 65) return 'amber';
  return 'blue';
}

/** The tighter plan window: whichever of 5-hour or weekly is fuller. */
export function fullerWindow(windows: UsageWindow[]): UsageWindow | undefined {
  if (windows.length === 0) return undefined;
  return windows.reduce((best, window) => (window.usedPercent > best.usedPercent ? window : best));
}

function meta(id: UsageProviderId): (typeof USAGE_PROVIDERS)[number] {
  return USAGE_PROVIDERS.find((row) => row.id === id) ?? { id, label: id, name: id, app: id };
}

function shortName(reading: UsageReading): string {
  return reading.label || meta(reading.provider).name;
}

function ringSvg(percent: number, tone: UsageTone, dashed = false): string {
  const r = 8.5;
  const c = 2 * Math.PI * r;
  const filled = (Math.max(0, Math.min(100, percent)) / 100) * c;
  if (dashed) {
    return `<svg width="22" height="22" viewBox="0 0 22 22" aria-hidden="true"><circle cx="11" cy="11" r="${r}" fill="none" stroke="#3a4a60" stroke-width="3" stroke-dasharray="3 3"/></svg>`;
  }
  return `<svg class="usage-ring-svg" width="22" height="22" viewBox="0 0 22 22" aria-hidden="true"><circle cx="11" cy="11" r="${r}" fill="none" stroke="#2a3a50" stroke-width="3"/><circle cx="11" cy="11" r="${r}" fill="none" stroke="${TONE_COLOR[tone]}" stroke-width="3" stroke-linecap="round" stroke-dasharray="${filled.toFixed(2)} ${c.toFixed(2)}" transform="rotate(-90 11 11)"/></svg>`;
}

function displayPercent(value: number): number {
  return Math.round(value);
}

function resetLine(resetsAt: string | null, now: number): string {
  if (!resetsAt) return '';
  const then = Date.parse(resetsAt);
  if (Number.isNaN(then)) return '';
  const date = new Date(then);
  const startOfToday = new Date(now).setHours(0, 0, 0, 0);
  if (then >= startOfToday && then < startOfToday + 86_400_000) {
    return `resets ${date.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}`;
  }
  return `resets ${date.toLocaleDateString([], { weekday: 'short' })}`;
}

function sourceLine(reading: UsageReading, now: number, official = true): string {
  const ago = reading.checkedAt ? relativeTime(reading.checkedAt, now) : '';
  const base = official ? 'from Automater Lite' : 'Shared local cache';
  return ago && reading.state === 'ok' ? `${base} · ${ago}` : base;
}

export function usagePopover(reading: UsageReading, now: number, official = true): string {
  const primary = fullerWindow(reading.windows);
  const other = reading.windows.find((window) => window !== primary);
  const name = shortName(reading);
  const primaryPct = primary ? displayPercent(primary.usedPercent) : 0;
  const primaryTone = usageTone(primaryPct);
  const reset = primary ? resetLine(primary.resetsAt, now) : '';
  const otherPct = other ? displayPercent(other.usedPercent) : 0;
  const otherBlock = other
    ? `<div class="usage-pop-row"><span>${escapeHtml(other.label)} limit</span><b>${otherPct}%</b></div>
      <div class="usage-bar"><span style="width:${otherPct}%;background:${TONE_COLOR[usageTone(otherPct)]}"></span></div>`
    : '';
  const stale = reading.state === 'error' ? '<div class="usage-pop-row muted"><span>Couldn\'t check. Last good value is shown.</span></div>' : '';
  const signin = reading.state === 'signin'
    ? `<div class="usage-pop-row"><span>${escapeHtml(`Sign in again in ${meta(reading.provider).app}`)}</span></div>`
    : '';
  const needs = reading.state === 'needs-lite'
    ? `<div class="usage-pop-row"><span>${official ? 'Needs Automater Lite' : 'Needs desktop companion'}</span></div>`
    : '';
  const unavailable = reading.state === 'unavailable'
    ? '<div class="usage-pop-row"><span>Not available on this Mac yet</span></div>'
    : '';
  const numbers = primary && reading.state !== 'signin' && reading.state !== 'unavailable' && reading.state !== 'needs-lite'
    ? `<div class="usage-pop-row"><span>${escapeHtml(primary.label)} limit</span><b>${primaryPct}%</b></div>
      <div class="usage-bar"><span style="width:${primaryPct}%;background:${TONE_COLOR[primaryTone]}"></span></div>
      ${reset ? `<div class="usage-pop-row muted"><span>${escapeHtml(reset)}</span></div>` : ''}
      ${otherBlock}`
    : '';
  const liteRow = official
    ? '<button type="button" class="usage-pop-link" data-action="destination" data-value="lite" data-menu="usage-popover">See every provider in Automater Lite <span aria-hidden="true">↗</span></button>'
    : '';
  return `<div class="usage-pop" role="dialog" aria-label="${escapeHtml(name)} usage">
      <div class="usage-pop-head"><b>${escapeHtml(name)}</b><span class="muted">${escapeHtml(sourceLine(reading, now, official))}</span></div>
      ${signin}${needs}${unavailable}${stale}${numbers}
      <button type="button" class="usage-pop-link" data-action="show-usage">Usage on the strip</button>
      ${liteRow}
    </div>`;
}

function ringButton(reading: UsageReading, official = true): string {
  const name = shortName(reading);
  if (reading.state === 'needs-lite') {
    const label = official ? `${name} usage needs Automater Lite` : `${name} usage needs desktop companion`;
    const tag = official ? 'Lite' : '—';
    return `<button type="button" class="usage-ring needs" aria-label="${escapeHtml(label)}" data-action="usage-ring" data-value="${escapeHtml(reading.provider)}">${ringSvg(0, 'blue', true)}<span class="usage-ring-label">${escapeHtml(name)}</span><span class="usage-ring-pct muted">${tag}</span></button>`;
  }
  if (reading.state === 'signin') {
    return `<button type="button" class="usage-ring" aria-label="${escapeHtml(`Sign in again in ${meta(reading.provider).app}`)}" data-action="usage-ring" data-value="${escapeHtml(reading.provider)}">${ringSvg(0, 'blue', true)}<span class="usage-ring-label">${escapeHtml(name)}</span><span class="usage-ring-pct muted">In</span></button>`;
  }
  if (reading.state === 'unavailable') {
    return `<button type="button" class="usage-ring" aria-label="${escapeHtml(name)} not available on this Mac yet" data-action="usage-ring" data-value="${escapeHtml(reading.provider)}">${ringSvg(0, 'blue', true)}<span class="usage-ring-label">${escapeHtml(name)}</span><span class="usage-ring-pct muted">—</span></button>`;
  }
  const primary = fullerWindow(reading.windows);
  if (!primary) {
    const label = reading.state === 'error' ? "Couldn't check" : reading.state === 'checking' ? 'Checking' : `${name} usage`;
    return `<button type="button" class="usage-ring" aria-label="${escapeHtml(label)}" data-action="usage-ring" data-value="${escapeHtml(reading.provider)}">${ringSvg(0, 'blue', true)}<span class="usage-ring-label">${escapeHtml(name)}</span><span class="usage-ring-pct muted">${reading.state === 'error' ? '—' : '…'}</span></button>`;
  }
  const pct = displayPercent(primary.usedPercent);
  const tone = usageTone(primary.usedPercent);
  const stale = reading.state === 'error' ? ' is-stale' : '';
  const aria = reading.state === 'error'
    ? `${name} couldn't check, last ${pct}% of ${primary.label} limit used`
    : `${name} ${pct}% of ${primary.label} limit used`;
  return `<button type="button" class="usage-ring${stale}" data-tone="${tone}" aria-label="${escapeHtml(aria)}" data-action="usage-ring" data-value="${escapeHtml(reading.provider)}">${ringSvg(primary.usedPercent, tone)}<span class="usage-ring-label">${escapeHtml(name)}</span><span class="usage-ring-pct">${pct}%</span></button>`;
}

function ringsFor(usage: MiniUsage, picks: UsageProviderId[]): UsageReading[] {
  return picks.map((id) => usage.readings.find((reading) => reading.provider === id) ?? {
    provider: id,
    label: meta(id).name,
    source: 'mini',
    state: 'checking',
    windows: [],
    checkedAt: null,
  });
}

/** The strip and footer show the same readings and availability states. */
export function stripUsage(state: MiniState): string {
  return ringsFor(state.usage, state.settings.usageProviders)
    .map((reading) => ringButton(reading, state.official))
    .join('');
}

/** Right side of the footer: the word count, then a ring per pick or Show usage. */
export function usageFooter(
  usage: MiniUsage,
  picks: UsageProviderId[],
  wordsHtml: string,
  popover: UsageProviderId | undefined,
  now: number,
  official = true,
): string {
  if (picks.length === 0) {
    return `<span class="usage-end">${wordsHtml}<button type="button" class="chip-button usage-show" data-action="show-usage">Show usage</button></span>`;
  }
  const trimmed = wordsHtml.replace(' dictated', '');
  const readings = ringsFor(usage, picks);
  const items = readings.map((reading) => ringButton(reading, official)).join('');
  const open = readings.find((reading) => reading.provider === popover);
  const pop = open ? usagePopover(open, now, official) : '';
  return `<span class="usage-end">${trimmed}<span class="usage-rings">${items}</span></span>${pop}`;
}

function rowNote(id: UsageProviderId, state: MiniState, picked: boolean): string {
  const available = state.usage.available.find((row) => row.provider === id);
  const reading = state.usage.readings.find((row) => row.provider === id);
  if (reading?.state === 'needs-lite' || available?.needsLite) {
    return state.official
      ? 'Streams locally from free Automater Lite. Mini never reads your AI login tokens.'
      : 'Streams locally from a desktop companion’s shared cache. Mini never reads your AI login tokens.';
  }
  if (reading?.state === 'signin') {
    return `Sign in again in ${meta(id).app}`;
  }
  if (reading?.state === 'unavailable' || (id === 'claude' && available && !available.signedIn && state.platform === 'macos' && !reading)) {
    return 'Not available on this Mac yet';
  }
  if (available && !available.signedIn) {
    return state.official
      ? 'Streams locally from free Automater Lite.'
      : 'Streams locally from a desktop companion’s shared cache.';
  }
  if (!available) {
    return state.official
      ? 'Install free Automater Lite to stream live quota here.'
      : 'Connect a desktop companion to stream live quota here.';
  }
  if (!picked) {
    return state.official
      ? `Available from Lite · pick up to ${MAX_USAGE_PICKS}.`
      : `Available from shared cache · pick up to ${MAX_USAGE_PICKS}.`;
  }
  const primary = reading ? fullerWindow(reading.windows) : undefined;
  const window = primary ? `${primary.label.toLowerCase()} limit` : 'plan limits';
  return state.official
    ? `From Automater Lite · ${window}`
    : `Shared cache · ${window}`;
}

function providerRow(id: UsageProviderId, state: MiniState): string {
  const { name } = meta(id);
  const picks = state.settings.usageProviders;
  const picked = picks.includes(id);
  const reading = state.usage.readings.find((row) => row.provider === id);
  const available = state.usage.available.find((row) => row.provider === id);
  const needsLite = reading?.state === 'needs-lite' || Boolean(available?.needsLite);
  const unavailable = reading?.state === 'unavailable';
  const locked = picks.length >= MAX_USAGE_PICKS;
  const disabled = (!picked && locked) || (!picked && (needsLite || unavailable));
  const badge = needsLite
    ? (state.official ? ' <span class="usage-badge">Needs Lite</span>' : ' <span class="usage-badge">Needs desktop companion</span>')
    : '';
  const primary = reading && (reading.state === 'ok' || reading.state === 'error') ? fullerWindow(reading.windows) : undefined;
  const ring = primary
    ? `<span class="usage-row-ring">${ringSvg(primary.usedPercent, usageTone(primary.usedPercent))}<b>${displayPercent(primary.usedPercent)}%</b></span>`
    : '';
  return `<label class="setting-row usage-provider${disabled ? ' is-disabled' : ''}">
      <input type="checkbox" data-action="usage-toggle" data-value="${escapeHtml(id)}"${picked ? ' checked' : ''}${disabled ? ' disabled' : ''}>
      <div class="model-names"><span class="setting-label">${escapeHtml(name)}${badge}</span>
      <span class="setting-note">${escapeHtml(rowNote(id, state, picked))}</span></div>${ring}
    </label>`;
}

export function usageSettings(state: MiniState): string {
  const rows = USAGE_PROVIDERS.map((row) => providerRow(row.id, state)).join('');
  const hasLive = state.usage.readings.some((row) => row.state === 'ok');
  const source = hasLive
    ? (state.official
      ? '<div class="setting-row"><div class="model-names"><span class="setting-label">Numbers from Automater Lite</span><span class="setting-note">Read locally from Automater Lite’s shared cache. Mini never reads your AI login tokens or queries provider APIs.</span></div></div>'
      : '<div class="setting-row"><div class="model-names"><span class="setting-label">Shared cache</span><span class="setting-note">Read locally from the shared cache. Mini never reads your AI login tokens or queries provider APIs.</span></div></div>')
    : (state.official
      ? '<div class="setting-row"><div class="model-names"><span class="setting-label">Powered by Automater Lite (free)</span><span class="setting-note">Mini never reads your AI login tokens. Install free Automater Lite to stream live quota rings and usage bars here automatically.</span></div></div>'
      : '<div class="setting-row"><div class="model-names"><span class="setting-label">Shared cache</span><span class="setting-note">Mini never reads your AI login tokens. Connect a desktop companion to stream live quota rings locally.</span></div></div>');
  const companionGroup = state.official && !hasLive && !state.settings.hideLitePreview
    ? settingsGroup(
      'Companion app',
      `<div class="setting-row"><div class="model-names"><span class="setting-label">Automater Lite</span><span class="setting-note">Free companion for live AI usage rings, charts, and alerts across every provider.</span></div><div class="setting-actions"><button type="button" class="chip-button" data-action="open-lite-download">Install Lite (free) ↗</button><button type="button" class="chip-button" data-action="hide-lite-preview">Dismiss</button></div></div>`,
    )
    : (state.official && hasLive && !state.settings.hideLitePreview
      ? settingsGroup('Every provider', '<div class="setting-row"><div class="model-names"><span class="setting-label">Automater Lite</span><span class="setting-note">Shows usage for every AI tool you use, with alerts before a limit.</span></div><button type="button" class="chip-button" data-action="destination" data-value="lite" data-menu="usage">Get Lite ↗</button></div>')
      : '');
  return settingsGroup(`Show in the strip and footer (up to ${MAX_USAGE_PICKS})`, rows)
    + settingsGroup('Where the numbers come from', source)
    + companionGroup;
}
