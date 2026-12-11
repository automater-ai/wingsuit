// SPDX-License-Identifier: MPL-2.0
// Pieces every view shares: escaping, number and time formats, icons, key
// chips, switches and take rows. Pure: values in, HTML strings out.

import type { BarState, MiniState, Take } from '../contracts/ipc';
import { shortcutParts } from '../shortcut';

const HTML_ESCAPES: Record<string, string> = {
  '&': '&amp;',
  '<': '&lt;',
  '>': '&gt;',
  '"': '&quot;',
  "'": '&#39;',
};

export function escapeHtml(value: string): string {
  return value.replace(/[&<>"']/g, (char) => HTML_ESCAPES[char]);
}

/** Shown only when a section is taller than the active monitor's work area. */
export function pageControls(regionId: string): string {
  return `<nav class="drawer-pages" aria-label="Page navigation">
    <button type="button" data-action="page-previous" aria-controls="${regionId}">Previous</button>
    <span class="page-count" role="status"></span>
    <button type="button" data-action="page-next" aria-controls="${regionId}">Next</button>
  </nav>`;
}

/** What the window says for each error code the host answers. */
const ERROR_COPY: Record<string, string> = {
  not_implemented: 'Not available in this build yet.',
  models_missing: 'The speech models are not downloaded yet.',
  engine_missing: 'The speech engine is missing from this build.',
  engine_failed: 'The speech engine stopped. Try again.',
  memory_low: 'Your computer is low on memory, so Mini could not load its speech model. Close some apps and try again.',
  mic_unavailable: 'No microphone found.',
  mic_denied: 'Mini cannot use the microphone. Check your system privacy settings.',
  owner_foreign: 'Another app is handling dictation.',
  invalid_hotkey: 'That key combination cannot be used.',
  invalid_models_dir: 'That folder cannot be used.',
  transcript_not_saved: 'Mini could not save this dictation to voice activity. You can still copy it.',
  transcribe_blank: 'The final pass did not find any words.',
  capture_interrupted: 'The microphone stopped during dictation.',
  invalid_dictionary_entry: 'Enter a preferred spelling and a valid spoken variant.',
  dictionary_entry_missing: 'This term is no longer in the dictionary.',
  dictionary_not_saved: 'Mini could not save the dictionary.',
  destination_open_failed: 'Mini could not open your browser.',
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
  activity_clear_failed: 'Mini could not clear all voice activity.',
  activity_line_missing: 'This agent line is no longer in voice activity.',
  invalid_voice: 'That voice cannot be used.',
  hooks_not_installed: "Mini could not change that project's settings.",
  usage_refresh_failed: 'Mini could not refresh usage right now.',
  chats_unavailable: 'Mini could not open the local chat index.',
  chats_refresh_failed: 'Mini could not refresh local chats right now.',
  chats_search_failed: 'Mini could not search local chats right now.',
  chats_read_failed: 'Mini could not read that chat session.',
  chat_session_missing: 'That chat session is no longer in the local index.',
  chat_folder_unavailable: 'That project folder is not available on this computer.',
  invalid_provider: 'That provider filter is not recognized.',
  // The user closed the folder picker: nothing to say.
  folder_not_chosen: '',
};

/** Plain words for an error code (`code` or `code: detail`), never the code;
 * an empty string means say nothing. */
export function errorSentence(code: string): string {
  const key = code.split(':')[0].trim();
  return Object.hasOwn(ERROR_COPY, key) ? ERROR_COPY[key] : 'Something went wrong.';
}

/** The line under the hotkey on the Voice card and in Settings; null says
 * nothing (armed, or standing by). */
export function hotkeyLine(state: MiniState, tab: 'voice' | 'settings'): string | null {
  switch (state.hotkeyState) {
    case 'shared':
      return 'Another app uses this hotkey too, so both react when you press it.';
    case 'refused':
      return tab === 'voice'
        ? 'That hotkey is already used by another app. Pick another one in Settings.'
        : 'That hotkey is already used by another app.';
    default:
      return null;
  }
}

/** Whole decimal megabytes, the unit the window uses. */
export function megabytes(bytes: number): number {
  return Math.round(bytes / 1_000_000);
}

/** `312 MB of 716 MB` */
export function bytesProgress(doneBytes: number, totalBytes: number): string {
  return `${megabytes(doneBytes)} MB of ${megabytes(totalBytes)} MB`;
}

export function percent(doneBytes: number, totalBytes: number): number {
  return totalBytes > 0 ? Math.min(100, Math.round((doneBytes / totalBytes) * 100)) : 0;
}

export function durationSeconds(durationMs: number): string {
  return `${(durationMs / 1000).toFixed(1)} s`;
}

/** `0:04` */
export function formatElapsed(elapsedMs: number): string {
  const seconds = Math.max(0, Math.floor(elapsedMs / 1000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
}

/** `Just now`, `12 min ago`, `1 hr ago`, `Yesterday`, else the date. */
export function relativeTime(at: string, now: number): string {
  const then = Date.parse(at);
  if (Number.isNaN(then)) return '';
  const minutes = Math.floor((now - then) / 60_000);
  if (minutes < 1) return 'Just now';
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} hr ago`;
  const startOfToday = new Date(now).setHours(0, 0, 0, 0);
  if (then >= startOfToday - 86_400_000) return 'Yesterday';
  return new Date(then).toLocaleDateString();
}

/** `Automater Mini v0.1.0`, or the community build's name. */
export function productLine(state: MiniState): string {
  return `${state.official ? 'Automater Mini' : 'Mini (community build)'} v${state.version}`;
}

const svg = (size: number, body: string, attrs = 'stroke="currentColor" stroke-width="2"') =>
  `<svg viewBox="0 0 24 24" width="${size}" height="${size}" fill="none" ${attrs} stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;

const MIC = '<rect x="9" y="3" width="6" height="11" rx="3"></rect><path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3"></path>';
/** Icons drawn in the accent colour (`.accent-stroke` in styles.css). */
const ACCENT_STROKE = 'class="accent-stroke" stroke="currentColor" stroke-width="2"';

export const icons = {
  micTab: svg(16, '<rect x="9" y="3" width="6" height="11" rx="3"></rect><path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3M9 21h6"></path>'),
  chat: svg(16, '<path d="M21 12a8 8 0 0 1-8 8H6l-3 2 1.2-3.6A8 8 0 1 1 21 12z"></path>'),
  search: svg(15, '<circle cx="11" cy="11" r="6.5"></circle><path d="m20 20-4.2-4.2"></path>'),
  refresh: svg(14, '<path d="M20 11a8 8 0 0 0-14.5-4.5M4 4v4h4M4 13a8 8 0 0 0 14.5 4.5M20 20v-4h-4"></path>'),
  history: svg(16, '<circle cx="12" cy="12" r="8.5"></circle><path d="M12 7.5V12l3 2"></path>'),
  speaker: svg(16, '<path d="M4 10v4h3l5 4V6L7 10zM15.5 9a4 4 0 0 1 0 6"></path>'),
  sliders: svg(16, '<path d="M4 7h10M18 7h2M4 17h2M10 17h10"></path><circle cx="16" cy="7" r="2"></circle><circle cx="8" cy="17" r="2"></circle>'),
  close: svg(16, '<path d="M6 6l12 12M18 6 6 18"></path>'),
  /** The single chevron of the compact Back control. */
  chevronLeft: svg(13, '<path d="M14.5 5.5 8 12l6.5 6.5"></path>', 'stroke="currentColor" stroke-width="2.2"'),
  mic: svg(17, MIC, ACCENT_STROKE),
  /** The mic as the control that starts a take. */
  micButton: `<button type="button" class="mic-button" aria-label="Start dictation" data-action="dictation-start">${svg(17, MIC, ACCENT_STROKE)}</button>`,
  micSmall: svg(14, MIC),
  check: svg(14, '<path d="m5 12 5 5L20 7"></path>', 'stroke="currentColor" stroke-width="2.4"'),
  done: svg(14, '<path d="M5 12.5l4.5 4.5L19 7.5"></path>', 'stroke="currentColor" stroke-width="2.4"'),
  lock: svg(20, '<rect x="5" y="11" width="14" height="9" rx="2"></rect><path d="M8 11V8a4 4 0 0 1 8 0v3"></path>'),
  folder: (size: number) =>
    svg(size, '<path d="M3 7a1 1 0 0 1 1-1h5l2 2h8a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z"></path>', ACCENT_STROKE),
  pause: svg(13, '<path d="M9 6v12M15 6v12"></path>', 'stroke="currentColor" stroke-width="2.4"'),
};

/** A named group in Mini's V2 settings, with the host controls inside it. */
export function settingsGroup(title: string, content: string): string {
  return `<section class="mini-setting-group" aria-label="${escapeHtml(title)}"><h3>${escapeHtml(title)}</h3><div class="mini-setting-group-body">${content}</div></section>`;
}

export function keyChips(accelerator: string): string {
  return shortcutParts(accelerator)
    .map((part) => `<kbd>${escapeHtml(part)}</kbd>`)
    .join('+');
}

export function toggleSwitch(label: string, checked: boolean, action: string, extraClass = ''): string {
  return `<button type="button" role="switch" class="switch${extraClass ? ` ${extraClass}` : ''}" aria-checked="${checked}" aria-label="${escapeHtml(label)}" data-action="${action}"><span aria-hidden="true"></span></button>`;
}

/** The ring's length: a circle of radius 8. */
const RING = 2 * Math.PI * 8;

/** The bar's countdown: a thin ring that drains, the whole seconds left inside. */
export function countdownRing(countdown: BarState['countdown']): string {
  if (!countdown) return '';
  const { leftMs, totalMs } = countdown;
  const drained = totalMs > 0 ? RING * (1 - leftMs / totalMs) : RING;
  // The drain runs on from where the host's clock is; under reduced motion
  // the ring steps once a second instead.
  return `<span class="countdown" aria-hidden="true">
    <svg viewBox="0 0 20 20" width="20" height="20"><circle class="countdown-track" cx="10" cy="10" r="8"></circle><circle class="countdown-ring" cx="10" cy="10" r="8" style="stroke-dashoffset:${drained.toFixed(2)};animation-duration:${totalMs}ms;animation-delay:-${totalMs - leftMs}ms"></circle></svg>
    <span class="countdown-digit">${Math.ceil(leftMs / 1000)}</span>
  </span>`;
}

/** `end`: drawn at the right of the row (the bar's countdown). */
export function takeRow(take: Take, now: number, options: { fresh?: boolean; detail?: boolean; end?: string } = {}): string {
  const meta = options.detail
    ? `<span>${escapeHtml(relativeTime(take.at, now))}</span><span>${escapeHtml(`${take.engine} · ${take.model}`)}</span>${take.inserted ? '<span class="in-badge">IN</span>' : ''}`
    : `<span>${escapeHtml(relativeTime(take.at, now))}</span>`;
  return `<div class="take${options.fresh ? ' is-fresh' : ''}${options.detail ? ' is-detail' : ''}">
    <p>${escapeHtml(take.text)}</p>
    <div class="take-meta">${meta}<button type="button" class="link-button" data-action="copy" data-take="${escapeHtml(take.id)}">Copy</button>${options.end ?? ''}</div>
  </div>`;
}
