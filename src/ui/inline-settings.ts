// SPDX-License-Identifier: MPL-2.0
// Simplified Inline Drawer Settings inside the cohesive 388px top-hat drawer.
// Replaces the separate 520x440 popup window with 3 clean user tabs
// (General · AI & Voice · Apps) plus a strictly server-verified Super Admin
// Dev tab housing experimental layouts and diagnostic controls.

import { canEnableJev, isJevEffectivelyEnabled } from '../bar-logic';
import type {
  MiniBarLayout,
  MiniColorStyle,
  MiniCornerStyle,
  MiniDensityStyle,
  MiniFontSizeStyle,
  MiniIdlePillStyle,
  MiniSmartVoiceRouting,
  MiniSubnavStyle,
  TalkBackState,
  WingsuitLiveVoiceMode,
} from '../contracts/ipc';
import {
  BAR_MAX_WIDTH,
  BAR_MIN_WIDTH,
  BAR_MIN_WIDTH_MINIMAL,
  resolveBarWidth,
  type MiniThemePref,
  type V13DrawerTab,
  type V13SettingsTab,
  type View,
} from './app';
import { answersButton, codexAnswers, RESTART_HINT } from './agents';
import { bytesProgress, errorSentence, escapeHtml, keyChips, percent } from './parts';
import { providerOptions } from './wingsuit';

const INLINE_BAR_LAYOUTS: readonly { id: MiniBarLayout; label: string }[] = [
  { id: 'ambient-dock', label: 'V18 Default (3-Icon Pill)' },
  { id: 'accordion-pill', label: 'V17 Accordion (4-Pill)' },
  { id: 'tri-icon', label: 'Tri-Icon' },
  { id: 'dual-capsule', label: 'Dual Capsule' },
  { id: 'jev-omni', label: 'Jev Omni' },
  { id: 'command-pills', label: '3-Pill Bar' },
  { id: 'logo-boss', label: 'Logo Boss' },
  { id: 'hybrid', label: 'Hybrid' },
];

const INLINE_KEY_VENDORS: readonly { id: string; label: string }[] = [
  { id: 'openai', label: 'OpenAI' },
  { id: 'anthropic', label: 'Anthropic' },
  { id: 'gemini', label: 'Gemini' },
  { id: 'openrouter', label: 'OpenRouter' },
  { id: 'typesafe', label: 'TypeSafe Jev' },
];

const COMMUNITY_PROVIDER_CHIPS: readonly { id: string; label: string; action: string; value: string }[] = [
  { id: 'openai', label: 'OpenAI', action: 'v13-pick-key-vendor', value: 'openai' },
  { id: 'anthropic', label: 'Anthropic', action: 'v13-pick-key-vendor', value: 'anthropic' },
  { id: 'gemini', label: 'Gemini', action: 'v13-pick-key-vendor', value: 'gemini' },
  { id: 'ollama', label: 'Ollama (Local)', action: 'ws-set-provider', value: 'ollama:gemma3:4b' },
  { id: 'codex', label: 'Codex CLI', action: 'ws-set-provider', value: 'cli:codex' },
  { id: 'claude-cli', label: 'Claude CLI', action: 'ws-set-provider', value: 'cli:claude' },
  { id: 'automater-fast', label: 'Automater Fast (Opt-in)', action: 'ws-set-provider', value: 'automater:fast' },
];

/** Strictly true ONLY when running an Official build AND logged in as a server-verified superadmin. */
export function isSuperAdminEligible(view: View): boolean {
  return Boolean(view.state.official && view.state.wingsuit?.hosted?.isSuperAdmin === true);
}

/** Resolve active inline settings tab, strictly enforcing edition & Super Admin gates. */
export function resolveV13SettingsTab(view: View): V13SettingsTab {
  const raw = view.v13SettingsTab ?? 'general';
  if (raw === 'dev' && !isSuperAdminEligible(view)) return 'general';
  if (raw === 'apps' && (!view.state.official || view.state.settings.hideLitePreview)) return 'general';
  return raw;
}

export function inlineSettingsTabLabel(tab: V13SettingsTab): string {
  switch (tab) {
    case 'ai-voice': return 'AI & Voice';
    case 'apps': return 'Apps';
    case 'dev': return 'Developer';
    case 'general':
    default:
      return 'General';
  }
}

function returnTabLabel(tab: V13DrawerTab | undefined): string {
  switch (tab) {
    case 'search': return 'Search';
    case 'alerts': return 'Monitor';
    case 'dictate': return 'Speak';
    case 'control':
    default:
      return 'Control';
  }
}

function inlineToggle(label: string, on: boolean, action: string, tone: 'green' | 'blue' = 'green', disabled = false): string {
  return `<button type="button" class="v13-tog${on ? ` is-on is-${tone}` : ''}" role="switch" aria-checked="${on}" aria-label="${escapeHtml(label)}" data-action="${action}"${disabled ? ' disabled' : ''}></button>`;
}

function segBtn(label: string, active: boolean, action: string, value: string, extraAttrs = ''): string {
  return `<button type="button" class="v13-seg-sm-btn${active ? ' is-on' : ''}" aria-pressed="${active}" data-action="${action}" data-value="${escapeHtml(value)}"${extraAttrs}>${escapeHtml(label)}</button>`;
}

const THEME_CIRCLE_SVG = '<svg class="v13-theme-circ-svg" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="8.5"></circle><path d="M12 3.5a8.5 8.5 0 0 1 0 17Z" fill="currentColor" stroke="none"></path></svg>';

