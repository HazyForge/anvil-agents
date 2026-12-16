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
  define: {
    "process.env.IS_PREACT": JSON.stringify("false"),
  },
  optimizeDeps: {
    exclude: ["./src/wasm-pkg/anvil_iso.js"],
  },
  server: {
    host: "127.0.0.1",
    port: 5177,
    fs: {
      allow: ["..", "../..", anvilUiRoot],
    },
  },
});
