// SPDX-License-Identifier: MPL-2.0
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { updateChildren } from './dom-patch';

/** The few DOM calls the patcher makes: Mini's tests run without a browser. */
class FakeElement {
  nodeName = 'BUTTON';
  nodeValue = null;
  id = '';
  classList = { contains: () => false };
  childNodes: FakeElement[] = [];
  parent: FakeElement | null = null;
  constructor(readonly dataset: Record<string, string> = {}, children: FakeElement[] = []) {
    children.forEach((child) => this.insertBefore(child, null));
  }
  get firstChild(): FakeElement | null { return this.childNodes[0] ?? null; }
  get nextSibling(): FakeElement | null {
    const siblings = this.parent?.childNodes ?? [];
    return siblings[siblings.indexOf(this) + 1] ?? null;
  }
  removeChild(child: FakeElement): void { this.childNodes.splice(this.childNodes.indexOf(child), 1); }
  insertBefore(child: FakeElement, before: FakeElement | null): void {
    child.parent?.removeChild(child);
    this.childNodes.splice(before ? this.childNodes.indexOf(before) : this.childNodes.length, 0, child);
    child.parent = this;
  }
  cloneNode(): FakeElement { return new FakeElement({ ...this.dataset }, this.childNodes.map((child) => child.cloneNode())); }
  get attributes(): { name: string; value: string }[] {
    return Object.entries(this.dataset).map(([name, value]) => ({ name, value }));
  }
  getAttributeNames(): string[] { return Object.keys(this.dataset); }
  hasAttribute(name: string): boolean { return name in this.dataset; }
  getAttribute(name: string): string | null { return this.dataset[name] ?? null; }
  setAttribute(name: string, value: string): void { this.dataset[name] = value; }
  removeAttribute(name: string): void { delete this.dataset[name]; }
}

const patch = (mounted: FakeElement, next: FakeElement[]): void =>
  updateChildren(mounted as unknown as Node, new FakeElement({}, next) as unknown as Node);
const hits = (count: number): FakeElement[] =>
  Array.from({ length: count }, (_, index) => new FakeElement({ action: 'bar-search-select', index: String(index) }));
const shown = (list: FakeElement): string[] => list.childNodes.map((row) => row.dataset.index ?? row.dataset.key);

describe('updateChildren', () => {
  beforeAll(() => {
    vi.stubGlobal('Element', FakeElement);
    vi.stubGlobal('HTMLElement', FakeElement);
    for (const name of ['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement']) vi.stubGlobal(name, class {});
  });
  afterAll(() => vi.unstubAllGlobals());

  it('shows every hit when an open result list grows, not only the last one', () => {
    const list = new FakeElement({}, hits(1));
    patch(list, hits(4));
    expect(shown(list)).toEqual(['0', '1', '2', '3']);
    patch(list, hits(2));
    expect(shown(list)).toEqual(['0', '1']);
  });

  it('keeps a mounted control when something new appears before it', () => {
    const field = new FakeElement({ action: 'type', key: 'field' });
    const form = new FakeElement({}, [new FakeElement({ action: 'open', key: 'old' }), field]);
    patch(form, [new FakeElement({ action: 'open', key: 'new' }), new FakeElement({ action: 'type', key: 'field' })]);
    expect(shown(form)).toEqual(['new', 'field']);
    expect(form.childNodes[1]).toBe(field);
  });
});
