// SPDX-License-Identifier: MPL-2.0
// Standalone Mist-Blue Settings Window (520 × 440 px) — Horizon Drift Edition.
// Four focused sections (General · Wingsuit · Voice · Activity) plus Official-only
// Automater Apps footer tab. Azure toggle switches, rounded pill controls,
// Automater mark in the top-left header, and 100% Community neutrality.

import {
  appProfileDisplayName,
  canEnableJev,
  isJevEffectivelyEnabled,
  isPasteOutcomeWarning,
  pasteOutcomeLabel,
  SNIPPET_MAX_BYTES,
  utf8ByteLength,
} from '../bar-logic';
import type {
  DictionaryKind,
  EngineProvider,
  MiniBarLayout,
  MiniColorStyle,
  MiniCornerStyle,
  MiniDensityStyle,
  MiniFontSizeStyle,
  MiniIdlePillStyle,
  MiniSmartVoiceRouting,
  MiniSubnavStyle,
  SummaryReceiver,
  VoiceLens,
  WingsuitLiveVoiceMode,
  WingsuitTargetScope,
} from '../contracts/ipc';
import { sharedLookState, sharedLookStatusLine } from '../shared-look';
import {
  BAR_MAX_WIDTH,
  BAR_MIN_WIDTH,
  BAR_MIN_WIDTH_MINIMAL,
  horizonModeHelper,
  horizonModeLabel,
  normalizeHorizonMode,
  resolveBarWidth,
  type ControlsTab,
  type HorizonMode,
  type MiniThemePref,
  type TapeFilter,
  type View,
} from './app';
import {
  bytesProgress,
  canOpenLitePortal,
  escapeHtml,
  hotkeyLine,
  icons,
  keyChips,
  percent,
  relativeTime,
  shortcutRegistered,
  toggleSwitch,
} from './parts';
import { answersButton, codexAnswers } from './agents';
import { boundAppDisplayName, flightBrainPills } from './popovers';
import { shortPath } from './settings';
import { MAX_USAGE_PICKS, USAGE_PROVIDERS } from './usage';
import { hostedVoice, providerOptions } from './wingsuit';

const CONTROL_TABS: readonly { id: Exclude<ControlsTab, 'lite'>; label: string; sidebarLabel: string; icon: string }[] = [
  { id: 'mini', label: 'General', sidebarLabel: 'General', icon: icons.gear },
  { id: 'wingsuit', label: 'Wingsuit', sidebarLabel: 'Wingsuit', icon: icons.wingsuit },
  { id: 'voice', label: 'Voice', sidebarLabel: 'Voice', icon: icons.micSmall },
  { id: 'tape', label: 'Activity', sidebarLabel: 'Activity', icon: icons.activity },
];

const ENGINES: readonly { id: EngineProvider; label: string }[] = [
  { id: 'auto', label: 'Auto' },
  { id: 'directml', label: 'DirectML' },
  { id: 'cuda', label: 'CUDA' },
  { id: 'cpu', label: 'CPU' },
];

const HORIZON_MODES: readonly { id: HorizonMode; label: string }[] = [
  { id: 'guide', label: 'Guide' },
  { id: 'background', label: 'Background' },
  { id: 'drive', label: 'Drive' },
];

const FLIGHT_SCOPES: readonly { id: WingsuitTargetScope; label: string }[] = [
  { id: 'screen', label: 'Screen' },
  { id: 'private-app', label: 'App' },
  { id: 'ai-fleet', label: 'Fleet' },
];

const KEY_VENDORS: readonly { id: string; label: string }[] = [
  { id: 'gemini', label: 'Gemini' },
  { id: 'openai', label: 'OpenAI' },
  { id: 'anthropic', label: 'Anthropic' },
  { id: 'openrouter', label: 'OpenRouter' },
  { id: 'typesafe', label: 'TypeSafe Jev' },
];

const LIVE_VOICE_MODES: readonly { id: WingsuitLiveVoiceMode; label: string }[] = [
  { id: 'auto', label: 'Auto (Live + CLI)' },
  { id: 'gemini-live', label: 'Gemini Live 1' },
  { id: 'gemini-duplex', label: 'Gemini Duplex' },
  { id: 'openai-realtime', label: 'GPT Realtime 2.1' },
  { id: 'hands-free', label: 'Hands-Free CLI' },
];

const THEME_OPTIONS: readonly { id: MiniThemePref; label: string }[] = [
  { id: 'dark', label: 'Dark' },
  { id: 'light', label: 'Light' },
  { id: 'auto', label: 'Auto' },
];

const COLOR_STYLE_OPTIONS: readonly { id: MiniColorStyle; label: string }[] = [
  { id: 'satin-mist', label: 'Satin' },
  { id: 'matte-charcoal', label: 'Charcoal' },
  { id: 'lite-blue', label: 'Crisp' },
  { id: 'deep-navy', label: 'Deep Navy' },
];

const CORNER_STYLE_OPTIONS: readonly { id: MiniCornerStyle; label: string }[] = [
  { id: 'subtle', label: 'Subtle' },
  { id: 'pronounced', label: 'Pronounced' },
];

const SUBNAV_STYLE_OPTIONS: readonly { id: MiniSubnavStyle; label: string }[] = [
  { id: 'soft-wash', label: 'Soft Wash' },
  { id: 'underline', label: 'Underline' },
  { id: 'minimal-dot', label: 'Minimal Dot' },
];

const IDLE_PILL_STYLE_OPTIONS: readonly { id: MiniIdlePillStyle; label: string }[] = [
  { id: 'small-icons', label: 'Small icons' },
  { id: 'color-bars', label: 'Color bars' },
];

const DENSITY_STYLE_OPTIONS: readonly { id: MiniDensityStyle; label: string }[] = [
  { id: 'compact', label: 'Compact' },
  { id: 'balanced', label: 'Balanced' },
  { id: 'airy', label: 'Airy' },
];

const FONT_SIZE_OPTIONS: readonly { id: MiniFontSizeStyle; label: string }[] = [
  { id: 'small', label: 'Small' },
  { id: 'medium', label: 'Normal' },
  { id: 'large', label: 'Large' },
];

const BAR_LAYOUT_OPTIONS: readonly {
  id: MiniBarLayout;
  num: string;
  label: string;
  caption: string;
  badge?: string;
}[] = [
  { id: 'ambient-dock', num: '1', label: 'Telescoping Pill (V18)', caption: 'Color A + auto-hiding Control · Search · Monitor pill', badge: 'Default' },
  { id: 'accordion-pill', num: '2', label: 'Accordion Pill (V17)', caption: 'Color A + 4-slot Control · Search · Speak · Monitor pill', badge: 'New' },
  { id: 'tri-icon', num: '3', label: 'Tri-Icon', caption: 'Bare Mic + Wingsuit icons' },
  { id: 'dual-capsule', num: '4', label: 'Dual Capsule', caption: 'Grouped Mic | Wingsuit pill' },
  { id: 'jev-omni', num: '5', label: 'Jev Omni', caption: 'Smart Auto-Jev voice bar' },
  { id: 'command-pills', num: '6', label: '3-Pill Bar', caption: 'Search · Wingsuit · Dictate' },
  { id: 'logo-boss', num: '7', label: 'Logo Boss', caption: 'Tap Logo to launch Wingsuit' },
  { id: 'hybrid', num: '8', label: 'Hybrid', caption: 'Mic + Wingsuit pill · balanced' },
];

const SMART_ROUTING_OPTIONS: readonly { id: MiniSmartVoiceRouting; label: string }[] = [
  { id: 'off', label: 'Off' },
  { id: 'wake-word', label: 'Wake-word' },
  { id: 'auto-jev', label: 'Auto Jev' },
];

