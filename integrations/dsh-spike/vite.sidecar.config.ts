// Build in the pinned DSH source checkout, beside the Vitest spike config.
import { readFileSync } from 'node:fs'
import { defineConfig } from 'vite'
import tsconfigPaths from 'vite-tsconfig-paths'
import { standardDecoratorPlugin } from '../../vitest.shared.ts'

export default defineConfig({
  plugins: [{
    name: 'preserve-dsh-attribution-manifest',
    generateBundle() {
      const manifest = readFileSync('packages/llm/llm/package.json', 'utf8')
      this.emitFile({ type: 'asset', fileName: 'package.json', source: manifest })
    },
  }, standardDecoratorPlugin(), tsconfigPaths({ loose: true, projects: ['./tsconfig.base.json'] })],
  ssr: { noExternal: true },
  build: {
    target: 'node24',
    ssr: 'tmp/atomcode-spike/sidecar/main.mjs',
    outDir: 'tmp/atomcode-spike/dist',
    rollupOptions: { output: { entryFileNames: 'lib/main.mjs', codeSplitting: false } },
  },
})
