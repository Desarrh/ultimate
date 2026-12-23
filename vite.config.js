import { defineConfig } from 'vite';

/** Fontsource also lists every font as .woff, for browsers older than WebView2: useless weight in the exe. */
const onlyWoff2 = { name: 'only-woff2', enforce: 'pre', transform: (css, id) => (/@fontsource.*\.css/.test(id) ? css.replace(/,\s*url\([^)]*\.woff\)\s*format\(['"]woff['"]\)/g, '') : null) };

export default defineConfig({
  plugins: [onlyWoff2],
  clearScreen: false,
  server: { port: 1420, strictPort: true, watch: { ignored: ['**/src-tauri/**'] } },
  build: { target: 'es2021', outDir: 'dist', emptyOutDir: true },
});