function renderMiniLayoutPreview(id: MiniBarLayout): string {
  const logo = '<i class="sp-mp-logo"></i>';
  const chev = '<i class="sp-mp-chev">⌄</i>';
  const mic = `<i class="sp-mp-ico is-mic">${icons.micSmall}</i>`;
  const ws = `<i class="sp-mp-ico is-ws">${icons.wingsuit}</i>`;
  const srch = `<i class="sp-mp-ico">${icons.search}</i>`;
  switch (id) {
    case 'ambient-dock':
      return `<div class="sp-mini-preview is-pill" aria-hidden="true">${logo}<span class="sp-mp-dual"><i class="sp-mp-circ is-c"></i></span><span class="sp-mp-text">2 AIs active…</span><span class="sp-mp-right">${chev}</span></div>`;
    case 'accordion-pill':
      return `<div class="sp-mini-preview is-pill" aria-hidden="true">${logo}<span class="sp-mp-dual"><i class="sp-mp-circ is-c"></i><i class="sp-mp-circ is-s"></i><i class="sp-mp-circ is-d"></i><i class="sp-mp-circ is-a"></i></span><span class="sp-mp-text">2 AIs…</span><span class="sp-mp-right">${chev}</span></div>`;
    case 'tri-icon':
      return `<div class="sp-mini-preview" aria-hidden="true">${logo}<span class="sp-mp-text">Search or ask…</span><span class="sp-mp-right">${mic}${ws}${chev}</span></div>`;
    case 'dual-capsule':
      return `<div class="sp-mini-preview" aria-hidden="true">${logo}<span class="sp-mp-text">Search…</span><span class="sp-mp-right"><span class="sp-mp-dual">${mic}<i class="sp-mp-sep"></i>${ws}</span>${chev}</span></div>`;
    case 'jev-omni':
      return `<div class="sp-mini-preview" aria-hidden="true">${logo}<span class="sp-mp-text">Ask or search…</span><span class="sp-mp-right"><span class="sp-mp-jev">${mic}<b>JEV</b></span>${chev}</span></div>`;
    case 'command-pills':
      return `<div class="sp-mini-preview" aria-hidden="true">${logo}<span class="sp-mp-pills"><span class="sp-mp-pill">${srch}</span><span class="sp-mp-pill is-ws">${ws}</span><span class="sp-mp-pill is-blue">${mic}</span></span><span class="sp-mp-right">${chev}</span></div>`;
    case 'logo-boss':
      return `<div class="sp-mini-preview" aria-hidden="true"><i class="sp-mp-logo is-boss"></i><span class="sp-mp-text">Search or ask…</span><span class="sp-mp-right">${mic}${chev}</span></div>`;
    case 'hybrid':
    default:
      return `<div class="sp-mini-preview" aria-hidden="true">${logo}<span class="sp-mp-text">Ask…</span><span class="sp-mp-right">${mic}<span class="sp-mp-wsp">${ws}<b>Wingsuit</b></span>${chev}</span></div>`;
  }
}

function smartRoutingHelper(routing: MiniSmartVoiceRouting, hasJevKey: boolean): string {
  switch (routing) {
    case 'off':
      return 'Mic always pastes dictated text — use a Wingsuit control for commands';
    case 'auto-jev':
      return hasJevKey
        ? 'Wake-word + TypeSafe Jev auto-routes commands vs dictated text'
        : 'Wake-word + local command detector (add a TypeSafe Jev key for AI routing)';
    case 'wake-word':
    default:
      return 'Say “Wingsuit, …” while dictating to run commands (0 ms offline)';
  }
}

const SUMMARY_RECEIVERS: readonly { id: SummaryReceiver; label: string }[] = [
  { id: 'auto', label: 'Auto' },
  { id: 'mini', label: 'Mini' },
  { id: 'lite', label: 'Lite' },
  { id: 'desktop', label: 'Desktop' },
];

function lensLabel(lens: VoiceLens): string {
  switch (lens) {
    case 'clean': return 'Clean';
    case 'bullets': return 'Bullets';
    case 'email': return 'Email';
    case 'code': return 'Code';
    case 'raw':
    default:
      return 'Raw';
  }
}

/** Compact header fallback when Controls is opened inline in non-host preview. */
export function renderControlsHeader(view: View): string {
  const { state } = view;
  const activeTab: ControlsTab = view.controlsTab ?? 'mini';

  const tabsHtml = CONTROL_TABS.map(({ id, label }) => {
    const active = activeTab === id;
    return `<button type="button" role="tab" id="ctrl-tab-${id}" class="ctrl-seg-btn${active ? ' is-active' : ''}" aria-selected="${active}" aria-controls="ctrl-panel-${id}" tabindex="${active ? 0 : -1}" data-action="controls-tab" data-value="${id}">${label}</button>`;
  }).join('');

  const showLitePortal = state.official && !state.settings.hideLitePreview;
  const captionPill = view.editorProtectsSurface && view.deferredAgentCaption
    ? `<span class="bar-caption-pill" role="status" title="${escapeHtml(view.deferredAgentCaption.text)}">${icons.speaker}<span>${escapeHtml(view.deferredAgentCaption.text)}</span></span>`
    : '';
  const rightMeta = captionPill || (showLitePortal
    ? '<button type="button" class="bar-lite-btn" data-action="bar-lite-portal" title="Open Automater Lite">Lite ↗</button>'
    : `<span class="ctrl-ver-badge">v${escapeHtml(state.version)} · Local</span>`);

  return `<nav class="ctrl-seg-nav" role="tablist" aria-label="Mini Controls">${tabsHtml}</nav>
    <div class="ctrl-head-right">
      ${rightMeta}
      <button type="button" class="bar-icon-btn is-collapse" title="Collapse Mini Controls (Esc)" aria-label="Collapse Mini Controls" data-action="bar-popover-close">${icons.chevronUp}</button>
    </div>`;
}

