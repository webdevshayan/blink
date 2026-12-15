import react from "@vitejs/plugin-react";
import { resolve } from "path";
import { defineConfig } from "vite";

// Two entry points: the hidden `main` window and the fullscreen transparent
// `overlay` window that hosts the Orb + annotation canvas (spec §6.1/6.2).
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { strictPort: true },
  build: {
    rollupOptions: {
      input: {
        main: resolve(__dirname, "index.html"),
        overlay: resolve(__dirname, "overlay.html"),
      },
    },
  },
});
