// SPDX-License-Identifier: MPL-2.0
// The Agents tab: talk back on or off, the Kokoro voice, the projects whose
// Claude Code speaks and asks here, and where the speak endpoint listens.

import type { MiniState, TalkBackState } from '../contracts/ipc';
import { bytesProgress, escapeHtml, icons, settingsGroup, toggleSwitch } from './parts';

/** Turns on answers for a project, and for Codex with it. */
export function answersButton(path: string, label: string, className: string): string {
  return `<button type="button" class="${className}" data-action="answers-on" data-path="${escapeHtml(path)}">${label}</button>`;
}

/** Claude Code reads a project's hooks when a chat starts. */
export const RESTART_HINT = 'Chats that are already open pick this up after you restart them.';

/** How Codex takes part. It has one hook file for all projects, so it counts once answers are on in one. */
export function codexAnswers(talkBack: TalkBackState, hintClass: string, buttonClass: string): string {
  const project = talkBack.projects.find((one) => one.answersOn);
  if (!project || talkBack.codexAnswers === null) return '';
  return talkBack.codexAnswers
    ? `<span class="${hintClass}">Codex asks you here too. It wants you to confirm that once. Then it waits up to 30 seconds for Mini before it asks you itself.</span>`
    : `<span class="${hintClass}">Codex does not ask you here yet. ${answersButton(project.path, 'Turn on for Codex', buttonClass)}</span>`;
}

export function renderAgents(state: MiniState, presentation: 'tab' | 'settings' = 'tab'): string {
  const talkBack = state.talkBack;
  const { voiceModel } = talkBack;
  const gettingVoice = voiceModel.state === 'downloading';
  const hint = gettingVoice
    ? `Getting the voice: ${bytesProgress(voiceModel.doneBytes, voiceModel.totalBytes)}.`
    : 'Your agent says a short line when a turn finishes, reads its notifications, and tells you when a subagent is done.';
  const voices = talkBack.voices
    .map((voice) => `<option value="${escapeHtml(voice)}"${voice === talkBack.voice ? ' selected' : ''}>${escapeHtml(voice)}</option>`)
    .join('');
  const projects = talkBack.projects
    .map(
      (project) => `<div class="project">
        ${icons.folder(17)}
        <div class="model-names"><span class="model-name">${escapeHtml(project.name)}</span><span class="project-hooks">${project.hooksInstalled} ${project.hooksInstalled === 1 ? 'hook' : 'hooks'} added${project.answersOn ? ' · answers on' : ''}</span></div>
        ${project.answersOn ? '' : answersButton(project.path, 'Turn on answers', 'link-button')}
        <button type="button" class="link-button danger" data-action="hooks-remove" data-path="${escapeHtml(project.path)}">Remove</button>
      </div>`,
    )
    .join('');
  const restart = talkBack.projects.length ? `<span class="hint">${RESTART_HINT}</span>` : '';
  const codex = codexAnswers(talkBack, 'hint', 'link-button');
  const endpoint = talkBack.endpoint.listening && talkBack.endpoint.address
    ? `<div class="endpoint">
        <span class="live-dot" aria-hidden="true"></span>
        <span>Listening on</span>
        <span class="mono">${escapeHtml(talkBack.endpoint.address)}</span>
        <span class="status-end">This computer only</span>
      </div>`
    : '';
  const enable = toggleSwitch('Agents talk back', talkBack.enabled, 'talkback-toggle');
  const voicePicker = `<label for="mini-voice">Voice</label>
      <select id="mini-voice" data-action="talkback-voice">${voices}</select>
      <button type="button" class="chip-button tall" data-action="talkback-test"${gettingVoice ? ' disabled' : ''}>Test speak</button>`;
  const addProject = '<button type="button" class="primary-button block short" data-action="hooks-add">Add a project folder</button>';
  if (presentation === 'settings') {
    const playback = `<div class="setting-row"><span class="setting-label">Speak agent replies</span>${enable}</div>
      <div class="setting-row voice-row">${voicePicker}</div>${gettingVoice ? `<span class="hint">${hint}</span>` : ''}`;
    return settingsGroup('Playback', playback)
      + settingsGroup('Claude Code projects', `${projects}${restart}${codex}${addProject}`)
      + (endpoint ? settingsGroup('Local listener', endpoint) : '');
  }
  const indexed = state.chats?.totalSessions ?? 0;
  const recallBadge = state.chats?.indexing ? 'Indexing' : `${indexed} local`;
  const recallCard = `<div class="card">
    <div class="card-head"><b class="card-title">Recall MCP</b><span class="badge ${state.chats?.indexing ? 'badge-downloading' : 'badge-ready'}">${escapeHtml(recallBadge)}</span></div>
    <span class="hint">Connect an AI client to search local chats and read usage for up to six providers you select in Settings.</span>
    <div class="button-row">
      <button type="button" class="chip-button" data-action="recall-copy-mcp">Copy MCP config</button>
      <button type="button" class="link-button" data-action="tab" data-tab="chats">Open Chats</button>
    </div>
  </div>`;
  return `<div class="card">
    <div class="card-head"><b class="card-title">Agents talk back</b>${enable}</div>
    <span class="hint">${hint}</span>
    <div class="voice-row">
      ${voicePicker}
    </div>
  </div>
  <div class="card">
    <b class="card-title">Voice and answers for Claude Code</b>
    <span class="hint">Pick a project folder. Claude Code speaks through Mini there, and when it needs your OK you can answer it here. Mini adds four entries to that project's private settings file, and Remove takes them out again.</span>
    ${projects}
    ${restart}
    ${codex}
    ${addProject}
  </div>
  ${recallCard}
  ${endpoint}`;
}