/** Tab 1: General (Design & Behavior + Window & System). */
function renderGeneralTab(view: View): string {
  const { state } = view;
  const activeTheme: MiniThemePref = view.themePref ?? 'dark';
  const themeButtons = THEME_OPTIONS.map(({ id, label }) => {
    const active = activeTheme === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set-theme" data-value="${id}">${label}</button>`;
  }).join('');

  const activeColorStyle: MiniColorStyle = state.settings.colorStyle ?? 'satin-mist';
  const colorStyleButtons = COLOR_STYLE_OPTIONS.map(({ id, label }) => {
    const active = activeColorStyle === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set-color-style" data-value="${id}">${label}</button>`;
  }).join('');

  const activeCorners: MiniCornerStyle = state.settings.cornerStyle ?? 'subtle';
  const cornerButtons = CORNER_STYLE_OPTIONS.map(({ id, label }) => {
    const active = activeCorners === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set-corner-style" data-value="${id}">${label}</button>`;
  }).join('');

  const activeSubnavStyle: MiniSubnavStyle = state.settings.subnavStyle ?? 'soft-wash';
  const subnavStyleButtons = SUBNAV_STYLE_OPTIONS.map(({ id, label }) => {
    const active = activeSubnavStyle === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set-subnav-style" data-value="${id}">${label}</button>`;
  }).join('');

  const activeIdlePillStyle: MiniIdlePillStyle = state.settings.idlePillStyle ?? 'small-icons';
  const idlePillStyleButtons = IDLE_PILL_STYLE_OPTIONS.map(({ id, label }) => {
    const active = activeIdlePillStyle === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set-idle-pill-style" data-value="${id}">${label}</button>`;
  }).join('');

  const activeDensity: MiniDensityStyle = state.settings.density ?? 'airy';
  const densityButtons = DENSITY_STYLE_OPTIONS.map(({ id, label }) => {
    const active = activeDensity === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set-density" data-value="${id}">${label}</button>`;
  }).join('');

  const activeFontSize: MiniFontSizeStyle = state.settings.fontSize ?? 'medium';
  const fontSizeButtons = FONT_SIZE_OPTIONS.map(({ id, label }) => {
    const active = activeFontSize === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set-font-size" data-value="${id}">${label}</button>`;
  }).join('');

  const activeBarLayout: MiniBarLayout = state.settings.barLayout ?? 'ambient-dock';
  const layoutCards = BAR_LAYOUT_OPTIONS.map(({ id, num, label, caption, badge }) => {
    const active = activeBarLayout === id;
    return `<button type="button" class="sp-layout-card${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set-bar-layout" data-value="${id}">
      ${renderMiniLayoutPreview(id)}
      <div class="sp-layout-meta">
        <span class="sp-layout-name"><em>${num}</em>${escapeHtml(label)}</span>
        ${badge ? `<span class="sp-layout-badge">${escapeHtml(badge)}</span>` : ''}
      </div>
      <span class="sp-layout-cap">${escapeHtml(caption)}</span>
    </button>`;
  }).join('');

  const activeRouting: MiniSmartVoiceRouting = state.settings.smartVoiceRouting ?? 'wake-word';
  const hasJevKey = Boolean(state.wingsuit?.hasJevKey || state.wingsuit?.savedKeyVendors?.includes('typesafe'));
  const routingButtons = SMART_ROUTING_OPTIONS.map(({ id, label }) => {
    const active = activeRouting === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set-smart-voice-routing" data-value="${id}">${label}</button>`;
  }).join('');

  const currentBarW = resolveBarWidth(view);
  const minBarW = state.settings.minimalMode === true ? BAR_MIN_WIDTH_MINIMAL : BAR_MIN_WIDTH;
  const hasCustomBarW = typeof state.settings.barWidth === 'number';
  const widthSub = hasCustomBarW
    ? `Saved ${currentBarW} px · Drag either side edge of the bar to resize`
    : `Default ${currentBarW} px · Drag either side edge of the bar to resize`;

  const picks = state.settings.usageProviders;
  const usageChips = USAGE_PROVIDERS.map(({ id, label }) => {
    const picked = picks.includes(id);
    const disabled = !picked && picks.length >= MAX_USAGE_PICKS;
    return `<button type="button" class="sp-chip-btn${picked ? ' is-active' : ''}" aria-pressed="${picked}"${disabled ? ' disabled' : ''} data-action="usage-toggle-chip" data-value="${id}"><i aria-hidden="true"></i><span>${label}</span></button>`;
  }).join('');

  const lookStatus = sharedLookStatusLine(state.settings.followCoreLook === true, sharedLookState(), state.official);
  const startupLabel = state.platform === 'windows' ? 'Launch at Windows sign-in' : 'Launch at sign-in';

  const savedPos = state.settings.windowPosition;
  const posSub = savedPos
    ? `Saved (${savedPos.x}, ${savedPos.y}) · Restores exact spot across restarts`
    : 'Restores exact spot across restarts';

  const hudRow = state.platform === 'windows'
    ? `<div class="sp-row">
        <div class="sp-row-copy">
          <span class="sp-row-title">Floating HUD pill</span>
          <span class="sp-row-sub">Native Windows pill for hotkey takes when bar is hidden</span>
        </div>
        <div class="sp-row-ctrl">${toggleSwitch('Floating HUD pill', state.settings.hudEnabled, 'toggle-hud', 'is-azure')}</div>
      </div>`
    : '';

  const litePortalRow = state.official
    ? `<div class="sp-row">
        <div class="sp-row-copy">
          <span class="sp-row-title">Show Lite ↗ portal</span>
          <span class="sp-row-sub">Quick jump to Automater Lite from expanded deck</span>
        </div>
        <div class="sp-row-ctrl">${toggleSwitch('Show Lite portal', !state.settings.hideLitePreview, 'toggle-lite-portal', 'is-azure')}</div>
      </div>`
    : '';

  const channel = state.settings.updateChannel;
  const autoExpandOn = state.settings.autoExpandWorking !== false;

  return `<div class="sp-section">
      <div class="sp-kicker">BAR LAYOUT &amp; VOICE ROUTING</div>
      <div class="sp-card">
        <div class="sp-row is-stack">
          <div class="sp-row-copy">
            <span class="sp-row-title">Floating bar style</span>
            <span class="sp-row-sub">Try all 7 navigation layouts — switches your floating bar live</span>
          </div>
          <div class="sp-layout-grid" role="radiogroup" aria-label="Floating bar style">${layoutCards}</div>
        </div>
        <div class="sp-row is-stack">
          <div class="sp-row-top">
            <div class="sp-row-copy">
              <span class="sp-row-title">Smart voice routing</span>
              <span class="sp-row-sub">${escapeHtml(smartRoutingHelper(activeRouting, hasJevKey))}</span>
            </div>
            <div class="sp-row-ctrl">
              <div class="sp-seg" role="group" aria-label="Smart voice routing">${routingButtons}</div>
            </div>
          </div>
        </div>
      </div>
    </div>
    <div class="sp-section">
      <div class="sp-kicker">DESIGN &amp; BEHAVIOR</div>
      <div class="sp-card">
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Theme</span>
            <span class="sp-row-sub">Dark, light, or match Windows</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Theme">${themeButtons}</div>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Color style</span>
            <span class="sp-row-sub">Surface &amp; accent palette</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Color style">${colorStyleButtons}</div>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Rounded corners</span>
            <span class="sp-row-sub">Subtle 15px or pronounced 24px pill</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Rounded corners">${cornerButtons}</div>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Header nav style</span>
            <span class="sp-row-sub">Frameless sub-tabs inside expanded drawer</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Header nav style">${subnavStyleButtons}</div>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Idle pill style</span>
            <span class="sp-row-sub">Small icons (default) or 3 color bars when resting</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Idle pill style">${idlePillStyleButtons}</div>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Spacing density</span>
            <span class="sp-row-sub">Compact, balanced, or airy layout padding &amp; typography</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Spacing density">${densityButtons}</div>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Dropdown text size</span>
            <span class="sp-row-sub">Adjust readability inside the expanded card</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Dropdown text size">${fontSizeButtons}</div>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Minimal Mode</span>
            <span class="sp-row-sub">352 × 32px Windows 11 titlebar bar</span>
          </div>
          <div class="sp-row-ctrl">${toggleSwitch('Minimal Mode', state.settings.minimalMode === true, 'toggle-minimal-mode', 'is-azure')}</div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Auto-expand while working</span>
            <span class="sp-row-sub">Opens Now card after 0.6s · Collapse stays closed</span>
          </div>
          <div class="sp-row-ctrl">${toggleSwitch('Auto-expand while working', autoExpandOn, 'toggle-auto-expand', 'is-azure')}</div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Subtle translucent glass</span>
            <span class="sp-row-sub">Softer border when resting on desktop</span>
          </div>
          <div class="sp-row-ctrl">${toggleSwitch('Subtle translucent glass', state.settings.lessProminent === true, 'toggle-less-prominent', 'is-azure')}</div>
        </div>
      </div>
    </div>
    <div class="sp-section">
      <div class="sp-kicker">WINDOW &amp; SYSTEM</div>
      <div class="sp-card">
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Bar width</span>
            <span class="sp-row-sub">${escapeHtml(widthSub)}</span>
          </div>
          <div class="sp-row-ctrl is-gap">
            <button type="button" class="sp-pill-btn" data-action="bar-width-step" data-value="-32" title="Make bar narrower"${currentBarW <= minBarW ? ' disabled' : ''}>−</button>
            <span class="sp-width-readout">${currentBarW}px</span>
            <button type="button" class="sp-pill-btn" data-action="bar-width-step" data-value="32" title="Make bar wider"${currentBarW >= BAR_MAX_WIDTH ? ' disabled' : ''}>+</button>
            <button type="button" class="sp-pill-btn" data-action="reset-bar-width" title="Reset bar back to default width"${hasCustomBarW ? '' : ' disabled'}>Reset</button>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Remember desktop position</span>
            <span class="sp-row-sub">${escapeHtml(posSub)}</span>
          </div>
          <div class="sp-row-ctrl is-gap">
            <span class="sp-dot-status"><i aria-hidden="true"></i>Active</span>
            <button type="button" class="sp-pill-btn" data-action="reset-window-position" title="Reset Mini bar back to top-center">Reset</button>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">${startupLabel}</span>
            <span class="sp-row-sub">Starts quietly in the background</span>
          </div>
          <div class="sp-row-ctrl">${toggleSwitch(startupLabel, state.settings.autostart, 'toggle-autostart', 'is-azure')}</div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Follow Core theme</span>
            <span class="sp-row-sub">${escapeHtml(lookStatus)}</span>
          </div>
          <div class="sp-row-ctrl">${toggleSwitch('Follow Core theme', state.settings.followCoreLook === true, 'toggle-core-look', 'is-azure')}</div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">App-aware context</span>
            <span class="sp-row-sub">Suggested lens &amp; quick actions from foreground app</span>
          </div>
          <div class="sp-row-ctrl">${toggleSwitch('App-aware context', state.settings.appContextEnabled !== false, 'toggle-app-context', 'is-azure')}</div>
        </div>
        <div class="sp-row is-wrap">
          <div class="sp-row-copy">
            <span class="sp-row-title">Usage providers (up to ${MAX_USAGE_PICKS})</span>
            <span class="sp-row-sub">Shown with remaining headroom on the strip and expanded deck</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-chip-row" role="group" aria-label="Usage providers">${usageChips}</div>
          </div>
        </div>
        ${hudRow}
        ${litePortalRow}
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Update channel</span>
            <span class="sp-row-sub">${state.official ? '' : 'Community · '}v${escapeHtml(state.version)} · Local · No account</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Update channel">
              <button type="button" class="sp-seg-btn${channel === 'stable' ? ' is-active' : ''}" aria-pressed="${channel === 'stable'}" data-action="set" data-key="updateChannel" data-value="stable">Stable</button>
              <button type="button" class="sp-seg-btn${channel === 'beta' ? ' is-active' : ''}" aria-pressed="${channel === 'beta'}" data-action="set" data-key="updateChannel" data-value="beta">Beta</button>
            </div>
          </div>
        </div>
      </div>
    </div>`;
}

