// SPDX-License-Identifier: MPL-2.0
// The Voice tab. One card per state: another app holds the dictation seat
// (HandledByLite), models still missing (FirstRun), then idle (Main), a take
// in progress (VoiceListening) or just finished (VoiceResult).

import type { MiniState, ModelFileState } from '../contracts/ipc';
import type { View } from './app';
import {
  bytesProgress,
  errorSentence,
  escapeHtml,
  formatElapsed,
  hotkeyLine,
  icons,
  keyChips,
  megabytes,
  percent,
  takeRow,
} from './parts';

/** Bar heights of the listening waveform, as drawn. */
const WAVE = [6, 12, 19, 10, 23, 14, 8, 17, 21, 11, 15, 7, 13, 5];

function badge(kind: string, label: string): string {
  return `<span class="badge badge-${kind}">${escapeHtml(label)}</span>`;
}

export function modeRow(state: MiniState): string {
  const mode = state.settings.hotkeyMode;
  const button = (value: string, label: string) =>
    `<button type="button" aria-pressed="${mode === value}" data-action="set" data-key="hotkeyMode" data-value="${value}">${label}</button>`;
  const hint = mode === 'toggle' ? 'Press once to start, again to finish.' : 'Hold to talk, release to finish.';
  return `<div class="mode-row">
    <div class="segmented" role="group" aria-label="Hotkey mode">${button('toggle', 'Toggle')}${button('hold', 'Hold')}</div>
    <span class="hint">${hint}</span>
  </div>`;
}

/** `end`: drawn at the right of the newest row (the bar's countdown). */
export function lastTakes(view: View, count: number, standby = false, end = ''): string {
  const fresh = view.state.phase === 'result' ? view.state.lastResult?.id : undefined;
  const rows = view.history
    .slice(0, count)
    .map((take, index) => takeRow(take, view.now, { fresh: take.id === fresh, end: index === 0 ? end : '' }))
    .join('');
  return `<div class="card takes${standby ? ' is-standby' : ''}">
    <div class="takes-head"><b>${standby ? 'Last takes in Mini' : 'Last takes'}</b><a href="#history" data-action="tab" data-tab="history">${view.state.bar ? 'All history' : 'Voice activity'}</a></div>
    ${rows}
  </div>`;
}

function idle(view: View): string {
  const { state } = view;
  const error = state.phase === 'error';
  const heard = hotkeyLine(state, 'voice');
  return `<div class="card">
    <div class="card-head"><b class="card-title">Dictation</b>${error ? badge('listening', 'Error') : badge('ready', 'Ready')}</div>
    <div class="voice-bar">
      ${icons.micButton}
      <span class="dots" aria-hidden="true">••••</span>
      <span class="keys">${keyChips(state.settings.hotkey)}</span>
    </div>
    ${heard ? `<span class="hint">${escapeHtml(heard)}</span>` : ''}
    ${error && state.errorMessage ? `<span class="hint">${escapeHtml(errorSentence(state.errorMessage))}</span>` : ''}
    ${modeRow(state)}
  </div>`;
}

/** The live words: final text bright, then the not-yet-final tail grey. */
export function liveWords(state: MiniState): string {
  const tail = state.liveTentative
    ? `${state.liveText ? ' ' : ''}<span class="live-tentative">${escapeHtml(state.liveTentative)}</span>`
    : '';
  return escapeHtml(state.liveText) + tail;
}

function listening(view: View): string {
  const { state } = view;
  const bars = WAVE.map((height) => `<span style="height:${height}px"></span>`).join('');
  const label = state.phase === 'transcribing' ? badge('downloading', 'Transcribing') : badge('listening', 'Listening');
  // Nothing to stop or cancel while the words are being worked out.
  const busy = state.phase === 'transcribing' ? ' disabled' : '';
  const hint = state.willPaste
    ? 'Stop pastes the take where your cursor is. Cancel throws it away.'
    : 'Stop keeps the take here for you to copy. Cancel throws it away.';
  // The final pass could not load yet (low memory); Stop still tries it.
  const problem = state.errorMessage ? errorSentence(state.errorMessage) : '';
  return `<div class="card is-active">
    <div class="card-head"><b class="card-title">Dictation</b>${label}</div>
    <div class="live-box">
      <div class="live-row">
        <span class="rec-dot" aria-hidden="true"></span>
        <span class="wave" aria-hidden="true">${bars}</span>
        <span class="elapsed">${formatElapsed(state.elapsedMs)}</span>
      </div>
      <p class="live-text">${liveWords(state)}<span class="caret" aria-hidden="true"></span></p>
    </div>
    ${problem ? `<span class="hint">${escapeHtml(problem)}</span>` : ''}
    <div class="button-row">
      <button type="button" class="primary-button" data-action="dictation-stop"${busy}>Stop</button>
      <button type="button" class="secondary-button" data-action="dictation-cancel"${busy}>Cancel</button>
    </div>
    <span class="hint">${hint}</span>
  </div>`;
}