function settingsFootLeft(view: View): string {
  const isLight = view.themePref === 'light';
  const tip = isLight ? 'Switch to Dark mode' : 'Switch to Light mode';
  return `<div class="v13-foot-tools">
    <button type="button" class="v13-util-btn" data-action="v13-settings-back">← ${escapeHtml(returnTabLabel(view.v13SettingsReturnTab))}</button>
    <button type="button" class="v13-theme-circ" data-action="v13-toggle-theme" title="${tip}" aria-label="${tip}">${THEME_CIRCLE_SVG}</button>
  </div>`;
}

function renderGeneralPanel(view: View): { body: string; foot: string } {
  const { state } = view;
  const activeTheme: MiniThemePref = view.themePref ?? 'dark';
  const activeColor: MiniColorStyle = state.settings.colorStyle ?? 'deep-navy';
  const activeCorner: MiniCornerStyle = state.settings.cornerStyle ?? 'subtle';
  const activeSubnav: MiniSubnavStyle = state.settings.subnavStyle ?? 'soft-wash';
  const activeIdlePill: MiniIdlePillStyle = state.settings.idlePillStyle ?? 'small-icons';
  const activeDensity: MiniDensityStyle = state.settings.density ?? 'balanced';
  const activeFontSize: MiniFontSizeStyle = state.settings.fontSize ?? 'medium';

  const hotkeyCtrl = view.capturingHotkey
    ? '<span class="v13-set-hint">Press keys…</span><button type="button" class="v13-set-btn" data-action="hotkey-cancel">Cancel</button>'
    : `<button type="button" class="v13-set-kbd" data-action="hotkey-change" title="Click to change global voice hotkey">${keyChips(state.settings.hotkey)}</button>`;

  const micOptions = `<option value=""${state.settings.micDeviceId === null ? ' selected' : ''}>Default Mic</option>`
    + state.mics.map((m) => `<option value="${escapeHtml(m.id)}"${m.id === state.settings.micDeviceId ? ' selected' : ''}>${escapeHtml(m.label)}</option>`).join('');

  const startupLabel = state.platform === 'windows' ? 'Start with Windows' : 'Launch at sign-in';
  const prioritizeRow = state.official
    ? `<div class="v13-set-row">
        <div class="v13-set-copy"><strong>Prioritize Mini shortcut</strong></div>
        ${inlineToggle('Prioritize Mini shortcut', state.settings.alwaysOwnShortcut === true, 'toggle-always-own-shortcut', 'blue')}
      </div>`
    : '';

  const versionTag = state.official
    ? `Automater Mini v${escapeHtml(state.version)}`
    : `Mini v${escapeHtml(state.version)} · MPL-2.0`;

  return {
    body: `<div class="v13-set-sec">
      <div class="v13-set-kicker"><span>Appearance</span></div>
      <div class="v13-set-group">
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Theme</strong></div>
          <div class="v13-seg-sm" role="group" aria-label="Theme">
            ${segBtn('Dark', activeTheme === 'dark', 'set-theme', 'dark')}
            ${segBtn('Light', activeTheme === 'light', 'set-theme', 'light')}
            ${segBtn('Auto', activeTheme === 'auto', 'set-theme', 'auto')}
          </div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Palette</strong></div>
          <div class="v13-seg-sm" role="group" aria-label="Palette">
            ${segBtn('Satin', activeColor === 'satin-mist', 'set-color-style', 'satin-mist')}
            ${segBtn('Charcoal', activeColor === 'matte-charcoal', 'set-color-style', 'matte-charcoal')}
            ${segBtn('Crisp', activeColor === 'lite-blue', 'set-color-style', 'lite-blue')}
            ${segBtn('Navy', activeColor === 'deep-navy', 'set-color-style', 'deep-navy')}
          </div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Spacing</strong></div>
          <div class="v13-seg-sm" role="group" aria-label="Spacing density">
            ${segBtn('Compact', activeDensity === 'compact', 'set-density', 'compact')}
            ${segBtn('Balanced', activeDensity === 'balanced', 'set-density', 'balanced')}
            ${segBtn('Airy', activeDensity === 'airy', 'set-density', 'airy')}
          </div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Text size</strong><span>Dropdown readability</span></div>
          <div class="v13-seg-sm" role="group" aria-label="Dropdown text size">
            ${segBtn('Small', activeFontSize === 'small', 'set-font-size', 'small')}
            ${segBtn('Normal', activeFontSize === 'medium', 'set-font-size', 'medium')}
            ${segBtn('Large', activeFontSize === 'large', 'set-font-size', 'large')}
          </div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Corners</strong></div>
          <div class="v13-seg-sm" role="group" aria-label="Rounded corners">
            ${segBtn('Subtle', activeCorner === 'subtle', 'set-corner-style', 'subtle')}
            ${segBtn('Pronounced', activeCorner === 'pronounced', 'set-corner-style', 'pronounced')}
          </div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Header nav</strong></div>
          <div class="v13-seg-sm" role="group" aria-label="Header nav style">
            ${segBtn('Soft Wash', activeSubnav === 'soft-wash', 'set-subnav-style', 'soft-wash')}
            ${segBtn('Line', activeSubnav === 'underline', 'set-subnav-style', 'underline')}
            ${segBtn('Dot', activeSubnav === 'minimal-dot', 'set-subnav-style', 'minimal-dot')}
          </div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Idle pill</strong><span>Icons → dots, or color bars</span></div>
          <div class="v13-seg-sm" role="group" aria-label="Idle pill style">
            ${segBtn('Small icons', activeIdlePill === 'small-icons', 'set-idle-pill-style', 'small-icons')}
            ${segBtn('Color bars', activeIdlePill === 'color-bars', 'set-idle-pill-style', 'color-bars')}
          </div>
        </div>
      </div>
    </div>
    <div class="v13-set-sec">
      <div class="v13-set-kicker"><span>Input &amp; Startup</span></div>
      <div class="v13-set-group">
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Voice hotkey</strong><span>Speak or paste anywhere</span></div>
          <div class="v13-set-ctrl">${hotkeyCtrl}</div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><label for="v13-set-mic"><strong>Microphone</strong></label></div>
          <select id="v13-set-mic" class="v13-set-sel" data-action="set-select" data-key="micDeviceId" aria-label="Microphone">${micOptions}</select>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Audio chimes</strong></div>
          ${inlineToggle('Audio chimes', state.settings.audioAlerts !== false, 'toggle-audio-alerts', 'green')}
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>${escapeHtml(startupLabel)}</strong></div>
          ${inlineToggle(startupLabel, state.settings.autostart, 'toggle-autostart', 'blue')}
        </div>
        ${prioritizeRow}
      </div>
    </div>`,
    foot: `${settingsFootLeft(view)}
      <span class="v13-foot-hint">${versionTag}</span>`,
  };
}

