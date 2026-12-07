// SPDX-License-Identifier: MPL-2.0
// The Agents tab: talk back on or off, the Kokoro voice, Claude Code hook
// projects, and where the speak endpoint listens.

import type { MiniState } from '../contracts/ipc';
import { bytesProgress, escapeHtml, icons, settingsGroup, toggleSwitch } from './parts';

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
        <div class="model-names"><span class="model-name">${escapeHtml(project.name)}</span><span class="project-hooks">${project.hooksInstalled} ${project.hooksInstalled === 1 ? 'hook' : 'hooks'} added</span></div>
        <button type="button" class="link-button danger" data-action="hooks-remove" data-path="${escapeHtml(project.path)}">Remove</button>
      </div>`,
    )
    .join('');
  // Claude Code reads a project's hooks when a chat starts.
  const restart = talkBack.projects.length
    ? '<span class="hint">Chats that are already open pick this up after you restart them.</span>'
    : '';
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
      + settingsGroup('Claude Code projects', `${projects}${restart}${addProject}`)
      + (endpoint ? settingsGroup('Local listener', endpoint) : '');
  }
  const indexed = state.chats?.totalSessions ?? 0;
  const recallBadge = state.chats?.indexing ? 'Indexing' : `${indexed} local`;
  const recallCard = `<div class="card">
    <div class="card-head"><b class="card-title">Recall MCP</b><span class="badge ${state.chats?.indexing ? 'badge-downloading' : 'badge-ready'}">${escapeHtml(recallBadge)}</span></div>
    <span class="hint">Let Claude Code, Codex or Gemini search your Core 5 local sessions over MCP (shares Mini's index).</span>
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
    <b class="card-title">Add voice to Claude Code</b>
    <span class="hint">Pick a project folder. Mini adds three hooks to that project's local settings file, and Remove takes them out again.</span>
    ${projects}
    ${restart}
    ${addProject}
  </div>
  ${recallCard}
  ${endpoint}`;
}
