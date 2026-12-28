// SPDX-License-Identifier: MPL-2.0
// The computer-owned Automater look — Mini's opt-in adapter.
//
// Core owns the value: the shared appearance report (`appearance.json` in
// the shared state dir) is the last look Core saved on this computer. Mini
// reads it through one bounded host command (never the daemon socket, never
// a URL, never a folder of its own) and a report is NOT proof that a Core is
// running or installed — the status copy below says so plainly. This module
// never writes the report and never changes what Mini has saved: opting in
// changes what Mini DISPLAYS, and turning it off — or a missing, unreadable
// or too-old-to-parse report — restores Mini's own dark look unchanged.
//
// The vocabulary and parser below are Mini's standalone copy of the
// settings-family shared module (`core-appearance.ts`; Rust twin: Core's
// `APPEARANCE_MODES` / `APPEARANCE_ACCENTS`). Mini ships as its own
// repository, so the sets are duplicated on purpose — they must stay in
// lockstep with Core's rows, which the tests pin from both ends.
//
// Reads are pull-only and user-bounded: one at boot, one when the
// Appearance page opens, one right after the opt-in flips. No timers, no
// watching, and nothing in the state-event path touches the disk. The apply
// path stamps attributes and one CSS custom property on <html> only.

/** The only modes the shared look can carry. `system` follows the OS. */
export const SHARED_LOOK_MODES = ['system', 'light', 'dark'] as const;
export type SharedLookMode = (typeof SHARED_LOOK_MODES)[number];

/** The eight shared accent ids, in Core's option order. */
export const SHARED_LOOK_ACCENT_IDS = [
  'blue',
  'green',
  'purple',
  'orange',
  'pink',
  'teal',
  'steel',
  'bronze',
] as const;
export type SharedLookAccentId = (typeof SHARED_LOOK_ACCENT_IDS)[number];

/** One shared accent; `hex` is the representative dark-mode swatch. */
export interface SharedLookAccent {
  readonly id: SharedLookAccentId;
  readonly label: string;
  readonly hex: string;
}

export const SHARED_LOOK_ACCENTS: readonly SharedLookAccent[] = [
  { id: 'blue', label: 'Aurora', hex: '#4b8dff' },
  { id: 'green', label: 'Verdant', hex: '#45d79a' },
  { id: 'purple', label: 'Cosmos', hex: '#b08cff' },
  { id: 'orange', label: 'Solar', hex: '#f4b860' },
  { id: 'pink', label: 'Bloom', hex: '#ff7eb6' },
  { id: 'teal', label: 'Tide', hex: '#3ed1c2' },
  { id: 'steel', label: 'Steel', hex: '#8a9bae' },
  { id: 'bronze', label: 'Bronze', hex: '#b89878' },
];

export function sharedLookAccent(id: string): SharedLookAccent | null {
  return SHARED_LOOK_ACCENTS.find((accent) => accent.id === id) ?? null;
}

function normalizeSharedLookMode(value: unknown): SharedLookMode | null {
  return typeof value === 'string' && (SHARED_LOOK_MODES as readonly string[]).includes(value)
    ? (value as SharedLookMode)
    : null;
}

function normalizeSharedLookAccent(value: unknown): SharedLookAccentId | null {
  return typeof value === 'string' &&
    (SHARED_LOOK_ACCENT_IDS as readonly string[]).includes(value)
    ? (value as SharedLookAccentId)
    : null;
}

/** The shared report shape. Extra keys are tolerated; anything wrong is
 * null, so a caller falls back to its own look, never to a guess. */
export interface AppearanceReport {
  version: 1;
  mode: SharedLookMode;
  accent: SharedLookAccentId;
}

export function parseAppearanceReport(value: unknown): AppearanceReport | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  const row = value as Record<string, unknown>;
  if (row.version !== 1) return null;
  const mode = normalizeSharedLookMode(row.mode);
  const accent = normalizeSharedLookAccent(row.accent);
  if (!mode || !accent) return null;
  return { version: 1, mode, accent };
}

/** What one host read learned, after the shared parser has had its say. */
export type MiniSharedLookState =
  | { status: 'report'; mode: SharedLookMode; accent: SharedLookAccentId; accentHex: string }
  | { status: 'missing' }
  | { status: 'invalid' };

/** Fold one host read into the display state. A read that could not happen
 * at all (no host, a failed command) carries no information: it reads as
 * missing, and Mini keeps its own look — the honest default. */
export function sharedLookFromFile(read: SharedLookFileRead | null | undefined): MiniSharedLookState {
  if (!read || read.status !== 'report') {
    return { status: read && read.status === 'invalid' ? 'invalid' : 'missing' };
  }
  const report = parseAppearanceReport(read.report);
  const accent = report && sharedLookAccent(report.accent);
  return report && accent
    ? { status: 'report', mode: report.mode, accent: report.accent, accentHex: accent.hex }
    : { status: 'invalid' };
}

/** The mode Mini renders: following + a real report resolves `system`
 * against the OS preference; everything else is Mini's own dark look. */
export function resolveMiniMode(
  follow: boolean,
  look: MiniSharedLookState,
  systemPrefersLight: boolean,
): 'light' | 'dark' {
  if (!follow || look.status !== 'report') return 'dark';
  if (look.mode === 'system') return systemPrefersLight ? 'light' : 'dark';
  return look.mode;
}

