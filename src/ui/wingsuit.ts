// SPDX-License-Identifier: MPL-2.0
// Automater Wingsuit tab for Automater Mini — voice-first desktop & AI-fleet operator.

import type { MiniState, WingsuitMode, WingsuitState, WingsuitTargetScope } from '../contracts/ipc';
import { backgroundMouse } from './app';
import { errorSentence, escapeHtml, formatElapsed, icons, renderAccessibilityOffer } from './parts';

const ALL_MODES: { id: WingsuitMode; label: string; title: string }[] = [
  { id: 'guide', label: 'Guide', title: 'Shows and explains on screen — never clicks' },
  { id: 'drive', label: 'Control', title: 'Clicks, types, and scrolls for you (Esc ×2 stops)' },
  { id: 'dry-run', label: 'Preview', title: 'Shows what it would do without touching anything' },
  { id: 'background', label: 'Quiet', title: 'Watches your AI sessions silently' },
];

const TARGETS: { id: WingsuitTargetScope; label: string }[] = [
  { id: 'screen', label: 'Whole screen' },
  { id: 'private-app', label: 'One app' },
  { id: 'ai-fleet', label: 'My AIs' },
];

const EXAMPLES: { label: string; prompt: string }[] = [
  { label: "What's on my screen?", prompt: 'Briefly describe what is on my screen right now.' },
  { label: 'Scroll down', prompt: 'scroll down' },
  { label: 'Test overlay', prompt: '__hud__' },
];

function modeDisplayLabel(mode: WingsuitMode): string {
  switch (mode) {
    case 'background': return 'Quiet';
    case 'guide': return 'Guide';
    case 'drive': return 'Control';
    case 'dry-run': return 'Preview';
  }
}

function modeHelperCopy(mode: WingsuitMode, state: MiniState): string {
  switch (mode) {
    case 'drive': return 'Clicks, types, and scrolls for you · Press Esc twice anytime to stop';
    case 'dry-run': return 'Preview only — plans actions without touching your screen';
    case 'background': return `Quiet mode — works step by step in one app · ${backgroundMouse(state)}`;
    case 'guide':
    default:
      return 'Shows and explains on your screen — never clicks without you';
  }
}

export function providerOptions(ws: WingsuitState): { spec: string; label: string }[] {
  const opts: { spec: string; label: string }[] = [];
  const pushUnique = (spec: string, label: string) => {
    if (!opts.some((o) => o.spec === spec)) {
      opts.push({ spec, label });
    }
  };

  if (ws.hosted) pushUnique('automater:fast', 'Automater Fast · Credits');
  // Put installed `CLI · codex` and Local GPU Ollama models right near the top
  // for 1-click switching between zero-key Codex and Local GPU vision models.
  if (ws.detectedClis.codex) {
    pushUnique('cli:codex', 'CLI · codex');
  }

  const configured = ws.configuredApiProviders ?? [];
  for (const api of configured) {
    if (api.spec.startsWith('ollama:')) {
      pushUnique(api.spec, api.label);
    }
  }
  if (ws.detectedClis.ollama && !opts.some((o) => o.spec.startsWith('ollama:'))) {
    pushUnique('ollama:gemma3:4b', 'Local GPU · gemma3:4b');
  }

  const clis = Object.entries(ws.detectedClis).filter(([, ok]) => ok);
  for (const [cli] of clis) {
    if (cli === 'ollama' || cli === 'codex') continue;
    pushUnique(`cli:${cli}`, `CLI · ${cli}`);
  }
  for (const api of configured) {
    if (api.spec.startsWith('ollama:')) continue;
    pushUnique(api.spec, api.label);
  }
  pushUnique('fake:demo', 'Offline Demo (zero key)');
  if (!opts.some((o) => o.spec === ws.providerSpec)) {
    opts.unshift({ spec: ws.providerSpec, label: ws.providerLabel });
  }
  return opts;
}