/** Tab 2: Wingsuit (Execution & Safety + Brain & Fast Router BYOK). */
function renderWingsuitTab(view: View): string {
  const ws = view.state.wingsuit;
  if (!ws) {
    return '<div class="sp-section"><div class="sp-card"><div class="sp-row"><span class="sp-row-sub">Wingsuit runtime initializing…</span></div></div></div>';
  }

  const activeMode = normalizeHorizonMode(ws.mode);
  const modeButtons = HORIZON_MODES.map(({ id, label }) => {
    const active = activeMode === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="wingsuit-mode" data-value="${id}">${label}</button>`;
  }).join('');

  const plannerOptions = providerOptions(ws).map((opt) =>
    `<option value="${escapeHtml(opt.spec)}"${opt.spec === ws.providerSpec ? ' selected' : ''}>${escapeHtml(opt.label)}</option>`,
  ).join('');

  const activeLiveVoiceMode: WingsuitLiveVoiceMode = ws.liveVoiceMode ?? 'auto';
  const liveVoiceOptions = LIVE_VOICE_MODES.map(({ id, label }) =>
    `<option value="${id}"${id === activeLiveVoiceMode ? ' selected' : ''}>${escapeHtml(label)}</option>`,
  ).join('');
  const liveActive = ws.livePhase !== 'off';
  const liveReadyText = ws.liveEffectiveLabel
    ? ws.liveEffectiveLabel
    : ws.localOnly
      ? 'Local only (cloud Live off)'
      : ws.hasLiveKey
        ? 'Gemini Live 1 / GPT 2.1 ready'
        : 'Hands-Free CLI';
  const liveKeysSummary = (ws.liveReadyVendors?.length ?? 0) > 0
    ? ` · Keys: ${ws.liveReadyVendors!.map((v) => (v === 'gemini' ? 'Gemini' : v === 'openai' ? 'OpenAI' : v)).join(', ')}`
    : '';

  const brains = flightBrainPills(ws);
  const brainPills = brains.map(({ spec, label }) => {
    const active = ws.providerSpec === spec;
    return `<button type="button" class="sp-chip-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="ws-set-provider" data-value="${escapeHtml(spec)}">${escapeHtml(label)}</button>`;
  }).join('');

  const activeApp = view.state.activeApp ?? null;
  const boundName = boundAppDisplayName(view.state);
  const scopeButtons = FLIGHT_SCOPES.map(({ id, label }) => {
    const active = ws.targetScope === id;
    const isApp = id === 'private-app';
    const disabled = isApp && !activeApp && !(active && boundName);
    const displayLabel = isApp && active && boundName ? `App · ${boundName}` : label;
    const title = disabled
      ? ' title="Focus another app first"'
      : isApp && active && boundName
        ? ` title="Bound to ${escapeHtml(boundName)}"`
        : isApp && activeApp
          ? ` title="Bind scope to ${escapeHtml(activeApp.label)}"`
          : '';
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}"${disabled ? ' disabled' : ''}${title} data-action="wingsuit-target" data-value="${id}">${escapeHtml(displayLabel)}</button>`;
  }).join('');

  const savedVendors = ws.savedKeyVendors ?? [];
  const keyVendor = view.wingsuitKeyVendor ?? 'gemini';
  const keyDraft = view.wingsuitKeyDraft ?? '';
  const vendorOptions = KEY_VENDORS.map(({ id, label }) =>
    `<option value="${id}"${id === keyVendor ? ' selected' : ''}>${label}</option>`,
  ).join('');

  const savedBadges = savedVendors.length > 0
    ? savedVendors.map((v) => `<span class="sp-key-ok">${escapeHtml(KEY_VENDORS.find((k) => k.id === v)?.label ?? v)} ✓</span>`).join(' ')
    : '<span class="sp-row-sub">No keys saved</span>';

  const jevGate = canEnableJev(ws);
  const jevOn = isJevEffectivelyEnabled(view.state);
  const hasJevKey = Boolean(ws.hasJevKey || savedVendors.includes('typesafe'));
  const jevSwitch = toggleSwitch('TypeSafe Jev Router', jevOn, 'toggle-jev', 'is-azure')
    .replace('role="switch"', jevGate.allowed ? 'role="switch"' : `role="switch" disabled title="${escapeHtml(jevGate.reason)}"`);
  const jevStatus = hasJevKey
    ? '<span class="sp-dot-status"><i aria-hidden="true"></i>Ready</span>'
    : '<span class="sp-row-sub">Dormant</span>';
  const jevTestResultHtml = view.jevTestResult
    ? (view.jevTestResult.ok
      ? `<span class="sp-status-ok" role="status">✓ ${escapeHtml(view.jevTestResult.model ?? ws.jevModel ?? 'jev-1.16.0')} · ${Math.round(view.jevTestResult.latencyMs)}ms</span>`
      : `<span class="sp-status-err" role="status">${escapeHtml(view.jevTestResult.error || 'Jev test failed')}</span>`)
    : '';
  const jevDecisionPill = jevOn && ws.jevLastDecision
    ? `<span class="sp-badge-azure" title="${escapeHtml(`${ws.jevLastDecision.seat}: ${ws.jevLastDecision.verdict}`)}">Jev · ${escapeHtml(ws.jevLastDecision.seat)} · ${Math.round(ws.jevLastDecision.latencyMs)}ms</span>`
    : '';

  const keyPlaceholder = keyVendor === 'typesafe'
    ? 'ts_... or sk-or-...'
    : 'Paste API key (stored in OS Keyring)…';
  const keyHintRow = keyVendor === 'typesafe'
    ? '<div class="sp-key-hint">Create a key at <span class="mono-hint">console.typesafe.ai</span> (or OpenRouter <span class="mono-hint">sk-or-</span>)</div>'
    : '';

  return `<div class="sp-section">
      <div class="sp-kicker">EXECUTION &amp; SAFETY</div>
      <div class="sp-card">
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Default mode</span>
            <span class="sp-row-sub">${escapeHtml(horizonModeHelper(activeMode, view.state))}</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Wingsuit default mode">${modeButtons}</div>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Confirm sensitive actions</span>
            <span class="sp-row-sub">Pause before sending, deleting, or paying</span>
          </div>
          <div class="sp-row-ctrl"><span class="sp-badge-azure">ALWAYS ON</span></div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Local-only privacy mode</span>
            <span class="sp-row-sub">Blocks all cloud vision &amp; API requests</span>
          </div>
          <div class="sp-row-ctrl">${toggleSwitch('Local-only privacy mode', ws.localOnly === true, 'toggle-wingsuit-local-only', 'is-azure')}</div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Target scope</span>
            <span class="sp-row-sub">Default screen or app boundary</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Wingsuit scope">${scopeButtons}</div>
          </div>
        </div>
      </div>
    </div>
    <div class="sp-section">
      <div class="sp-kicker">BRAIN &amp; FAST ROUTER (BYOK)</div>
      <div class="sp-card">
        <div class="sp-row">
          <div class="sp-row-copy">
            <label class="sp-row-title" for="ctrl-ws-planner">Primary planner</label>
            <span class="sp-row-sub">Used for multi-step &amp; delegated CLI tasks</span>
          </div>
          <div class="sp-row-ctrl">
            <select id="ctrl-ws-planner" class="sp-select" data-action="wingsuit-provider" aria-label="Primary planner">${plannerOptions}</select>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <label class="sp-row-title" for="ctrl-ws-live-voice">Live voice</label>
            <span class="sp-row-sub">${escapeHtml(liveReadyText + liveKeysSummary)}</span>
          </div>
          <div class="sp-row-ctrl is-gap">
            <select id="ctrl-ws-live-voice" class="sp-select is-compact" data-action="wingsuit-live-voice-mode" aria-label="Live voice engine"${liveActive || ws.localOnly ? ' disabled' : ''}>${liveVoiceOptions}</select>
            <button type="button" class="sp-pill-btn${liveActive ? ' is-warn' : ' is-azure'}" data-action="wingsuit-toggle-live"${ws.localOnly && !liveActive ? ' disabled' : ''}>${liveActive ? 'End Live' : 'Go Live'}</button>
          </div>
        </div>
        ${hostedVoice(ws, 'settings')}
        <div class="sp-row is-wrap">
          <div class="sp-chip-row" role="group" aria-label="Quick brain presets">${brainPills}</div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">TypeSafe Jev Router</span>
            <span class="sp-row-sub">${jevGate.allowed
              ? `Sub-second Watchtower &amp; safety checks (${escapeHtml(ws.jevModel ?? 'jev-1.16.0')})`
              : escapeHtml(!hasJevKey ? 'Sub-second Watchtower & safety checks' : jevGate.reason)}</span>
          </div>
          <div class="sp-row-ctrl is-gap">
            ${jevStatus}
            ${jevDecisionPill}
            <button type="button" class="sp-pill-btn" data-action="jev-test"${(!hasJevKey || view.jevTestBusy) ? ' disabled' : ''}>${view.jevTestBusy ? 'Testing…' : 'Test'}</button>
            ${jevSwitch}
          </div>
        </div>
        ${jevTestResultHtml ? `<div class="sp-row is-compact">${jevTestResultHtml}</div>` : ''}
        <div class="sp-row is-stack">
          <div class="sp-row-top">
            <div class="sp-row-copy">
              <span class="sp-row-title">API keys (OS Keyring)</span>
              <span class="sp-row-sub">Stored securely in OS Credential Manager</span>
            </div>
            <div class="sp-row-ctrl is-gap">${savedBadges}</div>
          </div>
          <div class="sp-inline-form">
            <select id="ctrl-ws-key-vendor" class="sp-select is-sm" aria-label="API key vendor" data-action="wingsuit-key-vendor">${vendorOptions}</select>
            <input id="ctrl-ws-key-input" class="sp-input" type="password" autocomplete="off" spellcheck="false" placeholder="${escapeHtml(keyPlaceholder)}" value="${escapeHtml(keyDraft)}" aria-label="Wingsuit API key" />
            <button type="button" class="sp-pill-btn is-azure" data-action="ctrl-ws-save-key">Save</button>
            ${savedVendors.includes(keyVendor) ? '<button type="button" class="sp-pill-btn" data-action="ctrl-ws-clear-key">Clear</button>' : ''}
          </div>
          ${keyHintRow}
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Screen disclosure</span>
            <span class="sp-row-sub">${ws.localOnly ? 'Local device only · zero network egress' : escapeHtml(ws.egressRecipient)}</span>
          </div>
          <div class="sp-row-ctrl">
            ${ws.disclosureAccepted
              ? `<span class="sp-badge-azure">${ws.localOnly ? 'LOCAL' : 'ALLOWED'}</span>`
              : '<button type="button" class="sp-pill-btn is-azure" data-action="ws-accept-disclosure">Allow</button>'}
          </div>
        </div>
      </div>
    </div>`;
}

