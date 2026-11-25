// SPDX-License-Identifier: MPL-2.0
import { describe, expect, it } from 'vitest';
import { captureModifierChord, captureShortcut, shortcutParts, shortcutRecorder, type ShortcutOs } from './shortcut';

type Key = { code: string; key?: string; ctrlKey?: boolean; altKey?: boolean; shiftKey?: boolean; metaKey?: boolean };

/** Plays keys into a fresh recorder: `+` presses, `-` releases. Returns the first answer. */
function record(os: ShortcutOs, steps: Array<['+' | '-', Key]>) {
  const recorder = shortcutRecorder(os);
  for (const [edge, key] of steps) {
    const event = { key: '', ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...key };
    const answer = edge === '+' ? recorder.keyDown(event) : recorder.keyUp(event);
    if (answer) return answer;
  }
  return null;
}

const down = (code: string, extra: Omit<Key, 'code'> = {}): ['+', Key] => ['+', { code, ...extra }];
const up = (code: string, extra: Omit<Key, 'code'> = {}): ['-', Key] => ['-', { code, ...extra }];
const HOLD_TWO = 'Hold two modifiers (like Ctrl + Win), then release.';

describe('modifier chords on Windows', () => {
  it('records Ctrl+Win and Win+Alt when a modifier is released, in either order', () => {
    expect(record('windows', [down('ControlLeft'), down('MetaLeft'), up('MetaLeft')])).toEqual({ accelerator: 'Ctrl+Super' });
    expect(record('windows', [down('ControlLeft'), down('MetaLeft'), up('ControlLeft')])).toEqual({ accelerator: 'Ctrl+Super' });
    expect(record('windows', [down('MetaLeft'), down('AltLeft'), up('AltLeft')])).toEqual({ accelerator: 'Alt+Super' });
    expect(record('windows', [down('AltRight'), down('MetaRight'), up('AltRight')])).toEqual({ accelerator: 'Alt+Super' });
    expect(shortcutParts('Alt+Super', 'windows')).toEqual(['Alt', 'Win']);
  });

  it('records Shift+Ctrl, since Ctrl is among them', () => {
    expect(record('windows', [down('ShiftLeft'), down('ControlRight'), up('ShiftLeft')])).toEqual({ accelerator: 'Ctrl+Shift' });
    expect(record('windows', [down('ControlLeft'), down('AltLeft'), down('ShiftLeft'), down('MetaLeft'), up('AltLeft')])).toEqual({
      accelerator: 'Ctrl+Alt+Shift+Super',
    });
  });

  it('asks for two modifiers when one is released alone, Shift or not', () => {
    expect(record('windows', [down('ShiftLeft'), up('ShiftLeft')])).toEqual({ error: HOLD_TWO });
    expect(record('windows', [down('ShiftLeft'), down('ShiftRight'), up('ShiftRight')])).toEqual({ error: HOLD_TWO });
    expect(record('windows', [down('ControlLeft'), up('ControlLeft')])).toEqual({ error: HOLD_TWO });
    expect(captureModifierChord(['ShiftLeft'], 'windows')).toEqual({ error: HOLD_TWO });
  });

  it('takes a Win key that Remote Desktop names OSLeft, OSRight, or not at all', () => {
    expect(record('windows', [down('ControlLeft'), down('OSLeft'), up('OSLeft')])).toEqual({ accelerator: 'Ctrl+Super' });
    expect(record('windows', [down('OSRight'), down('AltLeft'), up('OSRight')])).toEqual({ accelerator: 'Alt+Super' });
    expect(record('windows', [down('', { key: 'Meta' }), down('AltLeft'), up('AltLeft')])).toEqual({ accelerator: 'Alt+Super' });
    expect(record('windows', [down('ControlLeft'), down('', { key: 'OS' }), up('', { key: 'OS' })])).toEqual({ accelerator: 'Ctrl+Super' });
    // A key with that Win: Super is in, even if the event's flag missed it.
    expect(record('windows', [down('OSLeft'), down('F9')])).toEqual({ accelerator: 'Super+F9' });
    // No more "That key cannot be used": Win alone waits for the rest.
    expect(record('windows', [down('OSLeft'), down('', { key: 'Meta' })])).toBeNull();
    // An unnamed key that is not Win is still no modifier.
    expect(record('windows', [down('', { key: 'Unidentified' })])).toEqual({
      error: 'That key cannot be used in a global shortcut. Try a letter, digit, or F-key.',
    });
  });

  it('records nothing on a release after another key was pressed', () => {
    expect(record('windows', [down('ControlLeft'), down('MetaLeft'), down('PrintScreen'), up('MetaLeft')])).toEqual({
      error: 'That key cannot be used in a global shortcut. Try a letter, digit, or F-key.',
    });
    const recorder = shortcutRecorder('windows');
    const key = (code: string) => ({ code, key: '', ctrlKey: true, altKey: false, shiftKey: false, metaKey: false });
    recorder.keyDown(key('ControlLeft'));
    recorder.keyDown(key('PrintScreen'));
    expect(recorder.keyUp(key('ControlLeft'))).toBeNull();
    // With every key up the next chord counts again.
    recorder.keyDown(key('ControlLeft'));
    recorder.keyDown(key('MetaLeft'));
    expect(recorder.keyUp(key('MetaLeft'))).toEqual({ accelerator: 'Ctrl+Super' });
  });

  it('still records a key with its modifiers on its keydown', () => {
    expect(record('windows', [down('ControlLeft'), down('AltLeft'), down('Space', { ctrlKey: true, altKey: true })])).toEqual({
      accelerator: 'Ctrl+Alt+Space',
    });
  });
});

describe('modifier chords on macOS and Linux', () => {
  for (const os of ['macos', 'linux'] as const) {
    it(`refuses one on ${os} and keeps key chords`, () => {
      const refused = { error: 'That needs a letter, digit, or F-key with it.' };
      expect(record(os, [down('ControlLeft'), down('MetaLeft'), up('MetaLeft')])).toEqual(refused);
      expect(record(os, [down('ShiftLeft'), down('AltLeft'), up('ShiftLeft')])).toEqual(refused);
      expect(record(os, [down('MetaLeft'), down('KeyK', { metaKey: true })])).toEqual({ accelerator: 'Super+K' });
      expect(captureShortcut({ code: 'MetaLeft', key: 'Meta', ctrlKey: false, altKey: false, shiftKey: false, metaKey: true }, os)).toEqual({
        error: 'Press a key.',
      });
    });
  }

  it('offers the two-modifier chord in the hint on Windows only', () => {
    const hint = captureShortcut({ code: 'OSLeft', key: 'Meta', ctrlKey: false, altKey: false, shiftKey: false, metaKey: true }, 'windows');
    expect(hint).toEqual({ error: 'Press a key, or hold two modifiers (like Ctrl + Win) and release them.' });
  });
});
