// SPDX-License-Identifier: MPL-2.0
import { describe, expect, it } from 'vitest';
import { stateGate } from './state-gate';

/** The window's state as main.ts keeps it: events always land, replies only while fresh. */
function windowState() {
  const gate = stateGate();
  let shown = 'boot';
  return {
    event(state: string) {
      gate.heard();
      shown = state;
    },
    call() {
      const mark = gate.mark();
      return (reply: string) => {
        if (gate.fresh(mark)) shown = reply;
      };
    },
    get shown() {
      return shown;
    },
  };
}

describe('state gate', () => {
  it('adopts a reply when no event arrived during the call', () => {
    const win = windowState();
    const reply = win.call();
    reply('codex ok');
    expect(win.shown).toBe('codex ok');
  });

  it('keeps the newer event when a stale reply lands after it (Lite file answers first)', () => {
    const win = windowState();
    const reply = win.call();
    win.event('codex checking'); // the command emits the state it returns
    win.event('codex ok'); // the background check finishes first
    reply('codex checking'); // the command's reply arrives last
    expect(win.shown).toBe('codex ok');
  });

  it('judges each call from its own start', () => {
    const win = windowState();
    win.event('earlier');
    const reply = win.call();
    reply('reply');
    expect(win.shown).toBe('reply');
  });
});
