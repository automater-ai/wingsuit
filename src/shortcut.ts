// SPDX-License-Identifier: MPL-2.0
// Hotkey display and capture, copied from Automater Lite's voice-shortcut.ts:
// turn a real keypress into the accelerator string the host stores, so
// Settings never asks anyone to type "Ctrl+Alt+Space" by hand. The host
// validates again before it saves. A chord of modifiers only (Ctrl+Win) is
// Windows only: there Mini hears it through its own key listener.

export type ShortcutCapture = { accelerator: string } | { error: string };

export type ShortcutOs = 'windows' | 'macos' | 'linux';

/** The OS whose key names to show. Accelerators stay canonical (`Super`) on the wire. */
export function shortcutOs(
  userAgent = typeof navigator === 'undefined' ? '' : navigator.userAgent,
): ShortcutOs {
  if (/Macintosh/.test(userAgent)) return 'macos';
  return /Windows/.test(userAgent) ? 'windows' : 'linux';
}

type ShortcutModifier = 'ctrl' | 'alt' | 'shift' | 'super';

const MODIFIER_NAMES: Readonly<Record<ShortcutOs, Readonly<Record<ShortcutModifier, string>>>> = {
  windows: { ctrl: 'Ctrl', alt: 'Alt', shift: 'Shift', super: 'Win' },
  macos: { ctrl: '⌃', alt: '⌥', shift: '⇧', super: '⌘' },
  linux: { ctrl: 'Ctrl', alt: 'Alt', shift: 'Shift', super: 'Super' },
};

function modifierOf(part: string): ShortcutModifier | null {
  switch (part.toUpperCase()) {
    case 'CTRL':
    case 'CONTROL':
      return 'ctrl';
    case 'ALT':
    case 'OPTION':
      return 'alt';
    case 'SHIFT':
      return 'shift';
    case 'SUPER':
    case 'WIN':
    case 'META':
    case 'COMMAND':
    case 'CMD':
      return 'super';
    default:
      return null;
  }
}

/** Display names for one accelerator, one per key chip. */
export function shortcutParts(accelerator: string, os: ShortcutOs = shortcutOs()): string[] {
  return accelerator
    .split('+')
    .map((part) => part.trim())
    .filter((part) => part.length > 0)
    .map((part) => {
      const modifier = modifierOf(part);
      return modifier ? MODIFIER_NAMES[os][modifier] : part;
    });
}

/** Keys that only ever act as modifiers, never the trigger key on their own. */
const MODIFIER_CODES = new Set([
  'ControlLeft',
  'ControlRight',
  'AltLeft',
  'AltRight',
  'ShiftLeft',
  'ShiftRight',
  'MetaLeft',
  'MetaRight',
]);

/**
 * The modifier `event.code` of a key, or `null`. Over Remote Desktop WebView2
 * may report the Windows key as `OSLeft`/`OSRight`, or with no `code` and a
 * `key` of `Meta` or `OS`: all of those are Win (`MetaLeft`/`MetaRight`).
 */
export function modifierCode(event: Pick<KeyboardEvent, 'code' | 'key'>): string | null {
  if (MODIFIER_CODES.has(event.code)) return event.code;
  if (event.code === 'OSLeft') return 'MetaLeft';
  if (event.code === 'OSRight') return 'MetaRight';
  if (event.code === '' && (event.key === 'Meta' || event.key === 'OS')) return 'MetaLeft';
  return null;
}

/** `event.code` values that are not letters, digits or function keys. */
const NAMED_KEYS: Record<string, string> = {
  Space: 'Space',
  Enter: 'Enter',
  Tab: 'Tab',
  Backquote: 'Backquote',
  Minus: 'Minus',
  Equal: 'Equal',
  BracketLeft: 'BracketLeft',
  BracketRight: 'BracketRight',
  Backslash: 'Backslash',
  Semicolon: 'Semicolon',
  Quote: 'Quote',
  Comma: 'Comma',
  Period: 'Period',
  Slash: 'Slash',
  ArrowUp: 'Up',
  ArrowDown: 'Down',
  ArrowLeft: 'Left',
  ArrowRight: 'Right',
  Home: 'Home',
  End: 'End',
  PageUp: 'PageUp',
  PageDown: 'PageDown',
  Insert: 'Insert',
  Delete: 'Delete',
};

function triggerKeyFromCode(code: string): string | null {
  if (/^Key[A-Z]$/.test(code)) return code.slice(3);
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^Numpad[0-9]$/.test(code)) return code.slice(6);
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code;
  return NAMED_KEYS[code] ?? null;
}

export type ShortcutKeyEvent = Pick<KeyboardEvent, 'code' | 'key' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'metaKey'>;