function renderOfficialAccountCard(view: View): string {
  const ws = view.state.wingsuit;
  if (!ws?.hosted && !view.state.official) return '';
  const acct = ws?.hosted ?? {
    connected: false,
    codeSent: false,
    credits: null,
    included: null,
    ready: false,
    error: null,
  };

  const errLine = acct.error && acct.error !== 'mini_hosted_signin'
    ? `<div class="v13-acct-warn" role="status">${escapeHtml(errorSentence(acct.error))}</div>`
    : '';

  if (!acct.connected) {
    const codeSent = acct.codeSent;
    return `<div class="v13-acct-card ws-account" data-render-key="v13-acct-card">
      <div class="v13-acct-top">
        <strong>${codeSent ? 'Enter 6-digit code' : 'Free Starter Credits (Opt-In)'}</strong>
        <span class="v13-acct-badge">${codeSent ? 'Check inbox' : 'Optional'}</span>
      </div>
      <div class="v13-acct-sub">${codeSent
        ? 'Enter the 6-digit code sent to your email to activate Automater Fast.'
        : 'Creates an Automater account. Sends your request text and visible on-screen labels (buttons, links, tabs, list rows) to Automater — never a screenshot. Live voice sends microphone audio unless set to Hands-Free.'}</div>
      ${errLine}
      <div class="v13-acct-row">
        <input class="v13-acct-inp" data-hosted-input id="v13-hosted-${codeSent ? 'code' : 'email'}" type="${codeSent ? 'text' : 'email'}" autocomplete="${codeSent ? 'one-time-code' : 'off'}" spellcheck="false" ${codeSent ? 'maxlength="6" inputmode="numeric" pattern="[0-9]*"' : 'maxlength="254"'} placeholder="${codeSent ? '6-digit code' : 'you@email.com'}" aria-label="${codeSent ? 'Email sign-in code' : 'Automater email'}" />
        <button type="button" class="v13-acct-btn is-em is-primary" data-action="mini-hosted-${codeSent ? 'verify' : 'send'}">${codeSent ? 'Sign in' : 'Send code →'}</button>
        ${codeSent ? '<button type="button" class="v13-acct-btn is-gh" data-action="mini-hosted-cancel">Cancel</button>' : ''}
      </div>
    </div>`;
  }

  const credits = acct.credits ?? 0;
  const maxRef = Math.max(250, acct.includedLimit ?? acct.included ?? 250, credits);
  const pct = Math.max(4, Math.min(100, Math.round((credits / maxRef) * 100)));
  const low = credits <= 25;
  const creditsLabel = acct.credits == null
    ? 'Connected'
    : `${credits.toLocaleString(undefined, { maximumFractionDigits: 1 })} credits left`;

  return `<div class="v13-acct-card ws-account${low ? ' is-low' : ' is-blue'}" data-render-key="v13-acct-card">
    <div class="v13-acct-top">
      <strong>Automater Account</strong>
      <span class="v13-acct-badge${low ? ' is-a' : ' is-b'}">${escapeHtml(creditsLabel)}</span>
    </div>
    <div class="v13-acct-meter" aria-hidden="true"><i class="${low ? 'is-low' : 'is-b'}" style="width:${pct}%"></i></div>
    <div class="v13-acct-sub">${low
      ? 'Running low on credits. Upgrade to a Token Plan, top up pay-as-you-go, or use your own key below.'
      : 'Automater Fast &amp; Direct Voice ready. Top up anytime or switch to your own API key below.'}</div>
    ${errLine}
    <div class="v13-acct-row">
      <button type="button" class="v13-acct-btn is-bl is-flex" data-action="mini-hosted-billing">Token Plan →</button>
      <button type="button" class="v13-acct-btn is-em is-flex" data-action="mini-hosted-billing">Pay-as-you-go →</button>
      <button type="button" class="v13-acct-btn is-gh" data-action="mini-hosted-disconnect" title="Sign out of Automater account">Sign out</button>
    </div>
  </div>`;
}

