// SPDX-License-Identifier: MPL-2.0
// Tier 1 pill-native 504px inline micro-popovers: Voice Clipboard Rail + Format
// Lens, Wingsuit Flight Rack, Watchtower Mini-Stack, Usage Telemetry Strip, and
// Drop-Down Voice Catch Pad. Pure: View in, escaped HTML out.

import {
  askOf,
  canEnableJev,
  CATCH_PAD_MAX_BYTES,
  clampWatchtowerIndex,
  isJevEffectivelyEnabled,
  isPasteOutcomeWarning,
  pasteOutcomeLabel,
  replyDraft,
  resolveEffectiveLens,
  resolvePinnedAppLens,
  sortWatchtowerDots,
  utf8ByteLength,
} from '../bar-logic';
import type {
  MiniState,
  Take,
  UsageProviderId,
  UsageReading,
  VoiceLens,
  WingsuitAgentDot,
  WingsuitAsk,
  WingsuitMode,
  WingsuitReceipt,
  WingsuitState,
  WingsuitTargetScope,
} from '../contracts/ipc';
import type { View } from './app';
import { askAi, askButton, askButtons, renderAskText } from './ask';
import {
  canOpenLitePortal,
  escapeHtml,
  icons,
  relativeTime,
  shortcutRegistered,
  toggleSwitch,
} from './parts';
import { fullerWindow, MAX_USAGE_PICKS, USAGE_PROVIDERS, usageTone } from './usage';
import { hostedVoice, providerOptions } from './wingsuit';

const VOICE_LENSES: readonly { id: VoiceLens; label: string }[] = [
  { id: 'raw', label: 'Raw' },
  { id: 'clean', label: 'Clean' },
  { id: 'bullets', label: 'Bullets' },
  { id: 'email', label: 'Email' },
  { id: 'code', label: 'Code' },
];

const FLIGHT_MODES: readonly { id: WingsuitMode; label: string }[] = [
  { id: 'guide', label: 'Guide' },
  { id: 'drive', label: 'Control' },
  { id: 'dry-run', label: 'Preview' },
  { id: 'background', label: 'Quiet' },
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
  { id: 'typesafe', label: 'TypeSafe Jev' },
];

function shortBrainLabel(spec: string, rawLabel: string): string {
  if (spec === 'automater:fast') return 'Automater Fast';
  if (spec === 'cli:codex') return 'Codex CLI';
  if (spec === 'cli:claude') return 'Claude CLI';
  if (spec === 'cli:gemini') return 'Gemini CLI';
  if (spec === 'fake:demo') return 'Demo';
  if (spec === 'openai:gpt-6-luna') return 'GPT-6 Luna';
  if (spec === 'anthropic:claude-haiku-5.5') return 'Haiku 5.5';
  if (spec === 'gemini:gemini-3.1-flash-lite') return 'Gemini 3.1 Lite';
  if (spec === 'openrouter:anthropic/claude-haiku-5.5') return 'OR Haiku 5.5';
  if (spec.startsWith('ollama:')) {
    if (spec.toLowerCase().includes('gemma3')) return 'Gemma 3 GPU';
    return `${spec.slice('ollama:'.length).split(':')[0]} GPU`;
  }
  if (spec.startsWith('gemini:')) {
    if (spec.toLowerCase().includes('flash')) return 'Gemini Flash';
    return 'Gemini API';
  }
  return rawLabel.replace(/\s*\(zero key\)$/u, '');
}

/** Deduplicated pill list for the Wingsuit BRAIN selector in Flight Rack & Controls. */
export function flightBrainPills(ws: WingsuitState): { spec: string; label: string }[] {
  const base = providerOptions(ws);
  const out: { spec: string; label: string }[] = [];
  const push = (spec: string, label: string) => {
    if (!out.some((item) => item.spec === spec)) out.push({ spec, label });
  };
  for (const item of base) {
    push(item.spec, shortBrainLabel(item.spec, item.label));
  }
  return out;
}

function vendorLabel(id: string): string {
  return KEY_VENDORS.find((v) => v.id === id)?.label ?? id;
}

function collectRecentTakes(view: View): Take[] {
  const out: Take[] = [];
  const seen = new Set<string>();
  const add = (take: Take | null | undefined) => {
    if (!take || !take.text.trim() || seen.has(take.id)) return;
    seen.add(take.id);
    out.push(take);
  };
  add(view.state.lastResult);
  for (const take of view.state.recentTakes ?? []) add(take);
  for (const take of view.history) add(take);
  return out.slice(0, 5);
}

function shortAge(ms: number, now: number): string {
  const diffSec = Math.max(0, Math.floor((now - ms) / 1000));
  if (diffSec < 60) return `${diffSec}s`;
  const min = Math.floor(diffSec / 60);
  if (min < 60) return `${min}m`;
  return `${Math.floor(min / 60)}h`;
}

function usageResetText(resetsAt: string | null, now: number): string {
  if (!resetsAt) return '';
  const then = Date.parse(resetsAt);
  if (Number.isNaN(then)) return '';
  const date = new Date(then);
  const startOfToday = new Date(now).setHours(0, 0, 0, 0);
  if (then >= startOfToday && then < startOfToday + 86_400_000) {
    return `resets ${date.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}`;
  }
  return `resets ${date.toLocaleDateString([], { weekday: 'short' })}`;
}

