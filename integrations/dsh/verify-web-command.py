"""Run a trusted DSH command from a real TUI and its authenticated WebUI."""
import fcntl
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import socket
import struct
import subprocess
import tempfile
import termios
import time
import threading

ROOT = Path(__file__).resolve().parents[2]
helper = importlib.util.spec_from_file_location("probe", Path(__file__).with_name("verify-tui.py"))
probe = importlib.util.module_from_spec(helper)
helper.loader.exec_module(probe)


def install(home, permission_mode):
    shutil.copytree(os.environ["DSH_P0_DIST"], home / "dsh/runtime/0.3.0-rc.2" / Path(__file__).with_name("runtime-tar.sha256").read_text().strip())
    profile = home / "dsh/profiles/atomcode"
    package = profile / "node_modules/web-clock"
    bundles = ["web-clock"]
    manifest = {"dsh":{"profile":{}}}
    package.mkdir(parents=True)
    if os.environ.get("DSH_TEST_CROSS_VIEWER"):
        viewer = package.parent / "clock-viewer"
        viewer.mkdir()
        (viewer / "package.json").write_text(json.dumps({
            "name":"clock-viewer","version":"1.0.0","type":"module","main":"./index.js",
            "exports":{".":"./index.js","./client":"./client.js"},
            "dsh":{"bundle":{"patch":"./rows.yml"},"client":{"platform":"web"}},
        }))
        (viewer / "rows.yml").write_text("- insert:\n    - id: clock-viewer\n      name: clock-viewer\n")
        (viewer / "index.js").write_text("export function apply() {}")
        (viewer / "client.js").write_text("""
window.__ModuleLoader__.load({id:'clock-viewer',factory(require) {
  const React = require('react')
  return {inject:['slots','sidebarRightTabs'],apply(ctx) {
    ctx.sidebarRightTabs.register({id:'foreign-clock-view',kind:'foreign-clock',patterns:['dsh-resource://remote-clock/**'],canOpen:address => !address.endsWith('/declined'),
      title:address => address.startsWith('dsh-resource://') ? 'Foreign '+address.split('/').pop() : 'Foreign clock viewer'})
    ctx.slots.inject('sidebar.right.pane.tab',() => ctx.slots.register({name:'sidebar.right.pane.tab',key:'foreign-clock-view'},
      ({useTabInfo,sessionId}) => {
        const {tab} = useTabInfo()
        return React.createElement('output',{},JSON.stringify([sessionId,tab.contentId,tab.navigation.params]))
      }))
  }}
}})
""")
        bundles.append("clock-viewer")
    installed = os.environ.get("DSH_INSTALLED_PROFILE")
    if installed:
        for name, version in [("dsh-devkit-plugin", "0.3.0"), ("dsh-integrations-plugin", "0.3.1")]:
            source = Path(installed) / "node_modules" / name
            assert json.loads((source / "package.json").read_text())["version"] == version
            shutil.copytree(source, profile / "node_modules" / name)
            bundles.append(name)
    manifest["dsh"]["profile"]["bundles"] = bundles
    (profile / "package.json").write_text(json.dumps(manifest))
    lock = profile / "pnpm-lock.yaml"
    if not lock.exists():
        lock.write_text("lockfileVersion: '9.0'")
    (package / "package.json").write_text(json.dumps({
        "name": "web-clock", "version": "1.0.0", "type": "module", "main": "./index.js",
        "exports": {".": "./index.js", "./client": "./client.js"},
        "dsh": {"bundle": {"patch": "./rows.yml"}, "client": {"platform": "web"}},
    }))
    (package / "client.js").write_text("""
window.__ModuleLoader__.load({id:'web-clock',factory(require) {
  const React = require('react')
  let overlayChoices = []
  return {inject:['slots'],apply(ctx) {
    ctx.get('sidebarRightTabs').register({id:'clock-sheet-body',kind:'clock-sheet',multiple:true,keepMounted:true,title:()=>'Clock sheet'})
    ctx.slots.inject('sidebar.right.pane.tab', () => ctx.slots.register(
      {name:'sidebar.right.pane.tab',key:'clock-sheet-body'},({useTabInfo}) => {
        const {tab,sidebar,panel} = useTabInfo()
        const initialSignal = React.useRef(tab.signal)
        const [refreshes,setRefreshes] = React.useState(0)
        React.useEffect(() => tab.actions.bindCommands({refresh:() => setRefreshes(n => n+1)}),[tab.actions])
        return React.createElement(React.Fragment,{},React.createElement('input',{'aria-label':'Sheet draft'}),React.createElement('button',{onClick:tab.actions.close},'Close sheet'),
          React.createElement('button',{onClick:() => ctx.get('sidebarRight').float(tab.id,{x:40,y:70,width:420,height:240})},'Float sheet'),
          React.createElement('button',{onClick:() => ctx.get('sidebarRight').dock(panel.id)},'Dock sheet'),
          React.createElement('button',{onClick:() => tab.actions.openTab('clock-sheet',{preferNewPane:true,params:{label:'another sheet'}})},'Prefer another pane'),
          React.createElement('output',{'data-tab-id':tab.id,'data-address':tab.contentId,'data-pane':panel.id,'data-floating':String(panel.isFloating),'data-live-signal':String(initialSignal.current === tab.signal && !tab.signal.aborted),'data-visible':String(tab.visible),'data-expanded':String(sidebar.expanded),'data-refreshes':refreshes},tab.navigation.params?.label))
      }))
    ctx.get('sidebarRightTabs').register({id:'clock-details-body',kind:'clock-details',priority:'fallback',patterns:['dsh-resource://clock/**','dsh-resource://remote-clock/**'],canOpen:address => !address.endsWith('/refused'),
      title:address=>address.startsWith('dsh-resource://') ? 'Clock '+address.split('/').pop() : 'Clock details'})
    ctx.slots.inject('sidebar.right.pane.tab', () => ctx.slots.register(
      {name:'sidebar.right.pane.tab',key:'clock-details-body'},({useTabInfo}) => {
        const {tab} = useTabInfo()
        return React.createElement(React.Fragment,{},
          React.createElement('output',{'data-tab-id':tab.id,'data-address':tab.contentId,'data-line':tab.navigation.params?.line},String(tab.navigation.revision)),
          React.createElement('button',{onClick:tab.actions.close},'Close resource'),
          React.createElement('button',{onClick:() => tab.actions.openResource(tab.contentId,{destination:'sidebar',params:{line:19}})},'Reveal docked copy'),
          React.createElement('button',{onClick:() => tab.actions.openTab('clock-sheet',{preferNewPane:true,params:{label:'beside resource'}})},'Open beside resource'))
      }))
    ctx.get('sidebarRightTabs').register({id:'clock-panel-body',kind:'clock-panel',title:()=>'Clock panel'})
    ctx.inject(['commandUi','remote','remote.commands'], scope => scope.commandUi.decorate({name:'web-clock',available:() => true,
      ui:{kind:'popupSelect',options:async () => overlayChoices,
        onSelect:async (_option,{sessionId}) => {
          const result = await scope.remote.commands.execute(sessionId,'/web-clock receipt',[])
          if (!result.ok || result.value.result.text !== 'clock receipt') throw Error('Selection was not confirmed')
        }}}))
    ctx.slots.inject('shell.overlay', () => ctx.slots.register(
      {name:'shell.overlay',id:'clock-overlay',label:() => 'Clock overlay'},
      () => {
        React.useLayoutEffect(() => {
          overlayChoices = [{id:'clock',label:'Choose decorated clock'}]
          return () => {overlayChoices = []}
        },[])
        const [text,setText] = React.useState('Read floating clock')
        if (text === 'floating reply') return React.createElement('output',{style:{position:'fixed',top:80,right:16,pointerEvents:'none'}},text)
        return React.createElement('button',{style:{position:'fixed',top:80,right:16},onClick:async () => {
          const response = await fetch('/clock/echo',{method:'POST',body:'floating reply'})
          setText(await response.text())
        }},text,React.createElement('img',{src:'./clock/pixel.png',alt:'','data-clock-pixel':true,
          onError:e => {e.currentTarget.dataset.loadError='true'}}))
      }))
    ctx.inject(['slots','connection','remote','remote.commands'], scope => scope.slots.inject('conversation.input.overlay', () =>
      scope.slots.register({name:'conversation.input.overlay',id:'clock-choice',label:() => 'Clock choices',
        inject:sessionId => ({owner:sessionId})}, ({owner}) => {
          const [text,setText] = React.useState('Choose clock')
          const [late,setLate] = React.useState('unobserved')
          const generation = React.useSyncExternalStore(scope.connection.generation.subscribe,scope.connection.generation.getSnapshot)
          React.useLayoutEffect(() => scope.remote.$on('commands/change',async () => {
            const result = await scope.remote.commands.list(owner)
            if (result.ok) setLate(result.value.some(item => item.name === 'web-late') ? 'published' : 'withdrawn')
          }),[owner])
          const style = {position:'absolute',right:0,bottom:'calc(100% + 4px)'}
          if (text !== 'Choose clock') return React.createElement('output',{style:{...style,pointerEvents:'none'}},text)
          return React.createElement('button',{style,'data-connected':Boolean(generation),'data-late':late,onClick:async () => {
            const reply = await scope.remote.commands.execute(owner,'/web-clock receipt',[])
            setText(reply.ok ? owner + ' ' + reply.value.result.text : reply.error.message)
          }},text)
        })))
    ctx.slots.inject('conversation.input.dock', () => ctx.slots.register(
      {name:'conversation.input.dock',id:'clock-input',label:() => 'Clock input'},
      ({input,session}) => React.createElement(React.Fragment,{},React.createElement('button',{
        onClick:() => ctx.get('sidebarRight').openTab('clock-panel',{preferNewPane:true,params:{source:'composer'}}),
      },'Open clock panel'),React.createElement('button',{onClick:() =>
        ctx.get('sidebarRight').openResource('dsh-resource://clock/one',{revealIfOpened:false,params:{line:51}})},'Copy one into dock'),...['one','two'].map(item => React.createElement('button',{key:item,onClick:() =>
        ctx.get('sidebarRight').openResource('dsh-resource://clock/'+item,{destination:'float',revealIfOpened:false,
          preferNewPane:true,paneId:'ignored-pane',params:{line:42}})},'Float '+item)),React.createElement('output',{'data-revision':input.draftRev,'data-attachments':JSON.stringify(input.attachmentIds),
        'data-claim':JSON.stringify(input.claim ?? null),'data-references':JSON.stringify(input.occurrences),'data-queue':JSON.stringify(input.queue),'data-running':String(session.running)},
        JSON.stringify([session.sessionId,input.phase,input.draft])))))
    ctx.inject(['slots','remote','remote.commands'], ctx => ctx.slots.inject('sidebar.right.pane.tab', () => ctx.slots.register(
      {name:'sidebar.right.pane.tab',key:'clock-panel-body',label:() => 'Clock fallback'},
      ({useTabInfo,sessionId}) => {
        const {sidebar,panel,tab} = useTabInfo()
        const [refreshes,setRefreshes] = React.useState(0)
        const [route,setRoute] = React.useState('Read clock route')
        const [remote,setRemote] = React.useState('Run scoped command')
        React.useEffect(() => tab.actions.bindCommands({refresh:() => setRefreshes(n => n + 1)}),[tab.actions])
        return React.createElement('section',{},React.createElement('output',{'data-tab-id':tab.id,'data-pane':panel.id},
          JSON.stringify([sessionId,tab.kind,tab.navigation.address,tab.visible,sidebar.fullscreen,refreshes,tab.navigation.revision,tab.navigation.params])),
          React.createElement('button',{onClick:() => tab.actions.openTab(tab.kind,{paneId:panel.id,preferNewPane:true,
            revealIfOpened:false,params:{source:'panel'}})},'Navigate from panel'),
          React.createElement('button',{onClick:e => {
            const rejected = ['https://example.test/clock','dsh-resource://unknown/key','dsh-resource://clock/refused'].every(address => {
              try {tab.actions.openResource(address); return false} catch {return true}
            })
            e.currentTarget.textContent = rejected ? 'All refused' : 'Unexpected navigation'
          }},'Check refused addresses'),
          React.createElement('button',{onClick:() => tab.actions.openResource('dsh-resource://clock/shared',{revealIfOpened:false,params:{line:17}})},'Duplicate shared resource here'),
          React.createElement('button',{onClick:() => tab.actions.openResource('dsh-resource://clock/shared',{preferNewPane:true,params:{line:11}})},'Inspect shared resource'),
          React.createElement('button',{onClick:() => tab.actions.openTab('clock-sheet',{preferNewPane:true,params:{label:'split sheet'}})},'Open sheet beside clock'),
          ...['red','blue'].map(label => React.createElement('button',{key:label,onClick:() =>
            tab.actions.openTab('clock-sheet',{params:{label}})},'Sheet '+label)),
          React.createElement('button',{onClick:() => tab.actions.openResource('dsh-resource://explicit/report',{kind:'foreign-clock',params:{line:31}})},'Open explicit viewer'),
          React.createElement('button',{onClick:() => tab.actions.openResource('dsh-resource://remote-clock/declined',{params:{line:23}})},'Open declined clock'),
          React.createElement('button',{onClick:() => tab.actions.openResource('dsh-resource://remote-clock/report',{replaceTab:true,params:{line:19}})},'Open foreign clock'),
          ...['first','second','copy'].map(item => React.createElement('button',{key:item,onClick:() =>
            tab.actions.openResource('dsh-resource://clock/'+(item==='copy'?'first':item),{params:{line:7},revealIfOpened:item!=='copy'})},'Resource '+item)),
          React.createElement('button',{onClick:() => tab.actions.openTab('clock-details',{replaceTab:true})},'Replace with details'),
          React.createElement('button',{'data-command-outcome':remote,onClick:async () => {
            try {
              const commands = ctx.remote.commands
              const listing = await commands.list(sessionId)
              if (!listing.ok) throw Error(listing.error.message)
              const item = listing.value.find(row => row.definitionId === 'fixture.clock')
              const foreign = await commands.execute('foreign-session','/web-clock receipt',[])
              const reply = await commands.execute(sessionId,'/web-clock receipt',[])
              if (!reply.ok) throw Error(reply.error.message)
              if (item?.name !== 'web-clock' || foreign.ok || !reply.value.commandId) throw Error('invalid command binding')
              const controller = new AbortController()
              const waiting = commands.execute(sessionId,'/web-wait',[],controller.signal)
              async function expectState(expected) {
                for (let attempt=0; attempt<50; attempt++) {
                  const state = await commands.execute(sessionId,'/web-wait state',[])
                  if (state.value?.result.text === expected) return
                  await new Promise(resolve => setTimeout(resolve,50))
                }
                throw Error('Missing command state: '+expected)
              }
              await expectState('running')
              controller.abort()
              if ((await waiting).ok) throw Error('Expected cancelled invocation')
              await expectState('cancelled')
              setRemote(reply.value.result.text)
            } catch (error) {setRemote(String(error))}
          }},remote),
          React.createElement('button',{onClick:async () => {
            const result = await fetch('/clock/echo',{method:'POST',body:'字节'})
            setRoute(result.status+' '+await result.text())
          }},route),
          React.createElement('button',{onClick:tab.actions.close},'Close clock panel'))
      })))
    ctx.slots.inject('integrations.tab', () => ctx.slots.register(
      {name:'integrations.tab',id:'clock',label:() => 'Clock'},
      () => React.createElement('button', {onClick:e => e.currentTarget.textContent='Clock checked'}, 'Check clock')))
    ctx.slots.inject('settings.section', () => ctx.slots.register(
      {name:'settings.section',id:'clock',label:() => 'Clock settings'},
      ({close}) => React.createElement('button', {onClick:close}, 'Close clock settings')))
    ctx.slots.inject('tool.call.toolview', () => ctx.slots.register(
      {name:'tool.call.toolview',key:'fixture_ask_permission'},
      props => React.createElement('details', {}, React.createElement('summary', {}, 'Clock approval'),
        React.createElement('pre', {}, JSON.stringify([props.sessionId,props.callId,props.block.content])))))
  }}
}})
""")
    if os.environ.get("DSH_TEST_LATE_SHORTCUT"):
        (package / "client.js").write_text("""
window.__ModuleLoader__.load({id:'web-clock',factory() {
  return {inject:['shortcuts'],apply(ctx) {
    let off
    let runs = 0
    addEventListener('clock-enable',() => {
      off?.()
      off = ctx.shortcuts.register({id:'clock.late',label:() => 'Late clock',aliases:[],
        defaults:{['web:'+ctx.shortcuts.platform]:{code:'Slash',modifiers:['primary']}},
        regions:['editable','terminal'],modals:[],resolve:({region}) => ({status:'handled',run() {
          document.body.dataset.clockRegion = region
          document.body.dataset.clockRuns = String(++runs)
        }})})
    })
    addEventListener('clock-enable-stop',() => {
      ctx.shortcuts.registerFixed({id:'response.stop',label:()=>'Stop',keys:['Esc','Esc'],
        group:'input',bindings:[{code:'Escape',modifiers:[]}]})
    },{once:true})
    addEventListener('clock-sequence',() => {
      const off = ctx.shortcuts.registerFixed({id:'clock.sequence',label:()=>'Sequence',keys:['K','L'],
        group:'application',bindings:[{code:'KeyK',secondCode:'KeyL',modifiers:['primary','shift']}]})
      const seen = []
      const unwatch = ctx.shortcuts.observeFixedInput(input => {
        seen.push(input.type === 'reset' ? 'reset' : input.gesture.code)
        document.body.dataset.clockSequence = JSON.stringify(seen)
        if (input.type === 'keydown') input.consume()
      })
      addEventListener('clock-sequence-off',() => { unwatch(); off() },{once:true})
    },{once:true})
    addEventListener('clock-rebind',async event => {
      delete document.body.dataset.clockSave
      const edit = event.detail === 'reset' ? {type:'reset',id:'clock.late'}
        : {type:'set',id:'clock.late',binding:{code:'KeyJ',modifiers:['primary','shift']}}
      const result = await ctx.shortcuts.edit(edit,
        ctx.shortcuts.config.getSnapshot().revision)
      document.body.dataset.clockSave = result.status
    })
    let releaseFixed
    addEventListener('clock-reserve',() => {
      releaseFixed = ctx.shortcuts.registerFixed({id:'clock.fixed',label:()=>'Fixed',keys:['/'],
        group:'input',bindings:[{code:'Slash',modifiers:['primary']}]})
    })
    addEventListener('clock-release',() => releaseFixed())
    addEventListener('clock-disable',() => off?.())
    document.body.dataset.clockRuns = '0'
  }}
}})
""")
    (package / "rows.yml").write_text("- insert:\n    - id: web-clock\n      name: web-clock\n")
    if os.environ.get("DSH_TEST_SESSION_IMAGE"):
        import base64
        css = (Path(os.environ["DSH_P0_DIST"]) / "browser/tool-card.css").read_text()
        font = re.search(r"data:font/woff2;base64,([a-zA-Z0-9+/=]+)", css)
        assert font, "Expected an embedded WOFF2 fixture in the pinned browser runtime"
        (package / "fixture.woff2").write_bytes(base64.b64decode(font[1], validate=True))
    (package / "index.js").write_text("""
import {resolveDshHome} from '@deepseek-ai/dsh-home-paths'
import {readFileSync,writeFileSync} from 'node:fs'
import {join} from 'node:path'
const expectedDirectory = EXPECTED_DIRECTORY
export const inject = ['credentials','agentDefaultModel','webServer','commands','userQuestions','storage','storageDomain','approval','tools','workingDirectory','fs']
export function apply(ctx) {
  if (resolveDshHome() !== EXPECTED_PLUGIN_HOME) throw Error('Unexpected DSH plugin home')
  writeFileSync(join(resolveDshHome(),'fixture-state'),'mounted')
  const selection = ctx.agentDefaultModel.currentSelection()
  if (selection.provider !== 'fixture' || selection.model !== 'fixture') throw Error('Unexpected runtime default model')
  if (VERIFY_PERMISSION && (!process.permission || process.permission.has('fs.write', expectedDirectory) || process.permission.has('child')))
    throw new Error('Expected Node permissions without project write access')
  ctx.webServer.register({kind:'exact',path:'/clock/tone.wav',handler(_,res) {
    res.writeHead(200,{'content-type':'audio/wav'})
    res.end(Buffer.from('UklGRnQAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YVAAAACAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgA==','base64'))
  }})
  ctx.webServer.register({kind:'exact',path:'/clock/themes/card.css',handler(_,res) {
    res.writeHead(200,{'content-type':'text/css; charset=utf-8'})
    res.end('.clock-linked { background-image:url("../pixel.png?linked"); color:red }')
  }})
  ctx.webServer.register({kind:'exact',path:'/clock/font.woff2',handler(_,res) {
    res.writeHead(200,{'content-type':'font/woff2'})
    res.end(readFileSync(new URL('./fixture.woff2',import.meta.url)))
  }})
  ctx.webServer.register({kind:'exact',path:'/clock/pixel.png',handler(_,res) {
    res.writeHead(200,{'content-type':'image/png'})
    res.end(Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC','base64'))
  }})
  ctx.webServer.register({kind:'exact',path:'/clock/events',handler(_,res) {res.write('ready')}})
  ctx.webServer.register({kind:'exact',path:'/clock/echo',async handler(req,res) {
    const chunks = []
    for await (const chunk of req) chunks.push(chunk)
    res.writeHead(201,{'content-type':'text/plain'})
    res.end(Buffer.concat(chunks))
  }})
  const waits = new Map()
  ctx.commands.register({name:'web-wait',description:'Wait for a browser cancellation',
    async handler({agent, rawInput, signal}) {
      const id = agent.session.id
      if (rawInput.trim() === 'state') return {kind:'success',text:waits.get(id) || 'idle'}
      waits.set(id,'running')
      const stop = AbortSignal.any([signal,AbortSignal.timeout(15000)])
      if (!stop.aborted) await new Promise(resolve => stop.addEventListener('abort',resolve,{once:true}))
      waits.set(id,signal.aborted ? 'cancelled' : 'timed out')
      return {kind:'success',text:waits.get(id)}
    },
  })
  ctx.inject(['llm'], scope => {
    scope.commands.register({name:'inspect-session-image',description:'Inspect the last session image',
      async handler({agent,signal}) {
        const block = agent.session.deriveMessages().flatMap(m => m.content).findLast(b => b.type === 'image')
        if (!block) throw Error('Missing session image')
        const messages = [{role:'user',content:[{type:'text',text:'plugin-vision-probe'},block]}]
        const tools = [{name:'image_width',description:'Count horizontal pixels',parameters:{type:'object',properties:{}}}]
        let call, finish, usage
        for await (const chunk of scope.llm.stream({...selection,messages,tools,signal})) {
          if (chunk.type === 'block-end' && chunk.block.type === 'tool-call') call = chunk.block
          if (chunk.type === 'usage') usage = chunk.usage
          if (chunk.type === 'finish') finish = chunk.reason.kind
        }
        if (finish !== 'tool-calls' || call?.name !== 'image_width' || call.arguments !== '{}')
          throw Error('Missing image width tool call: ' + finish)
        if (usage?.inputTokens !== 7 || usage?.cacheReadTokens !== 3) throw Error('Incorrect cache usage split')
        messages.push({id:'probe-assistant',role:'assistant',source:{kind:'model',provider:selection.provider,model:selection.model},content:[call]},
          {id:'probe-tool',role:'tool',source:{kind:'tool',callId:call.id},toolCallId:call.id,
          content:[{type:'text',text:String(block.attachment.width)}]})
        let text = ''
        for await (const chunk of scope.llm.stream({...selection,messages,tools,signal})) {
          if (chunk.type === 'text-delta') text += chunk.text
          if (chunk.type === 'finish' && chunk.reason.kind !== 'stop') throw Error(JSON.stringify(chunk.reason))
        }
        return {kind:'success',text}
      }})
  })
  const images = new Map()
  ctx.provide('attachments',{
    async saveImages(inputs) {
      return inputs.map(({data,mediaType}) => {
        const attachmentId = 'fixture-image-' + images.size
        images.set(attachmentId, data)
        return {attachmentId,mediaType,width:1,height:1,bytes:data.length}
      })
    },
  })
  ctx.commands.register({name:'web-image',description:'Inspect attached images',input:{hint:'images',attachments:true},
    handler({attachments}) {
      const valid = attachments.filter(block => block.type === 'image' && images.get(block.attachment.attachmentId)?.length === block.attachment.bytes)
      return {kind:'success',text:'Clock received images: ' + valid.length}
    },
  })
  ctx.tools.register({
    name:'fixture_ask_permission',description:'Ask a DSH permission question',
    parameters:{type:'object',properties:{withdraw:{type:'boolean'}}},
    output:{schema:{type:'string'},render:(_,text) => [{type:'text',text}]},
    execute({withdraw},exec) {
      return ctx.approval.request({agent:exec.agent,callId:exec.callId,toolName:'fixture-action',
        reason:'Allow the fixture action?',signal:withdraw ? AbortSignal.any([AbortSignal.timeout(1500),exec.signal]) : exec.signal})
    },
  })
  let removeLate
  ctx.commands.register({
    name: 'web-clock', description: 'Web clock fixture', definitionId:'fixture.clock', input: {hint:'<action>', attachments:false},
    async handler({agent,rawInput,signal}) {
      const key = rawInput.trim()
      if (key === 'publish') {
        removeLate = ctx.commands.register({name:'web-late',description:'Late clock command',handler:() => ({kind:'success',text:'late clock'})})
        return {kind:'success',text:'published'}
      }
      if (key === 'withdraw' && removeLate) {
        removeLate()
        removeLate = undefined
        return {kind:'success',text:'withdrawn'}
      }
      if (key === 'receipt') return {kind:'success',text:'clock receipt'}
      if (key === 'decline') return {kind:'error',text:'clock declined'}
      if (['tui','browser','idle'].includes(key)) {
        const cwd = await ctx.workingDirectory.ensure(agent,signal)
        if (ctx.workingDirectory.get(agent.session) !== cwd || cwd !== expectedDirectory)
          throw new Error('Unexpected working directory: ' + cwd)
        const entries = await ctx.fs.listDir(await ctx.fs.resolve('listing-fixture',{signal}),signal)
        const plain = entries.find(entry => entry.name === 'plugin-read-fixture')
        if (entries.length !== 2 || plain?.size !== 5)
          throw new Error('Unexpected directory entries')
        const file = plain.target
        const link = await ctx.fs.lstat('fixture-alias',{cwd},signal)
        const dangling = await ctx.fs.lstat('fixture-dangling',{cwd},signal)
        if (link?.type !== 'symlink' || dangling?.type !== 'symlink' || link.version === plain.version)
          throw new Error('Unexpected link metadata')
        const parentPath = 'fixture-dir-link/../plugin-read-fixture'
        const throughParent = await ctx.fs.lstat(parentPath,{cwd},signal)
        const resolvedParent = await ctx.fs.resolve(parentPath,{cwd,signal})
        if (throughParent?.version !== plain.version || resolvedParent.targetKey !== file.targetKey)
          throw new Error('Unexpected physical parent traversal')
        const info = await ctx.fs.stat(file,signal)
        if (info?.type !== 'file' || info.size !== 5 || !info.version)
          throw new Error('Unexpected native file metadata')
        const text = await ctx.fs.readText(file,signal)
        const parts = []
        for await (const part of await ctx.fs.streamText(file,signal)) parts.push(part)
        if (parts.join('') !== text) throw new Error('Unexpected streamed file text')
        const bytes = await ctx.fs.readByteRange(file,{offset:1,length:2},signal)
        if (text !== 'A字B' || bytes.length !== 2 || bytes[0] !== 0xe5 || bytes[1] !== 0xad)
          throw new Error('Unexpected native filesystem read')
        const output = await ctx.fs.resolve('plugin-output/' + key + '.txt',{signal})
        const intent = {kind:'createIfAbsent'}
        const created = await ctx.fs.writeText(output,key,intent,signal)
        if (created.operation !== 'create' || created.before !== null || created.after !== key ||
            created.version !== (await ctx.fs.stat(output,signal)).version)
          throw new Error('Unexpected guarded create receipt')
        let collision
        try { await ctx.fs.writeText(output,'replacement',intent,signal) } catch (error) { collision = error.code }
        if (collision !== 'FS_NOT_OBSERVED') throw new Error('Expected creation conflict')
        const targetVersion = {kind:'replaceIfVersion',version:created.version}
        const updated = await ctx.fs.writeText(output,key+' updated',targetVersion,signal)
        if (updated.operation !== 'update' || updated.before !== key || updated.version === created.version)
          throw new Error('Unexpected versioned replacement receipt')
        let stale
        try { await ctx.fs.writeText(output,'obsolete',targetVersion,signal) } catch (error) { stale = error.code }
        if (stale !== 'FS_STALE_VERSION') throw new Error('Expected stale write to fail')
        const edited = await ctx.fs.editText(output,{oldString:'updated',newString:'edited',replaceAll:false},
          {version:updated.version},signal)
        if (edited.before !== key+' updated' || edited.after !== key+' edited') throw new Error('Unexpected edit receipt')
        const patched = await ctx.fs.patchText(output,[{oldLines:[key+' edited'],newLines:[key+' patched'],
          lineNumber:1,isEndOfFile:true}],{version:edited.version},signal)
        if (patched.before !== edited.after || patched.after !== key+' patched'+String.fromCharCode(10))
          throw new Error('Unexpected patch receipt')
        const published = await ctx.fs.writeText(output,key+' published',undefined,signal)
        if (published.operation !== 'update' || published.before !== patched.after || published.after !== key+' published')
          throw new Error('Unexpected overwrite receipt')
        const domain = await ctx.storage.domain.open({name:'web_clock',version:1,tables:{
          visits:{valueSchema:{parse(value) {
            if (typeof value !== 'string') throw new Error('Expected a visit label')
            return value
          }}},
        }})
        try {
          const visits = domain.table('visits')
          const previous = {browser:'tui', idle:'browser'}[key]
          if (previous && visits.get(previous) !== previous) throw new Error('Missing visit: ' + previous)
          await visits.put(key, key)
        } finally { await domain.close() }
      }
      if (['direct','direct-abort'].includes(rawInput.trim())) {
        try {
          const {answers} = await ctx.userQuestions.ask({agent,signal:rawInput.trim() === 'direct-abort' ? AbortSignal.timeout(1500) : signal,questions:[{id:'project-label',question:'Name this fixture',detail:'Shown by the DSH plugin',header:'Direct',options:[{label:'Amber'}]}]})
          return {kind:'success',text:'direct reply ' + JSON.stringify(answers)}
        } catch (error) {
          return {kind:'success',text:'direct error ' + error.code}
        }
      }
      if (['attempt-followup','question','batch-question'].includes(rawInput.trim())) {
        agent.followup({role:'user',content:[{type:'text',text:rawInput.trim().endsWith('question') ? 'ask the fixture ' + rawInput.trim() : 'requires approval'}]})
        await agent.whenIdle()
      }
      return {kind:'success', text:'clock-result' + rawInput}
    },
  })
}
""".replace("EXPECTED_PLUGIN_HOME", json.dumps(str((home / "dsh/plugin-home").resolve()))).replace("EXPECTED_DIRECTORY", json.dumps(str(home.parent))).replace("VERIFY_PERMISSION", json.dumps(permission_mode)))


