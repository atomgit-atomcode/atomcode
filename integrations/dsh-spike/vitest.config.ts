import { fileURLToPath } from 'node:url'
import tsconfigPaths from 'vite-tsconfig-paths'
import { defineConfig } from 'vitest/config'
import { standardDecoratorPlugin } from '../../vitest.shared.ts'

export default defineConfig({
  root: fileURLToPath(new URL('../..', import.meta.url)),
  plugins: [standardDecoratorPlugin(), tsconfigPaths({ loose: true, projects: ['./tsconfig.base.json'] })],
  test: {
    include: ['tmp/atomcode-spike/**/*.spec.ts'],
    testTimeout: 20000,
  },
})
