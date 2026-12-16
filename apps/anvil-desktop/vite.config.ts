import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

const anvilUiEntry = fileURLToPath(new URL("../../packages/anvil-ui/src/index.ts", import.meta.url));
const anvilUiRoot = fileURLToPath(new URL("../../packages/anvil-ui/src", import.meta.url));
const localReact = fileURLToPath(new URL("./node_modules/react", import.meta.url));

export default defineConfig({
  plugins: [react()],
  resolve: {
    dedupe: ["react", "react-dom"],
    alias: {
      "@anvil/ui": anvilUiEntry,
      react: localReact,
    },
  },
  clearScreen: false,
  server: {
    host: "127.0.0.1",
    port: 1420,
    strictPort: true,
    fs: {
      allow: ["..", "../..", anvilUiRoot],
    },
  },
  envPrefix: ["VITE_", "TAURI_ENV_"],
  build: {
    target: process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome105" : "safari15",
    minify: !process.env.TAURI_ENV_DEBUG ? "esbuild" : false,
    sourcemap: Boolean(process.env.TAURI_ENV_DEBUG),
  },
});