function wrapSheet(view: View, id: string, ariaLabel: string, innerHtml: string): string {
  const pos = view.barAnchoredBottom ? 'is-above' : 'is-below';
  return `<section class="bar-sheet is-${id} ${pos}" role="region" aria-label="${escapeHtml(ariaLabel)}" data-render-key="sheet-${id}">${innerHtml}</section>`;
}

/** 1. Voice Clipboard Rail + Format Lens (~124px–204px total with 50px pill). */
export function renderClipboardPopover(view: View): string {
  const { state } = view;
  const takes = collectRecentTakes(view);
  const latest = state.lastResult ?? takes[0] ?? null;
  const pinned = resolvePinnedAppLens(state);
  const activeLens: VoiceLens = resolveEffectiveLens(state);
  const activeLensLabel = VOICE_LENSES.find((l) => l.id === activeLens)?.label ?? 'Raw';
  const previewLens: VoiceLens = latest?.lens ?? activeLens;
  const previewLensLabel = VOICE_LENSES.find((l) => l.id === previewLens)?.label ?? activeLensLabel;
  const activeApp = state.activeApp ?? null;

  const privateRow = state.privateMode === true
    ? `<div class="sheet-row is-private" role="status">
        <span class="sheet-badge is-violet">PRIVATE</span>
        <span class="sheet-private-copy">Incognito active — takes &amp; snippets are not saved</span>
        <button type="button" class="rack-link-btn" data-action="toggle-private-mode">Turn off</button>
      </div>`
    : '';

  const snippetWarningBadge = state.lastResult?.snippetWarning === 'clipboard_unavailable'
    ? '<span class="sheet-badge is-amber">Clipboard unavailable</span>'
    : state.lastResult?.snippetWarning === 'oversized'
      ? '<span class="sheet-badge is-amber">Oversized</span>'
      : state.lastResult?.snippetWarning === 'private_mode'
        ? '<span class="sheet-badge is-violet">Private mode</span>'
        : '';

  const snippetRow = state.lastResult?.snippetTriggered
    ? `<div class="sheet-row is-snippet">
        <span class="sheet-badge is-mint">SNIPPET</span>
        <span class="sheet-snippet-copy" title="${escapeHtml(state.lastResult.text)}">“${escapeHtml(state.lastResult.snippetTriggered)}” → <strong>${escapeHtml(state.lastResult.text)}</strong></span>
        ${snippetWarningBadge}
        <button type="button" class="bar-pill-btn is-amber is-xs" data-action="undo-snippet" title="Preview raw spoken words without re-pasting">Undo · Raw</button>
      </div>`
    : '';

  const previewPasteFb = latest && view.pasteFeedback?.id === `preview:${latest.id}` ? view.pasteFeedback : null;
  const previewCopied = Boolean(latest && view.copiedFeedback === `preview-copy:${latest.id}`);
  const previewPasteLabel = previewPasteFb ? pasteOutcomeLabel(previewPasteFb.outcome) : '↵ Paste';
  const previewPasteClass = previewPasteFb
    ? (isPasteOutcomeWarning(previewPasteFb.outcome) ? ' is-warn' : ' is-copied')
    : ' is-accent';
  const previewRow = latest
    ? `<div class="sheet-row is-preview" role="region" aria-label="Latest take preview">
        <span class="sheet-badge">${escapeHtml(previewLensLabel)}</span>
        <span class="sheet-snippet-copy" title="${escapeHtml(latest.text)}">${escapeHtml(latest.text)}</span>
        <button type="button" class="tape-act-btn${previewCopied ? ' is-copied' : ''}" data-action="copy-text" data-take="preview-copy:${escapeHtml(latest.id)}" data-value="${escapeHtml(latest.text)}">${previewCopied ? 'Copied ✓' : 'Copy'}</button>
        <button type="button" class="tape-act-btn${previewPasteClass}" data-action="paste-take" data-take="preview:${escapeHtml(latest.id)}" data-value="${escapeHtml(latest.text)}" title="Paste preview into last active window">${escapeHtml(previewPasteLabel)}</button>
      </div>`
    : '';

  const takesStrip = takes.length > 0
    ? takes.map((take) => {
        const pf = view.pasteFeedback?.id === `paste:${take.id}` ? view.pasteFeedback : null;
        const feedbackClass = pf
          ? (isPasteOutcomeWarning(pf.outcome) ? ' is-warn' : ' is-copied')
          : '';
        const indicator = pf ? escapeHtml(pasteOutcomeLabel(pf.outcome)) : '↵';
        return `<button type="button" class="clip-take-chip${feedbackClass}" data-action="paste-take" data-take="${escapeHtml(take.id)}" data-value="${escapeHtml(take.text)}" title="Paste into last active window: ${escapeHtml(take.text)}">
          <span class="clip-ret" aria-hidden="true">${indicator}</span>
          <span class="clip-take-text">“${escapeHtml(take.text)}”</span>
        </button>`;
      }).join('')
    : '<span class="sheet-empty-inline">No recent takes yet · Press your hotkey or hold Mic to dictate</span>';

  const dictBtn = `<button type="button" class="clip-dict-btn" data-action="promote-last-take" data-value="${escapeHtml(latest?.text ?? '')}" title="Promote term to Personal Dictionary">Aa+ Dict</button>`;

  const lenses = VOICE_LENSES.map(({ id, label }) => {
    const active = activeLens === id;
    return `<button type="button" class="lens-chip${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="voice-lens" data-value="${id}">${label}</button>`;
  }).join('');

  const lensKickerHtml = pinned && activeApp
    ? `<span class="sheet-kicker">LENS</span><span class="clip-pinned-chip" title="Per-app profile active for ${escapeHtml(activeApp.label)}">Pinned · ${escapeHtml(activeApp.label)}</span>`
    : '<span class="sheet-kicker">FORMAT LENS</span>';

  const pinToggleHtml = activeApp
    ? `<button type="button" class="clip-pin-btn${pinned ? ' is-pinned' : ''}" aria-pressed="${Boolean(pinned)}" data-action="pin-app-lens" data-process="${escapeHtml(activeApp.process)}" data-lens="${escapeHtml(activeLens)}" title="${pinned ? `Unpin per-app lens for ${escapeHtml(activeApp.label)}` : `Pin ${escapeHtml(activeLensLabel)} lens for ${escapeHtml(activeApp.label)}`}">${pinned ? `Unpin ${escapeHtml(activeApp.label)}` : `Pin for ${escapeHtml(activeApp.label)}`}</button>`
    : '';

  return wrapSheet(
    view,
    'clipboard',
    'Voice Clipboard and Format Lens',
    `${privateRow}
    ${snippetRow}
    ${previewRow}
    <div class="clip-rail-row">
      <div class="clip-takes-strip" role="list" aria-label="Recent voice takes">${takesStrip}</div>
      ${dictBtn}
    </div>
    <div class="clip-lens-row">
      ${lensKickerHtml}
      <div class="lens-group" role="group" aria-label="Voice Format Lens">${lenses}</div>
      ${pinToggleHtml}
      <button type="button" class="bar-icon-btn is-tiny" title="Close Voice Clipboard (Esc)" aria-label="Close Voice Clipboard" data-action="bar-popover-close">×</button>
    </div>`,
  );
}

