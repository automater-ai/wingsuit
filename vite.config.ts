// SPDX-License-Identifier: MPL-2.0
import { defineConfig } from 'vite';

// Tauri expects a fixed dev port (tauri.conf.json `devUrl`).
export default defineConfig({
  clearScreen: false,
  server: { host: '127.0.0.1', port: 1440, strictPort: true },
  build: { target: 'es2022', outDir: 'dist', emptyOutDir: true },
});
