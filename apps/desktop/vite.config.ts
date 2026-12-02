import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri serves the built files from dist/ and, in dev, loads this server.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  base: "./",
  server: { port: 5173, strictPort: true },
  build: { target: "safari16", outDir: "dist" },
});