/** Resolve human-friendly bound app name for Wingsuit private-app scope. */
export function boundAppDisplayName(state: MiniState): string | null {
  const bound = state.wingsuit?.privateApp?.trim();
  if (!bound) return null;
  if (state.wingsuit?.privateAppLabel) return state.wingsuit.privateAppLabel;
  if (state.activeApp && state.activeApp.process.toLowerCase() === bound.toLowerCase()) {
    return state.activeApp.label;
  }
  return bound;
}

/** 2. Wingsuit Flight Rack (flush beneath the armed 50px Wingsuit toolbar). */
export function renderFlightRackPopover(view: View): string {
  const ws = view.state.wingsuit;
  if (!ws) return '';
  const brains = flightBrainPills(ws);
  const speakReplies = ws.speakReplies ?? true;
  const savedVendors = ws.savedKeyVendors ?? [];
  const keyVendor = view.wingsuitKeyVendor ?? 'gemini';
  const keyDraft = view.wingsuitKeyDraft ?? '';
  const activeApp = view.state.activeApp ?? null;
  const boundName = boundAppDisplayName(view.state);

  const brainPillsHtml = brains.map(({ spec, label }) => {
    const active = ws.providerSpec === spec;
    return `<button type="button" class="rack-pill${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="ws-set-provider" data-value="${escapeHtml(spec)}">${escapeHtml(label)}</button>`;
  }).join('');

  const modePillsHtml = FLIGHT_MODES.map(({ id, label }) => {
    const active = ws.mode === id;
    return `<button type="button" class="rack-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}" data-action="wingsuit-mode" data-value="${id}">${label}</button>`;
  }).join('');

  const scopePillsHtml = FLIGHT_SCOPES.map(({ id, label }) => {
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
    return `<button type="button" class="rack-seg-btn${active ? ' is-active' : ''}" aria-pressed="${active}"${disabled ? ' disabled' : ''}${title} data-action="wingsuit-target" data-value="${id}">${escapeHtml(displayLabel)}</button>`;
  }).join('');

  const savedKeysHtml = savedVendors.length > 0
    ? (savedVendors.length <= 2
      ? savedVendors.map((v) => `<span class="rack-key-ok">${escapeHtml(vendorLabel(v))} ✓</span>`).join(' · ')
      : `${savedVendors.slice(0, 2).map((v) => `<span class="rack-key-ok">${escapeHtml(vendorLabel(v))} ✓</span>`).join(' · ')} <span class="rack-muted" title="${escapeHtml(savedVendors.map(vendorLabel).join(', '))}">+${savedVendors.length - 2}</span>`)
    : '<span class="rack-muted">None</span>';

  const egressHtml = ws.localOnly
    ? '<span class="sheet-egress is-local" title="Local device only — Live requires Gemini cloud brain">LOCAL · ZERO CLOUD</span>'
    : `<span class="sheet-egress" title="${escapeHtml(ws.egressRecipient)}">${escapeHtml(ws.egressRecipient)}</span>`;

  const hintRowHtml = view.wingsuitHint
    ? `<div class="rack-row is-hint" role="status"><span class="rack-hint-copy">${escapeHtml(view.wingsuitHint)}</span></div>`
    : '';

  const vendorOptions = KEY_VENDORS.map(({ id, label }) =>
    `<option value="${id}"${id === keyVendor ? ' selected' : ''}>${label}</option>`,
  ).join('');

  const jevGate = canEnableJev(ws);
  const jevOn = isJevEffectivelyEnabled(view.state);
  const hasJevKey = Boolean(ws.hasJevKey || savedVendors.includes('typesafe'));
  const jevSwitch = toggleSwitch('Jev router & Control veto (BYOK)', jevOn, 'toggle-jev', 'is-led')
    .replace('role="switch"', jevGate.allowed ? 'role="switch"' : `role="switch" disabled title="${escapeHtml(jevGate.reason)}"`);
  const jevDecisionPill = jevOn && ws.jevLastDecision
    ? `<span class="jev-decision-pill" title="${escapeHtml(`${ws.jevLastDecision.seat}: ${ws.jevLastDecision.verdict}`)}">Jev · ${escapeHtml(ws.jevLastDecision.seat)} · ${Math.round(ws.jevLastDecision.latencyMs)}ms</span>`
    : '';
  const jevTestResultHtml = view.jevTestResult
    ? (view.jevTestResult.ok
      ? `<span class="jev-test-ok" role="status">✓ ${escapeHtml(view.jevTestResult.model ?? ws.jevModel ?? 'jev-1.16.0')} · ${Math.round(view.jevTestResult.latencyMs)}ms</span>`
      : `<span class="jev-test-err" role="status">${escapeHtml(view.jevTestResult.error || 'Jev test failed')}</span>`)
    : '';
  const jevTestBtn = hasJevKey || keyVendor === 'typesafe'
    ? `<button type="button" class="rack-btn is-compact" data-action="jev-test"${(!hasJevKey || view.jevTestBusy) ? ' disabled' : ''} title="${hasJevKey ? 'Test TypeSafe Jev key' : 'Save a TypeSafe Jev key first'}">${view.jevTestBusy ? 'Testing…' : 'Test Jev'}</button>`
    : '';

  const keyPlaceholder = keyVendor === 'typesafe'
    ? 'ts_... or sk-or-...'
    : `Paste ${vendorLabel(keyVendor)} API key…`;
  const keySlotHint = keyVendor === 'typesafe'
    ? '<span class="rack-key-hint">console.typesafe.ai</span>'
    : '';

  const keySlotHtml = view.flightKeyOpen
    ? `<div class="rack-row is-key-slot">
        <select id="flight-key-vendor" class="rack-select" aria-label="API key vendor" data-action="wingsuit-key-vendor">${vendorOptions}</select>
        <input id="flight-key-input" class="rack-input is-flex" type="password" autocomplete="off" spellcheck="false" placeholder="${escapeHtml(keyPlaceholder)}" value="${escapeHtml(keyDraft)}" aria-label="API key" />
        ${keySlotHint}
        <button type="button" class="rack-btn is-primary" data-action="flight-save-key">Save</button>
        ${savedVendors.includes(keyVendor) ? '<button type="button" class="rack-btn" data-action="flight-clear-key">Clear</button>' : ''}
      </div>`
    : '';

  const liveGated = Boolean(ws.localOnly);
  const liveBtnHtml = liveGated
    ? '<button type="button" class="rack-btn is-gated" aria-disabled="true" data-action="wingsuit-toggle-live" title="Live requires Gemini cloud brain">Live</button>'
    : '<button type="button" class="rack-btn is-live" data-action="wingsuit-toggle-live" title="Start hands-free Live mode"><span class="bar-green-dot" aria-hidden="true"></span><span>Live</span></button>';
  const undoBtnHtml = ws.undoDepth > 0
    ? `<button type="button" class="rack-btn is-amber" data-action="ws-undo" title="Undo last Wingsuit action">Undo (${ws.undoDepth})</button>`
    : '';

  return wrapSheet(
    view,
    'flight-rack',
    'Wingsuit Flight Rack',
    `<div class="rack-row">
      <span class="sheet-kicker is-fixed">BRAIN</span>
      <div class="rack-pills-scroll" role="group" aria-label="Wingsuit brain">${brainPillsHtml}</div>
    </div>
    <div class="rack-row is-split">
      <div class="rack-inline-group">
        <span class="sheet-kicker">MODE</span>
        <div class="rack-seg" role="group" aria-label="Wingsuit mode">${modePillsHtml}</div>
      </div>
      <div class="rack-inline-group">
        <span class="sheet-kicker">SCOPE</span>
        <div class="rack-seg" role="group" aria-label="Wingsuit scope">${scopePillsHtml}</div>
      </div>
    </div>
    <div class="rack-row is-jev">
      <div class="rack-inline-group">
        <span class="sheet-kicker">JEV</span>
        <span class="rack-jev-label" title="${jevGate.allowed ? 'Opt-in TypeSafe Jev router & Control veto' : escapeHtml(jevGate.reason)}">Jev router &amp; Control veto (BYOK)</span>
        ${jevDecisionPill}
      </div>
      <div class="rack-inline-group">
        ${jevTestResultHtml}
        ${jevTestBtn}
        ${jevSwitch}
      </div>
    </div>
    <div class="rack-row is-foot">
      <div class="rack-inline-group">
        ${liveBtnHtml}
        ${undoBtnHtml}
        <span class="sheet-kicker">SPEAK</span>
        ${toggleSwitch('Speak Wingsuit replies', speakReplies, 'wingsuit-speak-toggle', 'is-led')}
      </div>
      <div class="rack-inline-group rack-keys-inline">
        <span class="rack-muted">Keys:</span>
        ${savedKeysHtml}
        <button type="button" class="rack-link-btn" data-action="flight-key-toggle" aria-expanded="${Boolean(view.flightKeyOpen)}">${view.flightKeyOpen ? 'Done' : '+ Key'}</button>
      </div>
      ${egressHtml}
    </div>
    ${hintRowHtml}
    ${hostedVoice(ws, 'rack')}
    ${keySlotHtml}`,
  );
}