def configure_model(home, model_port):
    home.mkdir(parents=True, exist_ok=True)
    (home / "config.toml").write_text(
        'default_provider="fixture"\n[providers.fixture]\ntype="openai"\n'
        f'api_key="fixture"\nmodel="fixture"\nbase_url="http://127.0.0.1:{model_port}/v1"\ncontext_window=16000\n'
        + ('supports_vision=true\n' if os.environ.get('DSH_TEST_SESSION_IMAGE') else '')
    )


def enter(master, line):
    os.write(master, line.encode())
    time.sleep(0.3)
    os.write(master, b"\r")


def launch_token(master):
    screen = bytearray()
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if select.select([master], [], [], 0.2)[0]:
            screen.extend(os.read(master, 65536))
        plain = re.sub(rb"\x1b\[[0-9;?<>]*[a-zA-Z]", b"", screen)
        match = re.search(rb"token=([a-f0-9]{32})", plain)
        if match:
            return match.group(1).decode()
    raise RuntimeError("The embedded WebUI did not display a launch URL")


def drain_terminal(master):
    # Keep terminal redraws from blocking the process that hosts the web server.
    try:
        while os.read(master, 65536):
            pass
    except OSError:
        pass


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path != self.server.release_path:
            self.send_error(404)
            return
        self.server.release_requests.append(self.path)
        with self.server.archive.open("rb") as payload:
            self.send_response(200)
            self.send_header("Content-Length", str(os.fstat(payload.fileno()).st_size))
            self.end_headers()
            shutil.copyfileobj(payload, self.wfile)

    def do_POST(self):
        with self.server.calls.open("a") as calls:
            calls.write("request\n")
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if any(m["role"] == "user" and "hold-command-test" in str(m["content"]) for m in body["messages"]):
            self.server.waiting.touch()
            deadline = time.monotonic() + 45
            while not self.server.release.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        chunk = {"id": "test", "choices": [{"index": 0, "delta": {"content": "model finished"},
                                            "finish_reason": "stop"}]}
        messages = body["messages"]
        last_assistant = max((i for i, message in enumerate(messages) if message["role"] == "assistant"), default=-1)
        pending = messages[last_assistant + 1:]
        question = next((str(m["content"]) for m in pending if m["role"] == "user" and "ask the fixture " in str(m["content"])), None)
        answer = next((m for m in pending if m["role"] == "tool" and m.get("tool_call_id", "").startswith("label-choice-")), None)
        direct = any(m["role"] == "user" and "direct-permission-fixture" in str(m["content"]) for m in pending)
        approval = next((m for m in pending if m.get("tool_call_id", "").startswith("direct-approval-")), None)
        if any(m["role"] == "user" and "published-card-fixture" in str(m["content"]) for m in pending):
            call = {"index": 0, "id": "published-card-1", "type": "function",
                    "function": {"name": "checks", "arguments": '{"name":"typecheck"}'}}
            chunk["choices"] = [{"index": 0, "delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}]
        elif any(m.get("tool_call_id") == "published-card-1" for m in pending):
            report = next(m["content"] for m in pending if m.get("tool_call_id") == "published-card-1")
            self.server.devkit_report.write_text(str(report))
        elif direct:
            call = {"index": 0, "id": "direct-approval-" + str(len(messages)), "type": "function",
                    "function": {"name": "fixture_ask_permission", "arguments": json.dumps({"withdraw": any("withdraw" in str(m["content"]) for m in pending if m["role"] == "user")})}}
            chunk["choices"] = [{"index": 0, "delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}]
        elif approval:
            chunk["choices"][0]["delta"]["content"] = "Plugin decision: " + str(approval["content"])
        elif question:
            args = {"header": "Fixture", "question": "Which workspace label?", "mode": "text"}
            if "batch-question" in question:
                args = {"questions": [args, {"header": "Region", "question": "Which region?", "mode": "text"}]}
            call = {"index": 0, "id": "label-choice-" + str(len(messages)), "type": "function",
                    "function": {"name": "request_user_input", "arguments": json.dumps(args)}}
            chunk["choices"] = [{"index": 0, "delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}]
        elif answer:
            self.server.question_result.write_text(str(answer["content"]))
        if any("plugin-vision-probe" in str(m.get("content")) for m in messages):
            expected = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC"
            assert any(block.get("image_url",{}).get("url") == expected for m in messages
                       if isinstance(m.get("content"), list) for block in m["content"]), messages
            chunk["usage"] = {"prompt_tokens":10,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":3}}
            assert [t["function"]["name"] for t in body["tools"]] == ["image_width"]
            if messages[-1]["role"] == "tool":
                assert messages[-1]["tool_call_id"] == "measure-1" and messages[-1]["content"] == "1", messages[-1]
                assert messages[-2]["tool_calls"][0]["id"] == "measure-1"
                chunk["choices"][0]["delta"]["content"] = "Plugin received the session PNG"
            else:
                chunk["choices"] = [{"index":0,"delta":{"tool_calls":[{"index":0,"id":"measure-1","type":"function",
                    "function":{"name":"image_width","arguments":"{}"}}]},"finish_reason":"tool_calls"}]
        if any(m["role"]=="user" and "native-model-probe" in str(m["content"]) for m in messages):
            assert body["model"] == "fixture"
            chunk["choices"] = [{"index":0,"delta":{"content":"Native model fixture reply"},"finish_reason":"stop"}]
            chunk["usage"] = {"prompt_tokens":13,"completion_tokens":7,"total_tokens":20}
        self.wfile.write(("data: " + json.dumps(chunk) + "\n\ndata: [DONE]\n\n").encode())


def main():
    binary = Path(os.environ.get("ATOMCODE_BIN", ROOT / "target/debug/atomcode")).resolve()
    with tempfile.TemporaryDirectory(prefix="dsh-web-command-") as directory, ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        root = Path(directory).resolve()
        listing = root / "listing-fixture"
        listing.mkdir()
        (listing / "plugin-read-fixture").write_text("A字B", encoding="utf-8")
        (root / "fixture-alias").symlink_to(listing / "plugin-read-fixture")
        (root / "fixture-dangling").symlink_to(listing / "missing")
        (root / "fixture-dir-link").symlink_to(listing / "child")
        (listing / "child").mkdir()
        home = root / "product"
        server.devkit_report = root / "devkit-report"
        server.question_result = root / "question-result"
        server.calls = root / "provider-calls"
        server.waiting = root / "provider-waiting"
        server.release = root / "provider-release"
        threading.Thread(target=server.serve_forever, daemon=True).start()
        permission_mode = os.environ.get("DSH_TEST_NODE_PERMISSION") == "1"
        pet_first_use = os.environ.get("DSH_TEST_PET_UI") == "1" and bool(os.environ.get("DSH_RUNTIME_ARCHIVE"))
        server.release_path = None
        server.release_requests = []
        configure_model(home, server.server_port)
        if pet_first_use:
            upstream = Path(__file__).with_name("runtime-version").read_text().strip()
            pin = Path(__file__).with_name("runtime-tar.sha256").read_text().strip()
            server.release_path = f"/{upstream}-{pin[:12]}/dsh-runtime.tar.gz"
            server.archive = Path(os.environ["DSH_RUNTIME_ARCHIVE"]).resolve(strict=True)
        else:
            install(home, permission_mode)
        env = dict(os.environ, ATOMCODE_HOME=str(home), TERM="xterm-256color")
        if permission_mode:
            env["ATOMCODE_DSH_NODE_PERMISSION"] = "1"
        if pet_first_use:
            env["ATOMCODE_DSH_RUNTIME_BASE"] = f"http://127.0.0.1:{server.server_port}"
        else:
            subprocess.run([binary, "--no-telemetry", "plugin", "trust", "dsh:web-clock"],
                           env=env, cwd=root, check=True)
        if os.environ.get("DSH_TEST_CROSS_VIEWER"):
            subprocess.run([binary,"--no-telemetry","plugin","trust","dsh:clock-viewer"],env=env,cwd=root,check=True)
        if os.environ.get("DSH_TEST_SESSION_IMAGE"):
            subprocess.run([binary,"--no-telemetry","plugin","allow-dsh-model","web-clock"],env=env,cwd=root,check=True)
        if os.environ.get("DSH_INSTALLED_PROFILE"):
            for name in ["dsh-devkit-plugin", "dsh-integrations-plugin"]:
                subprocess.run([binary, "--no-telemetry", "plugin", "trust", "dsh:" + name],
                               env=env, cwd=root, check=True)
        prior_sessions = set()
        if os.environ.get("DSH_TEST_PARKED_PANEL"):
            subprocess.run([binary,"--no-telemetry","-C",root,"-p","Parked panel history"],env=env,cwd=root,check=True,timeout=60)
            prior_sessions = set((home / "sessions").glob("*/*.index"))
            historical, = prior_sessions
            env["DSH_TEST_HISTORY_SESSION"] = historical.stem
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 44, 180, 0, 0))
        child = subprocess.Popen(
            [binary, "--dev", "--lang", "en", "--no-telemetry", "--tui", "--no-mouse", "-C", root],
            env=env, cwd=root, stdin=slave, stdout=slave, stderr=slave, start_new_session=True,
        )
        os.close(slave)
        try:
            probe.wait_text(master, child, "Ask AtomCode")
            if pet_first_use:
                enter(master, "Start a pet session")
                probe.wait_text(master, child, "model finished", 20)
                assert not server.release_requests and not (home / "dsh/runtime").exists()
            else:
                enter(master, "/web-clock tui")
                probe.wait_text(master, child, "clock-result tui", 15)
                enter(master, "/web-clock direct")
                probe.wait_text(master, child, "Name this fixture", 15)
                os.write(master, b"\r")
                probe.wait_text(master, child, "direct reply", 15)
                enter(master, "direct-permission-fixture withdraw")
                probe.wait_text(master, child, "Plugin decision: cancelled", 15)
            if os.environ.get("DSH_INSTALLED_PROFILE"):
                (root / "dsh-checks.json").write_text(json.dumps({"checks":{"typecheck":{
                    "run":"printf devkit-recipe > devkit-result", "parse":"generic"}}}))
            enter(master, f"/webui --no-open --port {port}")
            token = launch_token(master)
            threading.Thread(target=drain_terminal, args=(master,), daemon=True).start()
            index, = set((home / "sessions").glob("*/*.index")) - prior_sessions
            if os.environ.get("DSH_TEST_LATE_SHORTCUT"):
                subprocess.run(["node","scripts/dsh-late-shortcut-e2e.mjs"],cwd=ROOT / "webui",
                    env=dict(env,TEST_PORT=str(port),TEST_SESSION=index.stem,TEST_TOKEN=token),check=True,timeout=100)
                return
            if os.environ.get("DSH_TEST_SESSION_IMAGE"):
                subprocess.run(["node","scripts/dsh-session-image-e2e.mjs"],cwd=ROOT / "webui",
                    env=dict(env,TEST_PORT=str(port),TEST_SESSION=index.stem,TEST_TOKEN=token),check=True,timeout=100)
                return
            if os.environ.get("DSH_TEST_PET_UI") == "1":
                subprocess.run(["node","scripts/dsh-pet-e2e.mjs"],cwd=ROOT / "webui",
                    env=dict(env,TEST_PORT=str(port),TEST_SESSION=index.stem,TEST_TOKEN=token),check=True)
                if pet_first_use:
                    assert server.release_requests == [server.release_path], server.release_requests
                usage=json.loads(index.read_text())["detached_model_usage"]
                assert any(row["provider_id"]=="fixture" and row["model_id"]=="fixture" and
                    row["tokens"]["input"]==13 and row["tokens"]["output"]==7 for row in usage), usage
                return
            if os.environ.get("DSH_INSTALLED_PROFILE"):
                enter(master, "published-card-fixture")
            subprocess.run(["node", "scripts/dsh-command-e2e.mjs"], cwd=ROOT / "webui",
                           env=dict(env, TEST_PORT=str(port), TEST_SESSION=index.stem, TEST_TOKEN=token, TEST_DIR=str(root)),
                           check=True)
            if any(os.environ.get(mode) for mode in ("DSH_TEST_CROSS_VIEWER","DSH_TEST_PARKED_PANEL","DSH_TEST_SPLIT_PANEL","DSH_TEST_PUBLISHED_CARD_ONLY")):
                return
            for frontend in ("tui", "browser", "idle"):
                assert (root / "plugin-output" / (frontend + ".txt")).read_text() == frontend + " published"
        finally:
            server.release.touch()
            server.shutdown()
            child.terminate()
            try:
                child.wait(timeout=10)
            finally:
                os.close(master)


if __name__ == "__main__":
    main()
