// SPDX-License-Identifier: MPL-2.0
// The computer-owned look: the vocabulary copy stays in lockstep with Core,
// the parser folds the host's read into the display state, and the copy
// never claims a Core is running.
import { beforeEach, describe, expect, it } from 'vitest';
import {
  SHARED_LOOK_ACCENTS,
  SHARED_LOOK_ACCENT_IDS,
  parseAppearanceReport,
  resetSharedLookForTest,
  resolveMiniMode,
  sharedLookFromFile,
  sharedLookStatusLine,
  sharedLookSummary,
  refreshSharedLook,
  installSharedLook,
  sharedLookState,
} from './shared-look';
import type { SharedLookFileRead } from './contracts/ipc';

beforeEach(() => resetSharedLookForTest());

describe('the vocabulary copy', () => {
  it('carries the eight shared accents with their color map', () => {
    expect([...SHARED_LOOK_ACCENT_IDS]).toEqual([
      'blue', 'green', 'purple', 'orange', 'pink', 'teal', 'steel', 'bronze',
    ]);
    expect(SHARED_LOOK_ACCENTS).toHaveLength(8);
    for (const accent of SHARED_LOOK_ACCENTS) {
      expect(accent.hex).toMatch(/^#[0-9a-f]{6}$/);
      expect(accent.label.length).toBeGreaterThan(0);
    }
  });

  it('parses a real report and tolerates keys a newer Core may add', () => {
    expect(parseAppearanceReport({ version: 1, mode: 'light', accent: 'teal', updatedAt: 123 })).toEqual({
      version: 1,
      mode: 'light',
      accent: 'teal',
    });
  });

  it('refuses anything that is not a version-1 look', () => {
    for (const bad of [
      { version: 2, mode: 'dark', accent: 'blue' },
      { version: 1, mode: 'vaporwave', accent: 'blue' },
      { version: 1, mode: 'dark', accent: 'chartreuse' },
      { version: 1, mode: 'dark' },
      '{"version":1}',
      null,
    ]) {
      expect(parseAppearanceReport(bad)).toBeNull();
    }
  });
});

describe('one host read', () => {
  it('folds a valid report into a look with the accent hex', () => {
    const read: SharedLookFileRead = { status: 'report', report: { version: 1, mode: 'system', accent: 'bronze' } };
    expect(sharedLookFromFile(read)).toEqual({
      status: 'report',
      mode: 'system',
      accent: 'bronze',
      accentHex: '#b89878',
    });
  });

  it('reads a report the shared parser rejects as invalid, and the rest as missing', () => {
    expect(sharedLookFromFile({ status: 'report', report: { version: 1, mode: 'nope', accent: 'blue' } })).toEqual({
      status: 'invalid',
    });
    expect(sharedLookFromFile({ status: 'report', report: '"just a string"' })).toEqual({ status: 'invalid' });
    expect(sharedLookFromFile({ status: 'missing' })).toEqual({ status: 'missing' });
    expect(sharedLookFromFile({ status: 'invalid' })).toEqual({ status: 'invalid' });
    // A read that could not happen carries no information.
    expect(sharedLookFromFile(null)).toEqual({ status: 'missing' });
  });
});

describe('the mode Mini renders', () => {
  const report = sharedLookFromFile({ status: 'report', report: { version: 1, mode: 'dark', accent: 'blue' } });
  const system = sharedLookFromFile({ status: 'report', report: { version: 1, mode: 'system', accent: 'blue' } });
  if (report?.status !== 'report' || system?.status !== 'report') throw new Error('fixture');

  it('is Mini dark unless following a real report', () => {
    expect(resolveMiniMode(false, report, true)).toBe('dark');
    expect(resolveMiniMode(true, { status: 'missing' }, true)).toBe('dark');
    expect(resolveMiniMode(true, { status: 'invalid' }, true)).toBe('dark');
    expect(resolveMiniMode(true, report, true)).toBe('dark');
  });

  it('resolves system against the OS preference', () => {
    expect(resolveMiniMode(true, system, true)).toBe('light');
    expect(resolveMiniMode(true, system, false)).toBe('dark');
  });

  it('renders a light report as light', () => {
    const light = sharedLookFromFile({ status: 'report', report: { version: 1, mode: 'light', accent: 'steel' } });
    if (light?.status !== 'report') throw new Error('fixture');
    expect(resolveMiniMode(true, light, false)).toBe('light');
  });
});

describe('the copy', () => {
  const report = sharedLookFromFile({ status: 'report', report: { version: 1, mode: 'light', accent: 'teal' } });
  if (report?.status !== 'report') throw new Error('fixture');

  it('explains an unreadable computer look in Overview', () => {
    expect(sharedLookSummary(true, { status: 'invalid' }).detail).toContain('could not be read');
  });

  it('never claims a Core is running', () => {
    expect(sharedLookStatusLine(false, report)).toContain('Off. Mini keeps its own dark look.');
    const on = sharedLookStatusLine(true, report);
    expect(on).toContain('Last look saved by Core · Light · Tide');
    expect(on).toContain('Last look saved by Core');
    expect(on).not.toContain('Core is running');
    expect(on).toContain("Change it in Desktop or Lite");
    expect(sharedLookStatusLine(true, { status: 'missing' })).toContain('no Core look was found');
    expect(sharedLookStatusLine(true, { status: 'invalid' })).toContain('unreadable');
  });

  it('keeps the Overview summary honest in every state', () => {
    expect(sharedLookSummary(false, report)).toEqual({ value: 'Mini default', detail: 'Dark · Built-in appearance' });
    expect(sharedLookSummary(true, report)).toEqual({
      value: 'Computer look',
      detail: 'Light · Tide · Managed in Automater Core',
    });
    expect(sharedLookSummary(true, { status: 'missing' }).detail).toContain('No Core look found');
  });
});

it('updates an open Settings view after each native read settles', async () => {
  const observations: string[] = [];
  let fail = false;
  installSharedLook({
    followAtInstall: true,
    read: async () => {
      if (fail) throw new Error('unavailable');
      return { status: 'report', report: { version: 1, mode: 'light', accent: 'teal' } };
    },
    changed: () => observations.push(sharedLookState().status),
  });
  refreshSharedLook();
  await new Promise((done) => setTimeout(done, 0));
  fail = true;
  refreshSharedLook();
  await new Promise((done) => setTimeout(done, 0));
  expect(observations).toEqual(['report', 'invalid']);
});