/** The selected AI holds a question open for Mini: all of it, and what answers it. */
function renderAskTriage(view: View, dot: WingsuitAgentDot, ask: WingsuitAsk): string {
  const ai = askAi(ask);
  const busy = view.v13QaBusy === true;
  const questions = ask.kind === 'question' ? dot.questions ?? [] : [];
  const [first] = questions;
  const several = questions.length > 1;
  // The buttons have no room for what a choice means, and several choices have no buttons.
  const choices = several || !first ? [] : first.options
    .filter((option) => option.description || first.multiSelect)
    .map((option) => [option.label, option.description].filter(Boolean).join(': '));
  const buttons = ask.kind !== 'question'
    ? askButtons(ask, 'rack-btn is-compact', 'rack-btn is-amber is-compact', busy)
    : several || !first || first.multiSelect
      ? ''
      : first.options.map((option) => askButton(ask, option.label, 'rack-btn is-compact', busy)).join('');
  const field = `<input id="wt-reply-input" data-render-key="wt-reply:${escapeHtml(dot.sessionId)}" class="rack-input is-flex" type="text" autocomplete="off" placeholder="${first ? `Or type your answer to ${ai}…` : `Or tell ${ai} what to do instead…`} (Enter)" aria-label="Reply to ${escapeHtml(dot.title)}" data-session="${escapeHtml(dot.sessionId)}" data-ask="${escapeHtml(ask.askId)}" value="${escapeHtml(replyDraft(view, dot.sessionId))}" />`;
  return `<div class="wt-triage" data-render-key="wt-triage">
      <div class="wt-triage-prompt">
        <span class="wt-led is-${escapeHtml(dot.state)}" aria-hidden="true"></span>
        <span class="wt-triage-head">${escapeHtml(ai)} · ${escapeHtml(dot.title)}</span>
      </div>
      ${renderAskText({ ...ask, text: [ask.text, ...choices].join('\n') }, dot)}
      ${several ? `<div class="ask-hint">${ai} asks several things. Answer them in ${ai}.</div>` : ''}
      ${buttons ? `<div class="wt-quick-chips is-ask" role="group" aria-label="Answers">${buttons}</div>` : ''}
      ${several ? '' : `<div class="wt-triage-bar">${field}</div>`}
    </div>`;
}

