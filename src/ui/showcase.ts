// SPDX-License-Identifier: MPL-2.0
// Interactive Live-Data Automater Lite Showcase (504px flush micro-sheet).
// Strictly gated to Official builds (`state.official === true`): returns "" on
// Community MPL-2.0 builds. 100% local HTML/CSS/SVG, zero remote assets, zero
// tracking parameters, hydrated directly from live local MiniState.

import type { ShowcaseTab, View } from './app';
import { escapeHtml } from './parts';
import { fullerWindow } from './usage';

const SHOWCASE_TABS: readonly { id: ShowcaseTab; label: string }[] = [
  { id: 'desk', label: 'Command Desk' },
  { id: 'usage', label: 'All Usage & Speed' },
  { id: 'fleet', label: 'Fleet & Cloud' },
  { id: 'voice', label: 'Voice & Phone' },
];

interface LiveMetrics {
  cliCount: number;
  cliNames: string[];
  chatCount: number;
  fleetCount: number;
  waitingCount: number;
  takesCount: number;
  claudePct: number | null;
  codexPct: number | null;
  hasLiveUsage: boolean;
  liteInstalled: boolean;
  modelsReady: boolean;
}

function collectMetrics(view: View): LiveMetrics {
  const { state } = view;
  const detected = state.wingsuit?.detectedClis ?? {};
  const cliNames = Object.entries(detected).filter(([, ok]) => ok).map(([name]) => name);
  const readings = state.usage.readings;
  const pctOf = (provider: 'claude' | 'codex') => {
    const r = readings.find((item) => item.provider === provider);
    if (!r || (r.state !== 'ok' && r.state !== 'error')) return null;
    const win = fullerWindow(r.windows);
    return win ? Math.max(0, Math.min(100, Math.round(win.usedPercent))) : null;
  };
  const takesCount = Math.max(state.recentTakes?.length ?? 0, view.history.length);
  const claudePct = pctOf('claude');
  const codexPct = pctOf('codex');
  return {
    cliCount: cliNames.length,
    cliNames,
    chatCount: state.chats?.totalSessions ?? 0,
    fleetCount: state.wingsuit?.bossDots?.length ?? 0,
    waitingCount: state.wingsuit?.attentionAgents ?? 0,
    takesCount,
    claudePct,
    codexPct,
    hasLiveUsage: claudePct !== null || codexPct !== null,
    liteInstalled: state.litePresence === 'running' || state.litePresence === 'installed',
    modelsReady: state.models.ready,
  };
}

