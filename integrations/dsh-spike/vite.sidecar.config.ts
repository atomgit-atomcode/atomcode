// Build in the pinned DSH source checkout, beside the Vitest spike config.
import { readFileSync } from 'node:fs'
import { defineConfig } from 'vite'
import tsconfigPaths from 'vite-tsconfig-paths'
import { standardDecoratorPlugin } from '../../vitest.shared.ts'

export default defineConfig(({ mode }) => ({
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
    emptyOutDir: mode !== 'manager',
    ssr: mode === 'instructions-test-plugin' ? 'packages/context/agent-instructions/src/index.ts' : mode === 'drive-test-plugin' ? 'packages/goal/command-goal/src/index.ts' : mode === 'manager' ? 'tmp/atomcode-spike/sidecar/manage.mjs' : mode === 'approval-test' ? 'tmp/atomcode-spike/approval-entry.ts' : 'tmp/atomcode-spike/sidecar/main.mjs',
    outDir: mode === 'instructions-test-plugin' ? 'tmp/atomcode-spike/dist-instructions-plugin' : mode === 'drive-test-plugin' ? 'tmp/atomcode-spike/dist-drive-plugin' : mode === 'approval-test' ? 'tmp/atomcode-spike/dist-approval' : 'tmp/atomcode-spike/dist',
    rollupOptions: { output: { entryFileNames: mode === 'manager' ? 'lib/manage.mjs' : 'lib/main.mjs', codeSplitting: false } },
  },
}))