/** 3. Watchtower Mini-Stack (keyboard-driven AI session triage queue opened from ● N AIs). */
export function renderWatchtowerPopover(view: View): string {
  const ws = view.state.wingsuit;
  const dots = sortWatchtowerDots(ws?.bossDots ?? []);
  const visibleDots = dots.slice(0, 5);
  const blocked = dots.filter((d) => d.state === 'blocked' || d.state === 'waiting').length;
  const badgeText = blocked > 0
    ? `${dots.length} ${dots.length === 1 ? 'AI' : 'AIs'} · ${blocked} waiting`
    : dots.length > 0
      ? `${dots.length} ${dots.length === 1 ? 'AI' : 'AIs'} active`
      : 'Fleet quiet';
  const selectedIdx = clampWatchtowerIndex(view.watchtowerSelected, visibleDots.length);
  const selectedDot = visibleDots[selectedIdx] ?? null;

  const captionPill = view.editorProtectsSurface && view.deferredAgentCaption
    ? `<span class="bar-caption-pill" role="status" title="${escapeHtml(view.deferredAgentCaption.text)}">${icons.speaker}<span>${escapeHtml(view.deferredAgentCaption.text)}</span></span>`
    : '';

  const rows = visibleDots.length > 0
    ? visibleDots.map((dot, idx) => {
        const summary = [dot.workspace, dot.prompt].filter(Boolean).join(' — ') || dot.state;
        const needsYou = dot.state === 'blocked' || dot.state === 'waiting';
        const isSelected = idx === selectedIdx;
        return `<div class="wt-row${needsYou ? ' is-attention' : ''}${isSelected ? ' is-selected' : ''}" role="option" aria-selected="${isSelected}" data-action="watchtower-select" data-index="${idx}">
          <span class="wt-led is-${escapeHtml(dot.state)}" title="${escapeHtml(dot.state)}" aria-hidden="true"></span>
          <div class="wt-copy">
            <span class="wt-title">${escapeHtml(dot.provider)} · ${escapeHtml(dot.title)}</span>
            <span class="wt-sub" title="${escapeHtml(summary)}">${escapeHtml(summary)}</span>
          </div>
          <span class="wt-age">${escapeHtml(shortAge(dot.updatedAtMs, view.now))}</span>
          <button type="button" class="rack-btn${needsYou ? ' is-amber' : ''}" data-action="bar-alert-check" data-value="${escapeHtml(dot.sessionId)}">Check</button>
        </div>`;
      }).join('')
    : '<div class="wt-empty">All AI sessions quiet · Watching Claude Code, Codex &amp; local CLIs</div>';

  const ask = askOf(ws, selectedDot?.sessionId);
  const triageHtml = selectedDot && ask
    ? renderAskTriage(view, selectedDot, ask)
    : selectedDot
    ? `<div class="wt-triage" data-render-key="wt-triage">
        <div class="wt-triage-prompt">
          <span class="wt-led is-${escapeHtml(selectedDot.state)}" aria-hidden="true"></span>
          <span class="wt-triage-head">${escapeHtml(selectedDot.provider)} · ${escapeHtml(selectedDot.title)}</span>
          <span class="wt-triage-text" title="${escapeHtml(selectedDot.prompt || selectedDot.workspace || selectedDot.state)}">${escapeHtml(selectedDot.prompt || selectedDot.workspace || selectedDot.state)}</span>
        </div>
        <div class="wt-triage-bar">
          <div class="wt-quick-chips" role="group" aria-label="Quick triage replies">
            <button type="button" class="rack-btn is-amber is-compact" data-action="watchtower-quick-reply" data-session="${escapeHtml(selectedDot.sessionId)}" data-value="Approve">Approve</button>
            <button type="button" class="rack-btn is-compact" data-action="watchtower-quick-reply" data-session="${escapeHtml(selectedDot.sessionId)}" data-value="Run tests">Run tests</button>
            <button type="button" class="rack-btn is-compact" data-action="watchtower-quick-reply" data-session="${escapeHtml(selectedDot.sessionId)}" data-value="Check">Check</button>
          </div>
          <input id="wt-reply-input" class="rack-input is-flex" type="text" autocomplete="off" placeholder="Reply to ${escapeHtml(selectedDot.title)}… (Enter)" aria-label="Reply to ${escapeHtml(selectedDot.title)}" data-session="${escapeHtml(selectedDot.sessionId)}" value="${escapeHtml(view.watchtowerReplyDraft ?? '')}" />
        </div>
      </div>`
    : '';

  return wrapSheet(
    view,
    'watchtower',
    'Watchtower AI Fleet',
    `<div class="sheet-head-row">
      <span class="sheet-kicker">WATCHTOWER FLEET</span>
      <span class="sheet-pill-count${blocked > 0 ? ' is-amber' : ''}">${escapeHtml(badgeText)}</span>
      ${captionPill}
      <div class="sheet-head-actions">
        <button type="button" class="rack-btn" data-action="wingsuit-refresh-watchtower" title="Scan local AI sessions">${icons.refresh}<span>Refresh</span></button>
        <button type="button" class="bar-icon-btn is-tiny" title="Close Watchtower (Esc)" aria-label="Close Watchtower" data-action="bar-popover-close">×</button>
      </div>
    </div>
    <div class="wt-list" role="listbox" aria-label="Watchtower sessions">${rows}</div>
    ${triageHtml}`,
  );
}

