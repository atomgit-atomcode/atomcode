import { createContext, type ComponentChildren } from 'preact';
import {createPortal} from 'preact/compat';
import { useRef, useLayoutEffect, useCallback, useContext, useEffect, useMemo, useState } from 'preact/hooks';
import { fetchDshBrowserModules, getSessionTranscript } from '../api';
import type { TranscriptTurn } from '../api';
import type { ToolRow } from '../lib/toolRows';
import { DshViewers, type ViewerCandidate, DshPanelNavigation, CardRegistration, DshPluginView, DshToolCard, type BrowserRegistration, type DshCardAssets, type PanelResource, type PanelPlacement, type InputZone, type SettingsSection } from './DshToolCard';

interface AnchoredCommand { invocation:CommandOverlay; anchor:HTMLElement; session:string }
const SharedCommand = createContext<((request:AnchoredCommand | null) => void) | null>(null);
const Catalog = createContext<{ session: string; tools: Map<string, DshCardAssets[]>; entries: Entry[]; commandOwners:Set<DshCardAssets>; overlays:ReturnType<typeof overlayEntries> } | null>(null);
type PanelNavigation = Map<string, {panelId:string; paneId?:string; floatOrder?:number; floating?:import("./DshToolCard").FloatRect; address?:string; title?:string; tabId:string; revision:number; params?:unknown}>;
type Entry = Omit<BrowserRegistration, 'state'> & { assets: DshCardAssets; navigation:PanelNavigation; state?: BrowserRegistration['state'] };
interface Listing { session: string; entries: Entry[] }