/** The projects whose Claude Code speaks through Mini and asks here, with the way to add one. */
function renderProjectRows(talkBack: TalkBackState): string {
  const projects = talkBack.projects.map((project) => `<div class="v13-set-row" title="${escapeHtml(project.path)}">
        <div class="v13-set-copy"><strong>${escapeHtml(project.name)}</strong></div>
        <div class="v13-set-ctrl">
          ${project.answersOn ? '<span class="v13-set-ok">● answers on</span>' : answersButton(project.path, 'Turn on answers', 'v13-set-btn is-pri')}
          <button type="button" class="v13-set-btn" data-action="hooks-remove" data-path="${escapeHtml(project.path)}" aria-label="Remove ${escapeHtml(project.name)}">Remove</button>
        </div>
      </div>`).join('');
  const notes = projects
    ? `<div class="v13-set-row"><div class="v13-set-copy is-wrapped"><span>${RESTART_HINT}</span>${codexAnswers(talkBack, 'v13-set-codex', 'v13-set-btn')}</div></div>`
    : '';
  return `<div class="v13-set-row">
        <div class="v13-set-copy"><strong>Claude Code projects</strong><span>Claude asks you here for your OK</span></div>
        <button type="button" class="v13-set-btn is-pri" data-action="hooks-add">+ Folder</button>
      </div>${projects}${notes}`;
}

