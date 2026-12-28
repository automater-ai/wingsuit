// SPDX-License-Identifier: MPL-2.0
// The classic list, overview and compact menu share the same controls and preferences.

import { SNIPPET_MAX_BYTES, utf8ByteLength } from '../bar-logic';
import { DEFAULT_SETTINGS_VERSION, SETTINGS_VERSIONS, type MiniAccent, type MiniState, type SettingsVersion } from '../contracts/ipc';
import { sharedAccentLabel, sharedLookState, sharedLookStatusLine, sharedLookSummary, sharedModeLabel, type MiniSharedLookState } from '../shared-look';
import type { View } from './app';
import { renderAgents } from './agents';
import { renderHistory } from './history';
import { modeRow } from './voice';
import { bytesProgress, escapeHtml, hotkeyLine, icons, keyChips, megabytes, settingsGroup, toggleSwitch } from './parts';
import { usageSettings } from './usage';

const ENGINES = [
  ['auto', 'Auto'],
  ['cpu', 'CPU'],
  ['directml', 'DirectML'],
  ['cuda', 'CUDA'],
] as const;

/** Mini's accent choices, in swatch order; Mint first, as the default. */
const ACCENTS: readonly (readonly [MiniAccent, string])[] = [
  ['mint', 'Mint'],
  ['blue', 'Blue'],
  ['purple', 'Purple'],
  ['orange', 'Orange'],
  ['pink', 'Pink'],
  ['steel', 'Steel'],
];

function accentLabel(state: MiniState): string {
  const current = state.settings.accent ?? 'mint';
  return ACCENTS.find(([id]) => id === current)?.[1] ?? 'Mint';
}

/** The sections the Overview leads to. */
const SECTION_TITLES = {
  dictation: 'Dictation',
  models: 'Speech models',
  talkback: 'Agent talk-back',
  activity: 'Voice activity',
  usage: 'Usage',
  appearance: 'Appearance',
  updates: 'Startup & updates',
  core: 'Automater Core',
  apps: 'Automater apps',
} as const;
export type SettingsSection = keyof typeof SECTION_TITLES;

export function isSettingsSection(value: string | undefined): value is SettingsSection {
  return value !== undefined && Object.hasOwn(SECTION_TITLES, value);
}

/** Back and Escape follow the same section hierarchy as the visible links. */
export function settingsParent(section: SettingsSection | undefined, version: SettingsVersion = DEFAULT_SETTINGS_VERSION): SettingsSection | undefined {
  if (version !== 'v3') return undefined;
  if (section === 'models') return 'dictation';
  if (section === 'usage') return 'appearance';
  return undefined;
}

function sectionTitle(section: SettingsSection, version: SettingsVersion = DEFAULT_SETTINGS_VERSION): string {
  if (version === 'v3' && section === 'updates') return 'About & updates';
  if (version === 'v3' && section === 'usage') return 'Usage on the strip';
  return SECTION_TITLES[section];
}

/** The last two segments of the models dir: `Automater/voice-models`. */
export function shortPath(path: string): string {
  return path.split(/[\\/]+/).filter(Boolean).slice(-2).join('/');
}

/** Desktop's settings status vocabulary (`settings-family-status.ts` and
 * `lib/status-tone.ts`), Mini's standalone copy. The tone is decided by the
 * host's own enums and booleans and never by reading the display words:
 * `healthy` a confirmed ready, armed or enabled; `elective-off` a choice the
 * user made (off, paused, standing by); `attention` something that needs
 * setting up; `broken` a confirmed failure or refusal; `checking` work in
 * flight; `unknown` nothing read yet — which claims neither success nor
 * failure; `reported` a plain fact (a theme, a version, a chord, an
 * account-free identity) that carries no health claim at all. */
export type SettingsStatusSemantics =
  | 'healthy'
  | 'elective-off'
  | 'attention'
  | 'broken'
  | 'checking'
  | 'unknown'
  | 'reported';

const STATUS_NAMES: Record<Exclude<SettingsStatusSemantics, 'reported'>, string> = {
  healthy: 'Active', 'elective-off': 'Off', attention: 'Needs attention',
  broken: 'Failed', checking: 'Checking', unknown: 'Unknown',
};

function statusMark(semantics: SettingsStatusSemantics): string {
  if (semantics === 'reported') return '';
  return `<span class="status-mark" data-status="${semantics}" role="img" aria-label="${STATUS_NAMES[semantics]}"></span>`;
}

/** One piece of status copy: the marker, then the words, in the tone the
 * semantics carry. `reported` leaves the words exactly as they were. */
function statusText(
  tag: 'span' | 'strong',
  className: string,
  text: string,
  semantics: SettingsStatusSemantics,
): string {
  return `<${tag} class="${className}" data-status="${semantics}">${statusMark(semantics)}${escapeHtml(text)}</${tag}>`;
}

/** A row's note line. With no semantics it renders exactly as it always has,
 * which is how V1 stays untouched. */
