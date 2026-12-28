// SPDX-License-Identifier: MPL-2.0
// Patches a freshly rendered page into the mounted one.

/** Keep controls mounted across state and clock ticks. A live editor keeps its
 * selection, undo stack and IME composition as surrounding content updates. */
export function renderKey(node: Node): string | null {
  if (!(node instanceof HTMLElement)) return null;
  const { renderKey, action, key, tab, take, value, line, path } = node.dataset;
  if (renderKey || node.id) return renderKey ?? node.id;
  return action ? [action, key, tab, take, value, line, path].join(' ') : null;
}

export function matches(node: Node, next: Node): boolean {
  return node.nodeName === next.nodeName && renderKey(node) === renderKey(next);
}

/** Mark the boxes that hide a part of their text. Only the drawn page knows which ones do. */
export function markCutText(root: ParentNode): void {
  for (const box of root.querySelectorAll<HTMLElement>('.ask-text')) {
    box.toggleAttribute('data-cut', box.scrollHeight > box.clientHeight + 1);
  }
}

export function updateChildren(parent: Node, next: Node): void {
  let current = parent.firstChild;
  for (const desired of Array.from(next.childNodes)) {
    if (!current || !matches(current, desired)) {
      // Only the nodes still ahead are free: rows that share a key sit before `current` once placed.
      let ahead = renderKey(desired) ? current?.nextSibling ?? null : null;
      while (ahead && !matches(ahead, desired)) ahead = ahead.nextSibling;
      if (ahead) {
        parent.insertBefore(ahead, current);
        current = ahead;
      } else {
        parent.insertBefore(desired.cloneNode(true), current);
        continue;
      }
    }
    if (current instanceof Element && desired instanceof Element) {
      for (const name of current.getAttributeNames()) {
        if (!desired.hasAttribute(name)) current.removeAttribute(name);
      }
      for (const { name, value } of desired.attributes) {
        if (current instanceof HTMLInputElement && name === 'value' && current === document.activeElement) continue;
        if (current.getAttribute(name) !== value) current.setAttribute(name, value);
      }
      // Value changes for mounted editors are explicit actions, never a render side effect.
      if (!(current instanceof HTMLTextAreaElement) && !current.classList.contains('note-measure')) updateChildren(current, desired);
      if (current instanceof HTMLSelectElement && desired instanceof HTMLSelectElement && current.value !== desired.value) {
        current.value = desired.value;
      }
      if (current instanceof HTMLInputElement && desired instanceof HTMLInputElement && current !== document.activeElement && !desired.hasAttribute('data-hosted-input') && current.value !== desired.value) {
        current.value = desired.value;
      }
    } else if (current.nodeValue !== desired.nodeValue) {
      current.nodeValue = desired.nodeValue;
    }
    current = current.nextSibling;
  }
  while (current) {
    const stale = current;
    current = current.nextSibling;
    parent.removeChild(stale);
  }
}