function renderAiVoicePanel(view: View): { body: string; foot: string } {
  const { state } = view;
  const ws = state.wingsuit;
  const talkBack = state.talkBack;
  const isOfficial = state.official;

  const rawOpts = ws ? providerOptions(ws) : [];
  const opts = isOfficial
    ? rawOpts
    : rawOpts.filter((o) => o.spec !== 'automater:fast' && !/automater fast/iu.test(o.label));
  if (!isOfficial && !opts.some((o) => o.spec === 'openai:gpt-5.4-mini')) {
    opts.unshift({ spec: 'openai:gpt-5.4-mini', label: 'OpenAI (BYOK)' });
  }
  const selectedSpec = !isOfficial && ws?.providerSpec === 'automater:fast'
    ? (opts[0]?.spec ?? '')
    : (ws?.providerSpec ?? '');
  const plannerOptions = opts.map((o) =>
    `<option value="${escapeHtml(o.spec)}"${o.spec === selectedSpec ? ' selected' : ''}>${escapeHtml(o.label)}</option>`,
  ).join('');

  const isFast = Boolean(isOfficial && ws?.providerSpec === 'automater:fast');
  const activeLive: WingsuitLiveVoiceMode = ws?.liveVoiceMode ?? 'auto';
  const liveChoices: readonly { id: WingsuitLiveVoiceMode; label: string }[] = [
    { id: 'auto', label: isFast ? 'Direct Voice (Auto)' : 'Auto (Live + CLI)' },
    { id: 'gemini-live', label: 'Gemini Live 1' },
    { id: 'openai-realtime', label: 'GPT Realtime 2.1' },
    { id: 'hands-free', label: 'Hands-Free' },
  ];
  const liveOptions = liveChoices.map(({ id, label }) =>
    `<option value="${id}"${id === activeLive ? ' selected' : ''}>${escapeHtml(label)}</option>`,
  ).join('');

  const savedVendors = ws?.savedKeyVendors ?? [];
  const keyVendor = view.wingsuitKeyVendor ?? 'openai';
  const keyDraft = view.wingsuitKeyDraft ?? '';
  const vendorOpts = INLINE_KEY_VENDORS.map(({ id, label }) =>
    `<option value="${id}"${id === keyVendor ? ' selected' : ''}>${escapeHtml(label)}</option>`,
  ).join('');
  const savedLabel = savedVendors.length > 0
    ? savedVendors.map((v) => INLINE_KEY_VENDORS.find((k) => k.id === v)?.label ?? v).join(', ') + ' ✓'
    : 'Optional BYOK (OS Keyring)';

  const downloading = state.models.files.some((f) => f.state === 'downloading');
  const dlPct = percent(state.models.doneBytes, state.models.totalBytes);
  const modelCtrl = state.models.ready
    ? '<span class="v13-set-ok">● Ready</span>'
    : downloading
      ? `<span class="v13-set-hint">${dlPct}% (${escapeHtml(bytesProgress(state.models.doneBytes, state.models.totalBytes))})</span><button type="button" class="v13-set-btn" data-action="models-pause">Pause</button>`
      : `<button type="button" class="v13-set-btn is-pri" data-action="download-start">${state.models.paused ? `Resume ${dlPct}%` : 'Download'}</button>`;

  if (!isOfficial) {
    // GitHub Open-Source Community Edition: BYOK / Local-first, neutral provider list including Automater Cloud, zero credit/login promos!
    const chipHtml = COMMUNITY_PROVIDER_CHIPS.map((c) => {
      const on = (c.action === 'v13-pick-key-vendor' && keyVendor === c.value)
        || (c.action === 'ws-set-provider' && ws?.providerSpec === c.value);
      return `<button type="button" class="v13-comm-chip${on ? ' is-on' : ''}" data-action="${c.action}" data-value="${escapeHtml(c.value)}">${escapeHtml(c.label)}</button>`;
    }).join('');

    return {
      body: `<div class="v13-set-sec">
        <div class="v13-set-kicker"><span>Model Provider (Bring Your Own Key or Local)</span></div>
        <div class="v13-set-group">
          <div class="v13-set-row">
            <div class="v13-set-copy"><label for="v13-ws-brain"><strong>Provider</strong></label><span>Local CLI, Ollama, or any API provider</span></div>
            <select id="v13-ws-brain" class="v13-set-sel" data-action="wingsuit-provider" aria-label="Model provider">${plannerOptions}</select>
          </div>
          <div class="v13-set-row is-chips">
            <div class="v13-comm-chips" role="group" aria-label="Supported providers">${chipHtml}</div>
          </div>
          <div class="v13-set-row is-key-row">
            <select id="ctrl-ws-key-vendor" class="v13-set-sel is-xs" data-action="wingsuit-key-vendor" aria-label="API key vendor">${vendorOpts}</select>
            <input id="ctrl-ws-key-input" class="v13-acct-inp" type="password" autocomplete="off" spellcheck="false" placeholder="sk-… (saved in OS Keyring)" value="${escapeHtml(keyDraft)}" aria-label="API key" />
            <button type="button" class="v13-acct-btn is-bl" data-action="ctrl-ws-save-key">Save</button>
            ${savedVendors.includes(keyVendor) ? '<button type="button" class="v13-acct-btn is-gh" data-action="ctrl-ws-clear-key">Clear</button>' : ''}
          </div>
        </div>
      </div>
      <div class="v13-acct-card is-slate">
        <div class="v13-acct-top"><strong>Zero Cloud Lock-In</strong><span class="v13-acct-badge is-b">Open Source</span></div>
        <div class="v13-acct-sub">No account required and no free-credit prompts. Automater Cloud works as a standard provider only if you choose it above and supply your own key or token.</div>
      </div>
      <div class="v13-set-sec">
        <div class="v13-set-kicker"><span>Voice &amp; Safety</span></div>
        <div class="v13-set-group">
          <div class="v13-set-row">
            <div class="v13-set-copy"><strong>Agents talk back</strong><span>Speak alerts &amp; replies aloud</span></div>
            ${inlineToggle('Agents talk back', talkBack.enabled, 'talkback-toggle', 'green')}
          </div>
          ${renderProjectRows(talkBack)}
          <div class="v13-set-row">
            <div class="v13-set-copy"><strong>Confirm risky clicks</strong><span>Ask before send / delete / pay</span></div>
            <div class="v13-set-ctrl"><span class="v13-set-ok">Always on</span></div>
          </div>
          <div class="v13-set-row">
            <div class="v13-set-copy"><strong>Local speech engine</strong><span>100% on-device STT &amp; TTS</span></div>
            <div class="v13-set-ctrl">${modelCtrl}</div>
          </div>
        </div>
      </div>`,
      foot: `${settingsFootLeft(view)}
        <span class="v13-foot-hint">Community Build · MPL-2.0</span>`,
    };
  }

  // Official Website Edition AI & Voice panel
  const keyEditorRow = view.v13KeyEditorOpen
    ? `<div class="v13-set-row is-key-row">
        <select id="ctrl-ws-key-vendor" class="v13-set-sel is-xs" data-action="wingsuit-key-vendor" aria-label="API key vendor">${vendorOpts}</select>
        <input id="ctrl-ws-key-input" class="v13-acct-inp" type="password" autocomplete="off" spellcheck="false" placeholder="Paste API key…" value="${escapeHtml(keyDraft)}" aria-label="API key" />
        <button type="button" class="v13-acct-btn is-bl" data-action="ctrl-ws-save-key">Save</button>
        ${savedVendors.includes(keyVendor) ? '<button type="button" class="v13-acct-btn is-gh" data-action="ctrl-ws-clear-key">Clear</button>' : ''}
      </div>`
    : '';

  const activeBrainFoot = ws?.providerLabel
    ? `${ws.providerLabel} active`
    : 'Ready';

  return {
    body: `${renderOfficialAccountCard(view)}
    <div class="v13-set-sec">
      <div class="v13-set-kicker"><span>AI Provider</span></div>
      <div class="v13-set-group">
        <div class="v13-set-row">
          <div class="v13-set-copy"><label for="v13-ws-brain"><strong>Brain</strong></label><span>Automater Fast, local, or your key</span></div>
          <select id="v13-ws-brain" class="v13-set-sel" data-action="wingsuit-provider" aria-label="AI Brain">${plannerOptions}</select>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><label for="v13-ws-live"><strong>Live voice</strong></label><span>${escapeHtml(ws?.liveEffectiveLabel || 'Direct Voice')}</span></div>
          <select id="v13-ws-live" class="v13-set-sel" data-action="wingsuit-live-voice-mode" aria-label="Live voice engine"${ws?.localOnly ? ' disabled' : ''}>${liveOptions}</select>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Own API key</strong><span>${escapeHtml(savedLabel)}</span></div>
          <button type="button" class="v13-set-btn" data-action="v13-toggle-key-editor">${view.v13KeyEditorOpen ? 'Done' : 'Add key…'}</button>
        </div>
        ${keyEditorRow}
      </div>
    </div>
    <div class="v13-set-sec">
      <div class="v13-set-kicker"><span>Voice &amp; Safety</span></div>
      <div class="v13-set-group">
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Agents talk back</strong><span>Speak alerts &amp; replies aloud</span></div>
          ${inlineToggle('Agents talk back', talkBack.enabled, 'talkback-toggle', 'green')}
        </div>
        ${renderProjectRows(talkBack)}
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Confirm risky clicks</strong><span>Ask before send / delete / pay</span></div>
          <div class="v13-set-ctrl"><span class="v13-set-ok">Always on</span></div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Local-only privacy</strong><span>Block all cloud requests</span></div>
          ${inlineToggle('Local-only privacy', ws?.localOnly === true, 'toggle-wingsuit-local-only', 'blue')}
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Local speech engine</strong><span>On-device STT &amp; TTS</span></div>
          <div class="v13-set-ctrl">${modelCtrl}</div>
        </div>
      </div>
    </div>`,
    foot: `${settingsFootLeft(view)}
      <span class="v13-foot-ready is-green">${escapeHtml(activeBrainFoot)}</span>`,
  };
}