export function DshCardCatalog({ sessionId, busy, children, onOpenPanel }: {
  onOpenPanel?: (session:string, assets:DshCardAssets, id:string, params?:unknown, placement?:PanelPlacement, resource?:PanelResource) => void;
  sessionId?: string | null; busy: boolean; children: ComponentChildren;
}) {
  const [anchored,setAnchored] = useState<AnchoredCommand | null>(null);
  const [listing, setListing] = useState<Listing | null>(null);
  useEffect(() => {
    if (!sessionId) { setListing(null); return; }
    let request: AbortController;
    function refresh() {
      request?.abort();
      const controller = request = new AbortController();
      fetchDshBrowserModules(sessionId!, controller.signal).then(result => {
        if (controller.signal.aborted) return;
        setListing(previous => {
          const entries = result.modules.map(({ name, source, digest }) => {
            const old = previous && previous.session === sessionId && previous.entries.find(({ assets }) =>
              assets.name === name && assets.generation === result.generation && assets.digest === digest && assets.source === source && assets.script === result.script && assets.style === result.style);
            return old || { navigation:new Map(), assets: { name, source, digest, generation:result.generation, script: result.script, style: result.style }, missing: [], tools: [], decorations: [], unsupported: [], sections: [], panels: [], docks: [], inputOverlays: [], tails: [], overlays: [] };
          });
          if (previous && previous.session === sessionId && previous.entries.length === entries.length &&
              entries.every((entry, index) => entry === previous.entries[index])) return previous;
          return {session: sessionId!, entries};
        });
      }).catch(() => { if (!controller.signal.aborted) setListing({session:sessionId!,entries:[]}); });
    }
    const runtimeChanged = (event: Event) => {
      if ((event as CustomEvent).detail === sessionId) refresh();
    };
    const changed = () => { setListing(null); refresh(); };
    refresh();
    window.addEventListener('dsh-packages-changed', changed);
    window.addEventListener('focus', refresh);
    window.addEventListener('chat-runtime-changed', runtimeChanged);
    return () => {
      request.abort();
      window.removeEventListener('focus', refresh);
      window.removeEventListener('chat-runtime-changed', runtimeChanged);
      window.removeEventListener('dsh-packages-changed', changed);
    };
  }, [sessionId, busy]);
  const register = useCallback((assets: DshCardAssets, registration: BrowserRegistration) => {
    setListing(current => current && ({
      ...current, entries: current.entries.map(entry => {
        if (entry.assets !== assets) return entry;
        const panels = new Set(registration.panels.map(panel => panel.id));
        for (const [key,tab] of entry.navigation) if (!panels.has(tab.panelId)) entry.navigation.delete(key);
        return { ...entry, ...registration };
      }),
    }));
  }, []);
  const active = listing && listing.session === sessionId ? listing : null;
  const catalog = useMemo(() => {
    if (!active) return null;
    const tools = new Map<string, DshCardAssets[]>();
    for (const entry of active.entries) {
      for (const key of new Set(entry.tools)) {
        const registered = tools.get(key);
        if (registered) registered.push(entry.assets);
        else tools.set(key, [entry.assets]);
      }
    }
    const overlays = overlayEntries(active.entries,'overlays');
    const commandOwners = new Set(active.entries.filter(entry => entry.sharedOverlays && entry.decorations.length &&
      overlays.filter(group => group.assets === entry.assets).length === 1).map(entry => entry.assets));
    return { session: active.session, tools, entries: active.entries, overlays, commandOwners };
  }, [active]);
  const viewers = useMemo(() => catalog?.entries.flatMap(entry => entry.panels.flatMap(panel =>
    panel.viewer ? [{...panel.viewer,id:panel.id,owner:entry.assets.name}] : [])) ?? [],[catalog]);
  const openPanel = useCallback(async (session:string, assets:DshCardAssets, id:string, params?:unknown, placement?:PanelPlacement,
    resource?:PanelResource, candidates?:ViewerCandidate[], signal?:AbortSignal) => {
    if (catalog?.session !== session || !catalog.entries.some(entry => entry.assets === assets)) return;
    if (candidates && resource?.address.startsWith('dsh-resource://') && signal) {
      for (const candidate of candidates) {
        if (signal.aborted || !candidate) return;
        const target = catalog.entries.find(entry => entry.assets.name === candidate.owner);
        const panel = target?.panels.find(p => p.id === candidate.id);
        if (!target || !panel?.viewer) continue;
        try {
          const title = assets === target.assets ? candidate.title : await panel.claim?.(resource.address,signal);
          if (typeof title !== 'string') continue;
          if (!signal.aborted) onOpenPanel?.(session,target.assets,panel.id,params,placement,{...resource,title});
          return;
        } catch (error) { if (!signal.aborted) console.error('DSH viewer unavailable',error); return; }
      }
      return;
    }
    if (catalog.entries.some(entry => entry.assets === assets && entry.panels.some(panel => panel.id === id)))
      onOpenPanel?.(session,assets,id,params,placement,resource);
  },[catalog,onOpenPanel]);
  return <DshViewers.Provider value={viewers}><DshPanelNavigation.Provider value={openPanel}><Catalog.Provider value={catalog}><SharedCommand.Provider value={setAnchored}>{children}</SharedCommand.Provider>
    {catalog && createPortal(catalog.overlays.map(({assets,section,ids},index) =>
      <DshPluginView shortcutOwner={catalog.overlays.findIndex(group => group.assets === assets) === index} overlayIds={ids} resident={catalog.commandOwners.has(assets)}
        anchored={catalog.commandOwners.has(assets) && anchored?.session === catalog.session && anchored.invocation.assets === assets ? anchored : undefined}
        key={JSON.stringify([catalog.session,assets.name,section.id])}
        sessionId={catalog.session} assets={assets} section={section} kind="shell.overlay" />), document.body)}
    {active?.entries.map(({ assets }) =>
      <CardRegistration shortcutOwner={!catalog?.overlays.some(group => group.assets === assets)} key={active.session + '/' + assets.name} sessionId={active.session} assets={assets} register={register} />)}
  </Catalog.Provider></DshPanelNavigation.Provider></DshViewers.Provider>;
}

// DSH list slots elect the lowest priority per id, then display winners by order.
function overlayEntries(entries: Entry[], key: 'overlays' | 'inputOverlays') {
  const winners = new Map<string, {assets:DshCardAssets; section:SettingsSection}>();
  for (const entry of entries) for (const section of entry[key]) {
    const existing = winners.get(section.id);
    if (!existing || (section.priority ?? 0) < (existing.section.priority ?? 0))
      winners.set(section.id, {assets:entry.assets,section});
  }
  const ordered = [...winners.values()].sort((a,b) => (a.section.order ?? 0) - (b.section.order ?? 0));
  const shared = new Set(entries.filter(entry => entry.sharedOverlays).map(entry => entry.assets));
  const groups: {assets:DshCardAssets; section:SettingsSection; ids:string[]}[] = [];
  for (const winner of ordered) {
    const previous = groups[groups.length - 1];
    // A foreign frame in between owns its stacking position and hit testing.
    if (previous?.assets === winner.assets && shared.has(winner.assets)) previous.ids.push(winner.section.id);
    else groups.push({...winner,ids:[winner.section.id]});
  }
  return groups;
}