/** Tab 3: Voice (Dictation Hotkey & Input + Audio & Spoken Replies + Privacy & Dictionary). */
function renderVoiceTab(view: View): string {
  const { state } = view;
  const talkBack = state.talkBack;
  const hotkeyNote = hotkeyLine(state, 'settings');

  const hotkeyRight = view.capturingHotkey
    ? '<span class="ctrl-capture-hint">Press keys…</span><button type="button" class="sp-pill-btn" data-action="hotkey-cancel">Cancel</button>'
    : `<span class="sp-keychips">${keyChips(state.settings.hotkey)}</span><button type="button" class="sp-pill-btn" data-action="hotkey-change">Edit</button>`;

  const micOptions = `<option value=""${state.settings.micDeviceId === null ? ' selected' : ''}>Default microphone</option>`
    + state.mics.map((m) => `<option value="${escapeHtml(m.id)}"${m.id === state.settings.micDeviceId ? ' selected' : ''}>${escapeHtml(m.label)}</option>`).join('');

  const enginePills = ENGINES.map(({ id, label }) => {
    const active = state.settings.engineProvider === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set" data-key="engineProvider" data-value="${id}">${label}</button>`;
  }).join('');

  const downloading = state.models.files.some((f) => f.state === 'downloading');
  const pct = percent(state.models.doneBytes, state.models.totalBytes);
  const gpuTag = state.settings.engineProvider === 'cpu' ? 'CPU' : 'GPU';
  const modelRight = state.models.ready
    ? `<span class="sp-dot-status"><i aria-hidden="true"></i>Ready (${gpuTag})</span><button type="button" class="sp-pill-btn" data-action="models-folder" title="${escapeHtml(state.models.modelsDir)}">Folder</button>`
    : downloading
      ? `<span class="sp-status-busy">${pct}% (${escapeHtml(bytesProgress(state.models.doneBytes, state.models.totalBytes))})</span><button type="button" class="sp-pill-btn" data-action="models-pause">Pause</button>`
      : `<span class="sp-status-warn">${state.models.paused ? `Paused ${pct}%` : 'Missing'}</span><button type="button" class="sp-pill-btn is-azure" data-action="download-start">${state.models.paused ? 'Resume' : 'Download'}</button>`;

  const voices = talkBack.voices.map((v) =>
    `<option value="${escapeHtml(v)}"${v === talkBack.voice ? ' selected' : ''}>${escapeHtml(v)}</option>`,
  ).join('');

  const audioAlertsOn = state.settings.audioAlerts !== false;
  const currentReceiver: SummaryReceiver = state.settings.summaryReceiver ?? 'auto';
  const receiverRow = state.official
    ? `<div class="sp-row">
        <div class="sp-row-copy">
          <span class="sp-row-title">Summary receiver</span>
          <span class="sp-row-sub">Where spoken agent summaries play when multiple apps run</span>
        </div>
        <div class="sp-row-ctrl">
          <div class="sp-seg" role="group" aria-label="Summary receiver">
            ${SUMMARY_RECEIVERS.map(({ id, label }) => {
              const active = currentReceiver === id;
              return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="set" data-key="summaryReceiver" data-value="${id}">${label}</button>`;
            }).join('')}
          </div>
        </div>
      </div>`
    : '';

  const projectChips = talkBack.projects.length > 0
    ? `<div class="sp-chip-row">${talkBack.projects.map((p) =>
        `<span class="sp-tag-chip" title="${escapeHtml(p.path)}"><span>${escapeHtml(p.name)}</span>${p.answersOn ? '<em>answers on</em>' : answersButton(p.path, 'Turn on answers', 'sp-chip-link')}<button type="button" aria-label="Remove hooks from ${escapeHtml(p.name)}" data-action="hooks-remove" data-path="${escapeHtml(p.path)}">×</button></span>`,
      ).join('')}</div>${codexAnswers(talkBack, 'sp-row-sub', 'sp-chip-link')}`
    : '';

  const dictEntries = state.dictionary ?? [];
  const snippetCount = dictEntries.filter((e) => e.kind === 'snippet').length;
  const termCount = dictEntries.length - snippetCount;
  const dictKind: DictionaryKind = view.controlsDictKind ?? 'spelling';
  const spokenDraft = view.controlsDictSpoken ?? '';
  const preferredDraft = view.controlsDictPreferred ?? '';
  const editingDict = Boolean(view.controlsDictEditId);
  const snippetBytes = dictKind === 'snippet' ? utf8ByteLength(preferredDraft) : 0;
  const snippetOver = snippetBytes > SNIPPET_MAX_BYTES;

  const dictRows = dictEntries.length > 0
    ? dictEntries.map((entry) => {
        const badge = entry.kind === 'snippet' ? 'SNIPPET' : entry.learned ? 'LEARNED' : 'SPELLING';
        const pair = entry.spoken
          ? `<span class="dict-spoken">${escapeHtml(entry.spoken)}</span><span class="dict-arrow" aria-hidden="true">→</span><span class="dict-pref">${escapeHtml(entry.preferred)}</span>`
          : `<span class="dict-pref">${escapeHtml(entry.preferred)}</span>`;
        return `<div class="ctrl-dict-row">
          <span class="sp-badge-azure">${badge}</span>
          <span class="ctrl-dict-pair" title="${escapeHtml(entry.spoken ? `${entry.spoken} → ${entry.preferred}` : entry.preferred)}">${pair}</span>
          <button type="button" class="rack-link-btn" data-action="controls-dict-edit" data-value="${escapeHtml(entry.id)}">Edit</button>
          <button type="button" class="bar-icon-btn is-tiny" aria-label="Remove ${escapeHtml(entry.preferred)}" data-action="dictionary-remove" data-value="${escapeHtml(entry.id)}">×</button>
        </div>`;
      }).join('')
    : '<div class="ctrl-dict-empty">Add custom spellings or spoken macros like “my booking link” → URL.</div>';

  const autoLearnSwitch = toggleSwitch('Auto-learn spelling corrections', state.settings.correctionLearning, 'toggle-corrections', 'is-azure')
    .replace('role="switch"', `role="switch"${state.correctionLearningSupported ? '' : ' disabled'}`);

  const profileEntries = Object.entries(state.settings.appVoiceProfiles ?? {});
  const appProfilesRow = profileEntries.length > 0
    ? `<div class="sp-row is-wrap">
        <span class="sp-row-title">App voice profiles</span>
        <div class="sp-chip-row" role="list" aria-label="Saved per-app voice profiles">
          ${profileEntries.map(([proc, lens]) => {
            const name = appProfileDisplayName(proc, state.activeApp);
            const lName = lensLabel(lens);
            return `<span class="sp-tag-chip" role="listitem">
              <span>${escapeHtml(name)}</span> → <strong>${escapeHtml(lName)}</strong>
              <button type="button" aria-label="Remove profile for ${escapeHtml(name)}" data-action="remove-app-profile" data-value="${escapeHtml(proc)}">×</button>
            </span>`;
          }).join('')}
        </div>
      </div>`
    : '';

  const lat = state.lastLatency;
  let latencyRow = '';
  if (lat) {
    const parts = [`mic ${Math.round(lat.micOpenMs)}`];
    if (typeof lat.firstPartialMs === 'number' && Number.isFinite(lat.firstPartialMs)) {
      parts.push(`1st ${Math.round(lat.firstPartialMs)}ms`);
    }
    parts.push(`stt ${Math.round(lat.transcribeMs)}`);
    parts.push(`paste ${Math.round(lat.pasteMs)}`);
    const hintText = lat.hint?.trim() || '';
    const amberTag = lat.coldModel && hintText ? `Cold model · ${hintText}` : hintText || (lat.coldModel ? 'Cold model' : '');
    latencyRow = `<div class="sp-row is-compact" aria-label="Last take latency">
      <span class="ctrl-latency-main">Last take · <strong>${Math.round(lat.totalMs)}ms</strong></span>
      <span class="ctrl-latency-breakdown">${escapeHtml(parts.join(' · '))}</span>
      ${amberTag ? `<span class="sheet-badge is-amber">${escapeHtml(amberTag)}</span>` : ''}
    </div>`;
  }

  return `<div class="sp-section">
      <div class="sp-kicker">DICTATION HOTKEY &amp; INPUT</div>
      <div class="sp-card">
        <div class="sp-row is-stack">
          <div class="sp-row-copy">
            <span class="sp-row-title">Global voice shortcut</span>
            <span class="sp-row-sub">Tap to toggle · Hold for push-to-talk</span>
          </div>
          <div class="sp-row-ctrl is-gap">${hotkeyRight}</div>
        </div>
        ${hotkeyNote ? `<div class="ctrl-inline-warn">${escapeHtml(hotkeyNote)}</div>` : ''}
        ${state.official
          ? `<div class="sp-row">
              <div class="sp-row-copy">
                <span class="sp-row-title">Always prioritize Mini</span>
                <span class="sp-row-sub">Use Mini for the global shortcut. You can still start voice in any connected app.</span>
              </div>
              <div class="sp-row-ctrl">${toggleSwitch('Always prioritize Mini', state.settings.alwaysOwnShortcut === true, 'toggle-always-own-shortcut', 'is-azure')}</div>
            </div>`
          : ''}
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Hotkey mode</span>
            <span class="sp-row-sub">Press once or hold while speaking</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Hotkey mode">
              <button type="button" class="sp-seg-btn${state.settings.hotkeyMode === 'toggle' ? ' is-active' : ''}" aria-pressed="${state.settings.hotkeyMode === 'toggle'}" data-action="set" data-key="hotkeyMode" data-value="toggle">Toggle</button>
              <button type="button" class="sp-seg-btn${state.settings.hotkeyMode === 'hold' ? ' is-active' : ''}" aria-pressed="${state.settings.hotkeyMode === 'hold'}" data-action="set" data-key="hotkeyMode" data-value="hold">Hold</button>
            </div>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <label class="sp-row-title" for="ctrl-mic">Microphone</label>
            <span class="sp-row-sub">Live input device</span>
          </div>
          <div class="sp-row-ctrl">
            <select id="ctrl-mic" class="sp-select" data-action="set-select" data-key="micDeviceId">${micOptions}</select>
          </div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Local speech engine</span>
            <span class="sp-row-sub">${escapeHtml(state.models.files[0]?.name ?? 'Speech model')} · 100% on-device · ${escapeHtml(shortPath(state.models.modelsDir))}</span>
          </div>
          <div class="sp-row-ctrl is-gap">${modelRight}</div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Acceleration</span>
            <span class="sp-row-sub">Hardware backend for local transcription</span>
          </div>
          <div class="sp-row-ctrl">
            <div class="sp-seg" role="group" aria-label="Local Speech Engine">${enginePills}</div>
          </div>
        </div>
        ${appProfilesRow}
        ${latencyRow}
      </div>
    </div>
    <div class="sp-section">
      <div class="sp-kicker">AUDIO &amp; SPOKEN REPLIES</div>
      <div class="sp-card">
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Audio alerts (chimes)</span>
            <span class="sp-row-sub">Subtle tones for listening, done, and attention</span>
          </div>
          <div class="sp-row-ctrl">${toggleSwitch('Audio alerts', audioAlertsOn, 'toggle-audio-alerts', 'is-azure')}</div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Agents talk back</span>
            <span class="sp-row-sub">Reads short agent &amp; Wingsuit replies aloud</span>
          </div>
          <div class="sp-row-ctrl is-gap">
            <select id="ctrl-voice" class="sp-select is-sm" aria-label="Agent Kokoro voice" data-action="talkback-voice">${voices}</select>
            <button type="button" class="sp-pill-btn" data-action="talkback-test"${talkBack.voiceModel.state === 'downloading' ? ' disabled' : ''}>Test</button>
            ${toggleSwitch('Agents talk back', talkBack.enabled, 'talkback-toggle', 'is-azure')}
          </div>
        </div>
        ${receiverRow}
        <div class="sp-row is-stack">
          <div class="sp-row-top">
            <div class="sp-row-copy">
              <span class="sp-row-title">Claude Code projects (${talkBack.projects.length} ${talkBack.projects.length === 1 ? 'folder' : 'folders'})</span>
              <span class="sp-row-sub">Claude speaks through Mini there, and asks you here for your OK</span>
            </div>
            <div class="sp-row-ctrl is-gap">
              <button type="button" class="sp-pill-btn" data-action="hooks-add">+ Folder</button>
              <button type="button" class="sp-pill-btn" data-action="recall-copy-mcp">Copy MCP</button>
            </div>
          </div>
          ${projectChips}
        </div>
      </div>
    </div>
    <div class="sp-section">
      <div class="sp-kicker">PRIVACY &amp; DICTIONARY</div>
      <div class="sp-card">
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Private mode (Incognito)</span>
            <span class="sp-row-sub">Don't save transcripts to local history</span>
          </div>
          <div class="sp-row-ctrl">${toggleSwitch('Private mode (Incognito)', state.privateMode === true, 'toggle-private-mode', 'is-azure')}</div>
        </div>
        <div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">Auto-learn spelling corrections</span>
            <span class="sp-row-sub">${state.correctionLearningSupported ? 'Learns edits right after paste' : 'Supported on Windows desktop apps'}</span>
          </div>
          <div class="sp-row-ctrl">${autoLearnSwitch}</div>
        </div>
        <div class="sp-row is-stack">
          <div class="sp-row-top">
            <div class="sp-row-copy">
              <span class="sp-row-title">Custom dictionary &amp; snippets</span>
              <span class="sp-row-sub">${termCount} ${termCount === 1 ? 'term' : 'terms'} · ${snippetCount} spoken ${snippetCount === 1 ? 'shortcut' : 'shortcuts'}</span>
            </div>
            <div class="sp-seg is-compact" role="group" aria-label="Entry kind">
              <button type="button" class="sp-seg-btn${dictKind === 'spelling' ? ' is-active' : ''}" aria-pressed="${dictKind === 'spelling'}" data-action="controls-dict-kind" data-value="spelling">Spelling</button>
              <button type="button" class="sp-seg-btn${dictKind === 'snippet' ? ' is-active' : ''}" aria-pressed="${dictKind === 'snippet'}" data-action="controls-dict-kind" data-value="snippet">Snippet</button>
            </div>
          </div>
          <div class="sp-inline-form">
            <input id="ctrl-dict-spoken" class="sp-input is-sm" type="text" placeholder="${dictKind === 'snippet' ? 'Spoken trigger…' : 'Spoken (opt)…'}" value="${escapeHtml(spokenDraft)}" aria-label="Spoken trigger" />
            ${dictKind === 'spelling'
              ? `<input id="ctrl-dict-preferred" class="sp-input" type="text" placeholder="Preferred spelling…" value="${escapeHtml(preferredDraft)}" aria-label="Preferred spelling or expansion" />`
              : `<span id="ctrl-dict-bytes" class="sp-row-sub${snippetOver ? ' is-warn' : ''}">${snippetBytes} / ${SNIPPET_MAX_BYTES} B</span>`}
            <button type="button" class="sp-pill-btn is-azure" data-action="controls-dict-add"${snippetOver ? ' disabled' : ''}>${editingDict ? 'Save' : 'Add'}</button>
            ${editingDict ? '<button type="button" class="sp-pill-btn" data-action="controls-dict-cancel">Cancel</button>' : ''}
          </div>
          ${dictKind === 'snippet'
            ? `<textarea id="ctrl-dict-preferred" class="sp-textarea" rows="2" placeholder="Multiline expansion ({{date}}, {{clipboard}}… · Ctrl+Enter to save)" aria-label="Preferred spelling or expansion">${escapeHtml(preferredDraft)}</textarea>`
            : ''}
          <div class="ctrl-dict-list">${dictRows}</div>
        </div>
      </div>
    </div>`;
}

/** Tab 4: Activity (Recent Wingsuit Flights + Recent Voice Takes & Spoken Lines). */
function renderActivityTab(view: View): string {
  const { state } = view;
  const ws = state.wingsuit;
  const filter: TapeFilter = view.tapeFilter ?? 'all';

  const clearControl = view.confirmSettingsAction === 'clear-activity'
    ? '<div class="sp-row-ctrl is-gap"><button type="button" class="sp-pill-btn is-danger" data-action="activity-clear">Confirm</button><button type="button" class="sp-pill-btn" data-action="settings-keep-activity">Keep</button></div>'
    : '<button type="button" class="sp-pill-btn" data-action="tape-clear-ask">Clear all</button>';

  const flights = ws?.recentTasks ?? [];
  const flightRows = flights.length > 0
    ? flights.slice(0, 6).map((task) => {
        const mode = horizonModeLabel(task.mode);
        const steps = `${task.stepCount} ${task.stepCount === 1 ? 'step' : 'steps'}`;
        const dur = task.totalMs >= 1000 ? `${(task.totalMs / 1000).toFixed(1)} s` : `${Math.round(task.totalMs)} ms`;
        const status = task.completed ? 'Completed' : 'Paused';
        const copyVal = task.answer ? `${task.utterance} — ${task.answer}` : task.utterance;
        const copied = view.copiedFeedback === `copy-text:${task.id}`;
        const rightBtn = task.reversible && (ws?.undoDepth ?? 0) > 0
          ? '<button type="button" class="sp-pill-btn is-amber" data-action="ws-undo">Undo</button>'
          : `<button type="button" class="sp-pill-btn${copied ? ' is-copied' : ' is-azure-soft'}" data-action="copy-text" data-take="copy-text:${escapeHtml(task.id)}" data-value="${escapeHtml(copyVal)}">${copied ? 'Copied ✓' : 'Done'}</button>`;
        return `<div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title">${escapeHtml(task.utterance)}</span>
            <span class="sp-row-sub">${escapeHtml(`${mode} · ${steps} · ${dur} · ${status}`)}</span>
          </div>
          <div class="sp-row-ctrl">${rightBtn}</div>
        </div>`;
      }).join('')
    : '<div class="sp-row"><span class="sp-row-sub">No recent Wingsuit flights yet.</span></div>';

  // Collect deduplicated takes + spoken lines
  interface VoiceActivityRow {
    kind: 'take' | 'spoken';
    id: string;
    text: string;
    atMs: number;
    meta: string;
  }
  const rows: VoiceActivityRow[] = [];
  const seenTakes = new Set<string>();
  const pushTake = (t: { id: string; text: string; at: string; inserted?: boolean }) => {
    if (!t.text.trim() || seenTakes.has(t.id)) return;
    seenTakes.add(t.id);
    const age = relativeTime(t.at, view.now) || 'Just now';
    rows.push({
      kind: 'take',
      id: t.id,
      text: t.text,
      atMs: Date.parse(t.at) || 0,
      meta: `${age} · ${t.inserted ? 'Pasted' : 'Copied'}`,
    });
  };
  if (state.lastResult) pushTake(state.lastResult);
  for (const t of state.recentTakes ?? []) pushTake(t);
  for (const t of view.history) pushTake(t);
  for (const a of view.agents) {
    rows.push({
      kind: 'spoken',
      id: a.id,
      text: a.text,
      atMs: Date.parse(a.at) || 0,
      meta: `${relativeTime(a.at, view.now) || 'Just now'} · Spoken (${a.voice})`,
    });
  }
  rows.sort((a, b) => b.atMs - a.atMs);
  const filteredRows = rows.filter((r) => {
    if (filter === 'takes') return r.kind === 'take';
    if (filter === 'spoken') return r.kind === 'spoken';
    return true;
  }).slice(0, 10);

  const filterBtns = (['all', 'takes', 'spoken'] as const).map((id) => {
    const label = id === 'all' ? 'All' : id === 'takes' ? 'Takes' : 'Spoken';
    const active = filter === id;
    return `<button type="button" class="sp-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="tape-filter" data-value="${id}">${label}</button>`;
  }).join('');

  const voiceRowsHtml = filteredRows.length > 0
    ? filteredRows.map((row) => {
        const copied = view.copiedFeedback === row.id;
        const pasteFb = view.pasteFeedback?.id === `tape-paste:${row.id}` ? view.pasteFeedback : null;
        const pasteLabel = pasteFb ? pasteOutcomeLabel(pasteFb.outcome) : 'Paste';
        const pasteWarn = pasteFb && isPasteOutcomeWarning(pasteFb.outcome);
        const actions = row.kind === 'take'
          ? `<button type="button" class="sp-pill-btn${copied ? ' is-copied' : ''}" data-action="copy" data-take="${escapeHtml(row.id)}">${copied ? 'Copied ✓' : 'Copy'}</button>
             <button type="button" class="sp-pill-btn${pasteWarn ? ' is-warn' : ''}" data-action="paste-take" data-take="tape-paste:${escapeHtml(row.id)}" data-value="${escapeHtml(row.text)}">${escapeHtml(pasteLabel)}</button>`
          : `<button type="button" class="sp-pill-btn is-azure-soft" data-action="activity-replay" data-line="${escapeHtml(row.id)}">▶ Replay</button>`;
        const display = row.kind === 'take' ? `“${row.text}”` : row.text;
        return `<div class="sp-row">
          <div class="sp-row-copy">
            <span class="sp-row-title" title="${escapeHtml(row.text)}">${escapeHtml(display)}</span>
            <span class="sp-row-sub">${escapeHtml(row.meta)}</span>
          </div>
          <div class="sp-row-ctrl is-gap">${actions}</div>
        </div>`;
      }).join('')
    : '<div class="sp-row"><span class="sp-row-sub">No voice activity recorded yet.</span></div>';

  const chatCount = state.chats?.totalSessions ?? 0;
  const chatsRight = canOpenLitePortal(state)
    ? '<button type="button" class="sp-link-btn" data-action="bar-lite-portal" data-tab="search">Full archive in Lite ↗</button>'
    : '<span class="sp-row-sub">Local Recall index</span>';
  const searchShortcutHint = shortcutRegistered(state, 'search') ? ' · <kbd>Ctrl+K</kbd>' : '';

  return `<div class="sp-section">
      <div class="sp-kicker-row">
        <span class="sp-kicker">RECENT WINGSUIT FLIGHTS</span>
        ${clearControl}
      </div>
      <div class="sp-card">${flightRows}</div>
    </div>
    <div class="sp-section">
      <div class="sp-kicker-row">
        <span class="sp-kicker">RECENT VOICE TAKES</span>
        <div class="sp-seg is-compact" role="group" aria-label="Activity filter">${filterBtns}</div>
      </div>
      <div class="sp-card">${voiceRowsHtml}</div>
    </div>
    <div class="sp-recall-foot">
      <span><strong>${chatCount} local ${chatCount === 1 ? 'chat' : 'chats'} indexed</strong>${searchShortcutHint}</span>
      ${chatsRight}
    </div>`;
}

