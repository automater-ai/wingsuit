// SPDX-License-Identifier: MPL-2.0
import { readdirSync, readFileSync } from 'node:fs';
import { expect, it } from 'vitest';

// Tauri reads a monitor's numbers on a worker thread. On Linux that closes Mini now and
// then, so the page asks Mini itself, which reads them where it is safe (monitors.rs).
it('asks Mini for its monitor, never Tauri', () => {
  const src = new URL('./', import.meta.url);
  const askers = readdirSync(src, { recursive: true, encoding: 'utf8' })
    .filter(file => file.endsWith('.ts') && !file.endsWith('.test.ts'))
    .filter(file => /\b(currentMonitor|primaryMonitor|availableMonitors|monitorFromPoint)\b/.test(readFileSync(new URL(file.replaceAll('\\', '/'), src), 'utf8')));
  expect(askers).toEqual([]);
  expect(readFileSync(new URL('./main.ts', src), 'utf8')).toContain("call('mini_bar_monitor')");
});
