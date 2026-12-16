import {BrowserShortcuts} from './shortcuts.mjs'
import {installCommandUi} from './command-ui.mjs'
import {installRemoteCommands} from './remote-commands.mjs'
// Each opaque iframe owns its DSH browser context and one call's render tree.
import {observeOverlay} from './overlay.mjs'
import {installPluginStyles} from './styles.mjs'
import {installPluginResources} from './resources.mjs'
import {installPluginFetch} from './fetch.mjs'
import * as React from 'react'
import {Context,FiberState} from '@deepseek-ai/cordis'
import {createClientModuleSystem} from '@deepseek-ai/dsh-client-modules/client'
import * as UiRenderer from '@deepseek-ai/dsh-client-ui-renderer/client'
import * as UiSlots from '@deepseek-ai/dsh-client-ui-slots/client'
import {PartialArguments} from '@deepseek-ai/dsh-util-values'
import {ConversationNodeAssembler} from 'dsh-card-assembler'
import {chatViewDefinition} from 'dsh-chat-snapshot'
import {nativeHistory} from '../sidecar/history.mjs'
import {ConversationEventRegistry} from 'dsh-card-events'
import {SidebarRightTabRegistry} from 'dsh-sidebar-tab-registry'
import {randomUUID} from '@deepseek-ai/dsh-util-crypto'
import {pageAddress} from 'dsh-sidebar-address'
import {useDisclosure} from 'dsh-card-disclosure'
import {LocaleRuntime,COMMON_NS,SETTINGS_NS} from 'dsh-browser-locale'
import * as common from 'dsh-common-dictionaries'
import * as settings from 'dsh-settings-dictionaries'
import platformModules from 'atomcode-dsh-platform'

