// SPDX-License-Identifier: MPL-2.0
// The picture in the Control drawer: there as long as the drawer is open, and always of what
// Control works in right now. What it works in can change while a picture is on its way.

export interface ControlPicture {
  /** What Control works in, `null` while the drawer is closed. True when that changed, and the picture so far has to go. */
  follow(shows: string | null): boolean;
}

/** `put` gets each picture, or why there is none. */
export function controlPicture<Frame>(
  take: () => Promise<Frame>,
  put: (frame: Frame | null, why: string | null) => void,
): ControlPicture {
  let shows: string | null = null;
  let comes = false;
  let timer: ReturnType<typeof setTimeout> | undefined;

  async function next(): Promise<void> {
    clearTimeout(timer);
    // One at a time: on a slow computer, each new request would overtake the picture on its way.
    if (comes || shows === null) return;
    comes = true;
    const [asked, began] = [shows, performance.now()];
    let [frame, why]: [Frame | null, string | null] = [null, null];
    try {
      frame = await take();
    } catch (error) {
      why = String(error);
    }
    comes = false;
    if (shows !== asked) return next();
    timer = setTimeout(() => void next(), Math.max(2_000, (performance.now() - began) * 4));
    put(frame, why);
  }

  return {
    follow(now) {
      if (now === shows) return false;
      shows = now;
      void next();
      return true;
    },
  };
}