function receiptRouteBadge(receipt: WingsuitReceipt): { label: string; tone: string } {
  switch (receipt.route) {
    case 'local-fast':
      return { label: 'Local <1ms', tone: 'is-mint' };
    case 'jev-router':
      return {
        label: typeof receipt.jevLatencyMs === 'number' && Number.isFinite(receipt.jevLatencyMs)
          ? `Jev ${Math.round(receipt.jevLatencyMs)}ms`
          : 'Jev',
        tone: 'is-violet',
      };
    case 'fleet':
      return { label: 'Fleet', tone: '' };
    case 'planner':
    default:
      return { label: 'Planner', tone: '' };
  }
}

/** 3b. Wingsuit Action Receipts & 3-Step Undo Popover (~175px flush micro-popover). */
export function renderReceiptsPopover(view: View): string {
  const ws = view.state.wingsuit;
  const receipts = (ws?.receipts ?? []).slice(0, 3);
  const undoDepth = ws?.undoDepth ?? 0;
  const topReversibleIdx = receipts.findIndex((r) => r.reversible);

  const countLabel = undoDepth > 0
    ? `${undoDepth} undoable`
    : receipts.length > 0
      ? `${receipts.length} recent`
      : 'No actions';

  const rows = receipts.length > 0
    ? receipts.map((receipt, idx) => {
        const route = receiptRouteBadge(receipt);
        const appPill = receipt.targetApp
          ? `<span class="rcpt-app">${escapeHtml(receipt.targetApp)}</span>`
          : '';
        const vetoBadge = receipt.jevVetoed
          ? '<span class="sheet-badge is-amber">Jev vetoed</span>'
          : '';
        const undoBtn = idx === topReversibleIdx && undoDepth > 0
          ? '<button type="button" class="rack-btn is-amber is-compact" data-action="ws-undo" title="Undo last reversible Wingsuit action">Undo last</button>'
          : '';
        return `<div class="rcpt-row${idx === topReversibleIdx ? ' is-top-reversible' : ''}">
          <div class="rcpt-main">
            <span class="rcpt-summary" title="${escapeHtml(receipt.summary)}">${escapeHtml(receipt.summary)}</span>
            <div class="rcpt-meta">
              ${appPill}
              <span class="sheet-badge ${route.tone}">${escapeHtml(route.label)}</span>
              ${vetoBadge}
            </div>
          </div>
          <span class="wt-age">${escapeHtml(shortAge(receipt.atMs, view.now))}</span>
          ${undoBtn}
        </div>`;
      }).join('')
    : '<div class="wt-empty">No recent Wingsuit action receipts yet.</div>';

  return wrapSheet(
    view,
    'receipts',
    'Wingsuit Action Receipts and Undo',
    `<div class="sheet-head-row">
      <span class="sheet-kicker">ACTION RECEIPTS</span>
      <span class="sheet-pill-count${undoDepth > 0 ? ' is-amber' : ''}">${escapeHtml(countLabel)}</span>
      <div class="sheet-head-actions">
        <button type="button" class="bar-icon-btn is-tiny" title="Close Action Receipts (Esc)" aria-label="Close Action Receipts" data-action="bar-popover-close">×</button>
      </div>
    </div>
    <div class="rcpt-list" role="list" aria-label="Recent Wingsuit action receipts">${rows}</div>`,
  );
}