function renderCorePresenceStrip(view: View): string {
  if (!view.state.official) return '';
  const core = view.state.corePresence;
  if (core?.state === 'running') {
    const bits: string[] = [];
    if (core.pid) bits.push(`PID ${core.pid}`);
    if (core.port) bits.push(`:${core.port}`);
    if (core.capabilitiesCount > 0) bits.push(`${core.capabilitiesCount} capabilities`);
    return `<div class="v13-core-strip is-running" data-render-key="v13-core-strip">
      <div class="v13-core-strip-copy">
        <div class="v13-core-strip-hd">
          <span class="v13-core-dot is-running" aria-hidden="true"></span>
          <strong>Automater Core</strong>
          <span class="v13-acct-badge">Detected</span>
        </div>
        <span class="v13-core-strip-sub">${escapeHtml(bits.length > 0 ? bits.join(' · ') : 'Shared engine active')}</span>
      </div>
      <span class="v13-core-chip">LIVE</span>
    </div>`;
  }
  if (core?.state === 'installed') {
    return `<div class="v13-core-strip is-installed" data-render-key="v13-core-strip">
      <div class="v13-core-strip-copy">
        <div class="v13-core-strip-hd">
          <span class="v13-core-dot is-installed" aria-hidden="true"></span>
          <strong>Automater Core</strong>
          <span class="v13-acct-badge is-b">Installed</span>
        </div>
        <span class="v13-core-strip-sub">Core sidecar found · Standby</span>
      </div>
      <span class="v13-core-chip is-muted">STANDBY</span>
    </div>`;
  }
  return `<div class="v13-core-strip is-absent" data-render-key="v13-core-strip">
    <div class="v13-core-strip-copy">
      <div class="v13-core-strip-hd">
        <span class="v13-core-dot" aria-hidden="true"></span>
        <strong>Automater Core</strong>
        <span class="v13-acct-badge is-m">Standalone</span>
      </div>
      <span class="v13-core-strip-sub">Not running · Mini using built-in engine</span>
    </div>
  </div>`;
}

function renderAppsPanel(view: View): { body: string; foot: string } {
  const { state } = view;
  const litePresence = state.litePresence ?? 'absent';
  const liteBadge = litePresence === 'running'
    ? '<span class="v13-acct-badge">Running</span>'
    : litePresence === 'installed'
      ? '<span class="v13-acct-badge is-b">Installed</span>'
      : '<span class="v13-acct-badge is-m">Not installed</span>';
  const liteBtn = litePresence === 'absent'
    ? '<button type="button" class="v13-set-btn is-pri" data-action="destination" data-value="lite">Install ↗</button>'
    : '<button type="button" class="v13-set-btn is-pri" data-action="bar-lite-portal">Open</button>';

  const deskPresence = state.desktopPresence ?? 'absent';
  const deskBadge = deskPresence === 'running'
    ? '<span class="v13-acct-badge">Running</span>'
    : deskPresence === 'installed'
      ? '<span class="v13-acct-badge is-b">Installed</span>'
      : '<span class="v13-acct-badge is-m">Not installed</span>';
  const deskBtn = deskPresence === 'absent'
    ? '<button type="button" class="v13-set-btn is-pri" data-action="destination" data-value="desktop">Install ↗</button>'
    : '<button type="button" class="v13-set-btn is-pri" data-action="open-desktop-app">Open</button>';

  return {
    body: `<div class="v13-set-sec">
      <div class="v13-set-kicker"><span>Automater Apps</span><span>Installed &amp; Info</span></div>
      <div class="v13-apps-grid">
        <article class="v13-app-card is-mini is-cur" style="--app-art:url('/apps/mini.webp')">
          <div class="v13-app-card-top">
            <span class="v13-app-badge-box" aria-hidden="true"><img src="/apps/automater-logo-120-mini.webp" alt="" width="36" height="36" draggable="false" /></span>
            <div class="v13-app-card-copy">
              <strong>MINI</strong>
              <span class="v13-app-tile-sub">Control &amp; voice</span>
            </div>
          </div>
          <div class="v13-app-card-status"><span class="v13-acct-badge">Running</span></div>
          <div class="v13-app-tile-acts">
            <button type="button" class="v13-set-btn" data-action="destination" data-value="mini-info">More info ↗</button>
            <button type="button" class="v13-set-btn" data-action="destination" data-value="mini-confirm" title="Optional. Confirm this installation in your browser.">Confirm install ↗</button>
          </div>
        </article>
        <article class="v13-app-card is-lite" style="--app-art:url('/apps/lite.webp')">
          <div class="v13-app-card-top">
            <span class="v13-app-badge-box" aria-hidden="true"><img src="/apps/automater-logo-120-lite.webp" alt="" width="36" height="36" draggable="false" /></span>
            <div class="v13-app-card-copy">
              <strong>LITE</strong>
              <span class="v13-app-tile-sub">Agent activity</span>
            </div>
          </div>
          <div class="v13-app-card-status">${liteBadge}</div>
          <div class="v13-app-tile-acts">
            ${liteBtn}
            <button type="button" class="v13-set-btn" data-action="destination" data-value="lite-info">Info ↗</button>
          </div>
        </article>
        <article class="v13-app-card is-desktop" style="--app-art:url('/apps/desktop.webp')">
          <div class="v13-app-card-top">
            <span class="v13-app-badge-box" aria-hidden="true"><img src="/apps/automater-logo-120-desktop.webp" alt="" width="36" height="36" draggable="false" /></span>
            <div class="v13-app-card-copy">
              <strong>DESKTOP</strong>
              <span class="v13-app-tile-sub">AI workspace</span>
            </div>
          </div>
          <div class="v13-app-card-status">${deskBadge}</div>
          <div class="v13-app-tile-acts">
            ${deskBtn}
            <button type="button" class="v13-set-btn" data-action="destination" data-value="desktop-info">Info ↗</button>
          </div>
        </article>
        <article class="v13-app-card is-mobile" style="--app-art:url('/apps/mobile.webp')">
          <div class="v13-app-card-top">
            <span class="v13-app-badge-box" aria-hidden="true"><img src="/apps/automater-logo-120-mobile.webp" alt="" width="36" height="36" draggable="false" /></span>
            <div class="v13-app-card-copy">
              <strong>MOBILE</strong>
              <span class="v13-app-tile-sub">Remote access</span>
            </div>
          </div>
          <div class="v13-app-card-status"><span class="v13-acct-badge is-b">iOS &amp; Android</span></div>
          <div class="v13-app-tile-acts">
            <button type="button" class="v13-set-btn is-pri" data-action="destination" data-value="mobile">Install ↗</button>
            <button type="button" class="v13-set-btn" data-action="destination" data-value="mobile-info">Info ↗</button>
          </div>
        </article>
      </div>
      ${renderCorePresenceStrip(view)}
    </div>`,
    foot: `${settingsFootLeft(view)}
      <span class="v13-foot-hint">Automater Mini v${escapeHtml(state.version)}</span>`,
  };
}