export function SessionToolCard({ sessionId, tool, children }: {
  sessionId: string | null; tool: ToolRow; children: ComponentChildren;
}) {
  const catalog = useContext(Catalog);
  const candidates = catalog?.session === sessionId ? catalog.tools.get(tool.name) : undefined;
  const receipt = tool.dshPresentation;
  const assets = candidates?.find(card => receipt && card.name === receipt.owner && card.digest === receipt.digest)
    ?? candidates?.[0];
  return assets && sessionId ? <DshToolCard sessionId={sessionId} assets={assets} tool={tool} fallback={children} /> : <>{children}</>;
}

export function useDshBrowserCatalog() {
  return useContext(Catalog);
}

/** Whether a plugin draws this tool as a card in the session. */
export function useIsToolCard(sessionId: string | null) {
  const catalog = useContext(Catalog);
  return useCallback((toolName: string) => Boolean(catalog && catalog.session === sessionId && catalog.tools.get(toolName)?.length),
    [catalog, sessionId]);
}

export function SessionSettingsSection({assets, section, onClose}: {
  assets: DshCardAssets; section: SettingsSection; onClose: () => void;
}) {
  const catalog = useDshBrowserCatalog();
  const contributors = useMemo(() => catalog?.entries.filter(entry =>
    entry.assets !== assets && entry.unsupported.some(key => section.children.includes(key))
  ).map(entry => entry.assets) || [], [catalog?.entries, assets, section]);
  if (!catalog) return null;
  return <DshPluginView sessionId={catalog.session} assets={assets} section={section}
    contributors={contributors} onClose={onClose} />;
}

export type CommandOverlay = {name:string; assets:DshCardAssets; command:{instance:string}; finish:(consumed:boolean,error?:string) => void};
const commandPopup = {id:'command-popup',label:'Command options',children:[]};
export function ComposerOverlays({session, invocation}: {session:string; invocation?:CommandOverlay}) {
  const catalog = useDshBrowserCatalog();
  const anchor = useRef<HTMLDivElement>(null);
  const entries = catalog?.session === session ? overlayEntries(catalog.entries, 'inputOverlays') : [];
  const publish = useContext(SharedCommand);
  const shared = !!invocation && catalog?.session === session && catalog.commandOwners.has(invocation.assets);
  useLayoutEffect(() => {
    if (!shared || !invocation || !anchor.current) return;
    publish?.({invocation,anchor:anchor.current,session});
    return () => publish?.(null);
  }, [publish,shared,invocation,session]);
  const active = entries.length > 0 || !!invocation;
  useLayoutEffect(() => {
    const el = anchor.current;
    if (!active || !el) return;
    // CSS anchors the frames to the composer. The inner viewport ends there
    // too, so upstream popups can measure and scroll in the visible space.
    const measure = () => el.style.setProperty('--composer-overlay-space', Math.max(0, el.getBoundingClientRect().top) + 'px');
    measure();
    const observer = new ResizeObserver(measure);
    for (let parent = el.parentElement; parent; parent = parent.parentElement) observer.observe(parent);
    window.addEventListener('resize',measure);
    window.addEventListener('scroll',measure,true);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize',measure);
      window.removeEventListener('scroll',measure,true);
    };
  }, [active]);
  return active ? <div ref={anchor} style={{position:'relative',height:0}}>
    {invocation && !shared && <DshPluginView key={JSON.stringify([session,invocation.assets.name,invocation.name])}
      assets={invocation.assets} section={commandPopup} sessionId={session} kind="conversation.input.overlay" invocation={invocation} />}
    {entries.map(({assets,section,ids}) => <DshPluginView overlayIds={ids} key={JSON.stringify([session,assets.name,section.id])}
      assets={assets} section={section} sessionId={session} kind="conversation.input.overlay" />)}
  </div> : null;
}

