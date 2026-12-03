import path from 'node:path';
import { createRequire } from 'node:module';
import { defineConfig, type Plugin } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

const mobileUiRoot = import.meta.dirname;
const uiCoreSrcRoot = path.resolve(mobileUiRoot, '../../../packages/axon-ui-core/src');
const mobilePkgAnchor = path.join(mobileUiRoot, 'package.json');
const require = createRequire(mobilePkgAnchor);

/**
 * 解析来自共享包 `@axon/ui-core` 的第三方包依赖，避免因 `packages/axon-ui-core`
 * 下无独立 `node_modules` 而触发导入解析失败，同时不新增冗余依赖。
 */
function sharedCoreModuleResolutionPlugin(): Plugin {
  const normalizedCoreRoot = path.normalize(uiCoreSrcRoot);
  return {
    name: 'axon-shared-core-module-resolution',
    async resolveId(source, importer, options) {
      if (
        importer === undefined ||
        source.startsWith('.') ||
        source.startsWith('/') ||
        source.startsWith('\0') ||
        source.startsWith('@axon/ui-core')
      ) {
        return null;
      }
      const normalizedImporter = path.normalize(importer.split('?', 1)[0]);
      if (!normalizedImporter.startsWith(normalizedCoreRoot)) {
        return null;
      }
      const resolved = await this.resolve(source, mobilePkgAnchor, {
        ...options,
        skipSelf: true,
      });
      if (resolved !== null) return resolved;
      try {
        return require.resolve(source);
      } catch {
        return null;
      }
    },
  };
}

export default defineConfig({
  base: './',
  plugins: [
    sharedCoreModuleResolutionPlugin(),
    react(),
    tailwindcss(),
  ],
  resolve: {
    alias: {
      '@axon/ui-core': uiCoreSrcRoot,
    },
  },
  server: {
    port: 1421,
    strictPort: true,
    fs: {
      allow: [path.resolve(mobileUiRoot, '../../..')],
    },
  },
  build: {
    target: 'esnext',
    outDir: 'dist',
    emptyOutDir: true,
  },
});
