import path from 'node:path';
import { ESLint } from 'eslint';

const uiRoot = path.resolve(import.meta.dirname, '..');
const repoRoot = path.resolve(uiRoot, '../../..');

const eslint = new ESLint({
  cwd: repoRoot,
  overrideConfigFile: path.join(uiRoot, 'eslint.config.js'),
});

const results = await eslint.lintFiles([
  'crates/axon-desktop/ui/src',
  'packages/axon-ui-core/src',
]);
const formatter = await eslint.loadFormatter('stylish');
const output = await formatter.format(results);
if (output.trim().length > 0) {
  console.log(output);
}

const hasErrors = results.some((item) => item.errorCount > 0 || item.fatalErrorCount > 0);
if (hasErrors) {
  process.exitCode = 1;
}