export function SessionInputDock({zone}: {zone: InputZone}) {
  const catalog = useDshBrowserCatalog();
  if (catalog?.session !== zone.session.sessionId) return null;
  const docks = catalog.entries.flatMap(({assets,docks}) => docks.map(section => ({assets,section})));
  docks.sort((a,b) => (a.section.priority ?? 0) - (b.section.priority ?? 0) || (a.section.order ?? 0) - (b.section.order ?? 0));
  return <>{docks.map(({assets,section}) =>
    <DshPluginView key={JSON.stringify([catalog.session,assets.name,section.id])} sessionId={catalog.session}
      assets={assets} section={section} kind="conversation.input.dock" zone={zone} />)}</>;
}

export function notifyChatRuntimeChanged(sessionId: string | null) {
  window.dispatchEvent(new CustomEvent('chat-runtime-changed', {detail:sessionId}));
}

function tailWindow(turn: TranscriptTurn, assets: DshCardAssets) {
  if (turn.undone || !assets.digest) return [];
  const records = new Map<number,{seq:number; at:number; native:Record<string,unknown>}>();
  const calls = new Map<number,{id:string; name:string; arguments:string}[]>();
  for (const step of turn.steps ?? []) for (const tool of step.tools) {
    const receipt = tool.dsh_presentation;
    if (!receipt?.window || receipt.owner !== assets.name || receipt.digest !== assets.digest ||
        tool.is_error !== false || tool.result === null) continue;
    const {start, asked, round, result, end} = receipt.window;
    const id = turn.turn_id;
    records.set(start.seq,{...start,native:{kind:'turn_start',turn:id}});
    let batch = calls.get(asked.seq);
    if (!batch) {
      batch = [];
      calls.set(asked.seq,batch);
      records.set(asked.seq,{...asked,native:{kind:'assistant_message',turn:id,round,tool_calls:batch}});
    }
    batch.push({id:tool.id,name:tool.name,arguments:tool.args});
    records.set(result.seq,{...result,native:{kind:'tool_result_logged',turn:id,round,call_id:tool.id,
      is_error:false,content:tool.result,presentationMeta:receipt.meta}});
    records.set(end.seq,{seq:end.seq,at:end.at,native:{kind:'turn_end',turn:id,stop:end.stop}});
  }
  return Array.from(records.values()).sort((a,b) => a.seq-b.seq);
}

export function SessionTurnTail({turn, sessionId}: {turn:TranscriptTurn; sessionId:string | null}) {
  const catalog = useDshBrowserCatalog();
  const views = useMemo(() => {
    if (!catalog || catalog.session !== sessionId) return [];
    return catalog.entries.flatMap(({assets,tails}) => {
      if (!tails.length) return [];
      const records = tailWindow(turn,assets);
      return records.length ? tails.map(section => ({assets,section,tail:{turn:turn.turn_id,records}})) : [];
    }).sort((a,b) => (a.section.priority ?? 0)-(b.section.priority ?? 0) || (a.section.order ?? 0)-(b.section.order ?? 0));
  },[catalog, sessionId, turn]);
  return sessionId && <>{views.map(({assets,section,tail}) =>
    <DshPluginView key={JSON.stringify([assets.name,section.id,tail.turn])} sessionId={sessionId}
      assets={assets} section={section} kind="conversation.chat.turnTail" tail={tail} />)}</>;
}

export function LiveTurnTail({project, session, call}: {project?:string; session:string | null; call?:string}) {
  const catalog = useDshBrowserCatalog();
  const enabled = catalog?.session === session && catalog.entries.some(entry => entry.tails.length);
  const [record,setRecord] = useState<{key:string; turn:TranscriptTurn} | null>(null);
  const key = JSON.stringify([project,session,call]);
  useEffect(() => {
    if (!enabled || !project || !session || !call) return;
    const controller = new AbortController();
    getSessionTranscript(project,session,controller.signal,{callId:call}).then(result => {
      if (controller.signal.aborted) return;
      setRecord(result.session_id === session && result.turns.length === 1 ? {key,turn:result.turns[0]} : null);
    }).catch(() => {if (!controller.signal.aborted) setRecord(null)});
    return () => controller.abort();
  },[enabled,project,session,call,key]);
  return enabled && record?.key === key ? <SessionTurnTail sessionId={session} turn={record.turn}/> : null;
}
