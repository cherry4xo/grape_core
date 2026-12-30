import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import path from 'path';

const port = parseInt(process.env.VITE_PORT ?? '5173');
const isBrowserMode = !!process.env.BROWSER_MODE;

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port,
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**'],
    },
  },
  build: {
    target: 'esnext',
    outDir: 'dist',
  },
  resolve: isBrowserMode
    ? {
        alias: {
          '@tauri-apps/api/core': path.resolve(__dirname, 'src/dev/tauri-mock-core.ts'),
          '@tauri-apps/api/event': path.resolve(__dirname, 'src/dev/tauri-mock-event.ts'),
          '@tauri-apps/plugin-dialog': path.resolve(__dirname, 'src/dev/tauri-mock-dialog.ts'),
        },
      }
    : undefined,
});
