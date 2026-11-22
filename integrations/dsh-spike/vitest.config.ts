import tsconfigPaths from 'vite-tsconfig-paths'
import { defineConfig } from 'vitest/config'
import { standardDecoratorPlugin } from '../../vitest.shared.ts'

export default defineConfig({
  root: new URL('../..', import.meta.url).pathname,
  plugins: [standardDecoratorPlugin(), tsconfigPaths({ loose: true, projects: ['./tsconfig.base.json'] })],
  test: {
    include: ['tmp/atomcode-spike/**/*.spec.ts'],
    testTimeout: 20000,
  },
})