/**
 * A global hotkey with no modifier would swallow that key in every app, so at
 * least one modifier is required. Shift alone is not enough either: Shift+letter
 * is just typing.
 */
export function captureShortcut(event: ShortcutKeyEvent, os: ShortcutOs = shortcutOs()): ShortcutCapture {
  if (modifierCode(event)) {
    return {
      error:
        os === 'windows'
          ? `Press a key, or hold two modifiers (like ${shortcutParts('Ctrl+Super', os).join(' + ')}) and release them.`
          : 'Press a key.',
    };
  }
  const key = triggerKeyFromCode(event.code);
  if (!key) {
    return { error: 'That key cannot be used in a global shortcut. Try a letter, digit, or F-key.' };
  }

  const parts: string[] = [];
  if (event.ctrlKey) parts.push('Ctrl');
  if (event.altKey) parts.push('Alt');
  if (event.shiftKey) parts.push('Shift');
  if (event.metaKey) parts.push('Super');

  if (!(event.ctrlKey || event.altKey || event.metaKey)) {
    return {
      error: `Include ${shortcutParts('Ctrl', os).join()}, ${shortcutParts('Alt', os).join()}, or ${shortcutParts('Super', os).join()} — a shortcut without one would capture that key everywhere.`,
    };
  }

  parts.push(key);
  return { accelerator: parts.join('+') };
}

/**
 * Modifier-only chord, captured when a modifier is RELEASED: turn the set of
 * currently held modifier `event.code`s (e.g. `{"ControlLeft","MetaLeft"}`)
 * into an accelerator like `Ctrl+Super`. Two groups are the floor (a lone
 * modifier would swallow Ctrl or Win everywhere) and Shift alone never
 * counts, mirroring `captureShortcut`.
 */
export function captureModifierChord(heldModifierCodes: Iterable<string>, os: ShortcutOs = shortcutOs()): ShortcutCapture {
  let ctrl = false;
  let alt = false;
  let shift = false;
  let meta = false;
  for (const code of heldModifierCodes) {
    if (code === 'ControlLeft' || code === 'ControlRight') {
      ctrl = true;
    } else if (code === 'AltLeft' || code === 'AltRight') {
      alt = true;
    } else if (code === 'ShiftLeft' || code === 'ShiftRight') {
      shift = true;
    } else if (code === 'MetaLeft' || code === 'MetaRight') {
      meta = true;
    }
  }

  const groups = [ctrl, alt, shift, meta].filter(Boolean).length;
  if (!(ctrl || alt || meta) || groups < 2) {
    return { error: `Hold two modifiers (like ${shortcutParts('Ctrl+Super', os).join(' + ')}), then release.` };
  }

  const parts: string[] = [];
  if (ctrl) parts.push('Ctrl');
  if (alt) parts.push('Alt');
  if (shift) parts.push('Shift');
  if (meta) parts.push('Super');
  return { accelerator: parts.join('+') };
}

export type ShortcutRecorder = {
  /** A key went down; a capture or a refusal, or `null` to keep listening. */
  keyDown(event: ShortcutKeyEvent): ShortcutCapture | null;
  /** A key came up; only a modifier's release can complete a chord. */
  keyUp(event: Pick<KeyboardEvent, 'code' | 'key'>): ShortcutCapture | null;
};

/**
 * The Settings recorder for one capture. A key with modifiers lands on its
 * keydown. Releasing a modifier with no other key pressed in between is a
 * modifier-only chord: captured on Windows (Lite's keyup path), refused
 * elsewhere, where the system cannot hear one.
 */
export function shortcutRecorder(os: ShortcutOs): ShortcutRecorder {
  const held = new Set<string>();
  let otherKey = false;
  return {
    keyDown(event) {
      const modifier = modifierCode(event);
      if (modifier) {
        held.add(modifier);
        return null;
      }
      otherKey = true;
      // A Win key that arrived under another name still counts as held.
      const win = held.has('MetaLeft') || held.has('MetaRight');
      const { code, key, ctrlKey, altKey, shiftKey } = event;
      return captureShortcut({ code, key, ctrlKey, altKey, shiftKey, metaKey: event.metaKey || win }, os);
    },
    keyUp(event) {
      const modifier = modifierCode(event);
      if (!modifier) return null;
      // The set still holds the released key, so the order of release does not matter.
      const captured = os === 'windows' ? captureModifierChord(held, os) : { error: 'That needs a letter, digit, or F-key with it.' };
      const chord = !otherKey;
      held.delete(modifier);
      if (held.size === 0) otherKey = false;
      return chord ? captured : null;
    },
  };
}