function renderSuperAdminDevPanel(view: View): { body: string; foot: string } {
  // Double defense-in-depth gate: never render Dev contents unless server-verified superadmin on Official build.
  if (!isSuperAdminEligible(view)) return renderGeneralPanel(view);

  const { state } = view;
  const ws = state.wingsuit;
  const activeLayout: MiniBarLayout = state.settings.barLayout ?? 'ambient-dock';
  const layoutOpts = INLINE_BAR_LAYOUTS.map(({ id, label }) =>
    `<option value="${id}"${id === activeLayout ? ' selected' : ''}>${escapeHtml(label)}</option>`,
  ).join('');

  const activeRouting: MiniSmartVoiceRouting = state.settings.smartVoiceRouting ?? 'wake-word';
  const routingOpts: readonly { id: MiniSmartVoiceRouting; label: string }[] = [
    { id: 'off', label: 'Off' },
    { id: 'wake-word', label: 'Wake-word' },
    { id: 'auto-jev', label: 'Auto Jev' },
  ];
  const routingSelect = routingOpts.map(({ id, label }) =>
    `<option value="${id}"${id === activeRouting ? ' selected' : ''}>${escapeHtml(label)}</option>`,
  ).join('');

  const jevGate = ws ? canEnableJev(ws) : { allowed: false, reason: 'Unavailable' };
  const jevOn = isJevEffectivelyEnabled(state);
  const hasJevKey = Boolean(ws?.hasJevKey || ws?.savedKeyVendors?.includes('typesafe'));
  const currentBarW = resolveBarWidth(view);
  const minBarW = state.settings.minimalMode === true ? BAR_MIN_WIDTH_MINIMAL : BAR_MIN_WIDTH;
  const hasCustomBarW = typeof state.settings.barWidth === 'number';
  const channel = state.settings.updateChannel;
  const devBarOn = view.devBarHidden !== true;

  return {
    body: `<div class="v13-set-sec" data-render-key="v13-settings-dev">
      <div class="v13-set-kicker is-amber"><span>Official Diagnostics</span><span class="v13-set-ok">● Verified</span></div>
      <div class="v13-set-group">
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Live Dev Status Bar</strong><span>Real-time upstream API, model &amp; hops</span></div>
          ${inlineToggle('Live Dev Status Bar', devBarOn, 'v13-dev-bar-visibility', 'green')}
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><label for="v13-dev-layout"><strong>Experimental bar layouts</strong></label><span>All 8 test bar designs (kept for testing)</span></div>
          <select id="v13-dev-layout" class="v13-set-sel" data-action="set-bar-layout-select" aria-label="Experimental bar layout">${layoutOpts}</select>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Minimal titlebar mode</strong><span>32px single-line test bar</span></div>
          ${inlineToggle('Minimal titlebar mode', state.settings.minimalMode === true, 'toggle-minimal-mode', 'blue')}
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>TypeSafe Jev Router</strong><span>${escapeHtml(jevGate.allowed ? (ws?.jevModel ?? 'jev-1.16.0') : jevGate.reason)}</span></div>
          <div class="v13-set-ctrl">
            ${hasJevKey ? `<button type="button" class="v13-set-btn" data-action="jev-test"${view.jevTestBusy ? ' disabled' : ''}>${view.jevTestBusy ? '…' : 'Test'}</button>` : ''}
            ${inlineToggle('TypeSafe Jev Router', jevOn, 'toggle-jev', 'blue', !jevGate.allowed)}
          </div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><label for="v13-dev-routing"><strong>Smart voice routing</strong></label><span>Wake-word / Auto Jev test</span></div>
          <select id="v13-dev-routing" class="v13-set-sel" data-action="set-smart-voice-routing-select" aria-label="Smart voice routing">${routingSelect}</select>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Bar width override</strong><span>Custom horizontal resize</span></div>
          <div class="v13-set-ctrl">
            <button type="button" class="v13-set-btn" data-action="bar-width-step" data-value="-32"${currentBarW <= minBarW ? ' disabled' : ''}>−</button>
            <span class="v13-set-w">${currentBarW}px</span>
            <button type="button" class="v13-set-btn" data-action="bar-width-step" data-value="32"${currentBarW >= BAR_MAX_WIDTH ? ' disabled' : ''}>+</button>
            <button type="button" class="v13-set-btn" data-action="reset-bar-width"${hasCustomBarW ? '' : ' disabled'}>Reset</button>
          </div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Update channel</strong><span>Stable releases or Beta previews</span></div>
          <div class="v13-seg-sm" role="group" aria-label="Update channel">
            ${segBtn('Stable', channel === 'stable', 'set', 'stable', ' data-key="updateChannel"')}
            ${segBtn('Beta', channel === 'beta', 'set', 'beta', ' data-key="updateChannel"')}
          </div>
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Auto-expand working</strong><span>Open Control card during runs</span></div>
          ${inlineToggle('Auto-expand while working', state.settings.autoExpandWorking !== false, 'toggle-auto-expand', 'blue')}
        </div>
        <div class="v13-set-row">
          <div class="v13-set-copy"><strong>Desktop position</strong><span>Re-center floating bar</span></div>
          <button type="button" class="v13-set-btn" data-action="reset-window-position">Reset spot</button>
        </div>
      </div>
    </div>`,
    foot: `${settingsFootLeft(view)}
      <span class="v13-foot-ready is-amber">superadmin · verified</span>`,
  };
}

