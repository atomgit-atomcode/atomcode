import { DshPanelFrame, type FloatRect } from './DshPanelFrame';
import {randomId} from '../lib/randomId';
// One opaque document and one port per session, call and approved module.
import {serveShortcutPreferences} from '../lib/dshShortcutPreferences';
import { createContext, h, type ComponentChildren } from 'preact';
import { useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import {callDshBrowserCommand} from '../api';
import type {CommandOverlay} from './DshCardCatalog';
import {connectShortcuts} from '../lib/dshShortcuts';
import {serveDshRoutes} from '../lib/dshRoutes';
import { useLanguage } from '../settings';
import { presentationFor, type ToolRow } from '../lib/toolRows';

export interface DshCardAssets {
  generation?:string;
  digest?: string;
  name: string;
  source: string;
  script: string;
  style: string;
}

export interface SettingsSection { id: string; label: string; children: string[]; priority?: number; order?: number }

export interface ViewerDefinition {kind:string; patterns:string[]; priority?:'builtin'|'fallback'|'extension'}
export interface ViewerCandidate {owner:string; id:string; title?:string}
export const DshViewers = createContext<(ViewerDefinition & {owner:string;id:string})[]>([]);

function readViewer(value:unknown):ViewerDefinition | undefined {
  const v = value as ViewerDefinition | null;
  if (!v || typeof v.kind !== 'string' || !Array.isArray(v.patterns) || !v.patterns.every(pattern => typeof pattern === 'string')) return;
  if (v.priority !== undefined && !['builtin','fallback','extension'].includes(v.priority)) return;
  return {kind:v.kind,patterns:v.patterns,priority:v.priority};
}

function claimViewer(port:MessagePort,id:string,address:string,signal:AbortSignal):Promise<string | null> {
  return new Promise((resolve,reject) => {
    if (signal.aborted) { reject(signal.reason); return; }
    const channel = new MessageChannel();
    function stop() {
      clearTimeout(timer);
      signal.removeEventListener('abort',abort);
      channel.port1.close();
    }
    function abort() { stop(); reject(new Error('DSH viewer unavailable')); }
    const timer = setTimeout(abort,3000);
    signal.addEventListener('abort',abort,{once:true});
    channel.port1.onmessage = ({data}) => {
      stop();
      if (data?.title === null || typeof data?.title === 'string') resolve(data.title);
      else reject(new Error('DSH viewer claim failed'));
    };
    port.postMessage({type:'atomcode.dsh.claim-viewer',id,address},[channel.port2]);
  });
}

export interface BrowserRegistration {
  state: 'active' | 'pending' | 'failed';
  missing: string[];
  tools: string[];
  decorations:string[];
  sharedOverlays?:boolean;
  unsupported: string[];
  sections: SettingsSection[];
  panels: (SettingsSection & {viewer?:ViewerDefinition;claim?:(address:string,signal:AbortSignal)=>Promise<string|null>;keepMounted?:boolean; openNew?:() => void})[];
  inputOverlays: SettingsSection[];
  docks: SettingsSection[];
  tails: SettingsSection[];
  overlays: SettingsSection[];
}

function settingsSections(value: unknown): SettingsSection[] {
  if (!Array.isArray(value)) return [];
  const sections: SettingsSection[] = [];
  for (const entry of value) {
    if (!entry || typeof entry.id !== 'string' || typeof entry.label !== 'string' ||
        !Array.isArray(entry.children) || !entry.children.every((key: unknown) => typeof key === 'string')) continue;
    sections.push({id:entry.id, label:entry.label, children:entry.children,
      priority:Number.isFinite(entry.priority) ? entry.priority : 0,
      order:Number.isFinite(entry.order) ? entry.order : 0});
  }
  return sections;
}

interface CardProps {
  sessionId: string;
  tool: ToolRow;
  assets: DshCardAssets;
  fallback?: ComponentChildren;
}

// Each explicit native selection can start one popup, including across frame
// replacement or a change of winning overlays during the same invocation.
const openedCommands = new WeakSet<object>();
const noContributors: DshCardAssets[] = [];
const frameSource = '/?dsh-frame';

// Sandboxed frames don't inherit the DSH shell's theme. Tooltips mounted on
// document.body need opaque colors even outside #root. Let plugin themes win.
const tooltipDefaults = '<style>:where(:root){--dsw-alias-tooltip-bg:#292b2f;--dsw-static-neutral-00:#fff}</style>';

function useFrameBootstrap(frame: {current: HTMLIFrameElement | null}, html: string) {
  useLayoutEffect(() => {
    let sent: HTMLIFrameElement | null = null;
    function bootstrap(event: MessageEvent) {
      if (!frame.current || sent === frame.current || event.source !== frame.current.contentWindow ||
          event.origin !== 'null' || event.data?.type !== 'atomcode.dsh.frame-bootstrap') return;
      sent = frame.current;
      frame.current.contentWindow?.postMessage({type: 'atomcode.dsh.frame-content', html}, '*');
    }
    window.addEventListener('message', bootstrap);
    return () => window.removeEventListener('message', bootstrap);
  }, [frame, html]);
}

function useCardDocument(sessionId: string, callId: string, toolName: string, assets: DshCardAssets, contributors = noContributors, commandSurface = '') {
  const lang = useLanguage();
  const { name, source, script, style, digest, generation } = assets;
  return useMemo(() => {
    const token = Array.from(crypto.getRandomValues(new Uint32Array(4)), n => n.toString(16).padStart(8, '0')).join('');
    const attr = (value: string) => value.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;');
    const inline = (js: string) => '<script>' + js.replace(/<\/script/gi, '<\\/script') + '</script>';
    const html = '<!doctype html><html lang="' + lang + '"><meta charset=utf-8><meta http-equiv="Content-Security-Policy" content="default-src \'none\'; base-uri \'none\'; form-action \'none\'; script-src \'unsafe-inline\'; style-src \'unsafe-inline\'; font-src data: blob:; img-src data: blob:; media-src data: blob:">' +
      tooltipDefaults +
      '<div id="root" data-session="' + attr(sessionId) + '" data-command-surface="' + attr(commandSurface) + '" data-routes="' + Boolean(generation && digest && !contributors.length) + '" data-module="' + attr(name) + '" data-contributors="' + attr(JSON.stringify(contributors.map(c => c.name))) + '" data-token="' + token + '"></div><style>' +
      style.replace(/<\/style/gi, '<\\/style') + '</style>' + inline(script) + inline(source) + contributors.map(c => inline(c.source)).join('');
    return { html, token };
  }, [sessionId, callId, toolName, name, source, script, style, digest, generation, contributors, lang, commandSurface]);
}

export type { FloatRect } from './DshPanelFrame';
export interface PanelPlacement {replaceTab?:string; paneId?:string; preferNewPane?:boolean}
export interface PanelResource {destination?:'float'|'sidebar'; address:string; title:string; duplicate:boolean}
export const DshPanelNavigation = createContext<((session:string, assets:DshCardAssets, id:string, params?:unknown, placement?:PanelPlacement, resource?:PanelResource, candidates?:ViewerCandidate[], signal?:AbortSignal) => void) | undefined>(undefined);

function useRoutes(frame: {current:HTMLIFrameElement | null}, token:string, session:string, assets:DshCardAssets, enabled=true, command?:Parameters<typeof serveDshRoutes>[6]) {
  useLayoutEffect(() => {
    if (enabled && assets.digest && assets.generation) return serveShortcutPreferences(frame,token,assets.name);
  },[enabled,frame,token,assets.digest,assets.generation,assets.name]);
  const open = useContext(DshPanelNavigation);
  const viewers = useContext(DshViewers);
  useLayoutEffect(() => {
    if (!enabled || !assets.digest || !assets.generation) return;
    const publish = () => frame.current?.contentWindow?.postMessage({type:'atomcode.dsh.viewers',token,rows:viewers},'*');
    function ready(event:MessageEvent) {
      if (isReady(event,frame.current,token)) publish();
    }
    publish();
    window.addEventListener('message',ready);
    return () => window.removeEventListener('message',ready);
  },[frame,viewers,token,enabled,assets]);
  useLayoutEffect(() => {
    if (!open || !enabled || !assets.digest || !assets.generation) return;
    const lifetime = new AbortController();
    function navigate(event: MessageEvent) {
      if (frame.current && event.source === frame.current.contentWindow && event.origin === 'null' &&
          event.data?.type === 'atomcode.dsh.move-panel' && event.data.token === token && typeof event.data.id === 'string') {
        const {operation,id,rect} = event.data;
        if (operation !== 'float' && operation !== 'dock') return;
        if (rect !== undefined && (!rect || ![rect.x,rect.y,rect.width,rect.height].every(Number.isFinite) || rect.width <= 0 || rect.height <= 0)) return;
        window.dispatchEvent(new CustomEvent('dsh-move-panel',{detail:{session,assets,operation,id,rect}}));
        return;
      }
      if (frame.current && event.source === frame.current.contentWindow && event.origin === 'null' &&
          event.data?.type === 'atomcode.dsh.open-panel' && event.data.token === token && typeof event.data.id === 'string')
        open?.(session,assets,event.data.id,event.data.params,{
          replaceTab:typeof event.data.replaceTab === 'string' ? event.data.replaceTab : undefined,
          paneId:typeof event.data.paneId === 'string' ? event.data.paneId : undefined, preferNewPane:event.data.preferNewPane === true},
          typeof event.data.resource?.address === 'string' && (event.data.resource.address.startsWith('dsh-resource://') || event.data.resource.address.startsWith('sidebar://')) &&
          typeof event.data.resource.title === 'string' ? {address:event.data.resource.address,
            destination:['float','sidebar'].includes(event.data.resource.destination) ? event.data.resource.destination : undefined,title:event.data.resource.title,duplicate:event.data.resource.duplicate === true} : undefined,Array.isArray(event.data.candidates) ? event.data.candidates : undefined,lifetime.signal);
    }
    window.addEventListener('message',navigate);
    return () => { lifetime.abort(); window.removeEventListener('message',navigate); };
  },[open,enabled,frame,token,session,assets]);
  useLayoutEffect(() => {
    if (enabled && assets.digest && assets.generation) return serveDshRoutes(frame,token,session,assets.generation,assets.name,assets.digest,command);
  }, [frame,token,session,assets,enabled,command]);
}

function isReady(event: MessageEvent, frame: HTMLIFrameElement | null, token: string) {
  return frame && event.source === frame.contentWindow && event.origin === 'null' &&
    event.data?.type === 'atomcode.dsh.card-ready' && event.data.token === token && event.ports.length === 1;
}

export function CardRegistration({ sessionId, assets, register, shortcutOwner }: {
  shortcutOwner:boolean; sessionId: string; assets: DshCardAssets; register: (assets: DshCardAssets, registration: BrowserRegistration) => void;
}) {
  const doc = useCardDocument(sessionId, '', '', assets);
  const frame = useRef<HTMLIFrameElement>(null);
  useFrameBootstrap(frame, doc.html);
  const [registered, setRegistered] = useState('');
  const [candidate,setCandidate] = useState<{token:string;frame:HTMLIFrameElement;port:MessagePort;rows:unknown[];hasPageLauncher:boolean} | null>(null);
  const keepLauncher = candidate?.token === doc.token && candidate.hasPageLauncher;
  const live = shortcutOwner && candidate?.token === doc.token;
  useLayoutEffect(() => live && candidate.frame === frame.current ? connectShortcuts(candidate.port,sessionId,candidate.rows) : undefined,[live,candidate,sessionId]);
  useRoutes(frame,doc.token,sessionId,assets,registered !== doc.token || live || keepLauncher);
  useLayoutEffect(() => {
    let port:MessagePort | undefined;
    let previous:HTMLIFrameElement | null = null;
    function ready(event: MessageEvent) {
      if (frame.current === previous || !isReady(event, frame.current, doc.token)) return;
      previous = frame.current;
      port?.close();
      port = event.ports[0];
      // A routed package may register its first shortcut after activation.
      if (previous && event.data.state === 'active' && assets.digest && assets.generation && Array.isArray(event.data.shortcuts)) {
        setCandidate({token:doc.token,frame:previous,port,rows:event.data.shortcuts,hasPageLauncher:Array.isArray(event.data.panels) && event.data.panels.some((p:{multiple?:boolean;viewer?:unknown} | null) => p?.multiple === true || Boolean(readViewer(p?.viewer)))});
      } else {
        setCandidate(null);
        port.close();
      }
      const strings = (value: unknown): string[] => Array.isArray(value) ? value.filter(v => typeof v === 'string') : [];
      const { state, missing, tools, unsupported, sections, panels, docks, tails, overlays, inputOverlays } = event.data;
      register(assets, {
        // Earlier packaged browser kernels only reported their registrations.
        state: state === 'pending' || state === 'failed' ? state : 'active',
        sharedOverlays:event.data.sharedOverlays === true, decorations:strings(event.data.decorations), missing: strings(missing), tools: strings(tools), unsupported: strings(unsupported),
        sections: settingsSections(sections), panels: settingsSections(panels).map(panel => {
          const definition = panels.find((p:{id?:string} | null) => p?.id === panel.id);
          const viewer = readViewer(definition?.viewer);
          const peer = port;
          return {...panel,viewer,claim:viewer && peer ? (address,signal) => claimViewer(peer,panel.id,address,signal) : undefined,keepMounted:definition?.keepMounted === true,
            openNew:definition?.multiple === true ? () => port?.postMessage({type:'atomcode.dsh.new-page',id:panel.id}) : undefined};
        }), docks: settingsSections(docks), inputOverlays: settingsSections(inputOverlays), tails: settingsSections(tails), overlays: settingsSections(overlays),
      });
      setRegistered(doc.token);
    }
    window.addEventListener('message', ready);
    return () => { window.removeEventListener('message', ready); port?.close(); };
  }, [doc, assets, register]);
  return registered === doc.token && !live && !keepLauncher ? null : <iframe key={doc.token} ref={frame} hidden sandbox="allow-scripts" src={frameSource} />;
}

export function DshToolCard({ sessionId, tool, assets, fallback }: CardProps) {
  const document = useCardDocument(sessionId, tool.id, tool.name, assets);
  return h(CardFrame, { key: document.token, sessionId, tool, assets, fallback, ...document });
}

function CardFrame({ sessionId, tool, assets, html, token, fallback }: CardProps & { html: string; token: string }) {
  const frame = useRef<HTMLIFrameElement>(null);
  useFrameBootstrap(frame, html);
  useRoutes(frame,token,sessionId,assets);
  const [port, setPort] = useState<MessagePort | null>(null);
  const [unsupported, setUnsupported] = useState(false);
  const [rendered, setRendered] = useState(false);
  useLayoutEffect(() => {
    let connected: MessagePort | undefined;
    function ready(event: MessageEvent) {
      if (connected || !isReady(event, frame.current, token)) return;
      connected = event.ports[0];
      if (Array.isArray(event.data.tools) && event.data.tools.includes(tool.name)) {
        connected.onmessage = ({ data }) => {
          if (data?.type === 'atomcode.dsh.card-rendered') setRendered(true);
          if (data?.type === 'atomcode.dsh.card-unavailable') setUnsupported(true);
        };
        setPort(connected);
      }
      else {
        connected.close();
        setUnsupported(true);
      }
    }
    window.addEventListener('message', ready);
    return () => {
      window.removeEventListener('message', ready);
      connected?.close();
    };
  }, [token, tool.name]);
  useEffect(() => {
    if (!port) return;
    const settled = tool.status === 'done' || tool.status === 'error';
    const call = { name: tool.name, argsRaw: tool.args };
    const meta = presentationFor(tool, assets.name, assets.digest);
    const block = settled ? {
      kind: 'tool-result', name: tool.name, callId: tool.id, call, callTime: null, subCalls: [],
      isError: tool.status === 'error',
      ...(meta === undefined ? {} : {meta}),
      content: tool.output === undefined ? [] : [{ type: 'text', text: tool.output }],
    } : { ...call, phase: 'start', callId: tool.id, subCalls: [] };
    port.postMessage({ type: 'tool.call.toolview', sessionId, callId: tool.id, toolName: tool.name,
      phase: settled ? 'result' : 'start', block });
  }, [port, sessionId, tool.id, tool.name, tool.args, tool.status, tool.output, tool.dshPresentation, assets]);
  if (unsupported) return <>{fallback}</>;
  return <>{!rendered && fallback}<iframe ref={frame} hidden={!rendered} title={tool.name} sandbox="allow-scripts" src={frameSource} /></>;
}

export interface InputZone {
  input: {draft: string; draftRev: number; phase: 'plain' | 'claimed' | 'submitting' | 'sending'; claim?: {name:string; token:string; attachments:boolean}; attachmentIds: string[]; occurrences: {occurrenceId:number; source:'reference'; ref:string; label:string; appearance:'session';
      clipboardText:string; offset:number; length:number}[];
    queue: {id:string; role:'user'; source:{kind:'user'}; content:{type:'text'; text:string}[]}[]};
  session: {sessionId: string; running: boolean; blank: boolean; hasMore: boolean; loadingOlder: boolean;
    openState: 'open'; openError: null; subagent: null; removed: false; pendingSubmissions?: never[];
    historyWasPartial: boolean; historyLoadStatus: 'idle' | 'loading' | 'error'; awaitingFirstTurn?: boolean};
}

export function DshPluginView({assets, sessionId, section, onClose, contributors, kind = 'settings.section', fullscreen = false, expanded = true, visible = true, routesEnabled = true, paneOrder, floatLevel, onFloatRect, navigation, zone, tail, onRefreshCommand, invocation, overlayIds, resident=false, anchored, shortcutOwner=false}: {
  visible?:boolean;
  routesEnabled?:boolean;
  paneOrder?:number;
  floatLevel?:number;
  onFloatRect?:(rect:FloatRect) => void;
  expanded?:boolean;
  navigation?:{floating?:FloatRect; address?:string; tabId:string; revision:number; params?:unknown};
  shortcutOwner?:boolean;
  resident?:boolean;
  anchored?:{invocation:CommandOverlay; anchor:HTMLElement; session:string};
  overlayIds?:string[];
  invocation?:{name:string; command:{instance:string}; finish:(consumed:boolean,error?:string) => void};
  tail?: {turn:number; records:unknown[]};
  onRefreshCommand?: (command: () => void) => () => void;
  assets: DshCardAssets; contributors?: DshCardAssets[]; zone?: InputZone; kind?: 'shell.overlay' | 'conversation.input.overlay' | 'settings.section' | 'sidebar.right.pane.tab' | 'conversation.input.dock' | 'conversation.chat.turnTail'; fullscreen?: boolean; sessionId: string; section: SettingsSection; onClose?: () => void;
}) {
  const doc = useCardDocument(sessionId, JSON.stringify([section.id,tail?.turn]), kind, assets, contributors, resident ? '$resident' : invocation?.name);
  const frame = useRef<HTMLIFrameElement>(null);
  useFrameBootstrap(frame, doc.html);
  const permission = useRef<{token:string; signal:AbortSignal} | null>(null);
  const selected = anchored?.invocation ?? invocation;
  const selectedRef = useRef(selected);
  selectedRef.current = selected;
  const command = useMemo(() => () => {
    const selection = selectedRef.current;
    return selection && {name:selection.name,instance:selection.command.instance,
      lifetime:permission.current?.token === doc.token ? permission.current.signal : undefined,
      allowHistory:!resident};
  },[doc.token,resident]);
  useRoutes(frame,doc.token,sessionId,assets,routesEnabled && !contributors?.length,command);
  useLayoutEffect(() => {
    if (routesEnabled) return;
    const unavailable = (event:MessageEvent) => {
      if (event.source !== frame.current?.contentWindow || event.origin !== 'null' || event.data?.token !== doc.token ||
          event.ports.length !== 1 || !['atomcode.dsh.command','atomcode.dsh.fetch','atomcode.dsh.command-history'].includes(event.data.type)) return;
      event.ports[0].postMessage({error:'Plugin session is inactive'});
      event.ports[0].close();
    };
    window.addEventListener('message',unavailable);
    return () => window.removeEventListener('message',unavailable);
  },[routesEnabled,doc.token]);
  const [connected, setConnected] = useState<{token:string; port:MessagePort; shortcuts:unknown} | null>(null);
  useLayoutEffect(() => shortcutOwner && connected?.token === doc.token ? connectShortcuts(connected.port,sessionId,connected.shortcuts) : undefined,[shortcutOwner,connected,doc.token,sessionId]);
  const [overlay,setOverlay] = useState({token:'',clipPath:'inset(50%)',interactive:false});
  const [height, setHeight] = useState(0);
  const activeInvocation = useRef(selected);
  activeInvocation.current = selected;
  const opening = useRef<{id:string; selection:NonNullable<typeof selected>} | null>(null);
  const close = useRef(onClose);
  close.current = onClose;
  const [refresh,setRefresh] = useState<{token:string; run:() => void}>();
  useLayoutEffect(() => {
    if (visible && refresh?.token === doc.token) return onRefreshCommand?.(refresh.run);
  },[doc.token,onRefreshCommand,refresh,visible]);
  const [shown, setShown] = useState('');
  useLayoutEffect(() => {
    let port: MessagePort | undefined;
    function ready(event: MessageEvent) {
      if (port || !isReady(event, frame.current, doc.token)) return;
      port = event.ports[0];
      const entries = kind === 'shell.overlay' ? event.data.overlays : kind === 'settings.section' ? event.data.sections :
        kind === 'conversation.input.overlay' ? event.data.inputOverlays : kind === 'sidebar.right.pane.tab' ? event.data.panels : kind === 'conversation.chat.turnTail' ? event.data.tails : event.data.docks;
      if (!settingsSections(entries).some(s => s.id === section.id)) { port.close(); activeInvocation.current?.finish(false,'Command popup unavailable'); return; }
      port.onmessage = ({data}) => {
        if (resident && data?.type?.startsWith('atomcode.dsh.command-') &&
            (!opening.current || data.openId !== opening.current.id || opening.current.selection !== activeInvocation.current)) return;
        if (data?.type === 'atomcode.dsh.command-consumed') activeInvocation.current?.finish(true);
        if (data?.type === 'atomcode.dsh.command-closed') activeInvocation.current?.finish(false);
        if (data?.type === 'atomcode.dsh.command-error') activeInvocation.current?.finish(false,String(data.error));
        if ((kind === 'shell.overlay' || kind === 'conversation.input.overlay') && data?.type === 'atomcode.dsh.overlay-bounds' && Array.isArray(data.rects)) {
          const paths: string[] = [];
          for (const rect of data.rects) {
            if (!Array.isArray(rect) || rect.length !== 4 || !rect.every(Number.isSafeInteger)) continue;
            const [left,top,right,bottom] = rect;
            if (left >= 0 && top >= 0 && right > left && bottom > top)
              paths.push(`M${left} ${top}H${right}V${bottom}H${left}Z`);
          }
          setOverlay({token:doc.token,clipPath: paths.length ? `path('${paths.join(' ')}')` : 'inset(50%)', interactive:data.interactive === true});
        }
        if (kind === 'sidebar.right.pane.tab' && data?.type === 'atomcode.dsh.panel-commands') {
          setRefresh(data.refresh === true ? {token:doc.token,run:() => port?.postMessage({type:'atomcode.dsh.panel-refresh'})} : undefined);
        }
        if ((kind === 'settings.section' && data?.type === 'atomcode.dsh.settings-close') ||
            (kind === 'sidebar.right.pane.tab' && data?.type === 'atomcode.dsh.panel-close')) close.current?.();
        if ((kind === 'conversation.input.dock' || kind === 'conversation.chat.turnTail') && data?.type === 'atomcode.dsh.dock-height' && Number.isFinite(data.height))
          setHeight(Math.max(0, Math.min(kind === 'conversation.chat.turnTail' ? 960 : 240, data.height)));
        if (data?.type === 'atomcode.dsh.card-rendered') setShown(doc.token);
        if (data?.type === 'atomcode.dsh.card-unavailable') setShown('');
      };
      setConnected({token:doc.token, port, shortcuts:event.data.shortcuts});
    }
    window.addEventListener('message', ready);
    return () => { window.removeEventListener('message', ready); port?.close(); };
  }, [doc, section.id, kind,resident]);
  useEffect(() => {
    if (kind !== 'conversation.input.overlay' || connected?.token !== doc.token || shown !== doc.token || !overlay.interactive) return;
    const outside = (event:PointerEvent) => {
      if (!frame.current || getComputedStyle(frame.current).visibility !== 'visible') return;
      const composer = frame.current.parentElement?.nextElementSibling;
      connected.port.postMessage({type:'atomcode.dsh.composer-pointer',insideComposer:
        event.target instanceof Node && !!composer?.contains(event.target)});
    };
    document.addEventListener('pointerdown',outside,true);
    return () => document.removeEventListener('pointerdown',outside,true);
  }, [kind,connected,doc.token,shown,overlay.interactive]);
  useEffect(() => {
    if (connected?.token !== doc.token) return;
    if (!selected || !assets.generation || !assets.digest || (resident && shown !== doc.token)) return;
    const controller = new AbortController();
    const binding = {session:sessionId,generation:assets.generation,packageName:assets.name,digest:assets.digest};
    const id = randomId();
    let observer:ResizeObserver | undefined;
    const place = () => {
      if (!anchored) return;
      const {left,top,width} = anchored.anchor.getBoundingClientRect();
      connected.port.postMessage({type:'atomcode.dsh.command-position',openId:id,left,top,width});
    };
    const outside = (event:PointerEvent) => {
      connected.port.postMessage({type:'atomcode.dsh.composer-pointer',openId:id,insideComposer:
        event.target instanceof Node && !!anchored?.anchor.nextElementSibling?.contains(event.target)});
    };
    void callDshBrowserCommand(binding,{method:'list'},controller.signal).then(entries => {
      if (controller.signal.aborted) return;
      if (!Array.isArray(entries) || !entries.some(entry => entry.descriptor?.name === selected.name && entry.instance === selected.command.instance))
        throw Error('Selected command changed');
      if (openedCommands.has(selected)) throw Error('Command view changed');
      openedCommands.add(selected);
      permission.current = {token:doc.token,signal:controller.signal};
      opening.current = {id,selection:selected};
      if (anchored) {
        connected.port.postMessage({type:'atomcode.dsh.command-open',openId:id,name:selected.name,sessionId});
        place();
        observer = new ResizeObserver(place);
        for (let el:HTMLElement | null = anchored.anchor; el; el=el.parentElement) observer.observe(el);
        window.addEventListener('scroll',place,true);
        document.addEventListener('pointerdown',outside,true);
      } else connected.port.postMessage({type:kind,id:section.id,sessionId});
    }).catch(error => { if (!controller.signal.aborted) selected.finish(false,String(error)); });
    return () => {
      controller.abort();
      observer?.disconnect();
      window.removeEventListener('scroll',place,true);
      document.removeEventListener('pointerdown',outside,true);
      if (anchored) connected.port.postMessage({type:'atomcode.dsh.command-release',openId:id});
      opening.current = null;
      permission.current = null;
    };
  },[connected,doc.token,assets,selected,anchored,resident,resident ? shown : '',kind,section.id,sessionId]);
  useEffect(() => {
    if (connected?.token !== doc.token || invocation) return;
    if (kind === 'conversation.chat.turnTail') {
      if (tail) connected.port.postMessage({type:kind,id:section.id,sessionId,...tail});
      return;
    }
    if (kind === 'conversation.input.dock') {
      if (zone?.session.sessionId === sessionId) connected.port.postMessage({type:kind,id:section.id,sessionId,zone});
      return;
    }
    connected.port.postMessage(kind === 'settings.section' ? {type:kind,id:section.id} :
      {type:kind,id:section.id,title:section.label,sessionId,fullscreen,expanded,visible,navigation,ids:overlayIds});
  }, [connected, doc.token, zone, tail, section.id, section.label, kind, sessionId, fullscreen, expanded, visible, navigation, assets, invocation, overlayIds]);
  const frameClass = kind === 'shell.overlay' || kind === 'conversation.input.overlay' ? 'dsh-shell-overlay' :
    kind === 'settings.section' ? 'dsh-plugin-settings-frame' : undefined;
  const element = <iframe ref={frame} key={doc.token} class={frameClass} hidden={!visible || shown !== doc.token} title={section.label}
    style={{width:'100%', border:0, ...((kind === 'shell.overlay' || kind === 'conversation.input.overlay') ? {
      ...(kind === 'shell.overlay' ? {position:'fixed',inset:0,height:'100%'} as const :
        {position:'absolute',bottom:0,left:0,height:'var(--composer-overlay-space, 0px)'} as const), zIndex:20,
      clipPath:overlay.token === doc.token ? overlay.clipPath : 'inset(50%)',pointerEvents:overlay.token === doc.token && overlay.interactive ? 'auto' : 'none',background:'transparent'} as const : {}), ...((kind === 'conversation.input.dock' || kind === 'conversation.chat.turnTail') ? {height,display:shown === doc.token ? 'block' : 'none'} : {})}} sandbox="allow-scripts" src={frameSource} />;
  return kind === 'sidebar.right.pane.tab' ? <DshPanelFrame rect={navigation?.floating} level={floatLevel} order={paneOrder}
    visible={visible && shown === doc.token} title={section.label} commit={onFloatRect}>{element}</DshPanelFrame> : element;
}
