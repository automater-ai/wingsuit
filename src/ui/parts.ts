// SPDX-License-Identifier: MPL-2.0
// Pieces every view shares: escaping, number and time formats, icons, key
// chips, switches and take rows. Pure: values in, HTML strings out.

import type { BarState, MiniState, ShortcutStatus, Take, WingsuitState } from '../contracts/ipc';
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

/** Escape untrusted text and highlight case-insensitive query tokens in `<mark class="hd-mark">`. */
export function highlightMatches(text: string, query: string): string {
  const terms = Array.from(
    new Set(
      query
        .trim()
        .split(/\s+/u)
        .map((t) => t.trim())
        .filter((t) => t.length > 0),
    ),
  ).sort((a, b) => b.length - a.length);
  if (terms.length === 0) return escapeHtml(text);
  const pattern = new RegExp(
    `(${terms.map((t) => t.replace(/[.*+?^${}()|[\]\\]/gu, '\\$&')).join('|')})`,
    'giu',
  );
  let out = '';
  let lastIndex = 0;
  for (const match of text.matchAll(pattern)) {
    const idx = match.index ?? 0;
    if (idx > lastIndex) out += escapeHtml(text.slice(lastIndex, idx));
    out += `<mark class="hd-mark">${escapeHtml(match[0])}</mark>`;
    lastIndex = idx + match[0].length;
  }
  if (lastIndex < text.length) out += escapeHtml(text.slice(lastIndex));
  return out;
}

