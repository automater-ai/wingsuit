// SPDX-License-Identifier: MPL-2.0
// Host commands that return the state also emit it as an event, and a
// background check they start can emit a newer state before the command's own
// reply reaches the window (a pick served from Lite's usage file answers in
// milliseconds). A reply is adopted only when no state event arrived since the
// call began; otherwise the event already carried the newest state.

export interface StateGate {
  /** A state event arrived. */
  heard(): void;
  /** Before a command: the mark its reply is checked against. */
  mark(): number;
  /** After a command: true when its reply is still the newest state. */
  fresh(mark: number): boolean;
}

export function stateGate(): StateGate {
  let events = 0;
  return {
    heard: () => {
      events += 1;
    },
    mark: () => events,
    fresh: (mark) => mark === events,
  };
}