function renderWireframe(tab: ShowcaseTab, m: LiveMetrics): string {
  const pillStat = m.claudePct !== null ? `${m.claudePct}%` : m.modelsReady ? 'Ready' : 'Setup';
  const cl = m.claudePct !== null ? `${m.claudePct}%` : '—';
  const cx = m.codexPct !== null ? `${m.codexPct}%` : '—';

  if (tab === 'usage') {
    const badge = m.hasLiveUsage ? '<span class="is-mint">LIVE DATA</span>' : '<span class="is-preview">PREVIEW</span>';
    const clLabel = m.claudePct !== null ? `${m.claudePct}%` : (m.hasLiveUsage ? '—' : 'Preview');
    const cxLabel = m.codexPct !== null ? `${m.codexPct}%` : (m.hasLiveUsage ? '—' : 'Preview');
    const clWidth = m.claudePct !== null ? m.claudePct : (m.hasLiveUsage ? 0 : 42);
    const cxWidth = m.codexPct !== null ? m.codexPct : (m.hasLiveUsage ? 0 : 78);
    return `<div class="sc-wire">
      <div class="sc-wire-pill"><i aria-hidden="true"></i><span>MINI PILL · ${escapeHtml(pillStat)}</span></div>
      <div class="sc-wire-arrow" aria-hidden="true">↓</div>
      <div class="sc-wire-desk">
        <div class="sc-wire-top"><span>ALL-PROVIDER TELEMETRY</span>${badge}</div>
        <div class="sc-wire-card">
          <div class="sc-wire-row"><span>CLAUDE</span><strong>${escapeHtml(clLabel)}</strong></div>
          <div class="sc-wire-bar"><i style="width:${clWidth}%"></i></div>
          <div class="sc-wire-row"><span>CODEX</span><strong>${escapeHtml(cxLabel)}</strong></div>
          <div class="sc-wire-bar"><i class="is-amber" style="width:${cxWidth}%"></i></div>
          <div class="sc-wire-row"><span>GEMINI · KIMI · Z.AI</span><strong class="is-mint">+${Math.max(2, m.cliCount)}</strong></div>
        </div>
        <div class="sc-wire-card">
          <div class="sc-wire-label">SPEED &amp; RESET RADAR</div>
          <div class="sc-wire-sub">Pre-limit alerts · tok/s ranks</div>
        </div>
      </div>
    </div>`;
  }

  if (tab === 'fleet') {
    const badge = m.fleetCount > 0 || m.chatCount > 0 ? '<span class="is-mint">LIVE DATA</span>' : '<span class="is-preview">PREVIEW</span>';
    return `<div class="sc-wire">
      <div class="sc-wire-pill"><i aria-hidden="true"></i><span>MINI WATCHTOWER · ${m.fleetCount} AIs</span></div>
      <div class="sc-wire-arrow" aria-hidden="true">↓</div>
      <div class="sc-wire-desk">
        <div class="sc-wire-top"><span>FLEET &amp; CLOUD PC</span>${badge}</div>
        <div class="sc-wire-card">
          <div class="sc-wire-label">LOCAL SESSIONS</div>
          <div class="sc-wire-sub"><span class="sc-dot is-mint"></span>${m.fleetCount} local ${m.fleetCount === 1 ? 'AI' : 'AIs'}${m.waitingCount > 0 ? ` · ${m.waitingCount} waiting` : ''}</div>
        </div>
        <div class="sc-wire-card">
          <div class="sc-wire-label">CLOUD COMPUTERS &amp; BOTS</div>
          <div class="sc-wire-sub"><span class="sc-dot is-violet"></span>Remote desks · Grok Bots</div>
        </div>
        <div class="sc-wire-card">
          <div class="sc-wire-label">POP-OUT SURFACES</div>
          <div class="sc-wire-sub">${m.chatCount} chats resumable in terminal</div>
        </div>
      </div>
    </div>`;
  }

  if (tab === 'voice') {
    const badge = m.liteInstalled ? '<span class="is-mint">SHARED LEDGER</span>' : '<span class="is-preview">PREVIEW</span>';
    const ledgerSub = m.liteInstalled ? 'Mini captures · Lite reads live' : 'Mini captures · Phone sync in Lite';
    return `<div class="sc-wire">
      <div class="sc-wire-pill"><i aria-hidden="true"></i><span>MINI VOICE · ${m.takesCount} TAKES</span></div>
      <div class="sc-wire-arrow" aria-hidden="true">↓</div>
      <div class="sc-wire-desk">
        <div class="sc-wire-top"><span>VOICE &amp; PHONE SYNC</span>${badge}</div>
        <div class="sc-wire-card">
          <div class="sc-wire-label">ZERO DUPLICATE RAM</div>
          <div class="sc-wire-sub">${ledgerSub}</div>
        </div>
        <div class="sc-wire-card">
          <div class="sc-wire-label">PRO VOICE REWRITE</div>
          <div class="sc-wire-sub">${m.takesCount} takes · 1-click tone polish</div>
        </div>
        <div class="sc-wire-card">
          <div class="sc-wire-label">PHONE &amp; MOBILE</div>
          <div class="sc-wire-sub">${m.liteInstalled ? 'Approve agents from your pocket' : 'Phone sync in Lite'}</div>
        </div>
      </div>
    </div>`;
  }

  // Default: 'desk' — Command Desk overview.
  const deskBadge = m.hasLiveUsage ? '<span class="is-mint">LIVE DATA</span>' : '<span class="is-preview">PREVIEW</span>';
  const syncLabel = m.liteInstalled ? 'Phone sync' : 'Phone sync in Lite';
  return `<div class="sc-wire">
    <div class="sc-wire-pill"><i aria-hidden="true"></i><span>MINI PILL · ${escapeHtml(pillStat)}</span></div>
    <div class="sc-wire-arrow" aria-hidden="true">↓</div>
    <div class="sc-wire-desk">
      <div class="sc-wire-top"><span>AUTOMATER LITE DESK</span>${deskBadge}</div>
      <div class="sc-wire-card">
        <div class="sc-wire-label">ALL-PROVIDER USAGE</div>
        <div class="sc-wire-sub">CL <strong>${escapeHtml(cl)}</strong> · CX <strong>${escapeHtml(cx)}</strong> · +${Math.max(2, m.cliCount)} tools</div>
      </div>
      <div class="sc-wire-card">
        <div class="sc-wire-label">FLEET WATCHTOWER</div>
        <div class="sc-wire-sub"><span class="sc-dot is-mint"></span>${m.fleetCount} local ${m.fleetCount === 1 ? 'AI' : 'AIs'} · <span class="sc-dot is-violet"></span>Cloud PC</div>
      </div>
      <div class="sc-wire-card">
        <div class="sc-wire-label">VOICE ACTIVITY &amp; CHATS</div>
        <div class="sc-wire-sub">${m.chatCount} chats · ${m.takesCount} takes · ${syncLabel}</div>
      </div>
    </div>
  </div>`;
}