/** Main Inline Drawer Settings renderer inside the cohesive 388px top-hat drawer. */
export function renderV13InlineSettings(view: View, closeIconHtml: string): string {
  const activeTab = resolveV13SettingsTab(view);
  const showApps = Boolean(view.state.official && !view.state.settings.hideLitePreview);
  const showDev = isSuperAdminEligible(view);

  const tabBtn = (id: V13SettingsTab, label: string, isDev = false) => {
    const on = activeTab === id;
    const activeCls = on ? (isDev ? ' is-active-a' : ' is-active') : '';
    const devCls = isDev ? ' is-dev-tab' : '';
    return `<button type="button" class="v13-fpill${activeCls}${devCls}" aria-pressed="${on}" data-action="v13-settings-tab" data-value="${id}">${escapeHtml(label)}</button>`;
  };

  let panel: { body: string; foot: string };
  switch (activeTab) {
    case 'ai-voice':
      panel = renderAiVoicePanel(view);
      break;
    case 'apps':
      panel = renderAppsPanel(view);
      break;
    case 'dev':
      panel = renderSuperAdminDevPanel(view);
      break;
    case 'general':
    default:
      panel = renderGeneralPanel(view);
      break;
  }

  const cardTone = activeTab === 'dev' ? 'is-amber' : 'is-pale';

  return `<section id="v13-settings-${activeTab}" class="v13-card ${cardTone} is-inline-settings" role="region" aria-label="Mini Settings — ${escapeHtml(inlineSettingsTabLabel(activeTab))}" data-render-key="v13-inline-settings">
    <div class="v13-tabs-head v13-subnav-head is-settings-head">
      <button type="button" class="v13-set-back" data-action="v13-settings-back" title="Back to ${escapeHtml(returnTabLabel(view.v13SettingsReturnTab))} (Esc)">← Back</button>
      <div class="v13-subnav-pills" role="tablist" aria-label="Settings sections">
        ${tabBtn('general', 'General')}
        ${tabBtn('ai-voice', 'AI & Voice')}
        ${showApps ? tabBtn('apps', 'Apps') : ''}
        ${showDev ? tabBtn('dev', 'Dev', true) : ''}
      </div>
      <button type="button" class="v13-big-x is-nav-x" data-action="v13-drawer-close" title="Close drawer (Esc)" aria-label="Close drawer">${closeIconHtml}</button>
    </div>
    ${view.failure ? `<div class="v13-set-failure" role="alert">${escapeHtml(view.failure)}</div>` : ''}
    <div class="v13-drawer-body v13-set-scroll" data-render-key="v13-settings-body-${activeTab}">${panel.body}</div>
    <div class="v13-card-foot v13-set-pinned-foot">${panel.foot}</div>
  </section>`;
}

export function estimateV13SettingsHeight(view: View): number {
  const density = view.state.settings.density ?? 'balanced';
  const densityScale = density === 'compact' ? 0.84 : density === 'balanced' ? 0.94 : 1.08;
  const fontSize = view.state.settings.fontSize ?? 'medium';
  const fontScale = fontSize === 'small' ? 0.96 : fontSize === 'large' ? 1.15 : 1.04;
  const scale = densityScale * fontScale;
  const tab = resolveV13SettingsTab(view);
  const base = tab === 'dev'
    ? 568
    : tab === 'ai-voice'
      ? (view.v13KeyEditorOpen ? 578 : 554)
      : tab === 'apps'
        ? 444
        : 592;
  return Math.round(base * scale);
}