/** Next to a question about an app that shows Control no buttons (Linux: mostly browsers). */
export function renderAccessibilityOffer(ws: WingsuitState | null | undefined): string {
  if (!ws?.pendingConfirm || typeof ws.accessibilityOn !== 'boolean') return '';
  return ws.accessibilityOn
    ? `<div class="ws-accessibility" role="status">
        <span>Accessibility is on. Now restart this app. If Control still asks every time, the app cannot show its buttons.</span>
      </div>`
    : `<div class="ws-accessibility">
        <span>Control cannot see the buttons in this app. Turn on accessibility, then restart the app.</span>
        <button type="button" class="ws-accessibility-on" data-action="wingsuit-accessibility">Turn on</button>
      </div>`;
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
  answers_port_unavailable: 'Mini could not open its local port for answers. Restart Mini to try again.',
  codex_hooks_not_changed: "That worked for Claude Code, but Mini could not change Codex's hook file.",
  usage_refresh_failed: 'Mini could not refresh usage right now.',
  mcp_path_unavailable: 'Mini could not find its executable. Reopen Mini from its installed location and try again.',
  chats_unavailable: 'Mini could not open the local chat index.',
  chats_refresh_failed: 'Mini could not refresh local chats right now.',
  chats_search_failed: 'Mini could not search local chats right now.',
  chats_read_failed: 'Mini could not read that chat session.',
  chat_session_missing: 'That chat session is no longer in the local index.',
  chat_folder_unavailable: 'That project folder is not available on this computer.',
  invalid_provider: 'That provider filter is not recognized.',
  wingsuit_empty_utterance: 'Click "Tap to talk", type a command, or choose an example below.',
  wingsuit_voice_empty: "Didn't catch any words — speak closer to your mic and try again.",
  wingsuit_voice_failed: 'Could not start listening on your microphone.',
  wingsuit_run_failed: 'Wingsuit could not complete that request. Try switching model or mode.',
  wingsuit_stopped: 'Stopped.',
  wingsuit_needs_accessibility: 'Allow Mini in Privacy & Security > Accessibility (System Settings), then try again.',
  wingsuit_own_click: 'Mini’s own Control was at work just now, so this did not count. Press it again.',
  wingsuit_accessibility_failed: 'Mini could not turn on accessibility. Turn it on in the settings of your desktop.',
  wingsuit_cli_timeout: 'The selected CLI timed out. Try a shorter command or switch providers.',
  wingsuit_cli_not_found: 'The selected CLI was not found on PATH. Pick CLI · codex, Ollama, or Offline Demo.',
  wingsuit_cli_auth: 'Sign-in expired for this CLI. Re-sign in or switch to CLI · codex.',
  wingsuit_cli_failed: 'The selected CLI returned an error. Check CLI sign-in or switch to CLI · codex.',
  wingsuit_quota_exceeded: 'API quota or rate limit reached. Switch to CLI · codex, CLI · claude, or Local · Ollama.',
  wingsuit_missing_key: 'That model needs its API key set. Pick a local CLI, Ollama, or Offline Demo.',
  wingsuit_http_failed: 'Could not reach the selected AI provider. Check your connection or switch models.',
  wingsuit_undo_failed: 'Wingsuit could not undo the last action.',
  wingsuit_invalid_provider: 'Use a valid vendor:model string, CLI, Ollama, or Demo.',
  mini_hosted_signin: 'Enter your Automater email in Wingsuit to sign in, or choose a local model.',
  mini_hosted_credits: 'Check your balance or add credits. Direct voice requires 20 available credits.',
  mini_hosted_rate: 'The voice or model limit was reached. Try again shortly.',
  mini_hosted_unavailable: 'Automater is unavailable. Refresh or choose a local model or your own key.',
  mini_hosted_code: 'Check the six-digit code or request a fresh one.',
  mini_hosted_email: 'Enter a valid email address.',
  mini_hosted_busy: 'Wait for the current request to finish.',
  mini_hosted_keyring: 'Unlock the system credential store and retry.',
  wingsuit_not_owner: 'Select Take over in Mini to control this screen.',
  wingsuit_seat_failed: 'Mini could not take over the Wingsuit seat.',
  wingsuit_live_needs_key: 'Add a Gemini or OpenAI API key in Options for sub-second Realtime — or use Hands-Free Live with Codex.',
  wingsuit_live_quota: 'Your API key has no credits remaining. Add a funded Gemini or OpenAI key in Options, or clear it to use Hands-Free Live.',
  wingsuit_live_quota_fallback: 'Env OpenAI key has no credits — running Hands-Free Live with Codex. Paste a Gemini key in Options for sub-second Realtime.',
  wingsuit_live_auth: 'Your API key was rejected by the provider. Check the key in Options.',
  wingsuit_live_failed: 'Live Realtime connection dropped. Check your API key or network and try again.',
  wingsuit_live_no_mic: 'No microphone found for Live Realtime mode.',
  wingsuit_local_only: 'Switch Brain to Gemini to enable cloud Live.',
  live_requires_cloud_provider: 'Switch Brain from Local-only to enable Live voice.',
  wingsuit_busy: 'Wait for the current Wingsuit task or Live session to stop first.',
  wingsuit_disclosure_required: 'Allow Wingsuit screen access before running commands.',
  wingsuit_app_not_found: 'Focus another app first to bind App scope.',
  wingsuit_app_target_unavailable: 'That app is closed or hidden. Open it, or press Change.',
  wingsuit_no_app_yet: 'Open an app first. Control works in the one you used last.',
  wingsuit_preview_unavailable: 'No picture right now.',
  wingsuit_app_out_of_reach: 'Bring the app you picked to the front, then try again.',
  wingsuit_mini_in_the_way: 'Mini is in the way. Move it, then try again.',
  wingsuit_picture_held: 'Mini cannot tell if a password shows, so it did not look at the screen.',
  note_too_large: 'Catch Pad exceeds the 64 KiB UTF-8 limit.',
  snippet_too_large: 'Snippet expansion exceeds the 4 KiB UTF-8 limit.',
  paste_blocked: 'Paste was blocked by the target app.',
  paste_failed: 'Could not paste into the target app.',
  lite_launch_failed: 'Could not open Automater Lite.',
  desktop_open_failed: 'Could not open Automater Desktop.',
  shortcut_reserved: 'That shortcut is reserved for another Mini action.',
  jev_missing_key: 'Save a TypeSafe Jev key first.',
  jev_local_only: 'Requires TypeSafe key & non-local brain.',
  jev_test_failed: 'Could not reach TypeSafe Jev. Check your API key and network.',
  triage_session_missing: 'That AI session is no longer waiting.',
  invalid_app_profile: 'Focus an app first to pin a voice profile.',
  // The user closed the folder picker: nothing to say.
  folder_not_chosen: '',
};

/** Whether a global summon shortcut is registered (assumes true when host omits status). */
export function shortcutRegistered(state: MiniState, key: keyof ShortcutStatus): boolean {
  return state.shortcutStatus ? Boolean(state.shortcutStatus[key]) : true;
}