function renderPitch(tab: ShowcaseTab, m: LiveMetrics): string {
  const toolHeadline = m.cliCount > 0
    ? `${m.cliCount} AI ${m.cliCount === 1 ? 'tool' : 'tools'} detected`
    : 'All your AI providers';
  const chatHeadline = m.chatCount > 0
    ? `${m.chatCount} local ${m.chatCount === 1 ? 'chat' : 'chats'} indexed`
    : 'Full local chat archive';

  switch (tab) {
    case 'usage':
      return `<div class="sc-eyebrow">ALL-PROVIDER TELEMETRY</div>
        <h3 class="sc-title">Every quota &amp; reset alert in one desk.</h3>
        <ul class="sc-bullets">
          <li><strong>${escapeHtml(toolHeadline)}</strong> — Mini shows 2 pill rings; Lite tracks every CLI &amp; API limit.</li>
          <li><strong>Proactive reset radar</strong> — Know before Claude, Codex, Kimi, or Z.ai throttle mid-build.</li>
          <li><strong>Zero extra sign-ins</strong> — Shares the same local readings Mini already trusts.</li>
        </ul>`;
    case 'fleet':
      return `<div class="sc-eyebrow">FLEET &amp; CLOUD COMPUTERS</div>
        <h3 class="sc-title">Command local AIs and remote Cloud PCs.</h3>
        <ul class="sc-bullets">
          <li><strong>${m.fleetCount} active local ${m.fleetCount === 1 ? 'session' : 'sessions'}</strong> — Jump straight from Watchtower to full terminal control.</li>
          <li><strong>${escapeHtml(chatHeadline)}</strong> — Resume sessions, Grok Bots &amp; pop-out cards.</li>
          <li><strong>Cloud Surfaces</strong> — Drive headless build boxes without leaving your keyboard.</li>
        </ul>`;
    case 'voice':
      return `<div class="sc-eyebrow">SHARED VOICE &amp; MOBILE</div>
        <h3 class="sc-title">Mini owns the mic. Lite syncs everywhere.</h3>
        <ul class="sc-bullets">
          <li>${m.liteInstalled
            ? `<strong>${m.takesCount} recent ${m.takesCount === 1 ? 'take' : 'takes'} synced</strong> — Lite reads Mini’s dictation ledger so Parakeet never loads twice.`
            : `<strong>${m.takesCount} local ${m.takesCount === 1 ? 'take' : 'takes'} · Phone sync in Lite</strong> — Install Lite to share Mini’s dictation ledger so Parakeet never loads twice.`}</li>
          <li><strong>Pro Voice Rewrite</strong> — Polish longer dictations and share across devices.</li>
          <li><strong>Mobile companion</strong> — Hear agent updates and approve prompts from your phone.</li>
        </ul>`;
    case 'desk':
    default:
      return `<div class="sc-eyebrow">COMPANION DESK · FREE UPGRADE</div>
        <h3 class="sc-title">Keep Mini as your pill. Open Lite for the full desk.</h3>
        <ul class="sc-bullets">
          <li><strong>${escapeHtml(toolHeadline)}</strong> — Track all limits, reset alerts &amp; speed ranks <em>(Mini shows 2)</em>.</li>
          <li><strong>${escapeHtml(chatHeadline)}</strong> — Resume in terminal, Grok Bots &amp; pop-out cards.</li>
          <li><strong>${m.liteInstalled ? 'Cloud &amp; Phone Sync' : 'Cloud &amp; Phone sync in Lite'}</strong> — Control Cloud PCs, Surfaces &amp; Pro Voice Rewrite.</li>
        </ul>`;
  }
}

export function renderLiteShowcase(view: View): string {
  // Strictly compiled/gated out for Community MPL-2.0 builds or when preview is hidden.
  if (!view.state.official || view.state.settings.hideLitePreview) return '';

  const tab: ShowcaseTab = view.showcaseTab ?? 'desk';
  const metrics = collectMetrics(view);
  const pos = view.barAnchoredBottom ? 'is-above' : 'is-below';

  const tabsHtml = SHOWCASE_TABS.map(({ id, label }) => {
    const active = tab === id;
    return `<button type="button" role="tab" id="sc-tab-${id}" class="sc-tab-btn${active ? ' is-active' : ''}" aria-selected="${active}" aria-controls="sc-panel-${id}" tabindex="${active ? 0 : -1}" data-action="showcase-tab" data-value="${id}">${escapeHtml(label)}</button>`;
  }).join('');

  return `<section class="bar-sheet is-showcase ${pos}" role="region" aria-label="Automater Lite Showcase" data-render-key="lite-showcase-${tab}">
    <div class="sc-tabs" role="tablist" aria-label="Automater Lite capabilities">${tabsHtml}</div>
    <div id="sc-panel-${tab}" class="sc-split" role="tabpanel" aria-labelledby="sc-tab-${tab}">
      <div class="sc-pitch">
        ${renderPitch(tab, metrics)}
      </div>
      <div class="sc-blueprint">
        ${renderWireframe(tab, metrics)}
      </div>
    </div>
    <div class="sc-footer">
      <span class="sc-note">Shared voice models · 0 MB re-download</span>
      <div class="sc-ctas">
        <button type="button" class="bar-pill-btn is-primary" data-action="open-lite-download">Get Automater Lite ↗</button>
        <button type="button" class="rack-link-btn" data-action="hide-lite-preview">Hide preview</button>
      </div>
    </div>
  </section>`;
}