const KEY_VENDORS: { id: string; label: string }[] = [
  { id: 'gemini', label: 'Gemini' },
  { id: 'openai', label: 'OpenAI' },
  { id: 'anthropic', label: 'Anthropic' },
  { id: 'typesafe', label: 'TypeSafe Jev' },
  { id: 'openrouter', label: 'OpenRouter' },
];

function vendorShortName(vendor: string): string {
  switch (vendor) {
    case 'gemini': return 'Gemini';
    case 'openai': return 'OpenAI';
    case 'anthropic': return 'Anthropic';
    case 'typesafe': return 'TypeSafe Jev';
    case 'openrouter': return 'OpenRouter';
    default: return vendor;
  }
}

/** Balance is supplied by the native host. Community builds have no account surface. */
export function hostedVoice(ws: WingsuitState, surface: 'settings' | 'page' | 'rack'): string {
  const account = ws.hosted;
  if (!account || ws.providerSpec !== 'automater:fast') return '';
  const connected = account.connected;
  const active = ws.livePhase !== 'off';
  const compact = surface === 'rack';
  const inSettings = surface === 'settings';
  const btn = (label: string, action: string, primary = false, disabled = false) =>
    inSettings
      ? `<button type="button" class="sp-pill-btn${primary ? ' is-azure is-primary' : ''}" data-action="mini-hosted-${action}"${disabled ? ' disabled' : ''}>${label}</button>`
      : `<button type="button" class="chip-button${primary ? ' is-primary' : ''}" data-action="mini-hosted-${action}"${disabled ? ' disabled' : ''}>${label}</button>`;
  const balance = account.credits == null ? 'Check credits' : `${account.credits.toLocaleString(undefined, { maximumFractionDigits: 3 })} credits`;
  const status = account.codeSent ? 'Check your inbox' : connected ? balance : 'Connect your Automater account';
  const msg = account.error && account.error !== 'mini_hosted_signin'
    ? `<div class="ws-account-warning" role="status">${escapeHtml(errorSentence(account.error))}</div>` : '';
  let buttons = '';
  if (!connected) {
    const code = account.codeSent;
    const inputClass = inSettings ? 'ws-key-input sp-input' : 'ws-key-input';
    buttons = `<input class="${inputClass}" data-hosted-input id="hosted-${surface}-${code ? 'code' : 'email'}"
      type="${code ? 'text' : 'email'}" autocomplete="${code ? 'one-time-code' : 'off'}" spellcheck="false"
      ${code ? 'maxlength="6" inputmode="numeric" pattern="[0-9]*"' : 'maxlength="254"'}
      placeholder="${code ? '6-digit code' : 'you@company.com'}" aria-label="${code ? 'Email sign-in code' : 'Automater email'}">
      ${btn(code ? 'Sign in' : 'Email code', code ? 'verify' : 'send', true)}
      ${code ? btn('Cancel', 'cancel') : btn('Reconnect', 'refresh')}`;
  } else if (active) {
    buttons = btn('End Live', 'end', true);
  } else {
    const enough = (account.credits ?? 0) >= 20;
    buttons = `${btn('Refresh', 'refresh')}${btn('Add credits', 'billing')}${btn('Sign out', 'disconnect')}`;
    if (ws.disclosureAccepted && (account.ready || account.audioAllowed)) {
      buttons += btn('Hybrid voice', 'hybrid', true, !account.ready)
        + btn('Direct voice · up to 20 credits', 'direct', false, !enough || !account.audioAllowed);
    }
  }
  const speeds = [
    account.lastModelMs != null ? `Hybrid reasoning ${account.lastModelMs} ms` : '',
    account.lastCost != null ? `${account.lastCost.toFixed(3)} credits` : '',
    account.firstAudioMs != null ? `Direct first audio ${account.firstAudioMs} ms` : '',
  ].filter(Boolean).join(' · ');
  const headingMeta = connected && account.included != null
    ? `<span class="ws-account-pill">${account.included.toLocaleString(undefined, { maximumFractionDigits: 3 })} included left</span>`
    : !connected && !account.codeSent
      ? '<span class="ws-account-pill">Included credits</span>'
      : '';
  return `<section class="ws-account${compact ? ' is-compact' : ''}${inSettings ? ' is-settings-row' : ''}" aria-label="Automater Fast">
    <div class="ws-account-heading"><strong>${escapeHtml(status)}</strong>${headingMeta}</div>
    <p>${connected
      ? 'Hybrid speaks locally and sends text and control labels. Direct sends microphone audio for up to 45s. Voice only, no screen.'
      : 'Use included credits, or choose a local model or your own key without signing in.'}</p>
    ${msg}
    <div class="ws-account-actions">${buttons}</div>
    ${speeds ? `<p class="ws-account-stats">${escapeHtml(speeds)}</p>` : ''}
  </section>`;
}

