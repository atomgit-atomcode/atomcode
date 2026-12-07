// Exercise a published module with the DSH browser runtime built from the selected source.
import {execFileSync} from 'node:child_process';
import {createServer} from 'node:http';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { mkdtemp, readFile, readdir, rm } from 'node:fs/promises';

const webui = fileURLToPath(new URL('..', import.meta.url));
const dsh = resolve(process.env.DSH_SRC);
const profile = resolve(process.env.DSH_INSTALLED_PROFILE);
const {PLATFORM_MODULES} = await import(pathToFileURL(join(dsh,'packages/client/web/src/platform.ts')).href);
const webModules = process.env.WEBUI_MODULES || join(webui, 'node_modules');
const webRequire = createRequire(join(webModules, '../package.json'));
const { chromium } = webRequire('playwright');
const dshRequire = createRequire(join(dsh, 'package.json'));
const { build } = dshRequire(dshRequire.resolve('esbuild', {
  paths: [join(dsh, 'node_modules/.pnpm/node_modules')],
}));
const plugin = join(profile, 'node_modules/dsh-devkit-plugin');
assert.equal(JSON.parse(await readFile(join(plugin, 'package.json'))).version, '0.3.0');
const work = await mkdtemp(join(tmpdir(), 'atomcode-dsh-card-'));
let browser;
let server;
try {
  const common = { bundle: true, write: false, jsx: 'automatic', define: { 'process.env.NODE_ENV': '"production"' } };
  const assetsDir = process.env.DSH_BROWSER_DIST || work;
  if (!process.env.DSH_BROWSER_DIST) execFileSync(process.execPath,[join(webui,'../integrations/dsh/browser/build.mjs'),dsh,assetsDir]);
  const assets = {name:'dsh-devkit-plugin',source:await readFile(join(plugin,'lib/client.js'),'utf8'),
    script:await readFile(join(assetsDir,'tool-card.js'),'utf8'),style:await readFile(join(assetsDir,'tool-card.css'),'utf8')};
  const settingsPlugin = join(profile,'node_modules/dsh-integrations-plugin');
  assert.equal(JSON.parse(await readFile(join(settingsPlugin,'package.json'))).version,'0.3.1');
  const petSource = process.env.DSH_PET_PROFILE && await readFile(join(process.env.DSH_PET_PROFILE,'node_modules/dsh-pet/lib/client.js'),'utf8');
  const petAssets = petSource && join(process.env.DSH_PET_PROFILE,'node_modules/dsh-pet/assets');
  const petConfig = petAssets && webRequire('typescript').parseConfigFileTextToJson('config.jsonc',
    await readFile(join(petAssets,'config.jsonc'),'utf8')).config;
  if (petConfig) petConfig.pets = [{...petConfig.pets[0],id:'fixture-fish',name:'Fixture Fish',
    display:'web',balanceEnabled:false,whisperEnabled:false}];
  const encodedPetConfig = Buffer.from(JSON.stringify({main:petConfig || {}})).toString('base64');
  const settingsModule = {name:'dsh-integrations-plugin',source:await readFile(join(settingsPlugin,'lib/client.js'),'utf8')};
  const script = code => '<script>' + code.replace(/<\/script/gi, '<\\/script') + '</script>';
  const fixtureSource = await readFile(join(webui,'../integrations/dsh/fixtures/composer-popup.ts'),'utf8');
  const popupBuild = await build({...common,format:'cjs',outfile:'popup.js',external:PLATFORM_MODULES,
    tsconfig:join(dsh,'tsconfig.base.json'),nodePaths:[join(dsh,'node_modules/.pnpm/node_modules')],
    stdin:{contents:fixtureSource,loader:'ts',resolveDir:join(dsh,'packages/client/ui-commands/src/client')}});
  const popupCode = popupBuild.outputFiles.find(file => file.path.endsWith('.js')).text;
  const popupCss = popupBuild.outputFiles.find(file => file.path.endsWith('.css')).text;
  const popupModule = {name:'popup-fixture',source:`window.__ModuleLoader__.load({id:'popup-fixture',factory(require){
    const style = document.createElement('style'); style.textContent = ${JSON.stringify(popupCss)}; document.head.appendChild(style);
    const module = {exports:{}}; const exports = module.exports;
    ${popupCode}
    return module.exports;
  }})`};
  const host = await build({ ...common, jsxImportSource: 'preact', nodePaths: [webModules],
    stdin: { resolveDir: webui, contents: `
      import {h,render as mount} from 'preact';
      import {useState} from 'preact/hooks';
      import {DshCardCatalog, SessionToolCard, SessionTurnTail, SessionSettingsSection, SessionInputDock, ComposerOverlays, useDshBrowserCatalog} from './src/components/DshCardCatalog';
      import {SettingsProvider,useSettings} from './src/settings';
      function LanguageControls({children}) {
        window.changeLanguage = useSettings().setLang;
        return children;
      }
      function render(node,root) {
        mount(h(SettingsProvider,{},h(LanguageControls,{},node)),root);
      }
      import {DshPluginsDialog} from './src/components/SettingsDialogs';
      const assets = ${JSON.stringify(assets)};
      window.openPluginList = () => {
        localStorage.setItem('atomcode.lang','en');
        render(h(SettingsProvider,{},h(DshCardCatalog,{sessionId:'session-b',busy:false},
          h(DshPluginsDialog,{onClose:() => window.show('session-b','call-c','visible before revocation')}))),document.getElementById('app'));
      };

      let selected = [{name:assets.name,source:assets.source,digest:"approved"}];
      window.fetch = async (url, init) => {
        if (String(url).endsWith('/plugins/dsh/browser/exchange')) {
          const req = JSON.parse(init.body);
          const config = req.path.split('?')[0].endsWith('/config');
          const video = req.path.startsWith('/dsh-pet-7340/thumb/main/') && req.path.endsWith('.webm');
          const encoded = video ? await window.readPetClip(decodeURIComponent(req.path.split('/').pop())) :
            config ? ${JSON.stringify(encodedPetConfig)} : btoa('{}');
          const rows = [{status:config || video ? 200 : 404,headers:[['content-type',video ? 'video/webm' : 'application/json']]},
            {data:encoded},{done:true}];
          if (config) window.petConfigRead = true;
          return new Response(rows.map(row => JSON.stringify(row)).join(String.fromCharCode(10))+String.fromCharCode(10));
        }
        if (String(url).endsWith('/plugins/dsh/browser/command')) {
          const {action,session} = JSON.parse(init.body);
          if (action.method === 'list') return Response.json([{descriptor:{name:'pet'},instance:'pet-id'}]);
          if (action.method === 'events/open') return Response.json({revision:1,home:'/fixture'});
          if (action.method === 'watch') return new Promise((_,reject) => init.signal.addEventListener('abort',()=>reject(init.signal.reason),{once:true}));
          if (action.method === 'execute') {
            window.petSelection = [session,action.name,action.instance,action.args.trim()];
            return Response.json({commandId:'selected-pet',result:{kind:'success',text:'selected'}});
          }
        }
        if (String(url).endsWith('/plugins/dsh')) return Response.json(selected.map(({name}) =>
          ({name,has_web_client:true,trusted:true,runtime:[]})));
        if (!String(url).includes('/plugins/dsh/browser?session=')) throw Error('Unexpected request: ' + url);
        return Response.json({modules:selected, ...(selected.some(m => m.name === 'dsh-pet') && {generation:'fixture-generation'}),
          script:assets.script, style:assets.style});
      };
      window.revoke = () => {selected = []; dispatchEvent(new Event('dsh-packages-changed'));};
      window.showPet = () => {
        selected = [{name:'dsh-pet',digest:'fixture-pet',source:${JSON.stringify(petSource || '')}}];
        dispatchEvent(new Event('dsh-packages-changed'));
      };
      window.showUnavailable = () => {
        selected = [{name:assets.name,source:assets.source},
          {name:'pending-plugin',source:"window.__ModuleLoader__.load({id:'pending-plugin',factory(){return {inject:['missing.service','slots'],apply(){throw Error('unreachable')}}}})"},
          {name:'failed-plugin',source:"window.__ModuleLoader__.load({id:'failed-plugin',factory(){throw Error('broken browser entry')}})"}];
        dispatchEvent(new Event('dsh-packages-changed'));
      };
      window.showSettings = (withTab = false) => {
        selected = [${JSON.stringify(settingsModule)}];
        if (withTab) selected.push({name:'tab-fixture',source:${JSON.stringify(`window.__ModuleLoader__.load({id:'tab-fixture',factory(require){
          const React = require('react');
          for (const id of ${JSON.stringify(PLATFORM_MODULES)}) {
            const library = require(id);
            if (!library || require(id) !== library) throw Error('Missing shared platform module: ' + id);
          }
          const {createPortal} = require('react-dom');
          const {Button} = require('@deepseek-ai/dsh-client-ui-primitives');
          const {z} = require('zod');
          return {inject:['slots','locale'],apply(ctx) {
            ctx.effect(() => ctx.locale.register('tab-fixture',{zh:{confirm:'确认'},en:{confirm:'Confirm'}}));
            const t = ctx.locale.bind('tab-fixture');
            ctx.slots.inject('integrations.tab',() => ctx.slots.register(
            {name:'integrations.tab',id:'checks',label:()=>'Checks tab'},
            () => createPortal(React.createElement(Button,{onClick:e => e.currentTarget.textContent=z.string().parse('Confirmed')},t('confirm')),document.body))) }};
        }})`)}});
        dispatchEvent(new Event('dsh-packages-changed'));
      };
      window.showOverlay = () => {
        selected = [{name:'overlay-fixture',source:${JSON.stringify(`window.__ModuleLoader__.load({id:'overlay-fixture',factory(require) {
          let clicks = 0;
          const React = require('react');
          const {createPortal} = require('react-dom');
          return {inject:['slots'],apply(ctx) {
            ctx.slots.inject('shell.overlay',() => ctx.slots.register({name:'shell.overlay',id:'float',label:()=>'Floating controls'},
              () => {
                const [moved,setMoved] = React.useState(false);
                const [position,setPosition] = React.useState([40,150]);
                return createPortal(React.createElement('div',{},
                  React.createElement('button',{style:{position:'fixed',left:position[0],top:position[1]},onPointerDown:e=>e.currentTarget.setPointerCapture(e.pointerId),
                    onPointerMove:e=>{if(e.currentTarget.hasPointerCapture(e.pointerId)) setPosition([e.clientX-8,e.clientY-8])}},'Drag'),
                  React.createElement('button',{style:{position:'fixed',left:moved ? 20 : 200,top:60},onClick:()=>{clicks++;setMoved(!moved)}},moved?'Moved':'Move'),
                  React.createElement('button',{style:{position:'fixed',right:20,bottom:20}},'Corner')),document.body);
              }));
            ctx.slots.inject('shell.overlay',() => ctx.slots.register({name:'shell.overlay',id:'counter',order:1,label:()=>'Counter'},
              () => {
                const [value,read] = React.useState(null);
                return React.createElement('button',{style:{position:'fixed',left:400,top:150},onClick:()=>read(clicks)},value ?? 'Read count');
              }));
          }};
        }})`)} }];
        selected.unshift({name:'alternate-overlay',source:${JSON.stringify(`window.__ModuleLoader__.load({id:'alternate-overlay',factory(require) {
          const React = require('react');
          return {inject:['slots'],apply(ctx) { ctx.slots.inject('shell.overlay', () => ctx.slots.register(
            {name:'shell.overlay',id:'float',label:()=>'Alternate controls',priority:10},
            () => React.createElement('button',{},'Alternate control'))) }};
        }})`)}});
        window.removeFirstOverlay = () => {
          selected = selected.filter(module => module.name !== 'overlay-fixture');
          dispatchEvent(new Event('dsh-packages-changed'));
        };
        render(h(DshCardCatalog,{sessionId:'overlay-session',busy:false},
          h('button',{style:{position:'fixed',left:340,top:90},onClick:e=>e.currentTarget.textContent='Host clicked'},'Host action')),
          document.getElementById('app'));
        dispatchEvent(new Event('dsh-packages-changed'));
      };
      window.showPopup = (session) => {
        selected = [${JSON.stringify(popupModule)}];
        render(h(DshCardCatalog,{sessionId:session,busy:false},
          h('section',{style:{margin:'240px auto 0',width:360}},
            h(ComposerOverlays,{session}),h('button',{id:'composer'},'Composer'))),document.getElementById('app'));
      };
      window.showDock = (session, owner, draft) => {
        selected = [{name:'dock-fixture',source:${JSON.stringify(`window.__ModuleLoader__.load({id:'dock-fixture',factory(require) {
          const React = require('react');
          return {inject:['slots'],apply(ctx) {ctx.slots.inject('conversation.input.dock',() => ctx.slots.register(
            {name:'conversation.input.dock',id:'scope',label:()=>'Scoped draft'},
            ({session,input}) => React.createElement('output',{},session.sessionId+' '+input.draft))) }};
        }})`)} }];
        render(h(DshCardCatalog,{sessionId:session,busy:false},
          h(SessionInputDock,{zone:{session:{sessionId:owner},input:{draft}}})),document.getElementById('app'));
      };
      window.showReceipt = (digest, owner, collision = false) => {
        const moduleName = 'receipt-fixture';
        selected = [{name:moduleName, digest, source:${JSON.stringify(`window.__ModuleLoader__.load({id:'receipt-fixture',factory(require) {
          const React = require('react');
          return {inject:['slots'],apply(ctx) {ctx.slots.inject('tool.call.toolview',() => ctx.slots.register(
            {name:'tool.call.toolview',key:'checks'},
            ({block}) => React.createElement('output',{},block.meta?.badge ?? 'withheld'))) }};
        }})`)} }];
        if (collision) selected.unshift({name:assets.name,source:assets.source,digest:'other-revision'});
        render(h(DshCardCatalog,{sessionId:'receipt-session',busy:false},
          h(SessionToolCard,{sessionId:'receipt-session',tool:{id:'call-a',name:'checks',args:'{}',output:'model text',status:'done',
            dshPresentation:{owner,digest:'first-revision',meta:{badge:'visible badge'}}}})),document.getElementById('app'));
        dispatchEvent(new Event('dsh-packages-changed'));
      };
      function Sections() {
        const catalog = useDshBrowserCatalog();
        return catalog?.entries.flatMap(e => e.sections.map(section => h(SessionSettingsSection,{
          key:section.id, assets:e.assets, section, sessionId:catalog.session, onClose:window.revoke
        }))) || null;
      }
      function PetChoice({assets}) {
        const [invocation,set] = useState(null);
        return h('div',{style:{position:'fixed',left:10,right:10,bottom:20}},
          h(ComposerOverlays,{session:'session-b',invocation}),
          h('button',{onClick:() => set({assets,name:'pet',command:{instance:'pet-id'},finish:(consumed,error) => {
            window.petOutcome = [consumed,error ?? null];set(null);
          }})},'Choose pet'));
      }
      function Status() {
        const entries = useDshBrowserCatalog()?.entries || [];
        return h('div',{},entries.find(e => e.assets.name === 'dsh-pet' && e.decorations.includes('pet')) && h(PetChoice,{assets:entries.find(e=>e.assets.name === 'dsh-pet').assets}), h('output', {'data-decorations':JSON.stringify(entries.flatMap(e => e.decorations)), 'data-states':JSON.stringify(Object.fromEntries(entries.map(e => [e.assets.name,[e.state,...e.missing]])))}, entries.flatMap(e => e.unsupported).join(',')));
      }
      window.show = (session, call, text, name = 'checks', status = 'done') =>
        render(h(DshCardCatalog, {sessionId:session, busy:false},
          h(SessionToolCard, {sessionId:session, tool: {id:call, name, status, args:JSON.stringify({name:call}), output:text}},
            h('span',{},'Native tool row')), h(Status), h(Sections)), document.getElementById('app'));
      window.showTail = (owner = assets.name) => {
        const id = 'checks-foot';
        const meta = {callId:id,ok:true,checks:Array.from({length:5},(_,i) => ({
          name:'lint-'+i,command:'lint',parser:'generic',status:'passed',exitCode:0,durationMs:1,summary:{},failures:[],
        }))};
        const position = seq => ({seq,at:seq*1000});
        const tool = {id,name:'checks',args:'{}',result:'five passed',is_error:false,
          dsh_presentation:{owner,digest:'approved',meta,window:{round:1,start:position(3),asked:position(5),result:position(7),end:{...position(9),stop:'Stopped'}}}};
        render(h(DshCardCatalog,{sessionId:'footer-session',busy:false},
          h(SessionTurnTail,{turn:{turn_id:12,undone:false,steps:[{tools:[tool]}]},sessionId:'footer-session'})), document.getElementById('app'));
      };
      const state = JSON.parse(location.hash.slice(1) ? decodeURIComponent(location.hash.slice(1)) : 'null');
      if (state === 'tail') showTail(); else show(...(state || ['session-a','call-a',undefined,'checks','pending']));
    ` } });
  const pageHtml = '<!doctype html><meta charset=utf-8><main id=app></main>' + script(host.outputFiles[0].text);
  const frameHtml = await readFile(join(webui, 'public/dsh-frame.html'));
  server = createServer((req, res) => {
    res.setHeader('Content-Type', 'text/html; charset=utf-8');
    res.end(req.url === '/?dsh-frame' ? frameHtml : pageHtml);
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  browser = await chromium.launch({ executablePath: process.env.DSH_BROWSER || (process.platform === 'darwin' ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : chromium.executablePath()) });
  const page = await browser.newPage();
  if (petAssets) {
    const clips = new Set(await readdir(join(petAssets,'webm')));
    await page.exposeFunction('readPetClip',async name => {
      assert.ok(clips.has(name) && name.endsWith('.webm'));
      return (await readFile(join(petAssets,'webm',name))).toString('base64');
    });
  }
  const errors = [];
  page.on('pageerror', e => { console.error(e.message); errors.push(e.message); });
  page.on('console', msg => { if (msg.type() === 'error') console.error(msg.text()); });
  await page.goto('http://127.0.0.1:' + server.address().port);
  const frame = page.frameLocator('iframe[title="checks"]');
  for (const [session, call, result] of [['session-a','call-a','first result'], ['session-b','call-b','second result']]) {
    if (call === 'call-b') await page.evaluate(args => window.show(...args), [session, call, result]);
    if (call === 'call-a') {
      await frame.locator('div[data-tool="checks"]').filter({hasText:call}).waitFor();
      const active = page.frames().find(f => f.parentFrame());
      await page.evaluate(args => window.show(...args), [session,call,result]);
      await frame.locator('summary').waitFor();
      assert.equal(page.frames().find(f => f.parentFrame()),active);
    }
    assert.equal(await page.locator('output[data-states]').innerText(),'');
    await frame.locator('summary', { hasText: 'Project checks' }).click();
    const details = frame.locator('details[open] pre');
    assert.equal(await details.innerText(), 'args: ' + JSON.stringify({name: call}) + '\n\n' + result);
  }
  await page.evaluate(() => { location.hash = encodeURIComponent(JSON.stringify(['session-b','call-b','restored result'])); });
  await page.reload();
  await frame.locator('summary', { hasText: 'Project checks' }).click();
  assert.equal(await frame.locator('details[open] pre').innerText(), 'args: {"name":"call-b"}\n\nrestored result');
  const tail = page.frameLocator('iframe[title="dsh-devkit"]');
  await page.evaluate(() => window.showTail());
  await tail.locator('[data-integration-card="checks-foot"]').waitFor();
  await tail.getByRole('button',{name:'Show all 5 rows'}).click();
  await tail.getByRole('button',{name:'Show less'}).waitFor();
  await page.evaluate(() => {location.hash = encodeURIComponent(JSON.stringify('tail'));});
  await page.reload();
  await tail.locator('[data-integration-card="checks-foot"]').waitFor();
  await page.evaluate(() => window.showTail('other-package'));
  await page.locator('iframe[title="dsh-devkit"]').waitFor({state:'detached'});
  await page.evaluate(() => window.show('session-b','unclaimed','unrelated output','other_tool'));
  await page.locator('iframe').waitFor({state:'detached'});
  await page.getByText('Native tool row').waitFor();
  await page.evaluate(() => window.show('session-b','call-c','visible before revocation'));
  await frame.locator('summary').waitFor();
  await page.evaluate(() => window.revoke());
  await page.locator('iframe').waitFor({state:'detached'});
  await page.getByText('Native tool row').waitFor();
  if (petSource) {
    await page.evaluate(() => window.showPet());
    await page.waitForFunction(() => JSON.parse(document.querySelector('output[data-states]').dataset.states)['dsh-pet']?.[0] === 'active');
    const states = JSON.parse(await page.locator('output[data-states]').getAttribute('data-states'));
    assert.deepEqual(states['dsh-pet'],['active']);
    await page.locator('iframe.dsh-shell-overlay[title="pet"]:not([hidden])').waitFor({state:'attached'});
    assert.equal(await page.locator('iframe.dsh-shell-overlay').count(),1);
    await page.waitForFunction(() => window.petConfigRead === true);
    await page.getByRole('button',{name:'Choose pet'}).click();
    const petView = page.frameLocator('iframe[title="pet"]');
    await petView.locator('video[src^="blob:"]').first().waitFor({state:'attached'});
    const decoded = await petView.locator('video[src^="blob:"]').first().evaluate(video =>
      new Promise(resolve => {
        const until = performance.now()+12000;
        function check() {
          if (video.videoWidth && video.videoHeight && video.readyState >= 2) return resolve(true);
          if (video.error || performance.now() > until) return resolve(false);
          setTimeout(check,50);
        }
        check();
      }));
    assert.equal(decoded,true,'Chrome must decode a frame of the published pet animation');
    const fish = petView.getByRole('option',{name:/Fixture Fish/});
    await fish.waitFor();
    await petView.locator('input').last().press('Escape');
    await fish.waitFor({state:'detached'});
    await page.getByRole('button',{name:'Choose pet'}).click();
    await fish.click();
    await page.waitForFunction(() => window.petOutcome?.[0] === true);
    assert.deepEqual(await page.evaluate(() => window.petSelection),['session-b','pet','pet-id','fixture-fish']);
    assert.ok(JSON.parse(await page.locator('output[data-states]').getAttribute('data-decorations')).includes('pet'));
  }
  await page.evaluate(() => window.showUnavailable());
  await page.waitForFunction(() => {
    const states = JSON.parse(document.querySelector('output[data-states]').dataset.states);
    return states['failed-plugin']?.[0] === 'failed' && states['pending-plugin']?.[0] === 'pending';
  });
  assert.deepEqual(JSON.parse(await page.locator('output[data-states]').getAttribute('data-states')), {
    'dsh-devkit-plugin':['active'], 'pending-plugin':['pending','missing.service'], 'failed-plugin':['failed'],
  });
  await frame.locator('summary', { hasText: 'Project checks' }).click();
  await frame.locator('details[open] pre').filter({hasText:'visible before revocation'}).waitFor();
  await page.evaluate(() => window.openPluginList());
  await page.getByText('Browser plugin is waiting for services: missing.service',{exact:true}).waitFor();
  await page.getByText('Browser plugin failed to load.',{exact:true}).waitFor();
  await page.locator('button.modal-close').click();
  await page.evaluate(() => window.showSettings());
  const section = page.frameLocator('iframe[title="Integrations"]');
  await section.getByRole('heading',{name:'Integrations',exact:true}).waitFor();
  await section.getByText('No integration is installed.',{exact:false}).waitFor();
  await page.evaluate(() => window.showSettings(true));
  await page.evaluate(() => window.changeLanguage('zh'));
  await section.getByRole('button',{name:'确认',exact:true}).waitFor();
  await page.evaluate(() => window.changeLanguage('en'));
  await section.getByRole('button',{name:'Confirm',exact:true}).click();
  await section.getByRole('button',{name:'Confirmed',exact:true}).waitFor();
  await page.evaluate(() => window.showSettings(false));
  await section.getByText('No integration is installed.',{exact:false}).waitFor();
  assert.equal(await section.getByRole('button',{name:'Confirmed'}).count(),0);
  await page.evaluate(() => window.revoke());
  await page.locator('iframe').waitFor({state:'detached'});
  const draft = page.frameLocator('iframe[title="Scoped draft"]').locator('output');
  await page.evaluate(() => window.showDock('alpha','alpha','one'));
  await draft.filter({hasText:'alpha one'}).waitFor();
  await page.evaluate(() => window.showDock('beta','alpha','one'));
  await page.locator('iframe[title="Scoped draft"]').waitFor({state:'detached'});
  await page.evaluate(() => window.showDock('beta','beta','two'));
  await draft.filter({hasText:'beta two'}).waitFor();
  await page.evaluate(() => window.showPopup('popup-a'));
  const popup = page.frameLocator('iframe[title="Scoped choices"]');
  const choice = popup.getByText('Next choice',{exact:true});
  await choice.waitFor();
  const rowBounds = await choice.boundingBox();
  const composerBounds = await page.locator('#composer').boundingBox();
  assert.ok(rowBounds.y >= 0 && rowBounds.y + rowBounds.height <= composerBounds.y);
  const firstChoice = popup.getByText('First choice',{exact:true});
  await firstChoice.waitFor();
  await popup.getByRole('textbox').fill('Next');
  await firstChoice.waitFor({state:'hidden'});
  await choice.click();
  assert.equal(await popup.locator('body').getAttribute('data-selected'),'popup-a/next');
  await choice.waitFor({state:'detached'});
  await page.evaluate(() => window.showPopup('popup-b'));
  await choice.waitFor();
  await page.locator('#composer').click();
  await choice.waitFor({state:'detached'});
  const receipt = page.frameLocator('iframe[title="checks"]').locator('output');
  for (const [digest, owner, expected, collision] of [
    ['first-revision','receipt-fixture','visible badge',true],
    ['next-revision','receipt-fixture','withheld'],
    ['first-revision','another-package','withheld'],
  ]) {
    await page.evaluate(args => window.showReceipt(...args), [digest, owner, collision]);
    await receipt.filter({hasText:expected}).waitFor();
    assert.equal(await receipt.innerText(), expected);
  }
  await page.evaluate(() => window.showOverlay());
  const overlay = page.frameLocator('iframe[title="Floating controls"]');
  await overlay.getByRole('button',{name:'Move',exact:true}).click({timeout:10000}).catch(async error => {
    console.error('Overlay geometry',await page.locator('iframe[title="Floating controls"]').evaluate(frame => ({
      hidden:frame.hidden,clip:getComputedStyle(frame).clipPath,rect:frame.getBoundingClientRect().toJSON(),
      target:document.elementFromPoint(215,70)?.tagName,
    })));
    throw error;
  });
  await overlay.getByRole('button',{name:'Moved'}).click();
  await overlay.getByRole('button',{name:'Read count'}).click();
  await overlay.getByRole('button',{name:'2',exact:true}).waitFor();
  await page.getByRole('button',{name:'Host action'}).click();
  await page.getByRole('button',{name:'Host clicked'}).waitFor();
  const drag = overlay.getByRole('button',{name:'Drag'});
  const start = await drag.boundingBox();
  await page.mouse.move(start.x+8,start.y+8);
  await page.mouse.down();
  await page.mouse.move(start.x+180,start.y+100,{steps:10});
  await page.mouse.up();
  await page.waitForFunction(() => document.elementFromPoint(220,250)?.matches('iframe[title="Floating controls"]'));
  const end = await drag.boundingBox();
  assert.ok(end.x > start.x+150 && end.y > start.y+70, 'pointer capture must follow the drag outside the old clip');
  await page.setViewportSize({width:800,height:500});
  await overlay.getByRole('button',{name:'Corner'}).click();
  assert.equal(await page.locator('iframe[title="Alternate controls"]').count(),0);
  await page.evaluate(() => window.removeFirstOverlay());
  await page.frameLocator('iframe[title="Alternate controls"]').getByRole('button',{name:'Alternate control'}).click();
  await page.locator('iframe[title="Floating controls"]').waitFor({state:'detached'});
  await page.evaluate(() => window.revoke());
  await page.locator('iframe[title="Alternate controls"]').waitFor({state:'detached'});
  assert.deepEqual(errors, []);
  console.log('Published checks card expanded for both tool calls in the sandboxed WebUI component.');
} finally {
  await browser?.close();
  server?.close();
  await rm(work, { recursive: true, force: true });
}
