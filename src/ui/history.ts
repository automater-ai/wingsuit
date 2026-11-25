// SPDX-License-Identifier: MPL-2.0

import type { AgentLine, Take } from '../contracts/ipc';
import type { View } from './app';
import { durationSeconds, escapeHtml, relativeTime, settingsGroup } from './parts';

function stamp(at: string, now: number): string {
  return `<time datetime="${escapeHtml(at)}">${escapeHtml(relativeTime(at, now))}</time>`;
}

function duration(ms: number | undefined): string {
  return ms === undefined ? '' : `<span>${durationSeconds(ms)}</span>`;
}

function modelName(model: string): string {
  if (model.startsWith('parakeet-')) return 'Parakeet';
  if (model.startsWith('zipformer-')) return 'Zipformer';
  return model;
}

function dictationRow(take: Take, now: number): string {
  const status = take.inserted ? 'Pasted' : take.kept || take.durationMs === undefined ? 'Kept' : 'Unpasted';
  return `<article class="take activity-row" data-render-key="take-${escapeHtml(take.id)}">
    <div class="take-meta activity-meta"><strong>Dictation</strong>${duration(take.durationMs)}<span>${status}</span>${stamp(take.at, now)}</div>
    <p>${escapeHtml(take.text)}</p>
    <div class="take-meta activity-actions">
      <span>${escapeHtml(modelName(take.model))}</span>
      <button type="button" class="link-button" data-action="copy" data-take="${escapeHtml(take.id)}" aria-label="Copy dictation">Copy</button>
    </div>
  </article>`;
}

function agentRow(agent: AgentLine, now: number): string {
  return `<article class="take activity-row agent-row" data-render-key="agent-${escapeHtml(agent.id)}">
    <div class="take-meta activity-meta"><strong>Agent</strong><span>${escapeHtml(agent.voice)}</span>${duration(agent.durationMs)}${stamp(agent.at, now)}</div>
    <p>${escapeHtml(agent.text)}</p>
    <div class="take-meta activity-actions">
      <button type="button" class="link-button" data-action="activity-replay" data-line="${escapeHtml(agent.id)}" aria-label="Play agent line">Play</button>
    </div>
  </article>`;
}

export function renderHistory(view: View, presentation: 'tab' | 'settings' = 'tab'): string {
  const entries = [
    ...view.history.map((take) => ({ at: Date.parse(take.at) || 0, html: dictationRow(take, view.now) })),
    ...view.agents.map((line) => ({ at: Date.parse(line.at) || 0, html: agentRow(line, view.now) })),
  ];
  entries.sort((a, b) => b.at - a.at);
  const rows = entries.length ? entries.map((entry) => entry.html).join('') : '<span class="hint">No voice activity yet.</span>';
  if (presentation === 'settings') {
    const clear = view.confirmSettingsAction === 'clear-activity'
      ? `<div class="mini-clear-confirm"><p>Remove saved dictations and spoken replies from this computer?</p><div class="button-row">
        <button type="button" id="mini-clear-cancel" class="chip-button" data-action="settings-keep-activity">Keep activity</button>
        <button type="button" class="chip-button danger" data-action="activity-clear">Clear activity</button></div></div>`
      : '<button id="mini-clear-activity" type="button" class="chip-button" data-action="settings-ask-clear">Clear activity…</button>';
    return settingsGroup('Recent activity', `<div class="history-list">${rows}</div>`)
      + (entries.length ? settingsGroup('Stored on this computer', clear) : '');
  }
  return `<div class="card list fill">
    <div class="history-head">
      <b class="card-title">Voice activity</b>
      <button type="button" class="secondary-button activity-clear" data-action="activity-clear">Clear activity</button>
    </div>
    <div class="history-list">${rows}</div>
  </div>`;
}