/** 4. Usage Telemetry Strip (flush horizontal 5h/weekly micro-bars + provider selector). */
export function renderUsagePopover(view: View): string {
  const { state } = view;
  const picks = state.settings.usageProviders;
  const readingById = (id: UsageProviderId): UsageReading | undefined =>
    state.usage.readings.find((r) => r.provider === id);

  const anyLite = state.usage.readings.some((r) => r.state === 'ok');
  const sourceCopy = anyLite
    ? (state.official ? 'from Automater Lite' : 'Shared cache')
    : (state.official ? 'Powered by Automater Lite' : 'Needs desktop companion');

  const renderCard = (id: UsageProviderId): string => {
    const label = USAGE_PROVIDERS.find((p) => p.id === id)?.label ?? id;
    const reading = readingById(id);
    if (!reading || reading.state === 'checking') {
      return `<div class="usage-strip-col"><div class="usage-strip-head"><strong>${escapeHtml(label)}</strong><span class="rack-muted">Checking…</span></div></div>`;
    }
    if (reading.state === 'needs-lite') {
      const badge = state.official ? 'Needs Lite' : 'Needs desktop companion';
      const note = state.official
        ? 'Read from Automater Lite when installed.'
        : 'Read from a desktop companion when installed.';
      return `<div class="usage-strip-col"><div class="usage-strip-head"><strong>${escapeHtml(label)}</strong><span class="sheet-badge is-amber">${badge}</span></div><span class="rack-muted">${note}</span></div>`;
    }
    if (reading.state === 'signin') {
      return `<div class="usage-strip-col"><div class="usage-strip-head"><strong>${escapeHtml(label)}</strong><span class="sheet-badge is-amber">Sign in</span></div><span class="rack-muted">Sign in again in ${escapeHtml(label)}.</span></div>`;
    }
    if (reading.state === 'unavailable') {
      return `<div class="usage-strip-col"><div class="usage-strip-head"><strong>${escapeHtml(label)}</strong><span class="rack-muted">Unavailable</span></div></div>`;
    }
    const primary = fullerWindow(reading.windows);
    const reset = primary ? usageResetText(primary.resetsAt, view.now) : '';
    const bars = reading.windows.slice(0, 2).map((win) => {
      const pct = Math.max(0, Math.min(100, Math.round(win.usedPercent)));
      const tone = usageTone(pct);
      return `<div class="usage-micro-row">
        <span class="usage-micro-label">${escapeHtml(win.label)}</span>
        <div class="usage-micro-track" aria-hidden="true"><i class="is-${tone}" style="width:${pct}%"></i></div>
        <span class="usage-micro-pct">${pct}%</span>
      </div>`;
    }).join('');
    return `<div class="usage-strip-col">
      <div class="usage-strip-head">
        <strong>${escapeHtml(reading.label || label)}</strong>
        <span class="rack-muted">${escapeHtml(reset || (reading.checkedAt ? relativeTime(reading.checkedAt, view.now) : ''))}</span>
      </div>
      ${bars || '<span class="rack-muted">No active window data</span>'}
    </div>`;
  };

  const telemetryHtml = picks.length > 0
    ? `<div class="usage-strip-grid">${picks.map(renderCard).join('')}</div>`
    : (state.settings.hideLitePreview
      ? '<div class="wt-empty">Connect Automater Lite to stream live AI usage right on the pill.</div>'
      : '<div class="wt-empty">Mini never reads your AI login tokens. Install free Automater Lite to stream live usage here automatically. <button type="button" class="rack-link-btn is-mint" data-action="open-lite-download">Install Lite (free) ↗</button> <button type="button" class="rack-link-btn" data-action="hide-lite-preview">Dismiss</button></div>');

  const chips = USAGE_PROVIDERS.map(({ id, label }) => {
    const picked = picks.includes(id);
    const disabled = !picked && picks.length >= MAX_USAGE_PICKS;
    return `<button type="button" class="rack-pill is-dot${picked ? ' is-active' : ''}" aria-pressed="${picked}"${disabled ? ' disabled' : ''} data-action="usage-toggle-chip" data-value="${id}"><i aria-hidden="true"></i><span>${label}</span></button>`;
  }).join('');

  const liteLink = canOpenLitePortal(state)
    ? '<button type="button" class="rack-link-btn is-mint" data-action="bar-lite-portal" data-tab="usage">All providers in Lite ↗</button>'
    : '';

  return wrapSheet(
    view,
    'usage',
    'Usage Telemetry',
    `<div class="sheet-head-row">
      <span class="sheet-kicker">PLAN USAGE</span>
      <span class="rack-muted">${escapeHtml(sourceCopy)}</span>
      <div class="sheet-head-actions">
        <button type="button" class="rack-btn" data-action="usage-refresh" title="Refresh plan usage">${icons.refresh}<span>Refresh</span></button>
        <button type="button" class="bar-icon-btn is-tiny" title="Close Usage Telemetry (Esc)" aria-label="Close Usage Telemetry" data-action="bar-popover-close">×</button>
      </div>
    </div>
    ${telemetryHtml}
    <div class="rack-row is-foot">
      <div class="rack-pills-scroll is-wrap" role="group" aria-label="Pill usage providers (up to ${MAX_USAGE_PICKS})">${chips}</div>
      ${liteLink}
    </div>`,
  );
}