/** Official-only Automater Apps tab: neutral 4-box install status & product info links (zero upsell). */
function renderAutomaterAppsTab(view: View): string {
  const { state } = view;
  if (!state.official || state.settings.hideLitePreview) return '';

  const litePresence = state.litePresence ?? 'absent';
  const liteStatus = litePresence === 'running'
    ? { cls: 'is-running', label: 'Running' }
    : litePresence === 'installed'
      ? { cls: 'is-installed', label: 'Installed' }
      : { cls: 'is-absent', label: 'Not installed' };
  const litePrimary = litePresence === 'absent'
    ? '<button type="button" class="sp-pill-btn is-azure" data-action="destination" data-value="lite">Install ↗</button>'
    : '<button type="button" class="sp-pill-btn is-azure-soft" data-action="bar-lite-portal">Open</button>';

  const desktopPresence = state.desktopPresence ?? 'absent';
  const desktopStatus = desktopPresence === 'running'
    ? { cls: 'is-running', label: 'Running' }
    : desktopPresence === 'installed'
      ? { cls: 'is-installed', label: 'Installed' }
      : { cls: 'is-absent', label: 'Not installed' };
  const desktopPrimary = desktopPresence === 'absent'
    ? '<button type="button" class="sp-pill-btn is-azure" data-action="destination" data-value="desktop">Install ↗</button>'
    : '<button type="button" class="sp-pill-btn is-azure-soft" data-action="open-desktop-app">Open</button>';

  return `<div class="sp-section" data-render-key="sp-automater-apps">
    <div class="sp-kicker">AUTOMATER APPS</div>
    <p class="sp-apps-intro">Apps installed on this computer, plus quick install and info links.</p>
    <div class="sp-apps-grid">
      <article class="sp-app-card is-current" aria-label="Automater Mini">
        <div class="sp-app-head">
          <span class="sp-app-ico is-brand"><img class="sp-app-logo" src="/automater-mark.png" alt="" draggable="false" /></span>
          <div class="sp-app-title-wrap">
            <strong class="sp-app-name">Automater Mini</strong>
            <span class="sp-app-status is-running"><i aria-hidden="true"></i>Running</span>
          </div>
        </div>
        <p class="sp-app-desc">Floating bar for local dictation, quick search, and Wingsuit voice.</p>
        <div class="sp-app-actions">
          <span class="sp-app-installed-note">Installed</span>
          <button type="button" class="sp-pill-btn" data-action="destination" data-value="mini-info">More info ↗</button>
        </div>
      </article>
      <article class="sp-app-card" aria-label="Automater Lite">
        <div class="sp-app-head">
          <span class="sp-app-ico">${icons.liteDesk}</span>
          <div class="sp-app-title-wrap">
            <strong class="sp-app-name">Automater Lite</strong>
            <span class="sp-app-status ${liteStatus.cls}">${litePresence === 'running' ? '<i aria-hidden="true"></i>' : ''}${liteStatus.label}</span>
          </div>
        </div>
        <p class="sp-app-desc">Companion command desk for AI sessions, usage limits, and chat search.</p>
        <div class="sp-app-actions">
          ${litePrimary}
          <button type="button" class="sp-pill-btn" data-action="destination" data-value="lite-info">More info ↗</button>
        </div>
      </article>
      <article class="sp-app-card" aria-label="Automater Desktop">
        <div class="sp-app-head">
          <span class="sp-app-ico">${icons.monitor}</span>
          <div class="sp-app-title-wrap">
            <strong class="sp-app-name">Automater Desktop</strong>
            <span class="sp-app-status ${desktopStatus.cls}">${desktopPresence === 'running' ? '<i aria-hidden="true"></i>' : ''}${desktopStatus.label}</span>
          </div>
        </div>
        <p class="sp-app-desc">Full desktop workspace for terminals, agents, and local workflows.</p>
        <div class="sp-app-actions">
          ${desktopPrimary}
          <button type="button" class="sp-pill-btn" data-action="destination" data-value="desktop-info">More info ↗</button>
        </div>
      </article>
      <article class="sp-app-card" aria-label="Automater Mobile">
        <div class="sp-app-head">
          <span class="sp-app-ico">${icons.phone}</span>
          <div class="sp-app-title-wrap">
            <strong class="sp-app-name">Automater Mobile</strong>
            <span class="sp-app-status is-mobile">iOS &amp; Android</span>
          </div>
        </div>
        <p class="sp-app-desc">Check running agents and approve prompts from your phone.</p>
        <div class="sp-app-actions">
          <button type="button" class="sp-pill-btn is-azure" data-action="destination" data-value="mobile">Install ↗</button>
          <button type="button" class="sp-pill-btn" data-action="destination" data-value="mobile-info">More info ↗</button>
        </div>
      </article>
    </div>
  </div>`;
}

