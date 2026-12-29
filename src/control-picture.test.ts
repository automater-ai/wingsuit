// SPDX-License-Identifier: MPL-2.0
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { controlPicture } from './control-picture';

/** The drawer, with a host that hands out a picture only when told to. */
function drawer() {
  const asked: { come: (frame: string) => void; fail: (why: string) => void }[] = [];
  const put = vi.fn();
  const take = () => new Promise<string>((come, fail) => asked.push({ come, fail }));
  return { ...controlPicture(take, put), asked, put };
}
const wait = (ms: number) => vi.advanceTimersByTimeAsync(ms);

describe('the picture of what Control works in', () => {
  beforeEach(() => vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] }));
  afterEach(() => vi.useRealTimers());

  it('comes at once, then again and again', async () => {
    const { follow, asked, put } = drawer();
    expect(follow('browser')).toBe(true);
    asked[0].come('one');
    await wait(0);
    expect(put).toHaveBeenLastCalledWith('one', null);
    await wait(2_000);
    asked[1].come('two');
    await wait(0);
    expect(put).toHaveBeenLastCalledWith('two', null);
    expect(follow('browser')).toBe(false);
  });

  it('is never asked for twice, and a slow computer gets a rest', async () => {
    const { asked, follow } = drawer();
    follow('browser');
    await wait(3_000);
    expect(asked).toHaveLength(1);
    asked[0].come('one');
    await wait(11_000);
    expect(asked).toHaveLength(1);
    await wait(1_000);
    expect(asked).toHaveLength(2);
  });

  it('is not of what Control worked in before', async () => {
    const { follow, asked, put } = drawer();
    follow('browser');
    expect(follow('letter')).toBe(true);
    expect(asked).toHaveLength(1);
    asked[0].come('browser');
    await wait(0);
    expect(put).not.toHaveBeenCalled();
    asked[1].come('letter');
    await wait(0);
    expect(put.mock.calls).toEqual([['letter', null]]);
  });

  it('comes no more often after a change', async () => {
    const { follow, asked } = drawer();
    follow('browser');
    asked[0].come('one');
    await wait(1_000);
    follow('letter');
    asked[1].come('two');
    await wait(1_999);
    expect(asked).toHaveLength(2);
    await wait(1);
    expect(asked).toHaveLength(3);
  });

  it('is not taken while the drawer is closed', async () => {
    const { follow, asked, put } = drawer();
    follow('browser');
    asked[0].come('one');
    await wait(0);
    follow(null);
    await wait(60_000);
    expect(asked).toHaveLength(1);
    follow('browser');
    follow(null);
    asked[1].come('late');
    await wait(60_000);
    expect(asked).toHaveLength(2);
    expect(put).toHaveBeenCalledTimes(1);
  });

  it('says why there is none, and is asked for again', async () => {
    const { follow, asked, put } = drawer();
    follow('browser');
    asked[0].fail('wingsuit_no_app_yet');
    await wait(2_000);
    expect(put).toHaveBeenLastCalledWith(null, 'wingsuit_no_app_yet');
    expect(asked).toHaveLength(2);
  });
});