function note(text: string, semantics?: SettingsStatusSemantics): string {
  return semantics
    ? `<span class="setting-note" data-status="${semantics}">${statusMark(semantics)}${escapeHtml(text)}</span>`
    : `<span class="setting-note">${escapeHtml(text)}</span>`;
}

/** The hint under a row, marked with the semantics the host's state gave. */
function statusHint(text: string, semantics: SettingsStatusSemantics): string {
  return `<span class="hint" data-status="${semantics}">${statusMark(semantics)}${escapeHtml(text)}</span>`;
}

/** The compact Back control both settings surfaces share: one chevron and the
 * visible word, top-left, transparent at rest, 44px to hit. Each keeps its own
 * action and destination, so a section returns to the Overview and the
 * Dictionary to the row that opened it. */
function backControl(action: 'settings-back' | 'dictionary-back', destination: string): string {
  return `<button type="button" class="back-control" data-action="${action}" aria-description="${escapeHtml(destination)}" title="${escapeHtml(destination)}">${icons.chevronLeft}<span>Back</span></button>`;
}

function option(value: string, label: string, selected: boolean): string {
  return `<option value="${escapeHtml(value)}"${selected ? ' selected' : ''}>${escapeHtml(label)}</option>`;
}

/** The row's own class: `last` closes the list, `has-note` marks a row with
 * a line under it. */
function rowClass(...parts: (string | boolean | undefined)[]): string {
  const extra = parts
    .filter((part): part is string => typeof part === 'string' && part.length > 0)
    .map((part) => ` ${part}`)
    .join('');
  return `class="setting-row${extra}"`;
}

function hotkeyRow(state: MiniState, capturingHotkey: boolean, last = false): string {
  const hotkey = capturingHotkey
    ? `<span class="keys capture-prompt">Press the key combination</span>
      <button type="button" class="chip-button" data-action="hotkey-cancel">Cancel</button>`
    : `<span class="keys">${keyChips(state.settings.hotkey)}</span>
      <button type="button" class="chip-button" aria-label="Change hotkey" data-action="hotkey-change">Change</button>`;
  return `<div ${rowClass(last ? 'last' : undefined, hotkeyLine(state, 'settings') ? 'has-note' : undefined)}>
      <span class="setting-label">Hotkey</span>
      ${hotkey}
    </div>`;
}

function micRow(state: MiniState, last = false): string {
  const mics =
    option('', 'Default microphone', state.settings.micDeviceId === null) +
    state.mics.map((mic) => option(mic.id, mic.label, mic.id === state.settings.micDeviceId)).join('');
  return `<div ${rowClass(last ? 'last' : undefined)}>
      <label class="setting-label" for="mini-mic">Microphone</label>
      <select id="mini-mic" class="setting-select" data-action="set-select" data-key="micDeviceId">${mics}</select>
    </div>`;
}

function modelsRow(state: MiniState, last = false): string {
  return `<div ${rowClass(last ? 'last' : undefined)}>
      <div class="model-names">
        <span class="setting-label">Models folder</span>
        <span class="setting-path" title="${escapeHtml(state.models.modelsDir)}">${escapeHtml(shortPath(state.models.modelsDir))}</span>
      </div>
      <button type="button" class="chip-button" aria-label="Change models folder" data-action="models-folder">Change</button>
    </div>`;
}

function engineRow(state: MiniState, last = false): string {
  const engines = ENGINES.map(
    ([value, label]) =>
      `<button type="button" aria-pressed="${state.settings.engineProvider === value}" data-action="set" data-key="engineProvider" data-value="${value}">${label}</button>`,
  ).join('');
  return `<div ${rowClass(last ? 'last' : undefined)}>
      <span class="setting-label">Engine</span>
      <div class="segmented small" role="group" aria-label="Engine">${engines}</div>
    </div>`;
}

function dictionaryRow(last = false): string {
  return `<div ${rowClass(last ? 'last' : undefined)}>
      <div class="model-names">
        <span class="setting-label">Dictionary</span>
        <span class="setting-note">Set preferred spellings for names and terms.</span>
      </div>
      <button type="button" class="chip-button" data-action="dictionary-open">Edit dictionary</button>
    </div>`;
}

function correctionRow(state: MiniState, last = false): string {
  return `<div ${rowClass(last ? 'last' : undefined)}>
      <div class="model-names">
        <span class="setting-label">Learn from corrections</span>
        <span id="correction-learning-note" class="setting-note">${state.correctionLearningSupported
          ? 'Learn spelling corrections to text Mini just pasted in supported Windows apps.'
          : 'Available in supported Windows apps.'}</span>
      </div>
      ${toggleSwitch('Learn from corrections', state.settings.correctionLearning, 'toggle-corrections')
        .replace('role="switch"', `role="switch" aria-describedby="correction-learning-note"${state.correctionLearningSupported ? '' : ' disabled'}`)}
    </div>`;
}

