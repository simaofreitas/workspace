import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig, type Plugin } from 'vite';

// The pipeline's own Today components, drawn in super.engineering. They are read from a product-pipeline checkout
// (PIPELINE, else the one beside this repository), so the page stays the console's page.
const here = path.dirname(fileURLToPath(import.meta.url));
// The real path, since Vite names imported files by theirs (a temporary folder is behind /var -> /private/var).
const pipeline = fs.realpathSync(path.resolve(process.env.PIPELINE ?? path.join(here, '../../../product-pipeline')));
const web = path.join(pipeline, 'web/src');

// The console's Tailwind entry names Tailwind by package, which only resolves from here, and Tailwind must read the
// console's components for their classes: so a copy of it lives here, pointed at them.
fs.mkdirSync(path.join(here, 'src/generated'), { recursive: true });
fs.writeFileSync(
  path.join(here, 'src/generated/tailwind.css'),
  `${fs.readFileSync(path.join(web, 'tailwind.css'), 'utf8')}\n@source ${JSON.stringify(web)};\n@source "..";\n`
);

// What the console's files need from outside this build: its packages come from here, and its router, which loads every
// page, gives way to links that open the console in the browser.
function fromThePipeline(): Plugin {
  const router = path.join(web, 'router');
  return {
    name: 'from-the-pipeline',
    enforce: 'pre',
    async resolveId(source, importer, options) {
      if (!importer?.startsWith(pipeline)) return null;
      if (source.startsWith('.') && path.resolve(path.dirname(importer), source) === router) {
        return path.join(here, 'src/router.tsx');
      }
      if (source === '@tanstack/react-router') return path.join(here, 'src/react-router.ts');
      if (source.startsWith('.') || source.startsWith('/') || source.startsWith('\0')) return null;
      return this.resolve(source, path.join(here, 'src/main.tsx'), { ...options, skipSelf: true });
    },
  };
}

export default defineConfig({
  base: './',
  resolve: { alias: { '@pipeline': web, '@tokens': path.join(pipeline, 'src/product_pipeline/templates/console/tokens.css') } },
  plugins: [fromThePipeline(), react(), tailwindcss()],
  server: { fs: { allow: [here, pipeline] } },
  // One classic script and one stylesheet beside index.html, as Super's own HTML extensions load them: its private origin
  // refuses the module scripts and asset folder a usual Vite build makes.
  define: { 'process.env.NODE_ENV': JSON.stringify('production') },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    assetsInlineLimit: 0,
    lib: { entry: path.join(here, 'src/main.tsx'), formats: ['iife'], name: 'Workbench', fileName: () => 'app.js', cssFileName: 'app' },
  },
});
