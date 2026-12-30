import { readFileSync } from 'node:fs';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

const tlsKeyPath = process.env.TLS_KEY_PATH;
const tlsCertPath = process.env.TLS_CERT_PATH;
const signalingTarget = process.env.SIGNALING_URL ?? 'http://localhost:3001';

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    host: true,
    port: 5173,
    strictPort: true,
    watch: {
      // Never watch Rust/Cargo build artifacts in src-tauri/ (prevents Windows EBUSY lock crashes
      // during `tauri dev` and avoids unnecessary chokidar overhead across target/).
      ignored: ['**/src-tauri/**'],
    },
    https:
      tlsKeyPath && tlsCertPath
        ? {
            key: readFileSync(tlsKeyPath),
            cert: readFileSync(tlsCertPath),
          }
        : undefined,
    proxy: {
      '/ws': {
        target: signalingTarget,
        ws: true,
        changeOrigin: true,
        secure: false,
      },
      '/health': {
        target: signalingTarget,
        changeOrigin: true,
        secure: false,
      },
      '/download': {
        target: signalingTarget,
        changeOrigin: true,
        secure: false,
      },
      '/api': {
        target: signalingTarget,
        changeOrigin: true,
        secure: false,
      },
    },
  },
});