function renderRackBody(view: View, activeTab: ControlsTab): string {
  switch (activeTab) {
    case 'wingsuit':
      return renderWingsuitTab(view);
    case 'voice':
      return renderVoiceTab(view);
    case 'tape':
      return renderActivityTab(view);
    case 'lite':
      if (view.state.official && !view.state.settings.hideLitePreview) {
        return renderAutomaterAppsTab(view);
      }
      return renderGeneralTab(view);
    case 'mini':
    default:
      return renderGeneralTab(view);
  }
}

/** Inline Controls sheet fallback (non-host browser preview). */
export function renderControlsSheet(view: View): string {
  const activeTab: ControlsTab = view.controlsTab ?? 'mini';
  const bodyHtml = renderRackBody(view, activeTab);
  const pos = view.barAnchoredBottom ? 'is-above' : 'is-below';
  return `<section id="ctrl-panel-${activeTab}" class="bar-sheet is-controls ${pos}" role="tabpanel" aria-labelledby="ctrl-tab-${activeTab}" aria-label="Mini Controls — ${escapeHtml(activeTab)}" data-render-key="controls-${activeTab}">
    <div class="ctrl-scroll">${bodyHtml}</div>
  </section>`;
}

/** Horizon Drift Standalone Mist-Blue Settings Pop-up Window (520 × 440 px). */
export function renderSettingsWindow(view: View): string {
  const { state } = view;
  const showLiteItem = state.official && !state.settings.hideLitePreview;
  const rawTab: ControlsTab = view.controlsTab ?? 'mini';
  const activeTab: ControlsTab = rawTab === 'lite' && !showLiteItem ? 'mini' : rawTab;

  const markHtml = state.official
    ? '<img class="sp-logo" src="/automater-mark.png" alt="" draggable="false" data-tauri-drag-region />'
    : '<span class="sp-logo-mono" aria-hidden="true" data-tauri-drag-region></span>';
  const titleText = state.official ? 'Automater Mini Settings' : 'Mini Settings';

  const navItems = CONTROL_TABS.map(({ id, sidebarLabel, icon }) => {
    const active = activeTab === id;
    return `<button type="button" role="tab" id="ctrl-tab-${id}" class="sp-nav-btn${active ? ' is-active' : ''}" aria-selected="${active}" aria-controls="ctrl-panel-${id}" tabindex="${active ? 0 : -1}" data-action="controls-tab" data-value="${id}">
      <span class="sp-nav-icon" aria-hidden="true">${icon}</span>
      <span>${escapeHtml(sidebarLabel)}</span>
    </button>`;
  }).join('');

  const liteFooterItem = showLiteItem
    ? `<div class="sp-sidebar-foot">
        <button type="button" role="tab" id="ctrl-tab-lite" class="sp-nav-btn is-lite${activeTab === 'lite' ? ' is-active' : ''}" aria-selected="${activeTab === 'lite'}" aria-controls="ctrl-panel-lite" tabindex="${activeTab === 'lite' ? 0 : -1}" data-action="controls-tab" data-value="lite">
          <span class="sp-nav-icon" aria-hidden="true">${icons.appsGrid}</span>
          <span>Automater Apps</span>
        </button>
      </div>`
    : '';

  const failureBanner = view.failure
    ? `<div class="sp-failure" role="alert">${escapeHtml(view.failure)}</div>`
    : '';

  return `<div class="mini is-settings-window" data-render-key="settings-window">
    <header class="sp-titlebar" data-tauri-drag-region>
      <div class="sp-title-left" data-tauri-drag-region>
        ${markHtml}
        <span class="sp-title-text" data-tauri-drag-region>${escapeHtml(titleText)}</span>
        <span class="sp-title-badge" data-tauri-drag-region>v${escapeHtml(state.version)} · Local</span>
      </div>
      <button type="button" class="sp-close-btn" title="Close Settings (Esc)" aria-label="Close Settings" data-action="settings-window-close">${icons.close}</button>
    </header>
    <div class="sp-body">
      <aside class="sp-sidebar" aria-label="Settings sections">
        <nav class="sp-nav" role="tablist" aria-orientation="vertical" aria-label="Mini Settings">
          ${navItems}
        </nav>
        ${liteFooterItem}
      </aside>
      <main id="ctrl-panel-${activeTab}" class="sp-main" role="tabpanel" aria-labelledby="ctrl-tab-${activeTab}" data-render-key="sp-panel-${activeTab}">
        ${failureBanner}
        <div class="sp-scroll">${renderRackBody(view, activeTab)}</div>
      </main>
    </div>
  </div>`;
}
