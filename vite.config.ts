import { defineConfig } from "vite";

// The desktop shell serves these files from disk; nothing is loaded remotely.
// The same bundle, built without TAURI_ENV_PLATFORM, is the browser demo
// (GitHub Pages): relative asset paths and the frozen fixtures in public/.
const desktopBuild = Boolean(process.env.TAURI_ENV_PLATFORM);

export default defineConfig({
  clearScreen: false,
  base: "./",
  // The frozen demonstration fixtures only serve the browser preview; keep the
  // ~7 MB out of the desktop installer where the Rust backend answers every call.
  publicDir: desktopBuild ? false : "public",
  server: { port: 5173, strictPort: true },
  build: {
    target: "es2022",
    // Bundle everything: the privileged webview must not fetch code at runtime.
    assetsInlineLimit: 0,
    // Hidden maps keep stack traces decodable locally without shipping the map
    // reference in the bundle; the desktop build omits them entirely.
    sourcemap: desktopBuild ? false : "hidden",
    outDir: "dist",
    emptyOutDir: true,
  },
});
