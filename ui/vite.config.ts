import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// The SPA is served same-origin by the daemon in production (embedded via
// rust-embed). In dev, point this at the running daemon's API — the default
// [web] listen in examples/config.web.toml is 127.0.0.1:8080.
export default defineConfig({
  plugins: [react()],
  server: {
    proxy: {
      "/api": { target: "http://127.0.0.1:8080", ws: true },
    },
  },
  build: {
    outDir: 'dist',
    sourcemap: false,
  },
})
