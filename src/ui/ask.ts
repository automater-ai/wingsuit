// SPDX-License-Identifier: MPL-2.0
// What an AI holds open for Mini: who wants what, the whole text of it, and the
// buttons that answer this question and no other. Pure: state in, escaped HTML out.

import type { WingsuitAgentDot, WingsuitAsk } from '../contracts/ipc';
import { escapeHtml } from './parts';

const RUNS = ['Bash', 'PowerShell', 'shell'];
const CHANGES_FILES = ['Edit', 'MultiEdit', 'Write', 'NotebookEdit', 'apply_patch'];
/** About what fits in the box before it scrolls (`.ask-text` in styles.css). */
const BOX_LINES = 14;
const BOX_COLUMNS = 56;

export function askAi(ask: WingsuitAsk): string {
  return ask.provider === 'codex' ? 'Codex' : 'Claude';
}

/** About how many lines of the text are on screen at once, for the first guess at the bar's height. */
export function askLinesShown(ask: WingsuitAsk): number {
  const lines = ask.text.split('\n').reduce((sum, line) => sum + Math.max(1, Math.ceil(line.length / BOX_COLUMNS)), 0);
  return Math.min(BOX_LINES, lines);
}

function head(ask: WingsuitAsk, dot: WingsuitAgentDot): string {
  const ai = askAi(ask);
  if (ask.kind === 'plan') return `${ai}’s plan`;
  const wants = ask.kind === 'question' ? 'asks you'
    : RUNS.includes(ask.tool) ? 'wants to run this'
    : CHANGES_FILES.includes(ask.tool) ? 'wants to change a file'
    : `wants to use ${ask.tool}`;
  const folder = dot.workspace?.split(/[\\/]/u).filter(Boolean).pop();
  return `${ask.helper ? `A helper of ${ai}` : ai} ${wants}${folder ? ` in ${folder}` : ''}`;
}

/** Said beside every question that Mini holds only for a while. */
export function askHurry(ask: WingsuitAsk | undefined): string {
  return ask?.givesUpSecs
    ? `<div class="ask-hint">No answer within ${ask.givesUpSecs} seconds? Then ${askAi(ask)} asks you itself.</div>`
    : '';
}

/** Everything the person has to read before answering. */
export function renderAskText(ask: WingsuitAsk, dot: WingsuitAgentDot): string {
  const title = head(ask, dot);
  const look = ask.kind !== 'command' ? ' is-prose' : RUNS.includes(ask.tool) ? ' is-exact' : '';
  const lines = ask.text.trimEnd().split('\n').length;
  return `<div class="ask-head">${escapeHtml(title)}</div>
    <div class="ask-text${look}" data-render-key="ask-text:${escapeHtml(ask.askId)}" tabindex="0" role="region" aria-label="${escapeHtml(title)}">${escapeHtml(ask.text || ask.tool)}</div><div class="ask-hint ask-more">Scroll to read all ${lines > 1 ? `${lines} lines` : 'of it'}.</div>
    ${ask.note?.trim() ? `<div class="ask-hint">${askAi(ask)} says: ${escapeHtml(ask.note.trim())}</div>` : ''}
    ${ask.tooLong ? `<div class="ask-hint">Too long to check here. Approve it in ${askAi(ask)}.</div>` : ''}
    ${askHurry(ask)}`;
}

/** One button that answers this question with a word of its own. */
export function askButton(ask: WingsuitAsk, value: string, className: string, busy: boolean): string {
  return `<button type="button" class="${className}" data-render-key="ask:${escapeHtml(`${ask.askId}:${value}`)}" data-action="watchtower-quick-reply" data-session="${escapeHtml(ask.sessionId)}" data-ask="${escapeHtml(ask.askId)}" data-value="${escapeHtml(value)}"${busy ? ' disabled' : ''}>${escapeHtml(value)}</button>`;
}

/** Deny and Approve. What cannot be read to its end cannot be approved. */
export function askButtons(ask: WingsuitAsk, denyClass: string, approveClass: string, busy: boolean): string {
  return askButton(ask, 'Deny', denyClass, busy) + (ask.tooLong ? '' : askButton(ask, 'Approve', approveClass, busy));
}