/** Whether a secondary Lite portal link has an active destination (installed Lite or enabled Showcase). */
export function canOpenLitePortal(state: MiniState): boolean {
  if (!state.official) return false;
  if (state.litePresence === 'running' || state.litePresence === 'installed') return true;
  return !state.settings.hideLitePreview;
}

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
  wingsuit: svg(16, '<path d="M2 12.5 12 5.5l10 7-4.8 1.4-5.2-3.4-5.2 3.4Z"></path><path d="M12 10.5V19"></path>'),
  wingsuitLarge: svg(22, '<path d="M2 12.5 12 5.5l10 7-4.8 1.4-5.2-3.4-5.2 3.4Z"></path><path d="M12 10.5V19"></path>', 'stroke="currentColor" stroke-width="2.1"'),
  bolt: svg(15, '<path d="M13 2 4 14h7l-1 8 9-12h-7l1-8z"></path>'),
  micTab: svg(16, '<rect x="9" y="3" width="6" height="11" rx="3"></rect><path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3M9 21h6"></path>'),
  chat: svg(16, '<path d="M21 12a8 8 0 0 1-8 8H6l-3 2 1.2-3.6A8 8 0 1 1 21 12z"></path>'),
  search: svg(15, '<circle cx="11" cy="11" r="6.5"></circle><path d="m20 20-4.2-4.2"></path>'),
  searchLarge: svg(22, '<circle cx="10.5" cy="10.5" r="7"></circle><path d="m20.5 20.5-4.7-4.7"></path>', 'stroke="currentColor" stroke-width="2.25"'),
  refresh: svg(14, '<path d="M20 11a8 8 0 0 0-14.5-4.5M4 4v4h4M4 13a8 8 0 0 0 14.5 4.5M20 20v-4h-4"></path>'),
  history: svg(16, '<circle cx="12" cy="12" r="8.5"></circle><path d="M12 7.5V12l3 2"></path>'),
  speaker: svg(16, '<path d="M4 10v4h3l5 4V6L7 10zM15.5 9a4 4 0 0 1 0 6"></path>'),
  speakerOn: svg(16, '<path d="M4.5 9.5H7.2L11 6v12l-3.8-3.5H4.5a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1z"></path><path d="M14.8 8.6a4.8 4.8 0 0 1 0 6.8"></path><path d="M17.4 6a8.4 8.4 0 0 1 0 12"></path>'),
  speakerOff: svg(16, '<path d="M4.5 9.5H7.2L11 6v12l-3.8-3.5H4.5a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1z"></path><path d="M15 9l5 6M20 9l-5 6"></path>'),
  sliders: svg(16, '<path d="M4 7h10M18 7h2M4 17h2M10 17h10"></path><circle cx="16" cy="7" r="2"></circle><circle cx="8" cy="17" r="2"></circle>'),
  close: svg(16, '<path d="M6 6l12 12M18 6 6 18"></path>'),
  /** The single chevron of the compact Back control. */
  chevronLeft: svg(13, '<path d="M14.5 5.5 8 12l6.5 6.5"></path>', 'stroke="currentColor" stroke-width="2.2"'),
  chevronUp: svg(16, '<path d="m18.5 15.25-6.5-6.5-6.5 6.5"></path>', 'stroke="currentColor" stroke-width="2.3"'),
  chevronDown: svg(21, '<path d="m5.5 8.75 6.5 6.5 6.5-6.5"></path>', 'stroke="currentColor" stroke-width="2.3"'),
  copy: svg(13, '<rect x="9" y="9" width="11" height="11" rx="2"></rect><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path>', 'stroke="currentColor" stroke-width="2"'),
  aiSpark: svg(14, '<path d="M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9Z"></path>', 'stroke="currentColor" stroke-width="1.9"'),
  gear: svg(15, '<circle cx="12" cy="12" r="3"></circle><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51h.01a1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.01a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"></path>', 'stroke="currentColor" stroke-width="1.8"'),
  mic: svg(17, MIC, ACCENT_STROKE),
  micLarge: svg(22, MIC, 'stroke="currentColor" stroke-width="2.1"'),
  /** The mic as the control that starts a take. */
  micButton: `<button type="button" class="mic-button" aria-label="Start dictation" data-action="dictation-start">${svg(17, MIC, ACCENT_STROKE)}</button>`,
  micSmall: svg(14, MIC),
  appsGrid: svg(15, '<rect x="3.5" y="3.5" width="7" height="7" rx="1.8"></rect><rect x="13.5" y="3.5" width="7" height="7" rx="1.8"></rect><rect x="3.5" y="13.5" width="7" height="7" rx="1.8"></rect><rect x="13.5" y="13.5" width="7" height="7" rx="1.8"></rect>', 'stroke="currentColor" stroke-width="1.9"'),
  liteDesk: svg(18, '<rect x="3" y="4" width="18" height="16" rx="2.5"></rect><path d="M3 9h18M9 9v11"></path>', 'stroke="currentColor" stroke-width="1.9"'),
  monitor: svg(18, '<rect x="3" y="4" width="18" height="12" rx="2.2"></rect><path d="M8 20h8M12 16v4"></path>', 'stroke="currentColor" stroke-width="1.9"'),
  phone: svg(18, '<rect x="7" y="2.5" width="10" height="19" rx="2.5"></rect><path d="M11 18h2"></path>', 'stroke="currentColor" stroke-width="1.9"'),
  stop: svg(13, '<rect x="5.5" y="5.5" width="13" height="13" rx="2.5" fill="currentColor" stroke="none"></rect>'),
  activity: svg(15, '<path d="M4 6h16M4 12h10M4 18h14"></path>', 'stroke="currentColor" stroke-width="1.9"'),
  externalLink: svg(13, '<path d="M14 5h5v5M19 5l-9 9M10 7H6a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h9a2 2 0 0 0 2-2v-4"></path>', 'stroke="currentColor" stroke-width="2"'),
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
