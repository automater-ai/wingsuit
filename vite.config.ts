// SPDX-License-Identifier: MPL-2.0
import { resolve } from 'node:path';
import { defineConfig } from 'vite';

// Tauri expects a fixed dev port (tauri.conf.json `devUrl`).
export default defineConfig({
  clearScreen: false,
  server: { host: '127.0.0.1', port: 1440, strictPort: true },
  build: {
    target: 'es2022',
    outDir: 'dist',
    emptyOutDir: true,
    rollupOptions: {
      input: {
        main: resolve(__dirname, 'index.html'),
        overlay: resolve(__dirname, 'overlay.html'),
      },
    },
  },
});
