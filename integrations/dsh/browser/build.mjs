// Build the browser portion of a pinned DSH runtime alongside its Node bundle.
import {execFileSync} from 'node:child_process'
import {realpathSync} from 'node:fs'
import {createRequire} from 'node:module'
import {mkdir,writeFile} from 'node:fs/promises'
import {join} from 'node:path'
import {fileURLToPath,pathToFileURL} from 'node:url'

const [source,destination] = process.argv.slice(2)
if (!source || !destination) throw Error('Usage: node build.mjs DSH_SOURCE OUTPUT_DIRECTORY')
// esbuild reports canonical importer paths, including for macOS TMPDIR symlinks.
const dsh = realpathSync(source)
const require = createRequire(join(dsh,'package.json'))
const deps = join(dsh,'node_modules/.pnpm/node_modules')
const {build} = require(require.resolve('esbuild',{paths:[deps]}))
const client = join(dsh,'packages/client')
// Resolve the shell's platform modules from the locked DSH workspace so plugin
// factories and the renderer receive the same React, Cordis and UI libraries.
const web = join(client,'web')
const {PLATFORM_MODULES,STATIC_MODULE_MANIFEST_EXPORT} = await import(pathToFileURL(join(web,'src/platform.ts')).href)
const platformSource = PLATFORM_MODULES.map((id,i) =>
  `import * as lib${i} from ${JSON.stringify(id)}`).join('\n') +
  '\nconst entries = [' + PLATFORM_MODULES.map((id,i) => `[${JSON.stringify(id)},lib${i}]`).join(',') + ']\n' +
  (STATIC_MODULE_MANIFEST_EXPORT
    ? 'export default entries.map(([id,exports]) => ({id,factory:() => exports}))'
    : 'export default Object.fromEntries(entries)')
// Generate from the same Host declarations that were locked for the sidecar.
const commandDescriptor = execFileSync(process.execPath,['--import','tsx','--input-type=module','-e',`
  import { WorkspaceTypertGenerator } from './packages/typert/generator/src/workspace.ts'
  const [artifact] = new WorkspaceTypertGenerator(process.cwd()).generate(['@deepseek-ai/dsh-commands'], ['host'])
  process.stdout.write(artifact.remote.js)
`],{cwd:dsh,encoding:'utf8'})
let shortcutStorageLinked = false
const result = await build({
  entryPoints:[fileURLToPath(new URL('./tool-card.mjs',import.meta.url))],
  absWorkingDir:dsh, tsconfig:join(dsh,'tsconfig.base.json'),
  nodePaths:[join(client,'web/node_modules'),deps], bundle:true, write:false, minify:true,
  format:'iife',platform:'browser',target:'es2022',jsx:'automatic',
  define:{'process.env.NODE_ENV':'"production"'},outfile:'tool-card.js',
  loader:{'.woff2':'dataurl','.woff':'dataurl','.ttf':'dataurl'},
  plugins:[{name:'dsh-platform',setup(plugin) {
    plugin.onResolve({filter:/^\.\/storage\.ts$/},args => {
      if (args.importer === join(client,'shortcuts/src/client/index.ts')) {
        shortcutStorageLinked = true
        return {path:fileURLToPath(new URL('./shortcut-storage.mjs',import.meta.url))}
      }
    })
    plugin.onResolve({filter:/^atomcode-dsh-command-descriptor$/},() => ({path:'commands',namespace:'dsh-descriptor'}))
    plugin.onLoad({filter:/.*/,namespace:'dsh-descriptor'},() => ({contents:commandDescriptor,resolveDir:dsh}))
    plugin.onResolve({filter:/^atomcode-dsh-platform$/},() => ({path:'modules',namespace:'dsh-platform'}))
    plugin.onLoad({filter:/.*/,namespace:'dsh-platform'},() => ({contents:platformSource,resolveDir:web}))
  }}],
  alias:{
    'dsh-shortcut-persistence':join(client,'shortcuts/src/persistence.ts'),
    'dsh-browser-shortcuts':join(client,'shortcuts/src/client/index.ts'),
    'dsh-browser-locale':join(client,'locale/src/client/index.ts'),
    'dsh-common-dictionaries':join(client,'locale/src/locales/index.ts'),
    'dsh-settings-dictionaries':join(client,'locale/src/locales/settings.ts'),
    'dsh-sidebar-tab-registry':join(client,'ui-sidebar-right/src/client/tab-registry.ts'),
    'dsh-sidebar-address':join(client,'ui-sidebar-right/src/client/contract/seed.ts'),
    'dsh-card-disclosure':join(client,'ui-chat/src/client/chat/use-disclosure.ts'),
    'dsh-card-assembler':join(client,'ui-conversation/src/client/conversation/assembler.ts'),
    'dsh-chat-snapshot':join(client,'ui-chat/src/client/conversation-nodes/chat-snapshot-builder.ts'),
    'dsh-client-sessions':join(dsh,'packages/api/session-controller/src/client/sessions/service.ts'),
    'dsh-card-events':join(client,'ui-conversation/src/client/conversation/event-registry.ts'),
    '@deepseek-ai/cordis':join(dsh,'vendor/cordis/src/index.ts'),
  },
})
if (!shortcutStorageLinked) throw Error('DSH shortcuts did not import the AtomCode storage adapter')
await mkdir(destination,{recursive:true})
for (const ext of ['js','css']) {
  const file = result.outputFiles.find(file => file.path.endsWith('.'+ext))
  if (!file) throw Error('Missing tool-card.'+ext)
  await writeFile(join(destination,'tool-card.'+ext),file.contents)
}
