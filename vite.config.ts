import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const host = process.env.TAURI_DEV_HOST;

export default defineConfig(async () => ({
  plugins: [react(), tailwindcss()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      ignored: ["**/src-tauri/**", "**/Release/**", "**/.cache/**", "**/assets_raw/**"],
    },
  },
  esbuild: {
    legalComments: "none",
  },
  build: {
    target: "es2021",
    sourcemap: false,
    chunkSizeWarningLimit: 1200,
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (id.includes("node_modules")) {
            if (id.includes("pdfjs-dist")) return "office-pdf-viewer";
            if (
              id.includes("@tiptap") ||
              id.includes("prosemirror") ||
              id.includes("docx-preview") ||
              id.includes("/docx/") ||
              id.includes("mammoth") ||
              id.includes("jszip")
            ) {
              return "office-word-studio";
            }
            if (id.includes("framer-motion")) return "motion";
            if (id.includes("lucide-react")) return "icons";
            if (id.includes("react-dom") || id.includes("/react/")) return "react-vendor";
          }
          return undefined;
        },
      },
    },
  },
}));
