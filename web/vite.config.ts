import { readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { brotliCompressSync, constants, gzipSync } from 'node:zlib';
import { defineConfig, type Plugin, type ProxyOptions } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import { BRAND } from './src/brand.ts';

let outDir = 'dist';

// Brotli and gzip copies of each text file over 1 KB, which the server sends to browsers that take
// them, so the bundle crosses the network once at about a third of its size.
const precompress: Plugin = {
  name: 'precompress',
  apply: 'build',
  closeBundle() {
    const walk = (dir: string): string[] => readdirSync(dir).flatMap((f) => (statSync(join(dir, f)).isDirectory() ? walk(join(dir, f)) : [join(dir, f)]));
    for (const file of walk(fileURLToPath(new URL(`./${outDir}`, import.meta.url)))) {
      if (!/\.(js|css|html|svg|json)$/.test(file) || statSync(file).size < 1024) continue;
      const data = readFileSync(file);
      writeFileSync(`${file}.br`, brotliCompressSync(data, { params: { [constants.BROTLI_PARAM_QUALITY]: 11 } }));
      writeFileSync(`${file}.gz`, gzipSync(data, { level: 9 }));
    }
  },
};

const target = new URL(process.env.API_URL ?? 'http://127.0.0.1:7340').origin;

// The server rejects requests whose Host or Origin isn't its own (DNS-rebinding protection),
// so the proxy presents both as the server's.
const toServer: ProxyOptions = {
  target,
  changeOrigin: true,
  configure: (proxy) => {
    proxy.on('proxyReq', (req) => {
      if (req.getHeader('origin')) req.setHeader('origin', target);
    });
  },
};
const proxy = { '/api': toServer, '/healthz': toServer };

// The server's policy for the UI, so `vite preview` catches anything production would block.
const CSP = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

export default defineConfig({
  plugins: [
    react(),
    tailwindcss(),
    { name: 'brand', transformIndexHtml: (html) => html.replace('%BRAND%', BRAND) },
    precompress,
  ],
  resolve: {
    alias: [
      // Radix imports react-remove-scroll, which this app never renders; src/lib/no-remove-scroll.ts says why.
      { find: /^react-remove-scroll$/, replacement: fileURLToPath(new URL('./src/lib/no-remove-scroll.ts', import.meta.url)) },
    ],
  },
  server: { proxy },
  preview: { proxy, headers: { 'content-security-policy': CSP } },
  build: { outDir, emptyOutDir: true },
});