/** 5a. Drop-Down Voice Catch Pad left-slot header (fits beside locked right dock). */
export function renderCatchPadHeader(view: View): string {
  const armed = view.state.padCaptureArmed === true;
  const hasText = Boolean((view.noteDraft ?? view.state.settings.note).trim());
  const pasteFb = view.pasteFeedback?.id === 'pad-paste-all' ? view.pasteFeedback : null;
  const pasteLabel = pasteFb ? pasteOutcomeLabel(pasteFb.outcome) : 'Paste';
  const pasteClass = pasteFb ? (isPasteOutcomeWarning(pasteFb.outcome) ? ' is-warn' : ' is-copied') : '';
  return `<button type="button" class="pad-capture-btn${armed ? ' is-armed' : ''}" aria-pressed="${armed}" data-action="pad-capture-toggle" title="Route finished dictation takes straight into Catch Pad instead of pasting externally"><i aria-hidden="true"></i><span>Dictate → Pad</span></button>
    <div class="bar-inline-actions">
      <button type="button" class="bar-icon-btn is-tiny" data-action="pad-dictate" title="Dictate directly into Catch Pad" aria-label="Dictate directly into Catch Pad">${icons.micSmall}</button>
      <button type="button" class="bar-pill-btn is-xs${pasteClass}" data-action="pad-paste-all"${hasText ? '' : ' disabled'} title="Paste full pad into last active window">${escapeHtml(pasteLabel)}</button>
      <button type="button" class="bar-pill-btn is-primary is-xs" data-action="pad-send-wingsuit"${hasText ? '' : ' disabled'} title="Send Catch Pad contents to Wingsuit">→ WS</button>
      <button type="button" class="bar-icon-btn is-tiny" title="Close Catch Pad (Esc)" aria-label="Close Catch Pad" data-action="bar-popover-close">×</button>
    </div>`;
}

/** Resolve Catch Pad footer save status text & tone from exact UTF-8 byte count and save state. */
export function catchPadStatusInfo(
  text: string,
  saveState: View['noteSaveState'],
  privateMode = false,
): { label: string; warn: boolean; bytes: number } {
  const bytes = utf8ByteLength(text);
  if (bytes > CATCH_PAD_MAX_BYTES || saveState === 'unsaved-limit') {
    return { label: 'Unsaved (64 KiB UTF-8 limit)', warn: true, bytes };
  }
  if (privateMode) {
    return { label: 'Private · Not saved', warn: false, bytes };
  }
  if (saveState === 'saving') {
    return { label: 'Saving…', warn: false, bytes };
  }
  if (saveState === 'unsaved-error') {
    return { label: 'Unsaved', warn: true, bytes };
  }
  return { label: 'Saved', warn: false, bytes };
}

/** 5b. Drop-Down Voice Catch Pad body. */
export function renderCatchPadPopover(view: View): string {
  const text = view.noteDraft ?? view.state.settings.note;
  const words = text.trim() ? (text.match(/\S+/gu)?.length ?? 0) : 0;
  const armed = view.state.padCaptureArmed === true;
  const isPrivate = view.state.privateMode === true;
  const status = catchPadStatusInfo(text, view.noteSaveState, isPrivate);
  const shortcutHtml = shortcutRegistered(view.state, 'pad')
    ? '<span class="rack-muted">Ctrl+Alt+N</span>'
    : '';
  const privateNotice = isPrivate
    ? `<div class="pad-private-notice" role="status">
        <span class="sheet-badge is-violet">PRIVATE</span>
        <span>Incognito active — Catch Pad changes are not saved</span>
      </div>`
    : '';
  const captionRow = view.editorProtectsSurface && view.deferredAgentCaption
    ? `<div class="pad-caption-row"><span class="bar-caption-pill" role="status" title="${escapeHtml(view.deferredAgentCaption.text)}">${icons.speaker}<span>${escapeHtml(view.deferredAgentCaption.text)}</span></span></div>`
    : '';
  return wrapSheet(
    view,
    'catch-pad',
    'Voice Catch Pad',
    `${privateNotice}
    ${captionRow}
    <div class="pad-body">
      <textarea id="bar-catch-pad" class="pad-textarea" aria-label="Voice Catch Pad" placeholder="Dictate or type quick notes… paste anywhere or send straight to Wingsuit" spellcheck="true">${escapeHtml(text)}</textarea>
      <div class="pad-foot">
        <span id="pad-word-meta" class="rack-muted">${words} ${words === 1 ? 'word' : 'words'}${armed ? ' · Auto-appending takes' : ''}</span>
        <span class="pad-foot-right">
          <span id="pad-save-status" class="pad-save-status${status.warn ? ' is-warn' : ''}" role="status">${escapeHtml(status.label)}</span>
          <button type="button" class="rack-link-btn" data-action="pad-clear"${text.trim() ? '' : ' disabled'} title="Clear Catch Pad">Clear</button>
          ${shortcutHtml}
        </span>
      </div>
    </div>`,
  );
}

/** Helper to derive visual badge tone from foreground app process/label. */
export function appBadgeKind(state: MiniState): string {
  const proc = (state.activeApp?.process ?? state.activeApp?.label ?? '').toLowerCase();
  if (proc.includes('code') || proc.includes('cursor') || proc.includes('idea')) return 'code';
  if (proc.includes('slack') || proc.includes('discord') || proc.includes('teams')) return 'chat';
  if (proc.includes('chrome') || proc.includes('edge') || proc.includes('firefox') || proc.includes('browser') || proc.includes('arc')) return 'browser';
  if (proc.includes('term') || proc.includes('wt') || proc.includes('powershell') || proc.includes('bash') || proc.includes('alacritty') || proc.includes('kitty')) return 'terminal';
  if (proc.includes('mail') || proc.includes('outlook') || proc.includes('thunderbird')) return 'mail';
  return 'notes';
}
