import path from "node:path";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig, loadEnv, type Plugin } from "vite";
import { paletteCss, paletteScript } from "../src/lib/palettes";

const root = import.meta.dirname;
const src = path.resolve(root, "../src");
const env = loadEnv("development", path.resolve(root, ".."), "SERVE_DEV_");

/** next-themes sets this only once React runs, which would flash the light theme first. */
const themeScript = `try{var t=localStorage.getItem("serve-theme");if(t!=="light"&&t!=="dark")t=matchMedia("(prefers-color-scheme: dark)").matches?"dark":"light";document.documentElement.dataset.theme=t;document.documentElement.style.colorScheme=t}catch(e){}`;

/** The chosen theme and colours apply before the first paint, so their script and styles are in the page itself. */
function palette(): Plugin {
  return {
    name: "serve:palette",
    transformIndexHtml: {
      order: "pre",
      handler: (html) => html.replace("<!--palette-->", () => `<script>${themeScript}${paletteScript}</script>\n    <style>${paletteCss}</style>`),
    },
  };
}

export default defineConfig({
  root,
  publicDir: path.resolve(root, "../public"),
  plugins: [palette(), react(), tailwindcss()],
  resolve: { alias: [{ find: /^@\//, replacement: `${src}/` }] },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "es2022",
    // The dashboard, and the public status pages.
    rollupOptions: { input: [path.resolve(root, "index.html"), path.resolve(root, "status.html")] },
  },
  // `pnpm dev`: the dashboard with live reload. Everything else comes from the server (`pnpm dev:server`).
  server: {
    port: 3000,
    strictPort: true,
    host: true,
    // Other names it is opened with, such as the dashboard domain.
    allowedHosts: env.SERVE_DEV_ORIGINS?.split(",").map((name) => name.trim()) ?? [],
    proxy: Object.fromEntries(["/api", "/schema"].map((at) => [at, { target: "http://127.0.0.1:3001", changeOrigin: false, xfwd: true }])),
  },
});
