import { registerHooks } from 'node:module';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { resolve as resolvePath } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import ts from 'typescript';

const desktopUiRoot = resolvePath(fileURLToPath(new URL('..', import.meta.url)));
const desktopSrcRoot = resolvePath(desktopUiRoot, 'src');
const uiCoreSrcRoot = resolvePath(desktopUiRoot, '../../../packages/axon-ui-core/src');
const desktopPkgAnchorUrl = pathToFileURL(resolvePath(desktopUiRoot, 'package.json')).href;

function resolveCandidateFile(basePath) {
  for (const suffix of ['', '.ts', '.tsx', '.js', '.mjs', '/index.ts', '/index.tsx']) {
    const candidate = basePath + suffix;
    if (existsSync(candidate) && statSync(candidate).isFile()) {
      return { url: pathToFileURL(candidate).href, shortCircuit: true };
    }
  }
  return null;
}

// 使用项目已有编译器，让 Node 的测试执行真实 TypeScript 模块（覆盖桌面壳与 @axon/ui-core）。
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@axon/ui-core/')) {
      const subpath = specifier.slice('@axon/ui-core/'.length);
      const found = resolveCandidateFile(resolvePath(uiCoreSrcRoot, subpath));
      if (found !== null) return found;
    }

    if (specifier.startsWith('.') && context.parentURL) {
      const parentDir = resolvePath(fileURLToPath(context.parentURL), '..');
      const target = resolvePath(parentDir, specifier);
      const direct = resolveCandidateFile(target);
      if (direct !== null) return direct;

      // 当单测或桌面侧仍按原相对路径引用已迁入 @axon/ui-core 的模块时，回落到共享包目录解析。
      const normTarget = target.replace(/\\/g, '/');
      const normDesktopSrc = desktopSrcRoot.replace(/\\/g, '/');
      if (normTarget.startsWith(`${normDesktopSrc}/`)) {
        const rel = normTarget.slice(normDesktopSrc.length + 1);
        const migrated = resolveCandidateFile(resolvePath(uiCoreSrcRoot, rel));
        if (migrated !== null) return migrated;
      }
    }

    try {
      return nextResolve(specifier, context);
    } catch (error) {
      if (
        !specifier.startsWith('.') &&
        !specifier.startsWith('/') &&
        !specifier.startsWith('node:')
      ) {
        return nextResolve(specifier, { ...context, parentURL: desktopPkgAnchorUrl });
      }
      throw error;
    }
  },
  load(url, context, nextLoad) {
    if (/\.tsx?$/.test(url)) {
      const source = readFileSync(fileURLToPath(url), 'utf8');
      return {
        format: 'module',
        shortCircuit: true,
        source: ts.transpileModule(source, {
          compilerOptions: {
            module: ts.ModuleKind.ESNext,
            target: ts.ScriptTarget.ESNext,
            // 界面组件以 .tsx 落地：这里按 React 17 的自动运行时转译 JSX，测试才能直接渲染组件。
            jsx: ts.JsxEmit.ReactJSX,
          },
        }).outputText,
      };
    }
    return nextLoad(url, context);
  },
});
