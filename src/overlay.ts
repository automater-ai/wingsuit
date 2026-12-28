// SPDX-License-Identifier: MPL-2.0
// Click-through transparent HUD renderer for Automater Wingsuit.
// Listens to `mini://wingsuit-overlay` from Rust (or `?demo=1` in browser preview).

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { Commands, OverlayPayload, OverlayShape } from './contracts/ipc';

export type { OverlayPayload, OverlayShape } from './contracts/ipc';

type OverlayCommand = Extract<keyof Commands, `mini_wingsuit_overlay_${string}`>;

function invokeOverlay<C extends OverlayCommand>(command: C): Promise<Commands[C][1]> {
  return invoke<Commands[C][1]>(command);
}

const SVG_NS = 'http://www.w3.org/2000/svg';
const root = document.getElementById('ws-overlay-root') as HTMLElement;
const hudLabel = document.getElementById('ws-hud-label') as HTMLElement;
const inkLayer = document.getElementById('ws-ink-layer') as unknown as SVGGElement;
const cursorEl = document.getElementById('ws-cursor') as HTMLElement;
const rippleEl = document.getElementById('ws-ripple') as HTMLElement;
const captionEl = document.getElementById('ws-caption') as HTMLElement;

let clearTimer: number | undefined;

function svgEl(tag: string, attrs: Record<string, string | number>): SVGElement {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) {
    el.setAttribute(k, String(v));
  }
  return el;
}

function renderShape(shape: OverlayShape): void {
  const stroke = shape.color || '#62dec0';
  if (shape.kind === 'circle' || shape.kind === 'point') {
    const r = shape.kind === 'point' ? 18 : Math.max(16, Math.abs(shape.x2 - shape.x1) / 2);
    const cx = shape.kind === 'point' ? shape.x1 : (shape.x1 + shape.x2) / 2;
    const cy = shape.kind === 'point' ? shape.y1 : (shape.y1 + shape.y2) / 2;
    inkLayer.appendChild(svgEl('circle', {
      cx, cy, r,
      fill: 'rgba(98, 222, 192, 0.12)',
      stroke,
      'stroke-width': 3,
    }));
    if (shape.label) appendLabel(cx, cy - r - 12, shape.label, stroke);
  } else if (shape.kind === 'box' || shape.kind === 'highlight') {
    const x = Math.min(shape.x1, shape.x2);
    const y = Math.min(shape.y1, shape.y2);
    const w = Math.max(24, Math.abs(shape.x2 - shape.x1));
    const h = Math.max(24, Math.abs(shape.y2 - shape.y1));
    inkLayer.appendChild(svgEl('rect', {
      x, y, width: w, height: h, rx: 10,
      fill: shape.kind === 'highlight' ? 'rgba(239, 189, 105, 0.24)' : 'rgba(98, 222, 192, 0.1)',
      stroke: shape.kind === 'highlight' ? '#efbd69' : stroke,
      'stroke-width': 2.5,
    }));
    if (shape.label) appendLabel(x + w / 2, y - 10, shape.label, stroke);
  } else if (shape.kind === 'arrow') {
    inkLayer.appendChild(svgEl('line', {
      x1: shape.x1, y1: shape.y1, x2: shape.x2, y2: shape.y2,
      stroke,
      'stroke-width': 3,
      'stroke-linecap': 'round',
      'marker-end': 'url(#ws-arrowhead)',
    }));
    if (shape.label) appendLabel((shape.x1 + shape.x2) / 2, (shape.y1 + shape.y2) / 2 - 12, shape.label, stroke);
  }
}

function appendLabel(x: number, y: number, text: string, accent: string): void {
  const padX = 10;
  const approxW = Math.min(320, Math.max(64, text.length * 7.2 + padX * 2));
  const clampedY = Math.max(58, y);
  inkLayer.appendChild(svgEl('rect', {
    x: x - approxW / 2,
    y: clampedY - 16,
    width: approxW,
    height: 24,
    rx: 8,
    fill: 'rgba(13, 19, 29, 0.92)',
    stroke: accent,
    'stroke-width': 1.2,
  }));
  const labelNode = svgEl('text', {
    x,
    y: clampedY,
    fill: '#eaf1f8',
    'font-size': 12,
    'font-weight': 650,
    'text-anchor': 'middle',
    'dominant-baseline': 'middle',
  });
  labelNode.textContent = text;
  inkLayer.appendChild(labelNode);
}

export function applyOverlay(payload: OverlayPayload): void {
  window.clearTimeout(clearTimer);
  root.dataset.tone = payload.tone;
  hudLabel.textContent = payload.statusLabel || 'Wingsuit';
  inkLayer.replaceChildren();
  for (const shape of payload.shapes ?? []) {
    renderShape(shape);
  }
  if (payload.cursor) {
    cursorEl.style.transform = `translate(${payload.cursor.x - 12}px, ${payload.cursor.y - 4}px)`;
    cursorEl.classList.add('is-active');
    if (payload.cursor.click) {
      rippleEl.style.left = `${payload.cursor.x}px`;
      rippleEl.style.top = `${payload.cursor.y}px`;
      rippleEl.classList.remove('is-pop');
      void rippleEl.offsetWidth;
      rippleEl.classList.add('is-pop');
    }
  } else {
    cursorEl.classList.remove('is-active');
  }
  if (payload.caption) {
    captionEl.textContent = payload.caption;
    captionEl.classList.add('is-shown');
  } else {
    captionEl.textContent = '';
    captionEl.classList.remove('is-shown');
  }
  root.classList.toggle('is-visible', payload.visible);
  if (payload.visible && payload.autoClearMs && payload.autoClearMs > 0) {
    clearTimer = window.setTimeout(() => {
      root.classList.remove('is-visible');
      if ('__TAURI_INTERNALS__' in window) {
        void invokeOverlay('mini_wingsuit_overlay_hide').catch(() => undefined);
      }
    }, payload.autoClearMs);
  }
}

async function bootOverlay(): Promise<void> {
  const params = new URLSearchParams(location.search);
  if (!('__TAURI_INTERNALS__' in window) || params.get('demo') === '1') {
    applyOverlay({
      visible: true,
      tone: 'guide',
      statusLabel: 'Wingsuit · Guiding (never clicks)',
      cursor: { x: 310, y: 195, click: true },
      caption: 'Here is where you can start — I highlighted it on the transparent overlay without moving your cursor.',
      shapes: [
        { kind: 'circle', x1: 270, y1: 145, x2: 358, y2: 233, label: 'Start here', color: '#62dec0' },
        { kind: 'arrow', x1: 180, y1: 115, x2: 272, y2: 168, color: '#62dec0' },
      ],
    });
    return;
  }
  await listen<OverlayPayload>('mini://wingsuit-overlay', ({ payload }) => {
    applyOverlay(payload);
  });
  const pending = await invokeOverlay('mini_wingsuit_overlay_ready').catch(() => null);
  if (pending) {
    applyOverlay(pending);
  }
}

void bootOverlay();
