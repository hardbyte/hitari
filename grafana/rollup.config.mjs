import { cpSync } from 'node:fs';
import resolve from '@rollup/plugin-node-resolve';
import typescript from '@rollup/plugin-typescript';

// Grafana gives its plugins these, and loads them as AMD modules.
const external = ['react', 'rxjs', '@grafana/data', '@grafana/runtime', '@grafana/ui'];

const plugin = (from, to) => ({
  input: `${from}/module.tsx`,
  external,
  output: { file: `${to}/module.js`, format: 'amd', sourcemap: true, interop: 'auto' },
  plugins: [
    resolve(),
    typescript({ noEmit: false, allowImportingTsExtensions: false, exclude: '**/*.test.ts' }),
    {
      name: 'static-files',
      writeBundle() {
        cpSync(`${from}/plugin.json`, `${to}/plugin.json`);
        cpSync('src/logo.svg', `${to}/logo.svg`);
      },
    },
  ],
});

export default [plugin('src', 'dist'), plugin('src/datasource', 'dist/datasource')];
