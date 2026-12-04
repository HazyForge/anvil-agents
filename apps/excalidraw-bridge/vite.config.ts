import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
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
      allow: ["..", "../.."],
    },
  },
});
