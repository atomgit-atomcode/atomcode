// Browser contract probe for the pinned upstream keyboard service.
import assert from 'node:assert/strict'
import {createServer} from 'node:http'
import {createRequire} from 'node:module'
import {join,resolve} from 'node:path'
import {chromium} from 'playwright'
import {acceptsWebShortcut} from '../src/lib/dshShortcuts.ts'
import {fileURLToPath,pathToFileURL} from 'node:url'

const source = resolve(process.env.DSH_SRC)
const require = createRequire(join(source,'package.json'))
const {build} = require(require.resolve('esbuild',{paths:[join(source,'node_modules/.pnpm/node_modules')]}))
// Check the parent document's acceptance rules against the locked DSH checkout.
const {isWebBindingAllowed} = await import(pathToFileURL(join(source,'packages/client/shortcuts/src/binding.ts')))
const modifiers = ['control','alt','shift','meta']
const codes = [
  ...Array.from('ABCDEFGHIJKLMNOPQRSTUVWXYZ',letter => 'Key'+letter),
  ...Array.from({length:10},(_,i) => 'Digit'+i), ...Array.from({length:24},(_,i) => 'F'+(i+1)),
  ...'Slash Comma Period Backslash Backquote Minus Equal BracketLeft BracketRight Semicolon Quote Enter Escape Space Tab Backspace Delete ArrowUp ArrowDown ArrowLeft ArrowRight'.split(' '),
]
for (const platform of ['macos','windows','linux']) for (const code of codes) {
  for (let mask=0; mask<16; mask++) {
    const active = modifiers.filter((_,index) => mask & (1 << index))
    assert.equal(acceptsWebShortcut(code,active,platform),isWebBindingAllowed({code,modifiers:active},platform),
      JSON.stringify({platform,code,modifiers:active}))
  }
}
console.log('Matched the pinned Web rules for',codes.length * 16 * 3,'device/key/modifier combinations.')
const result = await build({
  absWorkingDir:source, tsconfig:join(source,'tsconfig.base.json'),
  nodePaths:[join(source,'node_modules/.pnpm/node_modules')],
  outfile:'probe.js',bundle:true,write:false,format:'esm',target:'esnext',
  alias:{'@deepseek-ai/cordis':join(source,'vendor/cordis/src/index.ts'),
    'dsh-browser-shortcuts':join(source,'packages/client/shortcuts/src/client/index.ts'),
    'host-prefs':fileURLToPath(new URL('../src/lib/dshShortcutPreferences.ts',import.meta.url)),
    'host-shortcuts':fileURLToPath(new URL('../src/lib/dshShortcuts.ts',import.meta.url)),
    'probe-shortcuts':fileURLToPath(new URL('../../integrations/dsh/browser/shortcuts.mjs',import.meta.url))},
  define:{'process.env.NODE_ENV':'"production"'},loader:{'.css':'empty','.woff2':'dataurl'},
  stdin:{resolveDir:source,contents:`
    import {shortcutPreferences} from 'host-prefs'
    import {connectShortcuts, connectConversationStop, watchConversationStop} from 'host-shortcuts'
    import {Context} from '@deepseek-ai/cordis'
    import {BrowserShortcuts as Shortcuts} from 'probe-shortcuts'
    import {installStopShortcut} from './packages/client/ui-conversation/src/client/stop-shortcut.ts'
    const ctx = new Context()
    ctx.provide('locale',{subscribe:() => () => {}})
    await ctx.plugin(Shortcuts).await()
    const service = ctx.shortcuts
    let runs = 0
    const binding = {code:'KeyP',modifiers:['primary','shift']}
    const id = new URLSearchParams(location.search).has('second') ? 'second.open' : 'fixture.open'
    const register = (id,code) => service.register({
      id,label:()=>'Open',aliases:[],
      defaults:{['web:'+service.platform]:{...binding,code}},regions:['editable'],modals:[],
      resolve:()=>({status:'handled',run:()=>{runs++}}),
    })
    const off = register(id,binding.code)
    const snapshot = initial => {
      let value = initial
      const listeners = new Set()
      return {getSnapshot:()=>value,subscribe:listener=>{
        listeners.add(listener)
        return ()=>listeners.delete(listener)
      },set:next=>{value=next; for (const listener of listeners) listener()}}
    }
    const turn = snapshot(1)
    const pendingInteractions = snapshot(new Map())
    const sessionBinding = {session:snapshot({running:true,removed:false,subagent:null})}
    const stopped = []
    installStopShortcut(service,{binding:id=>id==='probe-session' ? sessionBinding : undefined},
      ()=>turn,{pendingInteractions},id=>stopped.push(id))
    let releaseFixed
    window.fixture = {
      rows:()=>service.bindings(), stopped,
      hostStops:[], shortcutPreferences,
      mountHostStop(session) {
        const owner = new MessageChannel()
        const release = service.registerFixed({id:'response.stop',keys:['Esc','Esc'],label:()=>'Stop',
          group:'input',bindings:[{code:'Escape',modifiers:[]}]})
        const rows = service.bindings()
        release()
        const disconnect = connectShortcuts(owner.port1,session,rows)
        const unwatch = watchConversationStop(session,()=>connectConversationStop(session,()=>this.hostStops.push(session)))
        return () => { unwatch(); disconnect(); owner.port1.close(); owner.port2.close() }
      },
      advance:()=>turn.set(turn.getSnapshot()+1),
      approval:active=>pendingInteractions.set(active ? new Map([['probe-session',{}]]) : new Map()),
      reserve:()=>{releaseFixed=service.registerFixed({id:'fixture.fixed',label:()=>'Fixed',keys:['P','L'],
        group:'application',bindings:[{...binding,secondCode:'KeyL'}]})},
      release:()=>releaseFixed(),
      registerOther:()=>{register('second.open','KeyL')},
      reset:id=>service.edit({type:'reset',id},service.config.getSnapshot().revision),
      runs:()=>runs,off,config:()=>service.config.getSnapshot(),
      rebind:(code='KeyL',revision=service.config.getSnapshot().revision)=>service.edit({type:'set',id,binding:{...binding,code}},revision),
      resetAll:()=>service.edit({type:'reset-all'},service.config.getSnapshot().revision),
    }
  `},
})
const script = result.outputFiles.find(file => file.path.endsWith('.js')).text
const html = '<div data-conversation-session="probe-session"><div data-conversation-region><input aria-label="editor"></div></div><input aria-label="outside"><script type="module">'+script.replace(/<\/script/gi,'<\\/script')+'</script>'
const server = createServer((_,res) => {
  res.setHeader('content-type','text/html')
  res.end(html+'<iframe sandbox="allow-scripts"></iframe>')
})
await new Promise((ok,fail)=>server.once('error',fail).listen(0,'127.0.0.1',ok))
let browser
try {
  browser = await chromium.launch({executablePath:process.env.DSH_BROWSER || (process.platform==='darwin'
    ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : chromium.executablePath())})
  const context = await browser.newContext()
  const prefs = await build({entryPoints:[fileURLToPath(new URL('../src/lib/dshShortcutPreferences.ts',import.meta.url))],
    bundle:true,write:false,format:'iife',globalName:'prefs'})
  await context.route('http://dsh.test/**',route=>route.fulfill({contentType:'text/html',
    body:'<script>'+prefs.outputFiles[0].text+'</script>'}))
  const lan = await Promise.all([context.newPage(),context.newPage()])
  await Promise.all(lan.map(tab=>tab.goto('http://dsh.test/')))
  assert.deepEqual(await lan[0].evaluate(()=>[isSecureContext,typeof navigator.locks]),[false,'undefined'])
  await lan[0].evaluate(()=>localStorage.setItem('atomcode.dsh.shortcuts.fixture','legacy'))
  assert.equal(await lan[1].evaluate(()=>prefs.shortcutPreferences('fixture').read()),'legacy')
  await lan[0].evaluate(()=>localStorage.removeItem('atomcode.dsh.shortcuts.fixture'))
  const outcomes = await Promise.all(lan.map((tab,index)=>tab.evaluate(value=>
    prefs.shortcutPreferences('fixture').write('legacy',value),String(index))))
  assert.equal(outcomes.filter(Boolean).length,1)
  await lan[1].reload()
  assert.equal(await lan[1].evaluate(()=>prefs.shortcutPreferences('fixture').read()),String(outcomes.indexOf(true)))
  await Promise.all(lan.map(tab=>tab.close()))
  console.log('Plain HTTP without Web Locks imported the existing profile, rejected a concurrent stale write and restored the winner after reload.')
  const page = await context.newPage()
  await page.goto('http://127.0.0.1:'+server.address().port)
  await page.waitForFunction(()=>window.fixture && fixture.config().status !== 'loading')
  await page.locator('iframe').evaluate((el,src)=>{el.srcdoc=src},html)
  const frame = page.frames()[1]
  await frame.waitForFunction(()=>window.fixture && fixture.config().status === 'unreadable')
  await page.evaluate(() => {
    for (const session of ['host-a','host-b']) {
      const region = document.createElement('div')
      region.dataset.conversationSession = session
      region.dataset.conversationRegion = 'composer'
      const editor = document.createElement('textarea')
      editor.setAttribute('aria-label',session)
      region.append(editor)
      document.body.append(region)
      fixture.mountHostStop(session)
    }
  })
  const hostA = page.getByLabel('host-a')
  const hostB = page.getByLabel('host-b')
  await hostA.press('Escape')
  await hostB.press('Escape')
  assert.deepEqual(await page.evaluate(()=>fixture.hostStops),[])
  await hostB.press('Escape')
  await hostA.press('Escape')
  await page.evaluate(() => {
    const approval = document.createElement('div')
    approval.setAttribute('role','dialog')
    document.body.append(approval)
    approval.remove()
  })
  await hostA.press('Escape')
  assert.deepEqual(await page.evaluate(()=>fixture.hostStops),['host-b'])
  await hostA.press('ArrowLeft')
  await hostA.press('Escape')
  assert.deepEqual(await page.evaluate(()=>fixture.hostStops),['host-b'])
  await hostA.press('Escape')
  assert.deepEqual(await page.evaluate(()=>fixture.hostStops),['host-b','host-a'])
  const editor = frame.getByLabel('editor')
  const escape = () => editor.press('Escape')
  const stopped = () => frame.evaluate(()=>fixture.stopped)
  await escape()
  assert.deepEqual(await stopped(),[])
  await escape()
  assert.deepEqual(await stopped(),['probe-session'])
  await escape()
  await editor.press('ArrowLeft')
  await escape()
  await frame.evaluate(()=>fixture.advance())
  await escape()
  await frame.evaluate(()=>fixture.approval(true))
  await escape()
  await frame.evaluate(()=>fixture.approval(false))
  await escape()
  await frame.getByLabel('outside').press('Escape')
  await escape()
  assert.deepEqual(await stopped(),['probe-session'])
  await escape()
  assert.deepEqual(await stopped(),['probe-session','probe-session'])
  assert.deepEqual(await page.evaluate(()=>fixture.stopped),[])
  console.log('Upstream double-Escape targeted the focused frame and reset on other input, turn changes, approval, and leaving the conversation.')
  await frame.evaluate(()=>fixture.reserve())
  const reserved = await frame.evaluate(()=>fixture.rows())
  assert.deepEqual(reserved.filter(row => row.id === 'fixture.fixed').map(row=>row.code).sort(),['KeyL','KeyP'])
  assert.ok(reserved.every(row=>row.regions.length===0))
  await frame.evaluate(()=>fixture.release())
  assert.deepEqual((await frame.evaluate(()=>fixture.rows())).map(row=>[row.id,row.regions]),[['fixture.open',['editable']]])
  const mod = await page.evaluate(()=>/mac|iphone|ipad/i.test(navigator.platform)?'Meta':'Control')
  const press = (owner,key)=>owner.getByLabel('editor').press(mod+'+Shift+'+key)
  const runs = owner=>owner.evaluate(()=>fixture.runs())
  await press(page,'p')
  assert.deepEqual([await runs(page),await runs(frame)],[1,0])
  await press(frame,'p')
  assert.deepEqual([await runs(page),await runs(frame)],[1,1])
  await frame.evaluate(()=>fixture.off())
  await press(frame,'p')
  assert.equal(await runs(frame),1)
  const edit = await page.evaluate(()=>fixture.rebind())
  assert.equal(edit.status,'saved')
  await page.reload()
  await page.waitForFunction(()=>window.fixture && fixture.config().status !== 'loading')
  await press(page,'p')
  assert.equal(await runs(page),0)
  await press(page,'l')
  assert.equal(await runs(page),1)
  const other = await context.newPage()
  await other.goto(page.url()+'?second')
  await other.waitForFunction(()=>window.fixture?.config().status === 'ready')
  const writes = await Promise.all([page,other].map((tab,index) => tab.evaluate(value =>
    fixture.shortcutPreferences('race').write(null,value),String(index))))
  assert.equal(writes.filter(Boolean).length,1)
  const winner = String(writes.indexOf(true))
  for (const tab of [page,other]) assert.equal(await tab.evaluate(()=>fixture.shortcutPreferences('race').read()),winner)
  assert.equal(await other.evaluate(()=>fixture.shortcutPreferences('other').read()),null)
  console.log('Concurrent tabs committed exactly one write against the same revision; a separate package retained its own profile.')
  const stale = await other.evaluate(()=>fixture.config().revision)
  assert.equal((await page.evaluate(()=>fixture.rebind('KeyM'))).status,'saved')
  assert.equal((await other.evaluate(revision=>fixture.rebind('KeyL',revision),stale)).status,'stale')
  assert.equal((await other.evaluate(()=>fixture.rebind('KeyL'))).status,'saved')
  await page.reload()
  await page.waitForFunction(()=>window.fixture?.config().status === 'ready')
  await press(page,'m')
  assert.equal(await runs(page),1)
  await press(other,'l')
  assert.equal(await runs(other),1)
  // Each upstream service validates only the definitions supplied by its own
  // window. A shared origin alone cannot arbitrate a cross-package collision.
  assert.equal((await other.evaluate(()=>fixture.rebind('KeyM'))).status,'saved')
  await press(other,'m')
  assert.equal(await runs(other),2)
  assert.equal((await other.evaluate(()=>fixture.resetAll())).status,'saved')
  await page.waitForFunction(()=>!Object.keys(fixture.config().document.profiles['web:macos'] ?? {}).length)
  await press(page,'p')
  assert.equal(await runs(page),2)
  console.log('Two partial catalogs retained independent edits and rejected stale writes. An overlapping edit was accepted and reset-all cleared both.')
  await other.close()
  await page.evaluate(()=>fixture.registerOther())
  const conflict = await page.evaluate(()=>fixture.rebind('KeyL'))
  assert.equal(conflict.status,'conflict')
  assert.ok(conflict.conflicts.includes('second.open'))
  assert.equal((await page.evaluate(()=>fixture.rebind('KeyM'))).status,'saved')
  assert.equal((await page.evaluate(()=>fixture.reset('second.open'))).status,'saved')
  await press(page,'m')
  assert.equal(await runs(page),3)
  console.log('A shared catalog rejected the same collision; resetting one command preserved the other binding.')
  console.log('Confirmed focus isolation, disposal, and parent-origin shortcut rebinding across refresh.')
} finally {
  await browser?.close()
  server.close()
}