export function sharedModeLabel(mode: SharedLookMode): string {
  return mode === 'system' ? 'System' : mode === 'dark' ? 'Dark' : 'Light';
}

export function sharedAccentLabel(id: string): string {
  return sharedLookAccent(id)?.label ?? id;
}

/**
 * The Appearance status line, shared by the section row and the Overview
 * summary. Every branch says exactly what Mini is doing and never claims a
 * Core is running: a report is the last look Core saved, nothing more.
 */
export function sharedLookStatusLine(follow: boolean, look: MiniSharedLookState, official = true): string {
  if (!follow) return "Off. Mini keeps its own dark look.";
  if (look.status === 'report') {
    const editor = official ? 'Change it in Desktop or Lite.' : 'Change it in desktop settings.';
    return `Last look saved by Core · ${sharedModeLabel(look.mode)} · ${sharedAccentLabel(look.accent)}. ${editor}`;
  }
  if (look.status === 'invalid') {
    return 'On, but the Core look saved on this computer is unreadable. Mini keeps its own dark look.';
  }
  return 'On, but no Core look was found on this computer. Mini keeps its own dark look.';
}

/** The Overview summary: honest in every state, or it says nothing. */
export function sharedLookSummary(follow: boolean, look: MiniSharedLookState): { value: string; detail: string } {
  if (!follow) return { value: 'Mini default', detail: 'Dark · Built-in appearance' };
  if (look.status === 'report') {
    return { value: 'Computer look', detail: `${sharedModeLabel(look.mode)} · ${sharedAccentLabel(look.accent)} · Managed in Automater Core` };
  }
  if (look.status === 'invalid') return { value: 'Mini default', detail: 'Dark · Computer appearance could not be read' };
  return { value: 'Mini default', detail: 'Dark · No Core look found on this computer' };
}

import type { SharedLookFileRead } from './contracts/ipc';

/** The host side of the adapter: one bounded read of the shared report. */
export interface SharedLookHost {
  read(): Promise<SharedLookFileRead>;
  changed?(): void;
  /** The saved opt-in at install, so the first paint already follows. */
  followAtInstall: boolean;
}

let host: SharedLookHost | null = null;
let follow = false;
let look: MiniSharedLookState = { status: 'missing' };
let systemPrefersLight = false;
let inFlight = false;
let stopWatchingMode: (() => void) | undefined;

function documentElement(): HTMLElement | null {
  try {
    return window.document.documentElement;
  } catch {
    return null;
  }
}

function prefersLight(): boolean {
  try {
    return window.matchMedia('(prefers-color-scheme: light)').matches;
  } catch {
    return false;
  }
}

/** Stamp the look on <html>: one mode attribute, one accent variable. */
function apply(): void {
  const root = documentElement();
  if (!root) return;
  root.dataset.miniMode = resolveMiniMode(follow, look, systemPrefersLight);
  if (follow && look.status === 'report') {
    root.dataset.miniFollow = 'on';
    root.style.setProperty('--mini-accent', look.accentHex);
  } else {
    delete root.dataset.miniFollow;
    root.style.removeProperty('--mini-accent');
  }
}

/**
 * Wire the adapter. Call once from main.ts, beside the first render. Also
 * follows the OS preference while opted in — one media listener, no timers.
 */
export function installSharedLook(sharedLookHost: SharedLookHost): void {
  host = sharedLookHost;
  follow = sharedLookHost.followAtInstall;
  systemPrefersLight = prefersLight();
  apply();
  try {
    stopWatchingMode?.();
    const query = window.matchMedia('(prefers-color-scheme: light)');
    const changed = (event: MediaQueryListEvent) => {
      systemPrefersLight = event.matches;
      apply();
    };
    query.addEventListener('change', changed);
    stopWatchingMode = () => query.removeEventListener('change', changed);
  } catch {
    // No media query (an old webview): `system` keeps reading dark.
  }
}

/** The saved opt-in changed (Settings, or a fresh host state): re-stamp. */
export function stampSharedLook(next: boolean): void {
  follow = next;
  apply();
}

/** One bounded read of the shared report, then a re-stamp. Never throws. */
export function refreshSharedLook(): void {
  if (!host || inFlight) return;
  inFlight = true;
  const reader = host;
  void reader.read()
    .then(sharedLookFromFile)
    .catch((): MiniSharedLookState => ({ status: 'invalid' }))
    .then((next) => {
      if (host !== reader) return;
      inFlight = false;
      look = next;
      apply();
      reader.changed?.();
    });
}

/** The live read state, for the settings rows and the Overview summary. */
export function sharedLookState(): MiniSharedLookState {
  return look;
}

/** Test helper: set the read state and the opt-in directly. */
export function setSharedLookForTest(next: MiniSharedLookState, following = false): void {
  look = next;
  follow = following;
}

/** Test helper: reset the module. */
export function resetSharedLookForTest(): void {
  stopWatchingMode?.();
  stopWatchingMode = undefined;
  host = null;
  follow = false;
  look = { status: 'missing' };
  inFlight = false;
}