const KEPT_LINE = 'Mini saved the live words because the final pass failed.';

function result(view: View): string {
  const { state } = view;
  const take = state.lastResult;
  if (!take) return idle(view);
  return `<div class="card">
    <div class="card-head"><b class="card-title">Dictation</b>${take.inserted ? badge('pasted', 'Pasted') : badge('ready', 'Ready to copy')}</div>
    <div class="result-box">
      ${icons.micButton}
      <p>${escapeHtml(take.text)}</p>
      <button type="button" class="chip-button" data-action="copy" data-take="${escapeHtml(take.id)}">Copy</button>
    </div>
    ${take.inserted ? `<div class="ok-line">${icons.check}<span>Pasted where your cursor was.</span></div>` : ''}
    ${state.errorMessage ? `<span class="hint">${escapeHtml(take.kept && state.errorMessage !== 'transcript_not_saved' ? KEPT_LINE : errorSentence(state.errorMessage))}</span>` : ''}
    ${modeRow(state)}
  </div>`;
}

function handled(view: View): string {
  const label = view.state.owner.ownerLabel ?? 'another app';
  return `<div class="card">
    <div class="card-head"><b class="card-title">Dictation</b>${badge('standby', 'Standby')}</div>
    <div class="standby">
      <span class="standby-icon" aria-hidden="true">${icons.lock}</span>
      <b>Dictation is handled by ${escapeHtml(label)}</b>
      <span>Mini is standing by with its hotkey off, so only one app listens at a time.</span>
    </div>
    ${view.state.owner.canTakeOver ? '<button type="button" class="primary-button block" data-action="owner-take-over">Take over</button>' : ''}
  </div>
  ${lastTakes(view, 2, true)}`;
}

function modelRow(file: ModelFileState): string {
  const names = `<div class="model-names"><span class="model-name">${escapeHtml(file.name)}</span><span class="model-purpose">${escapeHtml(file.purpose)}</span></div>`;
  if (file.state === 'ready') {
    return `<div class="model"><div class="model-row">${names}<span class="model-size is-done">${icons.done}${megabytes(file.totalBytes)} MB done</span></div></div>`;
  }
  const size = `<span class="model-size">${megabytes(file.doneBytes)} of ${megabytes(file.totalBytes)} MB</span>`;
  if (file.state === 'missing') {
    return `<div class="model"><div class="model-row">${names}${size}</div></div>`;
  }
  return `<div class="model is-progress">
    <div class="model-row">${names}${size}</div>
    <div class="bar small" aria-hidden="true"><div style="width:${percent(file.doneBytes, file.totalBytes)}%"></div></div>
  </div>`;
}

function firstRun(state: MiniState): string {
  const models = state.models;
  const downloading = models.files.some((file) => file.state === 'downloading');
  const status = downloading ? badge('downloading', 'Downloading') : models.paused ? badge('standby', 'Paused') : '';
  const action = downloading
    ? `<button type="button" class="chip-button wide" data-action="models-pause">${icons.pause}Pause</button>`
    : `<button type="button" class="chip-button wide" data-action="models-start">${models.paused ? 'Resume' : 'Download'}</button>`;
  return `<div class="card is-active fill">
    <div class="card-head"><b class="card-title">Getting your models</b>${status}</div>
    <span class="lead">Mini runs speech models on your own hardware. It downloads them once, ${megabytes(models.totalBytes)} MB in all, then dictation turns on.</span>
    <div class="progress">
      <div class="progress-head"><span>${bytesProgress(models.doneBytes, models.totalBytes)}</span><span class="progress-percent">${percent(models.doneBytes, models.totalBytes)}%</span></div>
      <div class="bar" aria-hidden="true"><div style="width:${percent(models.doneBytes, models.totalBytes)}%"></div></div>
    </div>
    <div class="models">${models.files.map(modelRow).join('')}</div>
    <div class="folder-row">
      ${icons.folder(16)}
      <span>${state.official ? 'Automater Lite uses the same folder, so nothing downloads twice.' : 'Shared voice-models folder so nothing downloads twice.'}</span>
      ${action}
    </div>
  </div>`;
}

/** The Dictation card for the take's phase (also the bar's card). */
export function dictationCard(view: View): string {
  const { state } = view;
  if (!state.models.ready) return firstRun(state);
  switch (state.phase) {
    case 'listening':
    case 'transcribing':
      return listening(view);
    case 'result':
      return result(view);
    case 'idle':
    case 'error':
      return idle(view);
  }
}

export function renderVoice(view: View): string {
  const { state } = view;
  if (state.owner.owner === 'foreign' || state.owner.owner === 'ambiguous') return handled(view);
  if (!state.models.ready) return firstRun(state);
  const shown = state.phase === 'idle' || state.phase === 'error' ? 3 : 2;
  return dictationCard(view) + lastTakes(view, shown);
}
