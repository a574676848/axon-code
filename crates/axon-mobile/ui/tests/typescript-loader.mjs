import { registerHooks } from 'node:module';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { resolve as resolvePath } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import ts from 'typescript';

const mobileUiRoot = resolvePath(fileURLToPath(new URL('..', import.meta.url)));
const uiCoreSrcRoot = resolvePath(mobileUiRoot, '../../../packages/axon-ui-core/src');
const mobilePkgAnchorUrl = pathToFileURL(resolvePath(mobileUiRoot, 'package.json')).href;

function resolveCandidateFile(basePath) {
  for (const suffix of ['', '.ts', '.tsx', '.js', '.mjs', '/index.ts', '/index.tsx']) {
    const candidate = basePath + suffix;
    if (existsSync(candidate) && statSync(candidate).isFile()) {
      return { url: pathToFileURL(candidate).href, shortCircuit: true };
    }
  }
  return null;
}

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
    }

    try {
      return nextResolve(specifier, context);
    } catch (error) {
      if (
        !specifier.startsWith('.') &&
        !specifier.startsWith('/') &&
        !specifier.startsWith('node:')
      ) {
        return nextResolve(specifier, { ...context, parentURL: mobilePkgAnchorUrl });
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
            jsx: ts.JsxEmit.ReactJSX,
          },
        }).outputText,
      };
    }
    return nextLoad(url, context);
  },
});