function livePhaseCopy(phase: WingsuitState['livePhase']): string {
  switch (phase) {
    case 'connecting': return 'Connecting live voice…';
    case 'speaking': return 'Speaking — interrupt anytime';
    case 'acting': return 'Acting on your screen…';
    case 'paused': return 'Paused';
    case 'listening':
    default:
      return 'Listening live — speak anytime (Esc ×2 stops)';
  }
}

export function renderWingsuit(
  state: MiniState,
  draft = '',
  busy = false,
  optionsOpen = false,
  hint: string | null = null,
  keyVendor = 'gemini',
  keyDraft = '',
): string {
  const ws = state.wingsuit;
  if (!ws) {
    return '<section class="card"><h2 class="card-title">Wingsuit</h2><p class="empty">Starting Wingsuit…</p></section>';
  }

  const voicePhase = ws.voicePhase ?? 'idle';
  const listening = voicePhase === 'listening';
  const transcribing = voicePhase === 'transcribing';
  const liveActive = ws.livePhase !== 'off';
  const running = busy || Boolean(ws.runStage);
  const voiceLevel = Math.max(0, Math.min(1, ws.voiceLevel ?? 0));
  const speakReplies = ws.speakReplies ?? true;
  const hasLiveKey = Boolean(ws.hasLiveKey);
  const savedVendors = ws.savedKeyVendors ?? [];

  const standbyOwner = ws.ownerLabel ?? (state.official ? 'Automater Lite' : 'another app');
  const standbyCopy = state.official
    ? 'Mini shares routines, notes and voice models with Lite while standing aside.'
    : 'Mini shares routines, notes and voice models while standing aside.';
  const standbyCard = ws.owner === 'foreign'
    ? `<section class="card ws-standby">
        <div class="card-head">
          <h3 class="card-title">Handled by ${escapeHtml(standbyOwner)}</h3>
          ${ws.canTakeOver ? '<button type="button" class="chip-button" data-action="wingsuit-take-over">Take over</button>' : ''}
        </div>
        <p class="card-copy">${standbyCopy}</p>
      </section>`
    : '';

  const confirmCard = ws.pendingConfirm
    ? `<section class="card ws-confirm">
        <div class="card-head">
          <h3 class="card-title">Confirm before Wingsuit acts</h3>
        </div>
        <p class="card-copy">Pending action: <code>${escapeHtml(ws.pendingConfirm)}</code></p>
        ${renderAccessibilityOffer(ws)}
        <div class="button-row">
          <button type="button" class="chip-button is-primary" data-action="wingsuit-confirm">Allow once</button>
          <button type="button" class="chip-button" data-action="wingsuit-reject">Cancel</button>
        </div>
      </section>`
    : '';

  const disclosureCard = !ws.disclosureAccepted && ws.owner !== 'foreign'
    ? `<section class="card ws-disclosure">
        <div class="card-head">
          <h3 class="card-title">What leaves your computer</h3>
          <span class="ws-privacy-pill">${escapeHtml(ws.egressRecipient)}</span>
        </div>
        <p class="card-copy">${ws.providerSpec === 'automater:fast'
          ? 'Hybrid sends your transcript and visible control labels to Automater. Audio and images stay local. Direct voice sends microphone audio only when you start it. Both use credits.'
          : ws.localOnly ? 'Your selected model runs on this computer.' : `Screenshots are sent to <strong>${escapeHtml(ws.egressRecipient)}</strong> so Wingsuit can see your screen. Passwords are blacked out first.`}</p>
        <div class="button-row">
          <button type="button" class="chip-button is-primary" data-action="wingsuit-accept-disclosure">Got it — continue</button>
          <button type="button" class="chip-button" data-action="wingsuit-try-demo">Try Offline Demo</button>
        </div>
      </section>`
    : '';

  const readinessCard = !ws.ready && ws.readinessProblems.length > 0
    ? `<section class="card ws-readiness">
        <h3 class="card-title">Needs screen permission</h3>
        <p class="card-copy">${escapeHtml(ws.readinessProblems[0])}</p>
      </section>`
    : '';

  // Big primary voice / status centerpiece — impossible to miss.
  let heroActionHtml = '';
  if (liveActive) {
    const liveTitle = ws.liveProviderLabel ?? 'Live Mode';
    const liveWords = (ws.voiceTranscript ?? '').trim();
    const liveSub = liveWords ? `“${liveWords}”` : (ws.runStage || livePhaseCopy(ws.livePhase));
    const meterHtml = ws.livePhase === 'listening'
      ? `<div class="ws-meter" aria-hidden="true"><span style="width:${Math.round(voiceLevel * 100)}%"></span></div>`
      : '';
    heroActionHtml = `
      <div class="ws-voice-stage is-live">
        <div class="ws-live-card">
          <span class="ws-live-pulse" aria-hidden="true"></span>
          <div class="ws-status-copy">
            <strong>${escapeHtml(liveTitle)}</strong>
            <span>${escapeHtml(liveSub)}</span>
          </div>
          <button type="button" class="chip-button" data-action="wingsuit-toggle-live">End Live</button>
        </div>
        ${meterHtml}
      </div>`;
  } else if (listening) {
    const liveWords = (ws.voiceTranscript ?? '').trim();
    const elapsed = formatElapsed(ws.voiceElapsedMs ?? 0);
    heroActionHtml = `
      <div class="ws-voice-stage is-listening">
        <button type="button" class="ws-talk-btn is-listening" data-action="wingsuit-voice-toggle">
          <span class="ws-talk-pulse" aria-hidden="true"></span>
          <span class="ws-talk-copy">
            <strong>Listening… tap to send (${elapsed})</strong>
            <span>Or just pause speaking — sends automatically</span>
          </span>
        </button>
        <div class="ws-meter" aria-hidden="true"><span style="width:${Math.round(voiceLevel * 100)}%"></span></div>
        <div class="ws-transcript-row">
          <span class="ws-transcript-text">${liveWords ? `“${escapeHtml(liveWords)}”` : 'Speak now — e.g. “What is on my screen?”'}</span>
          <button type="button" class="link-button ws-mini-link" data-action="wingsuit-voice-cancel">Cancel</button>
        </div>
      </div>`;
  } else if (transcribing) {
    heroActionHtml = `
      <div class="ws-voice-stage is-working">
        <div class="ws-status-bar">
          <span class="ws-spinner" aria-hidden="true"></span>
          <span>Finishing transcription…</span>
        </div>
      </div>`;
  } else if (running) {
    const stageCopy = ws.runStage || `Looking at your screen & asking ${ws.providerLabel}…`;
    heroActionHtml = `
      <div class="ws-voice-stage is-working">
        <div class="ws-status-bar">
          <span class="ws-spinner" aria-hidden="true"></span>
          <div class="ws-status-copy">
            <strong>${escapeHtml(stageCopy)}</strong>
            <span>Streaming response &amp; overlay live</span>
          </div>
          <button type="button" class="chip-button" data-action="wingsuit-stop">Stop</button>
        </div>
      </div>`;
  } else {
    const liveGated = ws.localOnly;
    const liveSub = ws.hosted && ws.providerSpec === 'automater:fast'
      ? 'Hybrid · local speech with Automater Fast'
      : liveGated
      ? 'Live requires Gemini cloud brain'
      : hasLiveKey
        ? 'Hands-free voice + live screen · Realtime or Codex'
        : 'Hands-free voice + screen · works with zero API keys';
    const liveBtnHtml = `<button type="button" class="ws-live-btn${liveGated ? ' is-gated' : ''}"${liveGated ? ' aria-disabled="true" title="Live requires Gemini cloud brain"' : ''} data-action="wingsuit-toggle-live">
          <span class="ws-live-icon" aria-hidden="true">${icons.bolt}</span>
          <span class="ws-live-copy">
            <strong>Go Live</strong>
            <span>${liveSub}</span>
          </span>
        </button>`;
    heroActionHtml = `
      <button type="button" class="ws-talk-btn" data-action="wingsuit-voice-toggle">
        <span class="ws-talk-icon" aria-hidden="true">${icons.micTab}</span>
        <span class="ws-talk-copy">
          <strong>Tap to talk</strong>
          <span>Speak any command — auto-sends when you pause</span>
        </span>
      </button>${liveBtnHtml}`;
  }

  const inlineNotice = ws.voiceError
    ? `<p class="ws-hint is-warn" role="status">${escapeHtml(errorSentence(ws.voiceError))}</p>`
    : ws.liveError
      ? `<p class="ws-hint is-warn" role="status">${escapeHtml(errorSentence(ws.liveError))}</p>`
      : hint
        ? `<p class="ws-hint" role="status">${escapeHtml(hint)}</p>`
        : '';

  const isGuide = ws.mode === 'guide';
  const isControl = ws.mode === 'drive';
  const extraModeBtn = !isGuide && !isControl
    ? `<button type="button" class="ws-seg is-active" aria-pressed="true" data-action="wingsuit-mode" data-value="${ws.mode}">${escapeHtml(modeDisplayLabel(ws.mode))}</button>`
    : '';
  const primaryToggleHtml = `
    <div class="ws-seg-group" role="group" aria-label="Wingsuit mode">
      <button type="button" class="ws-seg${isGuide ? ' is-active' : ''}" aria-pressed="${isGuide}" data-action="wingsuit-mode" data-value="guide" title="Shows and explains on screen without clicking">Guide</button>
      <button type="button" class="ws-seg${isControl ? ' is-active' : ''}" aria-pressed="${isControl}" data-action="wingsuit-mode" data-value="drive" title="Clicks, types, and scrolls for you">Control</button>
      ${extraModeBtn}
    </div>`;

  const examplesHtml = EXAMPLES.map((ex) =>
    `<button type="button" class="ws-chip" data-action="wingsuit-quick" data-value="${escapeHtml(ex.prompt)}"${running ? ' disabled' : ''}>${escapeHtml(ex.label)}</button>`,
  ).join('');

  const optionsHtml = providerOptions(ws)
    .map((o) => `<option value="${escapeHtml(o.spec)}"${o.spec === ws.providerSpec ? ' selected' : ''}>${escapeHtml(o.label)}</option>`)
    .join('');

  const allModesHtml = ALL_MODES.map((m) =>
    `<button type="button" class="ws-seg${ws.mode === m.id ? ' is-active' : ''}" title="${escapeHtml(m.title)}" data-action="wingsuit-mode" data-value="${m.id}">${m.label}</button>`,
  ).join('');

  const boundAppName = ws.privateApp
    ? (state.activeApp && state.activeApp.process.toLowerCase() === ws.privateApp.toLowerCase()
      ? state.activeApp.label
      : ws.privateApp)
    : null;
  const targetsHtml = TARGETS.map((t) => {
    const active = ws.targetScope === t.id;
    const isApp = t.id === 'private-app';
    const disabled = isApp && !state.activeApp && !(active && ws.privateApp);
    const label = isApp && active && boundAppName ? `App · ${boundAppName}` : t.label;
    const title = disabled
      ? ' title="Focus another app first"'
      : isApp && boundAppName
        ? ` title="Bound to ${escapeHtml(boundAppName)}"`
        : isApp && state.activeApp
          ? ` title="Bind to ${escapeHtml(state.activeApp.label)}"`
          : '';
    return `<button type="button" class="ws-seg${active ? ' is-active' : ''}" aria-pressed="${active}"${disabled ? ' disabled' : ''}${title} data-action="wingsuit-target" data-value="${t.id}">${escapeHtml(label)}</button>`;
  }).join('');

  const keyVendorOptionsHtml = KEY_VENDORS
    .map((v) => `<option value="${escapeHtml(v.id)}"${v.id === keyVendor ? ' selected' : ''}>${escapeHtml(v.label)}</option>`)
    .join('');

  const savedBadgesHtml = savedVendors.length > 0
    ? savedVendors.map((v) => `<span class="ws-key-badge">${escapeHtml(vendorShortName(v))} ✓</span>`).join('')
    : '<span class="ws-opt-note">Optional — unlocks Live Realtime</span>';

  const optionsDrawerHtml = optionsOpen
    ? `<div class="ws-options-panel">
        <div class="ws-opt-row">
          <label class="ws-opt-label" for="wingsuit-provider">AI Brain</label>
          <select id="wingsuit-provider" class="ws-select" aria-label="Wingsuit model" data-action="wingsuit-provider">${optionsHtml}</select>
        </div>
        <div class="ws-opt-row">
          <span class="ws-opt-label">Mode</span>
          <div class="ws-seg-group" role="group" aria-label="All modes">${allModesHtml}</div>
        </div>
        <div class="ws-opt-row">
          <span class="ws-opt-label">Target</span>
          <div class="ws-seg-group" role="group" aria-label="Target scope">${targetsHtml}</div>
        </div>
        <div class="ws-opt-row">
          <span class="ws-opt-label">Speak answers aloud</span>
          <button type="button" class="chip-button${speakReplies ? ' is-primary' : ''}" data-action="wingsuit-speak-toggle">${speakReplies ? 'On' : 'Off'}</button>
        </div>
        <div class="ws-key-section">
          <div class="ws-opt-row">
            <span class="ws-opt-label">API Keys</span>
            <div class="ws-key-badges">${savedBadgesHtml}</div>
          </div>
          <div class="ws-key-row">
            <select id="wingsuit-key-vendor" class="ws-select ws-key-vendor" aria-label="API key provider" data-action="wingsuit-key-vendor">${keyVendorOptionsHtml}</select>
            <input id="wingsuit-key-input" class="ws-input ws-key-input" type="password" autocomplete="off" spellcheck="false" placeholder="Paste API key…" value="${escapeHtml(keyDraft)}" aria-label="API key value" />
            <button type="button" class="chip-button is-primary" data-action="wingsuit-save-key">Save</button>
            ${savedVendors.includes(keyVendor) ? '<button type="button" class="link-button ws-mini-link" data-action="wingsuit-clear-key">Clear</button>' : ''}
          </div>
        </div>
        <div class="ws-opt-foot">
          <span class="ws-privacy-pill" title="Active egress target">${ws.localOnly ? 'Local' : escapeHtml(ws.egressRecipient)}</span>
          <span class="ws-hotkey-hint">Ctrl+Alt+W open · Esc ×2 stop</span>
        </div>
      </div>`
    : '';

  const latest = ws.recentTasks[0];
  const older = ws.recentTasks.slice(1, 3);
  const resultsHtml = latest
    ? `<section class="card ws-tasks">
        <div class="card-head">
          <h3 class="card-title">Recent actions</h3>
          <div class="ws-actions-inline">
            ${ws.undoDepth > 0 ? `<button type="button" class="link-button ws-mini-link" data-action="wingsuit-undo">Undo (${ws.undoDepth})</button>` : ''}
            <span class="ws-clock">${latest.usedInstant ? 'Instant' : latest.usedRoutine ? 'Routine' : escapeHtml(modeDisplayLabel(latest.mode))} · ${latest.totalMs.toFixed(0)} ms</span>
          </div>
        </div>
        <div class="ws-latest-box">
          <div class="ws-latest-prompt">${escapeHtml(latest.utterance)}</div>
          ${latest.answer
            ? `<p class="ws-latest-answer">${escapeHtml(latest.answer)}</p>`
            : `<p class="ws-latest-answer is-muted">${latest.completed ? 'Done.' : 'Did not complete.'}</p>`}
        </div>
        ${older.map((t) => `<div class="ws-task-row">
          <div class="ws-task-top">
            <span class="ws-task-utterance">${escapeHtml(t.utterance)}</span>
            <span class="ws-clock">${t.usedInstant ? 'Instant' : escapeHtml(modeDisplayLabel(t.mode))} · ${t.totalMs.toFixed(0)} ms</span>
          </div>
          ${t.answer ? `<p class="ws-answer">${escapeHtml(t.answer)}</p>` : ''}
        </div>`).join('')}
      </section>`
    : '';

  const dotsHtml = ws.bossDots.length > 0
    ? `<section class="card ws-dots">
        <div class="card-head">
          <h3 class="card-title">Your AI Sessions</h3>
          <div class="ws-actions-inline">
            <span class="ws-badge${ws.attentionAgents > 0 ? ' is-warn' : ''}">${ws.attentionAgents > 0 ? `${ws.attentionAgents} needs you` : `${ws.bossDots.length} active`}</span>
            <button type="button" class="link-button ws-mini-link" data-action="wingsuit-refresh-watchtower" title="Scan local Claude and Codex sessions">Refresh</button>
          </div>
        </div>
        <div class="ws-dot-list">
          ${ws.bossDots.slice(0, 3).map((d) => {
            const label = d.title.toLowerCase() === d.provider.toLowerCase()
              ? d.provider
              : `${d.provider} · ${d.title}`;
            return `<button type="button" class="ws-dot-row ws-dot-button" data-action="wingsuit-inspect-dot" data-value="${escapeHtml(`${d.provider} ${d.title}`)}" title="Check ${escapeHtml(label)}">
            <span class="ws-dot is-${escapeHtml(d.state)}" title="${escapeHtml(d.state)}"></span>
            <div class="ws-dot-copy">
              <strong>${escapeHtml(label)}</strong>
              <span>${escapeHtml(d.prompt ?? d.state)}</span>
            </div>
          </button>`;
          }).join('')}
        </div>
      </section>`
    : '';

  return `${standbyCard}${confirmCard}${readinessCard}${disclosureCard}
    <section class="card ws-card">
      <div class="card-head">
        <h2 class="card-title">Wingsuit</h2>
        ${primaryToggleHtml}
      </div>
      <p class="ws-sub">${escapeHtml(modeHelperCopy(ws.mode, state))}</p>
      ${hostedVoice(ws, 'page')}
      ${heroActionHtml}
      <div class="ws-composer">
        <input id="wingsuit-input" class="ws-input" type="text" placeholder="Or type what you want…" value="${escapeHtml(draft)}" aria-label="Ask Wingsuit"${running ? ' disabled' : ''} />
        <button type="button" class="ws-run-btn" data-action="wingsuit-run"${running ? ' disabled' : ''}>${running ? 'Working…' : 'Send'}</button>
      </div>
      ${inlineNotice}
      <div class="ws-starters" role="group" aria-label="Try an example">${examplesHtml}</div>
      <div class="ws-opt-bar">
        <button type="button" class="ws-opt-toggle" data-action="wingsuit-options-toggle" aria-expanded="${optionsOpen}">
          <span>Options · ${escapeHtml(ws.providerLabel)}</span>
          <span aria-hidden="true">${optionsOpen ? '▴' : '▾'}</span>
        </button>
        ${ws.undoDepth > 0 && !latest ? `<button type="button" class="link-button ws-mini-link" data-action="wingsuit-undo">Undo (${ws.undoDepth})</button>` : ''}
      </div>
      ${optionsDrawerHtml}
    </section>
    ${resultsHtml}
    ${dotsHtml}`;
}
