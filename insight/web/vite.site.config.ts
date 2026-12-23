import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));

// The marketing site in website/. It has no packages of its own: three comes
// from this folder's node_modules.
export default defineConfig({
  root: here("../../website"),
  cacheDir: here("node_modules/.vite-site"),
  resolve: { alias: { three: here("node_modules/three") } },
  server: { port: 5300, fs: { allow: [here("../../website"), here("node_modules")] } },
  build: { outDir: here("dist"), emptyOutDir: false, chunkSizeWarningLimit: 800 },
});
