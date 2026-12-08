/* ==================== 首屏 3D 控制台打包 ====================
 * 仅在修改 console.ts 时需要重新打包；产物 ../assets/console3d.js 已提交，官网本身无需构建。
 *   cd site/hero3d && npm i && npm run build
 */
import { build } from 'esbuild'

await build({
  entryPoints: ['entry.ts'],
  outfile: '../assets/console3d.js',
  bundle: true,
  format: 'iife',
  minify: true,
  target: 'es2020',
  legalComments: 'eof',
  banner: { js: '/* AtomCode 首屏 3D 控制台 · 由 site/hero3d/build.mjs 生成，请勿手改 · three.js MIT License */' },
})