function navigationRow(state: MiniState): string {
  const current = state.settings.navigationStyle ?? 'labels';
  const choices = (['labels', 'icons'] as const).map((style) =>
    `<button type="button" aria-pressed="${current === style}" data-action="set" data-key="navigationStyle" data-value="${style}">${style === 'labels' ? 'Labels' : 'Icons'}</button>`,
  ).join('');
  return `<div ${rowClass()}>
      <span class="setting-label">Navigation</span>
      <div class="segmented small" role="group" aria-label="Navigation">${choices}</div>
    </div>`;
}

/** Mini's own accent. While Mini follows a look Core saved, that look wins
 * and the note says so; the choice is still saved for when it stops. */
function accentRow(state: MiniState): string {
  const current = state.settings.accent ?? 'mint';
  const overridden = state.settings.followCoreLook === true && sharedLookState().status === 'report';
  const swatches = ACCENTS.map(([id, label]) =>
    `<button type="button" aria-label="${label}" title="${label}" aria-pressed="${current === id}" data-action="set" data-key="accent" data-value="${id}"></button>`,
  ).join('');
  return `<div ${rowClass()}>
      <div class="model-names">
        <span class="setting-label">Accent color</span>
        <span class="setting-note">${overridden ? `${accentLabel(state)} · This computer's look is used while you follow it.` : accentLabel(state)}</span>
      </div>
      <div class="accent-swatches" role="group" aria-label="Accent color">${swatches}</div>
    </div>`;
}

function lessProminentRow(state: MiniState): string {
  const enabled = state.settings.lessProminent === true;
  return `<div ${rowClass()}>
      <div class="model-names">
        <span class="setting-label">Less prominent design</span>
        <span class="setting-note">Remove the bright border and softly fade the idle bar into the background until hovered.</span>
      </div>
      ${toggleSwitch('Less prominent design', enabled, 'toggle-less-prominent')}
    </div>`;
}

/** The pill is a Windows surface; elsewhere the take shows in the window. */
function pillRow(state: MiniState, last = false): string {
  if (state.platform !== 'windows') return '';
  return `<div ${rowClass(last ? 'last' : undefined)}>
      <div class="model-names">
        <span class="setting-label">Windows pill</span>
        <span class="setting-note">Show the pill for hotkey takes when the floating strip is closed.</span>
      </div>
      ${toggleSwitch('Windows pill', state.settings.hudEnabled, 'toggle-hud')}
    </div>`;
}

function autostartRow(state: MiniState, label = state.platform === 'windows' ? 'Start with Windows' : 'Start at login'): string {
  return `<div class="setting-row">
      <span class="setting-label">${label}</span>
      ${toggleSwitch(label, state.settings.autostart, 'toggle-autostart', 'push')}
    </div>`;
}

function updatesRow(state: MiniState, last = false): string {
  if (!state.updatesAvailable) return '';
  return `<div ${rowClass(last ? 'last' : undefined)}>
      <span class="setting-label">Updates</span>
      <span class="setting-note">Check from the tray</span>
    </div>`;
}

/** The computer-owned look: a local opt-in, in both layouts. While on, the
 * shared report Core saved on this computer overrides what Mini displays;
 * the status line says exactly what was read and never claims a Core is
 * running — a report is the last look Core saved, nothing more. */
function coreLookRow(state: MiniState, last = false, marked = false): string {
  const follow = state.settings.followCoreLook === true;
  const look = sharedLookState();
  return `<div ${rowClass(last ? 'last' : undefined)}>
      <div class="model-names">
        <span class="setting-label">Follow this computer's look</span>
        ${note(sharedLookStatusLine(follow, look, state.official), marked ? coreLookSemantics(follow, look) : undefined)}
      </div>
      ${toggleSwitch("Follow this computer's look", follow, 'toggle-core-look')}
    </div>`;
}

/** Off is the user's choice; on with a real report is confirmed working; on
 * with nothing to follow needs a look. */
function coreLookSemantics(follow: boolean, look: MiniSharedLookState): SettingsStatusSemantics {
  if (!follow) return 'elective-off';
  return look.status === 'report' ? 'healthy' : 'attention';
}

/** The chord's own state, from the host's enum: a refusal is a confirmed
 * failure, a shared chord needs a look, anything else is a plain fact. */
function hotkeySemantics(state: MiniState): SettingsStatusSemantics {
  if (state.hotkeyState === 'refused') return 'broken';
  if (state.hotkeyState === 'shared') return 'attention';
  return 'reported';
}

function versionSwitch(saved: SettingsVersion = DEFAULT_SETTINGS_VERSION, compact = false): string {
  const names = { v1: 'Classic list', v2: 'Overview', v3: 'Compact settings' };
  const buttons = SETTINGS_VERSIONS.map(value =>
    `<button type="button" id="mini-layout-${value}" title="${names[value]}" aria-pressed="${saved === value}" data-action="settings-version" data-value="${value}">${value.toUpperCase()}</button>`,
  ).join('');
  const choices = `<div class="segmented small" role="group" aria-label="Settings layout">${buttons}</div>`;
  if (compact) return choices;
  return `<div ${rowClass()}>
      <div class="model-names">
        <span class="setting-label">Settings layout</span>
        <span class="setting-note">V1 list · V2 overview · V3 compact</span>
      </div>
      ${choices}
    </div>`;
}

/** What the window says about dictation right now. Nothing is assumed: the
 * owner, the hotkey state and the models are read as the host reports them,
 * and each branch carries its own semantics for the tone. */
function dictationStatus(state: MiniState): StatusLine {
  if (state.phase === 'listening') {
    return { value: 'Recording', detail: 'Mini is capturing dictation on this computer.', semantics: 'healthy' };
  }
  if (state.phase === 'transcribing') {
    return { value: 'Transcribing', detail: 'Mini is processing the latest take.', semantics: 'healthy' };
  }
  if (state.phase === 'error') return { value: 'Dictation failed', detail: state.errorMessage || 'Open Dictation to check the last take.', semantics: 'broken' };
  const owner = state.owner;
  if (owner.owner === 'foreign') {
    return {
      value: `${owner.ownerLabel ?? 'Another app'} has dictation`,
      detail: 'Mini is standing by until the shortcut is free.',
      semantics: 'elective-off',
    };
  }
  if (owner.owner === 'ambiguous') {
    return {
      value: 'Two apps answer the shortcut',
      detail: 'Take over from the Voice tab to give the shortcut to Mini.',
      semantics: 'attention',
    };
  }
  if (state.hotkeyState === 'refused') {
    return {
      value: 'The system refused the shortcut',
      detail: 'Pick another combination in Dictation.',
      semantics: 'broken',
    };
  }
  if (state.hotkeyState === 'shared') {
    return {
      value: 'The shortcut is shared',
      detail: 'Another app uses this shortcut too, so both react.',
      semantics: 'attention',
    };
  }
  if (state.hotkeyState === 'standby') {
    return { value: 'Mini is standing by', detail: 'Nothing is listening for the shortcut right now.', semantics: 'elective-off' };
  }
  // Only a chord the host registered and listens for is confirmed ready; a
  // state this build does not know stays unclaimed rather than green.
  const armed = state.hotkeyState === 'armed';
  return { value: armed ? 'Shortcut ready' : 'Shortcut not checked', detail: '', semantics: armed ? 'healthy' : 'unknown' };
}

function modelsStatus(state: MiniState, missingLabel = 'Not downloaded'): StatusLine {
  const { models } = state;
  if (models.ready) {
    return {
      value: 'Ready',
      detail: `${megabytes(models.totalBytes)} MB of speech files on this computer`,
      semantics: 'healthy',
    };
  }
  if (models.files.some((file) => file.state === 'error')) return { value: 'Download failed', detail: 'Open Speech models to retry.', semantics: 'broken' };
  if (models.files.some((file) => file.state === 'downloading')) {
    return { value: 'Downloading', detail: bytesProgress(models.doneBytes, models.totalBytes), semantics: 'checking' };
  }
  if (models.paused) {
    return { value: 'Paused', detail: 'The download can continue in Speech models.', semantics: 'elective-off' };
  }
  return { value: missingLabel, detail: 'Mini needs the local speech files before dictation.', semantics: 'attention' };
}

function usageStatus(state: MiniState): StatusLine {
  const picks = state.settings.usageProviders;
  if (picks.length === 0) {
    return { value: 'Off', detail: 'Pick up to six providers for the strip and footer.', semantics: 'elective-off' };
  }
  const names = picks
    .map((id) => state.usage.readings.find((row) => row.provider === id)?.label
      ?? state.usage.available.find((row) => row.provider === id)?.label
      ?? id)
    .join(' · ');
  const readings = state.usage.readings.filter((row) => picks.includes(row.provider));
  if (readings.some((row) => row.state === 'needs-lite')) {
    return {
      value: names,
      detail: state.official ? 'Needs Automater Lite for a provider.' : 'Needs a desktop companion for a provider.',
      semantics: 'attention',
    };
  }
  if (readings.some((row) => row.state === 'signin')) {
    return { value: names, detail: 'A provider needs a fresh sign-in.', semantics: 'attention' };
  }
  return { value: names, detail: 'Shown in the strip and footer.', semantics: 'reported' };
}

function talkbackStatus(state: MiniState): StatusLine {
  const talk = state.talkBack;
  if (!talk.enabled) return { value: 'Off', detail: 'Agent replies stay on screen.', semantics: 'elective-off' };
  if (talk.voiceModel.state !== 'ready') {
    const voice = talk.voiceModel.state;
    return {
      value: 'On',
      detail: voice === 'downloading' ? 'The speaking voice is still downloading.' : voice === 'error' ? 'The speaking voice download failed.' : voice === 'paused' ? 'The speaking voice download is paused.' : 'Download the speaking voice to hear replies.',
      semantics: voice === 'downloading' ? 'checking' : voice === 'error' ? 'broken' : 'attention',
    };
  }
  if (!talk.endpoint.listening) return { value: 'On', detail: 'Waiting for the talk-back listener.', semantics: 'attention' };
  const hooks = talk.projects.length;
  return {
    value: 'On',
    detail: hooks ? `Speaks replies on this computer · ${hooks} project${hooks === 1 ? '' : 's'} hooked` : 'Speaks replies on this computer.',
    semantics: 'healthy',
  };
}

/** One status readout: the words, and the semantics the host's state gave.
 * No semantics means a plain fact, left uncolored. */
interface StatusCopy {
  text: string;
  semantics?: SettingsStatusSemantics;
}

interface StatusLine {
  value: string;
  detail: string;
  semantics: SettingsStatusSemantics;
}

/** A single destination with its current readings. Long readings wrap inside the button. */
function summaryButton(section: SettingsSection, value: string, details: StatusCopy[] = [], description = '', label: string = SECTION_TITLES[section]): string {
  const hint = description ? ` title="${escapeHtml(description)}" aria-description="${escapeHtml(description)}"` : '';
  const readings = details.map(({ text, semantics = 'reported' }) =>
    statusText('span', 'overview-detail', text, semantics),
  ).join('');
  return `<button type="button" class="overview-summary" id="mini-open-${section}" data-action="settings-section" data-value="${section}"${hint}>
    <span class="overview-label">${escapeHtml(label)}</span>
    <span class="overview-readings">${statusText('strong', 'overview-value', value, 'reported')}${readings}</span>
  </button>`;
}

function summaries(state: MiniState): string {
  const { settings } = state;
  const dictation = dictationStatus(state);
  const look = sharedLookState();
  const appearance = settings.followCoreLook
    ? sharedLookSummary(true, look)
    : { value: 'Mini default', detail: `Dark · ${accentLabel(state)} accent` };
  const windowStatus: StatusCopy = state.platform === 'windows'
    ? { text: settings.hudEnabled ? 'Pill on' : 'Pill off', semantics: settings.hudEnabled ? 'healthy' : 'elective-off' }
    : { text: 'Built-in window' };
  return `<div class="overview-summaries">
    <div class="overview-summary">
      <span class="overview-label">Account</span>
      <strong class="overview-value">On this computer</strong>
      <span class="overview-detail">Mini works without an account.</span>
    </div>
    ${summaryButton('appearance', appearance.value, [
      { text: appearance.detail, semantics: settings.followCoreLook && look.status !== 'report' ? 'attention' : 'reported' },
      windowStatus,
    ])}
    ${summaryButton('dictation', settings.hotkey, [{ text: dictation.value, semantics: dictation.semantics }], dictation.detail)}
  </div>`;
}

/** One tile of the Overview: a live value and where it leads. Each part carries
 * its own semantics, so a descriptive chord, count or version stays neutral
 * while the status beside it is marked. */
function tile(target: SettingsSection, value: StatusCopy, detail: StatusCopy): string {
  const title = SECTION_TITLES[target];
  return `<button type="button" class="overview-tile" id="mini-open-${target}" data-action="settings-section" data-value="${target}">
    <span class="overview-tile-title">${escapeHtml(title)}</span>
    ${statusText('strong', 'overview-tile-value', value.text, value.semantics ?? 'reported')}
    ${statusText('span', 'overview-tile-detail', detail.text, detail.semantics ?? 'reported')}
  </button>`;
}

function overviewTiles(state: MiniState, view: View): string {
  const models = modelsStatus(state);
  const talk = talkbackStatus(state);
  const usage = usageStatus(state);
  const takes = view.history.length;
  const replies = view.agents.length;
  const channel = state.settings.updateChannel === 'beta' ? 'Beta channel' : 'Stable channel';
  const autostart = state.settings.autostart;
  const look = sharedLookState();
  return `<div class="overview-tiles">
    ${tile('models', { text: models.value, semantics: models.semantics }, { text: models.detail })}
    ${tile('talkback', { text: talk.value, semantics: talk.semantics }, { text: talk.detail })}
    ${tile('activity', { text: `${takes} take${takes === 1 ? '' : 's'}` }, { text: `${replies} spoken repl${replies === 1 ? 'y' : 'ies'} kept.` })}
    ${tile('usage', { text: usage.value, semantics: usage.semantics }, { text: usage.detail })}
    ${tile('updates', { text: autostart ? 'Starts at login' : 'Manual start', semantics: autostart ? 'healthy' : 'elective-off' }, { text: `${channel} · Mini v${state.version}` })}
    ${tile('core', { text: look.status === 'report' ? 'Saved appearance report' : 'No confirmed report', semantics: look.status === 'report' ? 'reported' : 'unknown' }, { text: state.official ? 'Managed in Desktop or Lite' : 'Managed in desktop settings' })}
    ${tile('apps', { text: `Mini ${state.version}` }, { text: 'Apps for this computer and phone' })}
  </div>`;
}

/** Account information and one entry for each settings section. */
function overview(state: MiniState, view: View): string {
  return `<div class="card settings settings-v2 settings-surface fill">
    <b class="card-title">Settings</b>
    ${versionSwitch(state.settings.settingsVersion)}
    ${summaries(state)}
    ${overviewTiles(state, view)}
  </div>`;
}

function compactSettings(state: MiniState): string {
  const settings = state.settings;
  const live = state.phase === 'listening' || state.phase === 'transcribing';
  const dictation = state.models.ready || live ? dictationStatus(state) : modelsStatus(state, 'Download needed');
  const look = sharedLookState();
  const appearance = settings.followCoreLook && look.status === 'report'
    ? `${sharedModeLabel(look.mode)} · ${sharedAccentLabel(look.accent)}`
    : `Dark · ${accentLabel(state)}`;
  return `<div class="card settings settings-v3 settings-surface fill">
    <header class="mini-detail-tools compact-settings-head"><h2 class="card-title">Settings</h2>${versionSwitch(settings.settingsVersion, true)}</header>
    <div class="compact-settings-rows">
      ${summaryButton('dictation', settings.hotkey, [{ text: dictation.value, semantics: dictation.semantics }], dictation.detail)}
      ${micRow(state)}
      ${summaryButton('appearance', appearance, [], sharedLookStatusLine(settings.followCoreLook, look, state.official))}
      ${autostartRow(state, 'Start at login')}
    </div>
    <button type="button" class="link-button compact-about" id="mini-open-updates" data-action="settings-section" data-value="updates">About &amp; updates</button>
  </div>`;
}

function infoRow(label: string, detail: string, control = ''): string {
  return `<div class="setting-row"><div class="model-names"><span class="setting-label">${escapeHtml(label)}</span>
    <span class="setting-note">${escapeHtml(detail)}</span></div>${control}</div>`;
}

function appLink(destination: 'desktop' | 'lite' | 'mobile', label: string): string {
  return `<button type="button" class="chip-button" data-action="destination" data-value="${destination}" data-menu="more-apps">${escapeHtml(label)} ↗</button>`;
}

function appsDetail(state: MiniState): string {
  const report = sharedLookState();
  const installed = infoRow(state.official ? 'Automater Mini' : 'Mini (community build)', `This app · v${state.version}`)
    + (report.status === 'report' ? infoRow('Automater Core', 'Saved a shared look on this computer. Manage it from Core’s own settings.') : '');
  if (!state.official) {
    return settingsGroup('On this computer', installed);
  }
  return settingsGroup('On this computer', installed)
    + settingsGroup('More Automater apps',
      infoRow('Automater Desktop', 'Workspace and tools for your computer.', appLink('desktop', 'View Desktop'))
      + infoRow('Automater Lite', 'Companion for this computer.', appLink('lite', 'Download Lite'))
      + infoRow('Automater Mobile', 'For iOS and Android.', appLink('mobile', 'View availability')));
}

function coreDetail(official: boolean): string {
  const look = sharedLookState();
  const reading = look.status === 'report' ? sharedLookSummary(true, look).detail
    : look.status === 'invalid' ? 'The saved report could not be read.' : 'No shared appearance report on this computer.';
  return settingsGroup('Computer appearance', infoRow('Last saved by Core', reading))
    + settingsGroup('Core services', infoRow('Service controls', official ? 'Open Automater Desktop or Lite on this computer to manage Core.' : 'Manage Core services from your desktop settings.'));
}

function ownershipRow(view: View): string {
  const { owner } = view.state;
  const current = owner.owner === 'this' ? 'Automater Mini' : owner.owner === 'foreign' ? owner.ownerLabel || 'Another app'
    : owner.owner === 'ambiguous' ? 'More than one app' : owner.ownerLabel || 'No owner reported';
  let control = '';
  if (owner.canTakeOver) {
    control = view.confirmSettingsAction === 'take-over'
      ? '<div class="mini-confirm"><span>Give this shortcut to Mini?</span><div class="button-row"><button id="mini-keep-owner" type="button" class="chip-button" data-action="settings-keep-owner">Cancel</button><button type="button" class="chip-button" data-action="owner-take-over">Take over</button></div></div>'
      : '<button type="button" id="mini-owner-action" class="chip-button" data-action="settings-ask-owner">Take over…</button>';
  }
  return infoRow('Dictation owner', current, control);
}

function modelsDetail(state: MiniState): string {
  const files = state.models.files.map(file => {
    const download = file.state === 'downloading' ? bytesProgress(file.doneBytes, file.totalBytes) : '';
    const labels = { ready: 'Ready', missing: 'Not downloaded', downloading: 'Downloading', paused: 'Paused', error: 'Download failed' };
    const tones: Record<typeof file.state, SettingsStatusSemantics> = {
      ready: 'healthy', missing: 'reported', downloading: 'checking', paused: 'elective-off', error: 'broken',
    };
    return infoRow(file.name, file.purpose,
      statusText('span', 'mini-file-state', download || labels[file.state], tones[file.state]));
  }).join('');
  return settingsGroup('Local models', modelsDownloadRow(state) + modelsRow(state))
    + (files ? settingsGroup('Model files', files) : '')
    + settingsGroup('Processing', engineRow(state));
}

function updateDetail(state: MiniState): string {
  const channel = state.settings.updateChannel === 'beta' ? 'beta' : 'stable';
  const options = (['stable', 'beta'] as const).map(value =>
    `<button type="button" aria-pressed="${channel === value}" data-action="set" data-key="updateChannel" data-value="${value}">${value === 'stable' ? 'Stable' : 'Beta'}</button>`).join('');
  const compact = (state.settings.settingsVersion ?? DEFAULT_SETTINGS_VERSION) === 'v3';
  const firstGroup = compact
    ? settingsGroup('About Mini', infoRow('On this computer', 'Mini works without an account.'))
    : settingsGroup('Startup', autostartRow(state));
  return firstGroup + settingsGroup('Updates', infoRow('Release channel', 'Saved for Mini on this computer.',
        `<div class="segmented small" role="group" aria-label="Release channel">${options}</div>`)
      + updatesRow(state)
      + infoRow('Build', `${state.official ? 'Official' : 'Community'} build · v${state.version}`));
}

function detailContent(view: View, id: SettingsSection): string {
  const { state } = view;
  const version = state.settings.settingsVersion ?? DEFAULT_SETTINGS_VERSION;
  const compact = version === 'v3';
  switch (id) {
    case 'dictation': {
      const heard = hotkeyLine(state, 'settings');
      const models = modelsStatus(state, 'Download needed');
      return settingsGroup('Activation', hotkeyRow(state, view.capturingHotkey)
        + (heard ? statusHint(heard, hotkeySemantics(state)) : '')
        + `<div class="setting-row mini-mode"><span class="setting-label">Shortcut behavior</span>${modeRow(state)}</div>`
        + ownershipRow(view))
        + (compact ? summaryButton('models', models.value, [], models.detail)
          : settingsGroup('Input', micRow(state) + engineRow(state)))
        + settingsGroup('Spelling', dictionaryRow() + correctionRow(state));
    }
    case 'models': return modelsDetail(state);
    case 'talkback': return renderAgents(state, 'settings');
    case 'activity': return renderHistory(view, 'settings');
    case 'usage': return usageSettings(state);
    case 'appearance': {
      const look = sharedLookState();
      const report = compact && !state.settings.followCoreLook && look.status === 'report'
        ? note(sharedLookStatusLine(true, look, state.official)) : '';
      const usage = usageStatus(state);
      return settingsGroup('Color', accentRow(state))
        + settingsGroup('Computer appearance', coreLookRow(state, false, true) + report)
        + settingsGroup('Window', navigationRow(state) + lessProminentRow(state) + pillRow(state))
        + (compact ? summaryButton('usage', usage.value, [], usage.detail, sectionTitle('usage', version)) : '');
    }
    case 'updates': return updateDetail(state);
    case 'core': return coreDetail(state.official);
    case 'apps': return appsDetail(state);
  }
}

function detailHeader(view: View, title: string, action: 'settings-back' | 'dictionary-back', parent: string): string {
  return `<header class="mini-detail-head"><div class="mini-detail-tools">${backControl(action, parent)}
    ${versionSwitch(view.state.settings.settingsVersion, true)}</div>
    <h2 id="mini-settings-heading" tabindex="-1">${escapeHtml(title)}</h2></header>`;
}

function section(view: View, sectionId: SettingsSection): string {
  const version = view.state.settings.settingsVersion ?? DEFAULT_SETTINGS_VERSION;
  const parent = settingsParent(sectionId, version);
  const back = parent ? SECTION_TITLES[parent] : version === 'v2' ? 'Settings overview' : 'Settings';
  return `<div class="card settings-${version} settings-surface settings-detail" data-mini-settings-page="${sectionId}">
    ${detailHeader(view, sectionTitle(sectionId, version), 'settings-back', back)}
    ${detailContent(view, sectionId)}
  </div>`;
}

/** The models the window downloads on this computer. */
function modelsDownloadRow(state: MiniState, last = false): string {
  const { models } = state;
  const downloading = models.files.some((file) => file.state === 'downloading');
  const failed = models.files.some((file) => file.state === 'error');
  const downloadStatus = modelsStatus(state);
  const label = failed ? 'Retry download' : models.paused ? 'Resume' : 'Download';
  const detail = failed ? 'A model download failed on this computer.'
    : downloading ? bytesProgress(models.doneBytes, models.totalBytes) : downloadStatus.detail;
  const action = models.ready ? '' : downloading
    ? '<button type="button" class="chip-button" data-action="models-pause">Pause</button>'
    : `<button type="button" class="chip-button" data-action="models-start">${label}</button>`;
  return `<div ${rowClass(last ? 'last' : undefined)}>
      <div class="model-names">
        <span class="setting-label">Local speech models</span>
        ${note(detail, downloadStatus.semantics)}
      </div>
      ${action}
    </div>`;
}

/** The list of rows Mini has always shipped. */
function legacy(state: MiniState, capturingHotkey: boolean): string {
  const heard = hotkeyLine(state, 'settings');
  return `<div class="card settings fill">
    <b class="card-title">Settings</b>
    ${versionSwitch(state.settings.settingsVersion)}
    ${hotkeyRow(state, capturingHotkey)}
    ${heard ? `<span class="hint">${escapeHtml(heard)}</span>` : ''}
    ${micRow(state)}
    ${modelsRow(state)}
    ${engineRow(state)}
    ${dictionaryRow()}
    ${correctionRow(state)}
    ${navigationRow(state)}
    ${accentRow(state)}
    ${lessProminentRow(state)}
    ${pillRow(state)}
    ${coreLookRow(state)}
    ${autostartRow(state)}
    ${updatesRow(state, true)}
  </div>`;
}

export function renderSettings(view: View): string {
  const { state } = view;
  const version = state.settings.settingsVersion ?? DEFAULT_SETTINGS_VERSION;
  if (view.settingsSection && (version !== 'v1' || view.settingsSection === 'usage')) return section(view, view.settingsSection);
  if (version === 'v1') return legacy(state, view.capturingHotkey);
  return version === 'v2' ? overview(state, view) : compactSettings(state);
}

export function renderDictionary(view: View): string {
  const draft = view.dictionaryDraft;
  const editing = Boolean(draft?.id);
  const isSnippet = draft?.kind === 'snippet';
  const disabled = view.dictionaryBusy ? ' disabled' : '';
  const entries = view.state.dictionary.map(({ id, spoken, preferred, learned, kind }) => `<article class="take dictionary-entry" data-render-key="${escapeHtml(id)}">
    <div class="card-head"><strong>${escapeHtml(preferred)}</strong><span class="hint">${kind === 'snippet' ? 'Snippet' : learned ? 'Learned' : 'Manual'}</span></div>
    ${spoken ? `<span class="hint">From “${escapeHtml(spoken)}”</span>` : ''}
    <div class="button-row">
      <button type="button" class="link-button" aria-label="Edit ${escapeHtml(preferred)}" data-action="dictionary-edit" data-value="${escapeHtml(id)}"${disabled}>Edit</button>
      <button type="button" class="link-button" aria-label="Remove ${escapeHtml(preferred)}" data-action="dictionary-remove" data-value="${escapeHtml(id)}"${disabled}>Remove</button>
    </div>
  </article>`).join('');
  const preferredValue = draft?.preferred ?? '';
  const snippetBytes = isSnippet ? utf8ByteLength(preferredValue) : 0;
  const preferredField = isSnippet
    ? `<label for="dictionary-preferred">Snippet expansion <span class="hint" id="dictionary-snippet-bytes">${snippetBytes} / ${SNIPPET_MAX_BYTES} B</span></label>
       <textarea id="dictionary-preferred" name="preferred" rows="2" required${disabled}>${escapeHtml(preferredValue)}</textarea>`
    : `<label for="dictionary-preferred">Preferred spelling</label>
       <input id="dictionary-preferred" name="preferred" value="${escapeHtml(preferredValue)}" required${disabled}>`;
  const form = `<form id="dictionary-form" class="card">
      ${preferredField}
      <label for="dictionary-spoken">${isSnippet ? 'Spoken trigger' : 'Spoken variant (optional)'}</label>
      <input id="dictionary-spoken" name="spoken" value="${escapeHtml(draft?.spoken ?? '')}"${isSnippet ? ' required' : ''}${disabled}>
      <div class="button-row">
        <button type="submit" class="chip-button"${disabled}>${editing ? (isSnippet ? 'Save snippet' : 'Save term') : 'Add term'}</button>
        ${editing ? `<button type="button" class="link-button" data-action="dictionary-cancel"${disabled}>Cancel</button>` : ''}
      </div>
    </form>`;
  const version = view.state.settings.settingsVersion ?? DEFAULT_SETTINGS_VERSION;
  if (version !== 'v1') {
    return `<div class="card dictionary settings-${version} settings-surface settings-detail" data-mini-settings-page="dictionary">
      ${detailHeader(view, 'Dictionary', 'dictionary-back', view.settingsSection === 'dictation' ? 'Dictation' : 'Settings')}
      ${settingsGroup(editing ? 'Edit term' : 'Add a term', form)}
      ${settingsGroup('Saved terms', entries || '<p class="hint">No saved terms yet.</p>')}
    </div>`;
  }
  return `<div class="dictionary"><div class="card-head">
    <h2 class="card-title">Dictionary</h2>
    <button type="button" class="link-button" data-action="dictionary-back">Back to Settings</button>
  </div>${form}${entries}</div>`;
}