const ctx = new Context()
const slot = 'tool.call.toolview'
const overlaySlot = 'shell.overlay'
const tailSlot = 'conversation.chat.turnTail'
const inputOverlaySlot = 'conversation.input.overlay'
const dockSlot = 'conversation.input.dock'
const panelSlot = 'sidebar.right.pane.tab'
const sidebarTabs = new SidebarRightTabRegistry(ctx)
function panelDefinition(key) {
  return sidebarTabs.entries().find(definition => definition.id === key)
}
const workbenchPane = 'workbench'
const panelLife = new AbortController()
let panelCommands
const panelActions = {
  close:() => channel.port1.postMessage({type:'atomcode.dsh.panel-close'}),
  openTab(kind,options = {}) {
    const {replaceTab,...placement} = options
    ctx.get('sidebarRight').openTab(kind,{paneId:view.info.panel.id,...placement,
      replaceTab:replaceTab === true ? view.info.tab.id : undefined})
  },
  openResource(address,options = {}) {
    const {replaceTab,...placement} = options
    ctx.get('sidebarRight').openResource(address,{paneId:view.info.panel.id,...placement,
      replaceTab:replaceTab === true ? view.info.tab.id : undefined})
  },
  bindCommands(commands) {
    panelCommands = commands
    const notify = () => channel.port1.postMessage({type:'atomcode.dsh.panel-commands',refresh:typeof panelCommands?.refresh === 'function'})
    notify()
    return () => {
      if (panelCommands !== commands) return
      panelCommands = undefined
      notify()
    }
  },
}
const settingsSlot = 'settings.section'
const mount = document.getElementById('root')
const name = mount.dataset.module
const contributors = JSON.parse(mount.dataset.contributors || '[]')
if (mount.dataset.routes === 'true') {
  installPluginFetch(mount.dataset.token)
  installPluginResources()
  installPluginStyles()
}
let viewerCatalog = []
window.addEventListener('message',event => {
  if (event.source === parent && event.data?.token === mount.dataset.token && event.data.type === 'atomcode.dsh.viewers')
    viewerCatalog = event.data.rows
})
function resourceCandidates(address, kind) {
  if (!viewerCatalog.some(row => row.owner !== name)) {
    const claim = sidebarTabs.claim(address,kind)
    return [{owner:name,id:sidebarTabs.get(claim.kind).id,title:claim.title}]
  }
  // Use the pinned registry for glob specificity, priority bands and kind takeover.
  const context = new Context()
  try {
    const registry = new SidebarRightTabRegistry(context)
    const owners = new Map()
    const register = (owner,definition) => {
      registry.register(definition)
      owners.set(definition.id,owner)
    }
    let local = false
    for (const row of viewerCatalog) {
      if (row.owner !== name) register(row.owner,row)
      else if (!local) {
        for (const definition of sidebarTabs.entries()) register(name,definition)
        local = true
      }
    }
    if (!local) for (const definition of sidebarTabs.entries()) register(name,definition)
    const definitions = kind === undefined ? registry.candidates(address) : [registry.get(kind)].filter(Boolean)
    const candidates = []
    for (const definition of definitions) {
      const owner = owners.get(definition.id)
      if (owner === name) {
        if (kind !== undefined && definition.canOpen && !definition.canOpen(address)) break
        candidates.push({owner,id:definition.id,title:definition.title(address)})
        break
      }
      candidates.push({owner,id:definition.id})
    }
    if (!candidates.length) throw Error('No DSH viewer accepts '+address)
    return candidates
  } finally { context.fiber.dispose() }
}
const expected = new Set([name,...contributors])
const loaded = new Set()
const facade = {mode:'queue',pendingQueue:[]}
const modules = createClientModuleSystem(facade,{id:'atomcode-card',exports:{}},{
  boot:{rev:'1',entries:[],batches:[]},
  staticModules:platformModules,
})
ctx.provide('modules',modules)
ctx.provide('uiConversation',{events:new ConversationEventRegistry(ctx)})
let view
let composerPopup
function refreshView() {
  view = {...view}
  for (const listener of listeners) listener()
}
const listeners = new Set()
function subscribe(listener) {
  listeners.add(listener)
  return () => listeners.delete(listener)
}
function CardRoot({renderSlot}) {
  const owner = React.useSyncExternalStore(subscribe,() => view)
  if (owner?.type === overlaySlot || owner?.type === inputOverlaySlot) {
    const layers = (owner.ids ?? [owner.id]).map(id =>
      React.createElement(React.Fragment,{key:id},renderSlot(owner.type,{},{only:id})))
    if (composerPopup?.ready) layers.push(React.createElement('div',{
      key:'$composer-popup', 'data-composer-card':'', 'data-composer-overlay':'',
      style:{position:'fixed',height:0,zIndex:2147483647,...composerPopup.position},
    },renderSlot(inputOverlaySlot,{},{only:'command-popup'})))
    return layers
  }
  if (owner?.type === tailSlot) return renderSlot(tailSlot,owner.props,{only:owner.id})
  if (owner?.type === dockSlot) return renderSlot(dockSlot,owner.zone,{only:owner.id})
  if (owner?.type === panelSlot) return renderSlot(panelSlot,{},{
    entryKey:owner.id, hookContext:owner.info,
  })
  if (owner?.type === settingsSlot) return renderSlot(settingsSlot,{
    close:() => channel.port1.postMessage({type:'atomcode.dsh.settings-close'}),
  },{only:owner.id})
  return owner ? renderSlot(slot,owner,{entryKey:owner.toolName}) : null
}
let pluginFiber
// The DSH registry labels each live slot injection, including contributions
// waiting for a declaration that this browser host does not implement.
function unsupportedSlots(effects, found = new Set()) {
  for (const effect of effects) {
    const label = effect.label ?? ''
    if (label.startsWith('slots.inject("') && label.endsWith('")')) {
      let key
      try { key = JSON.parse(label.slice('slots.inject('.length, -1)) } catch { continue }
      if (typeof key === 'string' && key !== slot && key !== settingsSlot && key !== panelSlot && key !== dockSlot && key !== tailSlot && key !== overlaySlot && key !== inputOverlaySlot) found.add(key)
    }
    unsupportedSlots(effect.children, found)
  }
  return found
}
let commandUi
let activation
window.__ModuleLoader__ = {load(registration) {
  if (!expected.has(registration.id) || loaded.has(registration.id)) throw Error('Unexpected card module')
  facade.load(registration)
  loaded.add(registration.id)
}}
async function activate() {
  await ctx.plugin(UiRenderer).await()
  const lang = document.documentElement.lang || 'en'
  const locale = new LocaleRuntime(ctx,undefined,{languages:[lang],preference:lang})
  for (const [id,label] of [['ja','日本語'],['es','Español'],['fr','Français'],['de','Deutsch'],['ru','Русский'],['pt','Português']]) {
    ctx.effect(() => locale.addLanguage({id,label,fallback:'en'}))
  }
  ctx.effect(() => locale.register(COMMON_NS,common))
  ctx.effect(() => locale.register(SETTINGS_NS,settings))
  ctx.provide('sidebarRightTabs',sidebarTabs)
  ctx.provide('locale',locale)
  ctx.slots.installLocale(locale)
  ctx.slots.register({name:'root',children:{[slot]:{kind:'keyed',scope:'session'},[settingsSlot]:{kind:'list',scope:'root'},
    [inputOverlaySlot]:{kind:'list',scope:'session'},[overlaySlot]:{kind:'list',scope:'root'},[dockSlot]:{kind:'list',scope:'session'},[tailSlot]:{kind:'list',scope:'session'},
    [panelSlot]:{kind:'keyed',scope:'session',inject:{hooks:{tabInfo:(_standard,info) => () => info}}}}},CardRoot)
  if (mount.dataset.routes === 'true') {
    await ctx.plugin(BrowserShortcuts).await()
    const shortcuts = ctx.shortcuts
    shortcuts.publish = () => channel.port1.postMessage({type:'atomcode.dsh.shortcuts',rows:shortcuts.bindings()})
    ctx.effect(() => shortcuts.catalog.subscribe(shortcuts.publish))
    ctx.effect(() => shortcuts.fixedCatalog.subscribe(shortcuts.publish))
    function openPanel(definition,options,resource,candidates) {
      if (Object.keys(options).some(key => !['params','revealIfOpened','paneId','preferNewPane','replaceTab'].includes(key)))
        throw Error('DSH panel placement is unavailable')
      if (options.paneId !== undefined && typeof options.paneId !== 'string') throw Error('Unknown DSH workbench pane')
      parent.postMessage({type:'atomcode.dsh.open-panel',token:mount.dataset.token,id:definition.id,
        params:options.params,replaceTab:options.replaceTab,paneId:options.paneId,preferNewPane:options.preferNewPane === true,resource,candidates},'*')
    }
    ctx.provide('sidebarRight',{
      float(id,rect) { parent.postMessage({type:'atomcode.dsh.move-panel',token:mount.dataset.token,operation:'float',id,rect},'*') },
      dock(id) { parent.postMessage({type:'atomcode.dsh.move-panel',token:mount.dataset.token,operation:'dock',id},'*') },
      openTab(kind,options = {}) {
        const definition = sidebarTabs.get(kind)
        if (!definition) throw Error('Unknown DSH panel kind')
        const address = definition.multiple === true ? pageAddress(kind)+'/'+randomUUID() : undefined
        openPanel(definition,options,address && {address,title:definition.title(address),duplicate:true})
      },
      openResource(address,options = {}) {
        if (typeof address !== 'string' || !address.startsWith('dsh-resource://')) throw Error('Expected a DSH resource address')
        const {kind,destination,...placement} = options
        if (destination !== undefined && destination !== 'sidebar' && destination !== 'float') throw Error('Unknown DSH resource destination')
        const candidates = resourceCandidates(address,kind)
        const target = destination ? {params:options.params} : placement
        openPanel(candidates[0],target,{address,destination,title:candidates[0].title ?? '',duplicate:target.revealIfOpened === false},candidates)
      },
    })
    await installRemoteCommands(ctx,mount.dataset.token,mount.dataset.session)
    commandUi = await installCommandUi(ctx,mount)
  }
  const plugin = await modules.import(name)
  pluginFiber = ctx.plugin(plugin)
  await pluginFiber.await()
  for (const id of contributors) {
    if (!loaded.has(id)) continue
    try {
      const contributor = await modules.import(id)
      await ctx.plugin(contributor).await()
    } catch (error) {
      console.error('Could not activate settings contributor',id,error)
    }
  }
}
const channel = new MessageChannel()
let binding
let unmount
channel.port1.onmessage = async ({data,ports}) => {
  if (data?.type === 'atomcode.dsh.claim-viewer' && ports.length === 1) {
    const definition = panelDefinition(data.id)
    try {
      const title = definition && (!definition.canOpen || definition.canOpen(data.address)) ? definition.title(data.address) : null
      ports[0].postMessage({title})
    } catch { ports[0].postMessage({error:true}) }
    finally { ports[0].close() }
    return
  }
  if (data?.type === 'atomcode.dsh.new-page') {
    const tab = panelDefinition(data.id)
    if (tab?.multiple === true) ctx.get('sidebarRight')?.openTab(tab.kind)
    return
  }
  if (data?.type === 'atomcode.dsh.shortcut-fixed') { ctx.get('shortcuts')?.receiveFixed(data); return }
  if (data?.type === 'atomcode.dsh.shortcut-run') { ctx.get('shortcuts')?.invoke(data); return }
  if (mount.dataset.commandSurface === '$resident' && view?.type === overlaySlot) {
    if (data?.type === 'atomcode.dsh.command-open' && data.sessionId === mount.dataset.session) {
      commandUi.release()
      const opening = composerPopup = {id:data.openId,ready:false}
      const reply = {postMessage:message => {
        if (composerPopup === opening) channel.port1.postMessage({...message,openId:opening.id})
      }}
      try {
        await commandUi.open(data.name,reply)
        if (composerPopup === opening) {opening.ready = true; refreshView()}
      } catch (error) { reply.postMessage({type:'atomcode.dsh.command-error',error:String(error)}) }
      return
    }
    if (data?.openId && data.openId === composerPopup?.id) {
      if (data.type === 'atomcode.dsh.command-position') {
        composerPopup.position = {left:data.left,top:data.top,width:data.width}
        refreshView()
        return
      }
      if (data.type === 'atomcode.dsh.command-release') {
        composerPopup = undefined
        commandUi.release()
        refreshView()
        return
      }
    }
  }
  if (data?.type === 'atomcode.dsh.composer-pointer' && (view?.type === inputOverlaySlot || (composerPopup && data.openId === composerPopup.id))) {
    const target = data.insideComposer ? mount : document.body
    target.dispatchEvent(new PointerEvent('pointerdown',{bubbles:true}))
    return
  }
  if (data?.type === 'atomcode.dsh.panel-refresh' && view?.type === panelSlot) {
    panelCommands?.refresh?.()
    return
  }
  if (!data || ![slot,settingsSlot,panelSlot,dockSlot,tailSlot,overlaySlot,inputOverlaySlot].includes(data.type) || !activation) return
  const identity = JSON.stringify([data.type,data.sessionId,data.callId,data.toolName,data.id,data.turn])
  if (binding !== undefined && binding !== identity) return
  binding = identity
  await activation
  if (data.type === slot) {
    const block = data.block
    block.args = PartialArguments.fromText(block.argsRaw ?? block.call?.argsRaw ?? '{}')
    view = {...data,useDisclosure}
  } else if (data.type === tailSlot) {
    const project = nativeHistory(data.sessionId)
    const assembler = new ConversationNodeAssembler(ctx.uiConversation.events,{entries:() => [chatViewDefinition]})
    const entries = data.records.flatMap(project).map((event,i) => ({type:'event',event:{...event,seq:i+1}}))
    assembler.replaceWindow(entries,false)
    assembler.activateTarget('chat')
    assembler.flush()
    const turn = assembler.snapshot('chat').timeline.turns.get(data.turn)
    if (!turn?.end) return
    view = {type:tailSlot,id:data.id,props:{turn,seq:turn.end.seq}}
  } else if (data.type === dockSlot) {
    if (data.zone?.session?.sessionId !== data.sessionId) return
    view = {type:dockSlot,id:data.id,zone:data.zone}
  } else if (data.type === panelSlot) {
    const {id,title,sessionId,fullscreen} = data
    const tabId = data.navigation?.tabId ?? JSON.stringify([sessionId,name,id])
    const kind = panelDefinition(id)?.kind ?? id
    const address = data.navigation?.address ?? pageAddress(kind)
    view = {type:panelSlot,id,info:{
      sidebar:{expanded:data.expanded !== false,fullscreen},panel:{id:data.navigation?.paneId ?? workbenchPane,isFloating:Boolean(data.navigation?.floating)},
      tab:{id:tabId,kind,contentId:address,title,visible:data.visible !== false,
        navigation:{address,revision:data.navigation?.revision ?? 0,params:data.navigation?.params},signal:panelLife.signal,
        actions:panelActions},
    }}
  } else {
    view = {type:data.type,id:data.id,ids:data.ids}
  }
  if (!unmount) {
    let scope = ctx
    if (mount.dataset.commandSurface && mount.dataset.commandSurface !== '$resident') {
      try { scope = await commandUi.open(mount.dataset.commandSurface,channel.port1) }
      catch (error) {
        channel.port1.postMessage({type:'atomcode.dsh.command-error',error:String(error)})
        return
      }
    }
    const session = {key:data.sessionId,ctx:scope,hooks:{},keyedHooks:{},props:{sessionId:data.sessionId}}
    const empty = {key:undefined,hooks:{},keyedHooks:{},props:{}}
    const source = {getSnapshot:() => session,subscribe:() => () => {}}
    const absent = {getSnapshot:() => empty,subscribe:() => () => {}}
    ctx.slots.installScope('session',{current:source,
      bindingSource:target => target === session.key || target?.id === session.key ? source : absent,
      renderArea:(binding,props) => binding.key === undefined ? props.empty?.() : props.children})
    ctx.slots.onEntryError((key) => {
      if (key === data.type) channel.port1.postMessage({type:'atomcode.dsh.card-unavailable'})
    })
    unmount = ctx.uiRenderer.mount(mount)
    if (data.type === inputOverlaySlot) {
      mount.setAttribute('data-composer-card','')
      mount.setAttribute('data-composer-overlay','')
      Object.assign(mount.style,{position:'absolute',bottom:'0',left:'0',right:'0',height:'0'})
    }
    if (data.type === overlaySlot || data.type === inputOverlaySlot) observeOverlay(channel.port1,mount)
    if (data.type === dockSlot || data.type === tailSlot) {
      document.body.style.margin = '0'
      const observer = new ResizeObserver(() => channel.port1.postMessage({
        type:'atomcode.dsh.dock-height',height:Math.ceil(mount.getBoundingClientRect().height),
      }))
      observer.observe(mount)
      addEventListener('pagehide',() => observer.disconnect(),{once:true})
    }
    channel.port1.postMessage({type:'atomcode.dsh.card-rendered'})
  } else {
    for (const listener of listeners) listener()
  }
}
// Discover registrations before the parent releases any call data.
document.addEventListener('DOMContentLoaded',async () => {
  let state = 'failed'
  let missing = []
  let tools = []
  let docks = []
  let inputOverlays = []
  let overlays = []
  let tails = []
  let panels = []
  let sections = []
  try {
    if (loaded.has(name)) {
      activation = activate()
      await activation
      if (pluginFiber.state === FiberState.PENDING) {
        state = 'pending'
        missing = Object.keys(pluginFiber.inject).filter(key => !pluginFiber._store[key]).sort()
        return
      }
      if (pluginFiber.state !== FiberState.ACTIVE) return
      tools = ctx.slots.entriesOfSlot(slot).map(entry => entry.options.key)
      const listEntries = key => ctx.slots.entriesOfSlot(key).map(({options}) => ({
        id:options.id,label:UiSlots.resolveSlotLabel(options.label) || options.id,priority:options.priority ?? 0,order:options.order ?? 0,children:[],
      }))
      inputOverlays = listEntries(inputOverlaySlot)
      overlays = listEntries(overlaySlot)
      tails = listEntries(tailSlot)
      docks = listEntries(dockSlot)
      panels = ctx.slots.entriesOfSlot(panelSlot).map(({options}) => {
        const definition = panelDefinition(options.key)
        const title = definition?.title(pageAddress(definition.kind))
        return {id:options.key,viewer:definition && {kind:definition.kind,patterns:definition.patterns ?? [],priority:definition.priority},multiple:definition?.multiple === true,keepMounted:definition?.keepMounted === true,label:title || UiSlots.resolveSlotLabel(options.label) || options.key,children:[]}
      })
      sections = ctx.slots.entriesOfSlot(settingsSlot).map(({options,children}) => ({
        id:options.id,children:Object.keys(children || {}),label:UiSlots.resolveSlotLabel(options.label) || options.id,
      }))
      state = 'active'
    }
  } catch (error) {
    console.error('Could not activate DSH card',error)
  } finally {
    parent.postMessage({type:'atomcode.dsh.card-ready',token:mount.dataset.token,state,shortcuts:ctx.get('shortcuts')?.bindings() ?? [],sharedOverlays:true,decorations:commandUi?.names() ?? [],missing,tools,sections,panels,docks,tails,overlays,inputOverlays,unsupported:[...unsupportedSlots(pluginFiber?.getEffects() ?? [])].sort()},'*',[channel.port2])
  }
},{once:true})
addEventListener('pagehide',() => { panelLife.abort(); channel.port1.close(); unmount?.(); void ctx.fiber.dispose() },{once:true})
