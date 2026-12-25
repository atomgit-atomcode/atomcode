import { ask } from "../lib/ask";
import { useDshBrowserCatalog } from './DshCardCatalog';
import { canSplitDshPane, defaultFloatRect, dshDividerWidth } from '../lib/dshPaneLayout';
import { randomId } from '../lib/randomId';
import { DshPanelNavigation, DshPluginView, type PanelResource, type PanelPlacement } from './DshToolCard';
import { lazy, Suspense } from "preact/compat";
import { useCallback, useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { ApiCallError, RelayRejectedError, workbenchRequest } from "../api";
import { useSettings } from "../settings";
import "./Workbench.css";
import { WorkbenchEditor } from "./WorkbenchEditor";
import { WorkbenchGit } from "./WorkbenchGit";
import { FileContent, FileGitDiff } from "./WorkbenchViewer";
import { WorkbenchCache } from "../lib/workbenchCache";
import { draftDirty, type WorkbenchDraft } from "../lib/workbenchDraft";
const TerminalView = lazy(() =>
  import("./WorkbenchTerminal").then((m) => ({ default: m.WorkbenchTerminal })),
);
type Entry = { name: string; directory: boolean };
type Saved = {
  path: string;
  files: string[];
  selected: string;
  terminals: string[];
  tab: "home" | "files" | "terminal" | "git" | `plugin:${string}`;
  drafts: Record<string, WorkbenchDraft>;
  editing: string[];
  /** Open files showing their current Git diff instead of content. */
  diffing: string[];
  positions: Record<string, number>;
  width: number;
  dshSplitPercent?: number;
  dshLeftPane?: string;
};
const empty = (): Saved => ({
  path: "",
  files: [],
  selected: "",
  terminals: [],
  tab: "home",
  drafts: {},
  editing: [],
  diffing: [],
  positions: {},
  width: 420,
});
const memory = new WorkbenchCache<Saved>();
/** Presentation state of read-only (historical session) panels. Kept apart
 *  from `memory` so browsing a session never sees or touches its drafts, and
 *  never persisted: it holds no drafts or terminals worth restoring. */
const readOnlyMemory = new WorkbenchCache<Saved>();
export function persistWorkbenchState() {
  for (const [session, state] of memory) {
    try {
      sessionStorage.setItem("workbench:" + session, JSON.stringify(state));
    } catch {
      /* dirty drafts still trigger the unload warning */
    }
  }
}
export function hasUnsavedWorkbenchDrafts(): boolean {
  if (
    [...memory.values()].some((state) =>
      Object.values(state.drafts).some(draftDirty),
    )
  )
    return true;
  try {
    for (let i = 0; i < sessionStorage.length; i++) {
      const key = sessionStorage.key(i);
      if (!key?.startsWith("workbench:") || memory.has(key.slice(10))) continue;
      const state = JSON.parse(sessionStorage.getItem(key) || "null");
      if (
        state?.drafts &&
        Object.values(state.drafts).some((draft) =>
          draftDirty(draft as WorkbenchDraft),
        )
      )
        return true;
    }
  } catch {
    /* memory state above remains authoritative */
  }
  return false;
}

function load(session: string): Saved {
  if (memory.has(session)) return memory.get(session)!;
  try {
    const data = JSON.parse(
      sessionStorage.getItem("workbench:" + session) || "null",
    );
    if (data && Array.isArray(data.files) && Array.isArray(data.terminals)) {
      const loaded = { ...empty(), ...data };
      memory.set(session, loaded);
      return loaded;
    }
  } catch {
    /* tab storage unavailable */
  }
  return empty();
}
/** Last chat git/file request seq each panel owner has applied. Seqs come
 *  from one monotonic counter, so a single watermark covers both kinds. */
const appliedRequests = new Map<string, number>();
/** Claims a request once; remounts (close/reopen, session switch) must not
 *  replay it, since the user may have moved on from that tab or file. */
function claimRequest(owner: string, request: { sessionId: string; seq: number } | undefined, session: string) {
  if (!request || request.sessionId !== session) return false;
  if ((appliedRequests.get(owner) ?? 0) >= request.seq) return false;
  appliedRequests.set(owner, request.seq);
  return true;
}
export interface PluginPanelRequest extends PanelPlacement { sessionId:string; seq:number; name:string; id:string; params?:unknown; resource?:PanelResource; digest:string; generation:string }

export function Workbench({
  session,
  cwd,
  onClose,
  gitRequest,
  pluginRequest,
  expanded = true,
  foreground = true,
  onRetainedSession,
  onPanelRequestHandled,
  onExpand,
  fileRequest,
  readOnly = false,
  title,
}: {
  session: string;
  cwd: string;
  onClose: () => void;
  onExpand?: () => void;
  onPanelRequestHandled?: (seq:number) => void;
  onRetainedSession?: (session:string,retain:boolean) => void;
  foreground?:boolean;
  expanded?:boolean;
  pluginRequest?: PluginPanelRequest;
  gitRequest?: { sessionId: string; path: string; seq: number };
  fileRequest?: { sessionId: string; path: string; seq: number };
  /** A historical session being browsed: files and current Git diffs only —
   *  no editor, save, terminal or other mutating call, and separate state. */
  readOnly?: boolean;
  /** Session name shown on a read-only panel. */
  title?: string;
}) {
  const { lang } = useSettings();
  const zh = lang === "zh";
  const cache = readOnly ? readOnlyMemory : memory;
  const panel = useRef<HTMLElement>(null);
  const [fullscreen, setFullscreen] = useState(false);
  const [contentMaximized, setContentMaximized] = useState(false);
  useLayoutEffect(() => {
    if (!expanded || (!fullscreen && !contentMaximized)) return;
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      event.preventDefault();
      if (contentMaximized) setContentMaximized(false);
      else setFullscreen(false);
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [expanded, fullscreen, contentMaximized]);
  const [saved, rawSetSaved] = useState<Saved>(() =>
    readOnly ? readOnlyMemory.get(session) ?? empty() : load(session),
  );
  useEffect(() => setContentMaximized(false), [session, saved.tab]);
  useEffect(() => {
    if (saved.tab === "files" && !saved.files.includes(saved.selected)) setContentMaximized(false);
  }, [saved.tab, saved.selected, saved.files]);
  const current = useRef(saved);
  const dragCleanup = useRef<(() => void) | null>(null);
  function setSaved(update: Saved | ((old: Saved) => Saved)) {
    const next =
      typeof update === "function"
        ? update(cache.get(session) || current.current)
        : update;
    current.current = next;
    const subscribed = cache.hasSubscribers(session);
    cache.set(session, next);
    if (alive.current && !subscribed) rawSetSaved(next);
    if (!alive.current && !readOnly) {
      try {
        sessionStorage.setItem("workbench:" + session, JSON.stringify(next));
      } catch {
        /* beforeunload warns while drafts are dirty */
      }
    }
  }
  const [entries, setEntries] = useState<Entry[]>([]);
  const directory = useRef<{ session: string; path: string; loaded: boolean } | null>(null);
  const [filesState, setFilesState] = useState<"loading" | "ready" | "failed" | "stale">("loading");
  const [directoryError, setDirectoryError] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [version, setVersion] = useState(0);
  const alive = useRef(true);
  useEffect(() => {
    if (!expanded) return;
    const refresh = () => {
      if (document.visibilityState === "visible") setVersion(v => v + 1);
    };
    const timer = setInterval(refresh, 10000);
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      clearInterval(timer);
      window.removeEventListener("focus", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [expanded,session]);

  useEffect(
    () =>
      cache.subscribe(session, (state) => {
        current.current = state;
        rawSetSaved(state);
      }),
    [session],
  );
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      dragCleanup.current?.();
      if (readOnly) return;
      try {
        sessionStorage.setItem(
          "workbench:" + session,
          JSON.stringify(current.current),
        );
      } catch {
        /* in-memory fallback */
      }
    };
  }, []);
  useEffect(() => {
    if (readOnly) return;
    const timer = setTimeout(() => {
      try {
        sessionStorage.setItem("workbench:" + session, JSON.stringify(saved));
      } catch {
        setError(
          zh
            ? "浏览器无法保存草稿；请保持页面打开并及时保存文件。"
            : "Draft storage is unavailable; keep this page open and save your files.",
        );
      }
    }, 400);
    return () => clearTimeout(timer);
  }, [saved, session]);
  useEffect(() => {
    if (!expanded) return;
    let cancelled = false;
    if (directory.current?.session !== session || directory.current.path !== saved.path) {
      directory.current = { session, path: saved.path, loaded: false };
    }
    const scope = directory.current;
    // Polling and focus refreshes must not unmount the current rows: doing so
    // flashes the tree and resets its scroll/focus even when nothing changed.
    // A new directory still clears the old rows while its first load is pending.
    if (!scope.loaded) {
      setDirectoryError("");
      setEntries([]);
      setFilesState("loading");
    }
    workbenchRequest<Entry[]>(
      "files?" + new URLSearchParams({ session_id: session, path: saved.path }),
    )
      .then((data) => {
        if (!cancelled) {
          scope.loaded = true;
          setDirectoryError("");
          setEntries(old => old.length === data.length && old.every((entry, i) =>
            entry.name === data[i].name && entry.directory === data[i].directory,
          ) ? old : data);
          setFilesState("ready");
        }
      })
      .catch((e) => {
        if (!cancelled) {
          setDirectoryError(e instanceof RelayRejectedError ? "" : String(e));
          setFilesState(scope.loaded ? "stale" : "failed");
        }
      });
    return () => {
      cancelled = true;
    };
  }, [expanded, session, saved.path, version]);
  const update = (patch: Partial<Saved>) =>
    setSaved((old) => ({ ...old, ...patch }));
  // Read-only panels claim under their own key: the same session may also
  // have had a mutable panel, and neither should consume the other's request.
  const requestOwner = (readOnly ? "read-only:" : "") + session;
  useEffect(() => {
    if (!claimRequest(requestOwner, gitRequest, session)) return;
    update({ tab: "git" });
    setVersion(value => value + 1);
    panel.current?.focus({ preventScroll: true });
  }, [session, gitRequest?.seq]);
  useEffect(() => {
    if (!fileRequest || !claimRequest(requestOwner, fileRequest, session)) return;
    openFile(fileRequest.path, "content");
    panel.current?.focus({ preventScroll: true });
  }, [session, fileRequest?.seq]);
  const closeGeneration = useRef(0);
  useLayoutEffect(() => {
    if (!foreground) closeGeneration.current++;
  },[foreground]);
  async function createTerminal() {
    const generation = closeGeneration.current;
    if (busy || readOnly) return;
    setBusy(true);
    setError("");
    try {
      const result = await workbenchRequest<{ id: string }>("terminals", {
        session_id: session,
      });
      if (!alive.current || closeGeneration.current !== generation) {
        await workbenchRequest(
          "terminals/" +
            result.id +
            "?" +
            new URLSearchParams({ session_id: session }),
          undefined,
          "DELETE",
        );
        return;
      }
      setSaved((old) => ({
        ...old,
        terminals: [...old.terminals, result.id],
        selected: result.id,
        tab: "terminal",
      }));
    } catch (e) {
      if (alive.current) setError(String(e));
    } finally {
      if (alive.current) setBusy(false);
    }
  }
  async function closeTerminal(id: string) {
    if (readOnly) return false;
    try {
      await workbenchRequest(
        "terminals/" + id + "?" + new URLSearchParams({ session_id: session }),
        undefined,
        "DELETE",
      );
    } catch (e) {
      if (!(e instanceof ApiCallError && e.status === 404)) {
        setError(String(e));
        return false;
      }
    }
    setSaved((old) => ({
      ...old,
      terminals: old.terminals.filter((t) => t !== id),
      selected: old.selected === id ? "" : old.selected,
    }));
    return true;
  }
  function openFile(path: string, view?: "content") {
    setSaved((old) => ({
      ...old,
      tab: "files",
      selected: path,
      files: old.files.includes(path) ? old.files : [...old.files, path],
      // A chat link asks for the content even if this file last showed a diff
      // or the editor; its draft stays and other files keep their modes.
      editing: view === "content" ? old.editing.filter((f) => f !== path) : old.editing,
      diffing: view === "content" ? old.diffing.filter((f) => f !== path) : old.diffing,
    }));
  }
  function setFileMode(path: string, mode: "content" | "edit" | "diff") {
    if (readOnly && mode === "edit") return;
    setSaved((old) => ({
      ...old,
      editing: mode === "edit"
        ? old.editing.includes(path) ? old.editing : [...old.editing, path]
        : old.editing.filter((f) => f !== path),
      diffing: mode === "diff"
        ? old.diffing.includes(path) ? old.diffing : [...old.diffing, path]
        : old.diffing.filter((f) => f !== path),
    }));
  }
  async function closeFile(file: string) {
    if (
      draftDirty(current.current.drafts[file]) &&
      !(await ask({
        title: zh ? "丢弃未保存的草稿？" : "Discard the unsaved draft?",
        body: zh ? `关闭 ${file} 会丢弃它的未保存草稿。` : `Closing ${file} discards its unsaved draft.`,
        confirmLabel: zh ? "丢弃并关闭" : "Discard and close",
        cancelLabel: zh ? "继续编辑" : "Keep editing",
      }))
    )
      return;
    setSaved((old) => {
      const drafts = { ...old.drafts };
      delete drafts[file];
      return {
        ...old,
        drafts,
        files: old.files.filter((f) => f !== file),
        editing: old.editing.filter((f) => f !== file),
        diffing: old.diffing.filter((f) => f !== file),
        selected: old.selected === file ? "" : old.selected,
      };
    });
  }
  async function closePanel() {
    if (
      !readOnly &&
      Object.values(current.current.drafts).some(draftDirty) &&
      !(await ask({
        title: zh ? "关闭工作区面板？" : "Close the workspace panel?",
        body: zh
          ? "有未保存的修改。草稿会保留在当前浏览器标签页，重新打开面板后可以继续编辑。"
          : "There are unsaved changes. The drafts stay in this browser tab, ready when you open the panel again.",
        confirmLabel: zh ? "保留草稿并关闭" : "Keep drafts and close",
        cancelLabel: zh ? "继续编辑" : "Keep editing",
      }))
    )
      return;
    closeGeneration.current++;
    setFullscreen(false);
    setContentMaximized(false);
    onClose();
  }
  function resize(event: PointerEvent) {
    event.preventDefault();
    dragCleanup.current?.();
    const start = event.clientX;
    const width = current.current.width;
    const move = (e: PointerEvent) =>
      update({
        width: Math.max(
          300,
          Math.min(900, window.innerWidth * 0.6, width + start - e.clientX),
        ),
      });
    const stop = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
      dragCleanup.current = null;
    };
    dragCleanup.current = stop;
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
  }
  // Escape closes the panel where it covers the chat (mobile full screen) or
  // holds nothing to lose (read-only); a desktop editing panel stays open.
  // Inputs and the terminal keep Escape for themselves.
  function escapeToClose(event: KeyboardEvent) {
    if (event.key !== "Escape" || event.defaultPrevented || fullscreen || contentMaximized) return;
    const target = event.target as HTMLElement | null;
    if (target?.closest("textarea, input, select, [contenteditable], .workbench-terminal")) return;
    if (!readOnly && !window.matchMedia("(max-width: 850px)").matches) return;
    event.preventDefault();
    closePanel();
  }
  const terminalsAllowed = !readOnly;
  const catalog = useDshBrowserCatalog();
  const [refreshPanel, setRefreshPanel] = useState<(() => void) | undefined>();
  const bindRefresh = useCallback((command:() => void) => {
    setRefreshPanel(() => command);
    return () => setRefreshPanel(active => active === command ? undefined : active);
  }, []);
  const openDshPanel = useContext(DshPanelNavigation);
  const [splitGuide,setSplitGuide] = useState<{source:string; destination:string}>();
  const guideElement = useRef<HTMLElement>(null);
  const splitButton = useRef<HTMLButtonElement>(null);
  const primaryPane = 'workbench';
  const paneSelections = useRef(new Map<string,`plugin:${string}`>());
  // DSH's sidebar reserves at least 20% of the available width for each pane.
  const clampSplit = (value:number) => Math.max(20,Math.min(80,Math.round(value)));
  const splitPercent = Number.isFinite(saved.dshSplitPercent) ? clampSplit(saved.dshSplitPercent!) : 50;
  const splitDrag = useRef<{pointer:number; startX:number; startPercent:number; width:number} | null>(null);
  const retained = useRef(new Set<string>());
  // Park only presentation state. A returning session must rediscover the same
  // plugin revision and runtime generation before its frame can use host routes.
  const parked = useRef<NonNullable<typeof catalog>['entries']>([]);
  const [,invalidateParked] = useState(0);
  useLayoutEffect(() => {
    const clear = () => { parked.current = []; retained.current.clear(); invalidateParked(n => n+1); };
    window.addEventListener('dsh-packages-changed',clear);
    return () => window.removeEventListener('dsh-packages-changed',clear);
  },[]);
  const discovered = foreground && catalog?.session === session ? catalog.entries : undefined;
  if (discovered && !readOnly) {
    parked.current = discovered.map(entry => {
      const prior = parked.current.find(p => p.assets.name === entry.assets.name && p.assets.digest === entry.assets.digest &&
        p.assets.generation === entry.assets.generation && p.assets.source === entry.assets.source);
      if (!prior || prior.navigation === entry.navigation) return entry;
      if (!entry.state) return prior;
      const ids = new Set(entry.panels.map(p => p.id));
      for (const [key,tab] of prior.navigation) if (ids.has(tab.panelId) && !entry.navigation.has(key)) entry.navigation.set(key,tab);
      return entry;
    });
  } else if (!foreground) {
    parked.current = parked.current.filter(entry => Array.from(entry.navigation.values()).some(tab => retained.current.has(tab.tabId)));
  }
  const panels = !readOnly ? parked.current.flatMap(entry =>
    entry.panels.flatMap(panel => {
      const pageKey = JSON.stringify([entry.assets.name,panel.id]);
      const page = {panel,navigation:entry.navigation,assets:entry.assets,navKey:pageKey,key:`plugin:${pageKey}` as const};
      const resources = Array.from(entry.navigation).flatMap(([navKey,tab]) =>
        tab.panelId === panel.id && (tab.address !== undefined || navKey !== pageKey)
          ? [{...page,navKey,key:`plugin:${navKey}` as const,panel:{...panel,openNew:undefined,label:tab.title ?? panel.label}}] : []);
      return [page,...resources];
    })) : [];
  const nextFloatOrder = () => panels.reduce((highest,p) => Math.max(highest,p.navigation.get(p.navKey)?.floatOrder ?? 0),0)+1;
  const [handledRequest,setHandledRequest] = useState<number>();
  useEffect(() => {
    if (handledRequest !== undefined) onPanelRequestHandled?.(handledRequest);
  },[handledRequest,onPanelRequestHandled]);
  useEffect(() => {
    if (readOnly || !pluginRequest || !claimRequest(requestOwner,pluginRequest,session)) return;
    setHandledRequest(pluginRequest.seq);
    const target = panels.find(({assets,panel}) => assets.name === pluginRequest.name &&
      assets.digest === pluginRequest.digest && assets.generation === pluginRequest.generation && panel.id === pluginRequest.id);
    if (target) {
      const resource = pluginRequest.resource;
      const left = saved.dshLeftPane ?? primaryPane;
      // DSH reveals the first copy in dock order, even if the right copy opened first.
      const allTabs = panels.flatMap(p => {
        const tab = p.navigation.get(p.navKey);
        return tab ? [{p,tab,pane:tab.paneId ?? primaryPane}] : [];
      }).sort((a,b) => Number(b.pane === left) - Number(a.pane === left));
      const openTabs = allTabs.filter(t => !t.tab.floating);
      const active = openTabs.find(({p}) => p.key === saved.tab);
      if (resource?.destination) {
        const wantsFloat = resource.destination === 'float';
        const copies = allTabs.filter(t => t.p.assets === target.assets && t.tab.panelId === target.panel.id && t.tab.address === resource.address);
        const dockedCopy = copies.find(t => !t.tab.floating);
        const floatingCopy = copies.filter(t => t.tab.floating).sort((a,b) => (a.tab.floatOrder ?? 0)-(b.tab.floatOrder ?? 0))[0];
        const copy = wantsFloat ? floatingCopy ?? dockedCopy : dockedCopy ?? floatingCopy;
        const key = copy?.p.navKey ?? JSON.stringify([target.assets.name,target.panel.id,randomId()]);
        const paneId = wantsFloat ? (copy?.tab.floating ? copy.pane : randomId()) :
          (copy && !copy.tab.floating ? copy.pane : active?.pane ?? openTabs[0]?.pane ?? primaryPane);
        const floating = wantsFloat ? copy?.tab.floating ?? defaultFloatRect(allTabs.length-openTabs.length) : undefined;
        target.navigation.set(key,{panelId:target.panel.id,paneId,floating,floatOrder:wantsFloat ? nextFloatOrder() : undefined,address:resource.address,title:resource.title,
          tabId:copy?.tab.tabId ?? randomId(),revision:(copy?.tab.revision ?? 0)+1,params:pluginRequest.params});
        if (!wantsFloat) update({tab:`plugin:${key}`});
        else if (active && active.p.key === copy?.p.key) {
          const others = openTabs.filter(t => t.p.key !== active.p.key);
          update({tab:(others.find(t => t.pane === active.pane) ?? others[0])?.p.key ?? 'home'});
        } else update({});
        return;
      }
      const replaced = openTabs.find(({tab}) => tab.tabId === pluginRequest.replaceTab);
      const guide = splitGuide && openTabs.some(t => t.pane === splitGuide.source) ? splitGuide : undefined;
      let pane = replaced?.pane ?? pluginRequest.paneId ?? guide?.destination ?? active?.pane ?? openTabs[0]?.pane ?? primaryPane;
      const occupied = new Set(openTabs.map(t => t.pane));
      if (guide) occupied.add(guide.destination);
      if (!occupied.has(pane) && (occupied.size > 0 || pane !== primaryPane)) return;
      const match = openTabs.find(t => t.p.assets === target.assets && t.tab.panelId === target.panel.id &&
        (resource ? !resource.duplicate && t.tab.address === resource.address : !t.tab.address && t.pane === pane));
      let leftPane = saved.dshLeftPane;
      if (match) pane = match.pane;
      else if (!replaced && pluginRequest.preferNewPane &&
               canSplitDshPane(occupied,pane,panel.current?.clientWidth ?? 0)) {
        // Native workspace views can cover a populated plugin pane. Preserve
        // its selected tab when a command opens a new page alongside it.
        leftPane = pane;
        pane = randomId();
      }
      const key = match?.p.navKey ?? (!resource && !target.navigation.has(target.navKey) ? target.navKey :
        JSON.stringify([target.assets.name,target.panel.id,randomId()]));
      if (!match && replaced) replaced.p.navigation.delete(replaced.p.navKey);
      target.navigation.set(key,{panelId:target.panel.id,paneId:pane,address:resource?.address,title:resource?.title,tabId:match?.tab.tabId ?? randomId(),revision:(match?.tab.revision ?? 0) + 1,params:pluginRequest.params});
      if (pane === guide?.destination) setSplitGuide(undefined);
      update({tab:`plugin:${key}`,dshLeftPane:leftPane});
    }
  },[session,pluginRequest?.seq]);
  const plugin = panels.find(p => p.key === saved.tab);
  if (expanded && plugin && !plugin.navigation.has(plugin.navKey))
    plugin.navigation.set(plugin.navKey,{panelId:plugin.panel.id,tabId:randomId(),revision:0});
  const paneOf = (p:typeof panels[number]) => p.navigation.get(p.navKey)?.paneId ?? primaryPane;
  const tabOf = (p:typeof panels[number]) => p.navigation.get(p.navKey);
  const floating = (p:typeof panels[number]) => tabOf(p)?.floating;
  if (plugin && !floating(plugin)) paneSelections.current.set(paneOf(plugin),plugin.key);
  const visiblePanels = new Map<string,typeof panels[number]>();
  if (expanded && plugin) {
    for (const p of panels) {
      if (!p.navigation.has(p.navKey) || floating(p)) continue;
      const pane = paneOf(p);
      if (!visiblePanels.has(pane) || paneSelections.current.get(pane) === p.key) visiblePanels.set(pane,p);
    }
  }
  const showGuide = splitGuide && visiblePanels.size === 1 && visiblePanels.has(splitGuide.source);
  useEffect(() => {
    if (splitGuide && !panels.some(p => p.navigation.has(p.navKey) && paneOf(p) === splitGuide.source))
      setSplitGuide(undefined);
  },[panels,splitGuide]);
  const guideDestination = showGuide ? splitGuide.destination : undefined;
  useLayoutEffect(() => {
    if (guideDestination) guideElement.current?.focus({preventScroll:true});
  },[guideDestination]);
  const isVisible = (p:typeof panels[number]) => visiblePanels.get(paneOf(p)) === p;
  const canUsePanel = (assets:typeof panels[number]['assets']) => Boolean(discovered?.some(entry => entry.assets === assets && entry.state === 'active'));
  useLayoutEffect(() => {
    if (!foreground || readOnly) return;
    function move(event:Event) {
      const {session:owner,assets,operation,id,rect} = (event as CustomEvent).detail;
      if (owner !== session || !canUsePanel(assets)) return;
      const target = panels.find(p => operation === 'float' ? tabOf(p)?.tabId === id : floating(p) && paneOf(p) === id);
      if (!target || !canUsePanel(target.assets)) return;
      const tab = tabOf(target)!;
      const docked = panels.filter(p => p !== target && tabOf(p) && !floating(p));
      if (operation === 'float') {
        if (tab.floating) return;
        target.navigation.set(target.navKey,{...tab,paneId:randomId(),floatOrder:nextFloatOrder(),floating:rect ?? defaultFloatRect(panels.filter(floating).length)});
        const next = docked.find(p => paneOf(p) === (tab.paneId ?? primaryPane)) ?? docked[0];
        update(target === plugin ? {tab:next?.key ?? 'home'} : {});
      } else {
        const landing = docked.find(p => p === plugin) ?? docked.find(p => paneOf(p) === (saved.dshLeftPane ?? primaryPane)) ?? docked[0];
        target.navigation.set(target.navKey,{...tab,paneId:landing ? paneOf(landing) : primaryPane,floating:undefined});
        update({tab:target.key});
        onExpand?.();
      }
    }
    window.addEventListener('dsh-move-panel',move);
    return () => window.removeEventListener('dsh-move-panel',move);
  });
  const mountedPanels = panels.filter(p => {
    const id = p.navigation.get(p.navKey)?.tabId;
    return Boolean(floating(p)) || isVisible(p) || (id && p.panel.keepMounted && retained.current.has(id));
  });
  retained.current = new Set(mountedPanels.flatMap(p => {
    const id = p.navigation.get(p.navKey)?.tabId;
    return id && (p.panel.keepMounted || floating(p)) ? [id] : [];
  }));
  const floatStack = mountedPanels.filter(floating).sort((a,b) => (tabOf(a)?.floatOrder ?? 0)-(tabOf(b)?.floatOrder ?? 0));
  const hasRetainedTabs = retained.current.size > 0;
  useLayoutEffect(() => {
    if (!hasRetainedTabs || !onRetainedSession) return;
    onRetainedSession(session,true);
    return () => onRetainedSession(session,false);
  },[hasRetainedTabs,onRetainedSession,session]);
  const tab = (!terminalsAllowed && saved.tab === "terminal") || (saved.tab.startsWith("plugin:") && !plugin) ? "home" : saved.tab;
  const fileSelected = saved.files.includes(saved.selected);
  const fileMode = !fileSelected
    ? "content"
    : !readOnly && saved.editing.includes(saved.selected)
      ? "edit"
      : saved.diffing.includes(saved.selected) ? "diff" : "content";
  return (
    <aside
      ref={panel}
      tabIndex={-1}
      class={"workbench" + ((fullscreen || contentMaximized) ? " workbench-fullscreen" : "") + (contentMaximized ? " workbench-content-maximized" : "") + (readOnly ? " workbench-read-only" : "") + (tab === "files" && !fileSelected ? " workbench-files-list-only" : "")}
      data-collapsed={!expanded || undefined}
      style={{ width: saved.width + "px" }}
      aria-label={readOnly
        ? (zh ? "只读工作区面板：" : "Read-only workspace panel: ") + (title || session)
        : zh ? "工作区面板" : "Workspace panel"}
      onKeyDown={escapeToClose}
    >
      <div
        class="workbench-resizer"
        role="separator"
        aria-orientation="vertical"
        aria-label={zh ? "调整工作区宽度" : "Resize workspace"}
        tabIndex={0}
        onPointerDown={resize}
        onKeyDown={(event) => {
          if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
            event.preventDefault();
            update({
              width: Math.max(
                300,
                Math.min(
                  900,
                  window.innerWidth * 0.6,
                  saved.width + (event.key === "ArrowLeft" ? 20 : -20),
                ),
              ),
            });
          }
        }}
      />
      <header>
        <div>
          <strong>
            {readOnly ? (zh ? "工作区 · 只读" : "Workspace · read-only") : zh ? "工作区" : "Workspace"}
          </strong>
          {readOnly && title && <small class="workbench-session-name" title={title}>{title}</small>}
          <small title={cwd}>{cwd}</small>
        </div>
        <div class="workbench-header-actions">
        <button
          hidden={contentMaximized}
          onClick={() => setFullscreen(value => !value)}
          aria-label={zh ? (fullscreen ? "退出工作区全屏" : "工作区全屏") : (fullscreen ? "Exit workspace fullscreen" : "Fullscreen workspace")}
          title={zh ? (fullscreen ? "退出全屏（Esc）" : "全屏") : (fullscreen ? "Exit fullscreen (Esc)" : "Fullscreen")}
          aria-pressed={fullscreen}
        >{fullscreen ? "⤡" : "⤢"}</button>
        <button
          onClick={closePanel}
          aria-label={zh ? "关闭工作区面板" : "Close workspace panel"}
        >
          ×
        </button>
        </div>
      </header>
      <nav aria-label={zh ? "工作区视图" : "Workspace views"}>
        <button class={tab === "home" ? "active" : ""} onClick={() => update({ tab: "home" })}>
          {zh ? "开始" : "Start"}
        </button>
        <button
          class={tab === "files" ? "active" : ""}
          onClick={() => update({ tab: "files" })}
        >
          {zh ? "文件" : "Files"}
        </button>
        {terminalsAllowed && <button
          class={tab === "terminal" ? "active" : ""}
          onClick={() => update({ tab: "terminal" })}
        >
          {zh ? "终端" : "Terminal"}
        </button>}
        <button
          class={tab === "git" ? "active" : ""}
          onClick={() => update({ tab: "git" })}
        >
          Git
        </button>
        {panels.map(({key,panel}) => <button key={key} class={tab === key ? 'active' : ''}
          onClick={panel.openNew ?? (() => update({tab:key}))}>{panel.openNew ? '+ ' : ''}{panel.label}</button>)}
        <span />
        {plugin && visiblePanels.size === 1 && !showGuide && <button ref={splitButton}
          aria-label={zh ? '向右拆分插件窗格' : 'Split plugin pane to the right'}
          title={zh ? '向右拆分插件窗格' : 'Split plugin pane to the right'}
          onClick={() => {
            const source = paneOf(plugin);
            if (!canSplitDshPane(new Set(visiblePanels.keys()),source,panel.current?.clientWidth ?? 0)) return;
            setSplitGuide({source,destination:randomId()});
            update({dshLeftPane:source});
          }}>◫</button>}
        <button
          title={plugin ? (zh ? "刷新面板" : "Refresh panel") : (zh ? "刷新文件" : "Refresh files")}
          disabled={Boolean(plugin) && !refreshPanel}
          onClick={() => plugin ? refreshPanel?.() : setVersion((v) => v + 1)}
        >
          ↻
        </button>
      </nav>
      {readOnly && (
        <p role="note" class="workbench-read-only-note">
          {zh
            ? "正在浏览历史会话：可查看文件与当前 Git 差异，不能编辑、保存或打开终端。内容是磁盘此刻的状态，不是当时的快照。"
            : "Browsing a past session: view files and current Git diffs only — no editing, saving or terminals. Content is the disk as it is now, not a snapshot from then."}
        </p>
      )}
      {tab === "files" && directoryError && <p role="alert" class="workbench-error">{directoryError}</p>}
      {error && (
        <p role="alert" class="workbench-error">
          {error}
        </p>
      )}
      <div class="dsh-workbench-panes" data-overlay-only={!plugin || !expanded || undefined} style={{flex:1,minHeight:0,
        '--dsh-divider-width':dshDividerWidth+'px','--dsh-pane-left':splitPercent,'--dsh-pane-right':100-splitPercent}}>
      {(visiblePanels.size === 2 || showGuide) && <div key="split-divider" class="dsh-pane-divider" role="separator" tabIndex={0}
        aria-label={zh ? '调整插件窗格宽度' : 'Resize plugin panes'} aria-orientation="vertical"
        aria-valuemin={20} aria-valuemax={80} aria-valuenow={splitPercent} aria-valuetext={splitPercent+'%'}
        onPointerDown={event => {
          if (event.button !== 0 || !event.isPrimary) return;
          const divider = event.currentTarget;
          const width = (divider.parentElement?.clientWidth ?? 0) - divider.offsetWidth;
          if (width <= 0) return;
          divider.focus();
          divider.setPointerCapture(event.pointerId);
          divider.dataset.dragging = "true";
          splitDrag.current = {pointer:event.pointerId,startX:event.clientX,startPercent:splitPercent,width};
        }}
        onPointerMove={event => {
          const drag = splitDrag.current;
          if (!drag || drag.pointer !== event.pointerId || !event.currentTarget.hasPointerCapture(event.pointerId)) return;
          update({dshSplitPercent:clampSplit(drag.startPercent + 100*(event.clientX-drag.startX)/drag.width)});
        }}
        onPointerUp={event => {
          if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
        }}
        onPointerCancel={event => {
          const drag = splitDrag.current;
          if (drag?.pointer === event.pointerId) update({dshSplitPercent:drag.startPercent});
        }}
        onLostPointerCapture={event => {
          delete event.currentTarget.dataset.dragging;
          splitDrag.current = null;
        }}
        onKeyDown={event => {
          const values:Record<string,number> = {ArrowLeft:splitPercent-5,ArrowRight:splitPercent+5,Home:20,End:80};
          if (typeof values[event.key] !== 'number') return;
          event.preventDefault();
          update({dshSplitPercent:clampSplit(values[event.key])});
        }}
      />}
      {showGuide && <section ref={guideElement} tabIndex={-1} class="dsh-split-guide" aria-label={zh ? '新插件窗格' : 'New plugin pane'}>
        <button onClick={() => {
          setSplitGuide(undefined);
          requestAnimationFrame(() => splitButton.current?.focus({preventScroll:true}));
        }}>{zh ? '关闭窗格' : 'Close pane'}</button>
        {panels.filter(p => canUsePanel(p.assets) && p.navKey === JSON.stringify([p.assets.name,p.panel.id])).map(p =>
          <button key={p.key} onClick={() => p.panel.openNew ? p.panel.openNew() :
            openDshPanel?.(session,p.assets,p.panel.id,undefined,{paneId:splitGuide.destination})}>{p.panel.label}</button>)}
      </section>}
      {mountedPanels.map(p => <DshPluginView key={p.navigation.get(p.navKey)!.tabId} kind="sidebar.right.pane.tab"
        floatLevel={floating(p) ? floatStack.indexOf(p)+1 : undefined} onFloatRect={rect => {
          const tab = tabOf(p);
          if (!tab?.floating || !canUsePanel(p.assets)) return;
          p.navigation.set(p.navKey,{...tab,floating:rect});
          update({});
        }}
        paneOrder={paneOf(p) === (saved.dshLeftPane ?? primaryPane) ? 0 : 2} routesEnabled={canUsePanel(p.assets)}
        assets={p.assets} section={p.panel} navigation={p.navigation.get(p.navKey)} expanded={expanded} visible={(Boolean(floating(p)) || isVisible(p)) && canUsePanel(p.assets)}
        sessionId={session} fullscreen={fullscreen} onRefreshCommand={p === plugin ? bindRefresh : undefined} onClose={() => {
          const closedPane = paneOf(p);
          const sibling = Array.from(visiblePanels.values()).find(other => paneOf(other) !== closedPane);
          p.navigation.delete(p.navKey);
          if (!panels.some(other => other.navigation.has(other.navKey) && paneOf(other) === closedPane))
            paneSelections.current.delete(closedPane);
          const next = panels.find(other => other !== p && other.navigation.has(other.navKey) && paneOf(other) === closedPane) ?? sibling;
          update(p === plugin ? {tab:next?.key ?? 'home'} : {});
        }} />)}
      </div>
      {!expanded || plugin ? null : tab === "home" ? (
        <div class="workbench-home">
          <div class="workbench-home-heading">
            <span aria-hidden="true" class="workbench-home-symbol">⌘</span>
            <h2>{zh ? "项目工作区" : "Project workspace"}</h2>
            <p>{readOnly
              ? zh ? "浏览文件或检查当前代码变更" : "Browse files or review current changes"
              : zh ? "浏览文件、运行命令或检查代码变更" : "Browse files, run commands, or review changes"}</p>
          </div>
          <div class="workbench-home-options">
            <button onClick={() => update({ tab: "files" })}>
              <span class="workbench-home-icon files" aria-hidden="true">▤</span>
              <span><strong>{zh ? "文件" : "Files"}</strong><small>{readOnly
                ? zh ? "浏览与预览项目文件" : "Browse and preview project files"
                : zh ? "浏览、预览与编辑项目文件" : "Browse, preview, and edit project files"}</small></span>
              <span aria-hidden="true">→</span>
            </button>
            {terminalsAllowed && <button disabled={busy} onClick={createTerminal}>
              <span class="workbench-home-icon terminal" aria-hidden="true">›_</span>
              <span><strong>{zh ? "新建终端" : "New terminal"}</strong><small>{zh ? "在当前项目中打开终端" : "Open a terminal in this project"}</small></span>
              <span aria-hidden="true">＋</span>
            </button>}
            <button onClick={() => update({ tab: "git" })}>
              <span class="workbench-home-icon git" aria-hidden="true">⑂</span>
              <span><strong>Git</strong><small>{zh ? "查看工作区变更与差异" : "Inspect working tree changes and diffs"}</small></span>
              <span aria-hidden="true">→</span>
            </button>
          </div>
        </div>
      ) : tab === "files" ? (
        <>
          <div class="workbench-path">
            <button
              disabled={!saved.path}
              onClick={() =>
                update({ path: saved.path.split("/").slice(0, -1).join("/") })
              }
            >
              ↑
            </button>
            <code>{saved.path || "/"}</code>
          </div>
          <div
            class="workbench-tree"
            aria-label={zh ? "文件列表" : "File list"}
          >
            {filesState === "loading" && <p role="status">{zh ? "正在加载目录…" : "Loading directory…"}</p>}
            {(filesState === "failed" || filesState === "stale") && <p role="status">
              {filesState === "stale"
                ? (zh ? "刷新失败，显示上次的目录。" : "Refresh failed. Showing the last directory listing.")
                : (zh ? "目录加载失败。" : "Directory could not be loaded.")}
              <button onClick={() => setVersion(v => v + 1)}>{zh ? "重试" : "Retry"}</button>
            </p>}
            {filesState === "ready" && entries.length === 0 && <p role="status">{zh ? "空目录" : "Empty directory"}</p>}
            {entries.map((entry) => (
              <button
                key={entry.name}
                onClick={() => {
                  const path = [saved.path, entry.name]
                    .filter(Boolean)
                    .join("/");
                  if (entry.directory) update({ path });
                  else openFile(path);
                }}
              >
                <span>{entry.directory ? "▸" : "·"}</span>
                {entry.name}
                {entry.directory && <span class="workbench-folder">/</span>}
              </button>
            ))}
          </div>
          <div class="workbench-tabs">
            {saved.files.map((file) => (
              <div key={file} class={saved.selected === file ? "active" : ""}>
                <button onClick={() => update({ selected: file })} title={file}>
                  {file.split("/").pop()}
                  {draftDirty(saved.drafts[file]) ? " ●" : ""}
                </button>
                <button
                  aria-label={(zh ? "关闭 " : "Close ") + file}
                  onClick={() => closeFile(file)}
                >
                  ×
                </button>
              </div>
            ))}
          </div>
          {fileSelected ? (
            <>
              <div class="workbench-file-mode" role="group" aria-label={zh ? "文件视图" : "File view"}>
                  <button
                    class={fileMode === "content" ? "active" : ""}
                    aria-pressed={fileMode === "content"}
                    onClick={() => setFileMode(saved.selected, "content")}
                  >
                    {zh ? "内容" : "Content"}
                  </button>
                  {!readOnly && <button
                    disabled={/\.(png|jpe?g|gif|webp)$/i.test(saved.selected)}
                    class={fileMode === "edit" ? "active" : ""}
                    aria-pressed={fileMode === "edit"}
                    onClick={() => setFileMode(saved.selected, "edit")}
                  >
                    {zh ? "编辑" : "Edit"}
                  </button>}
                  <button
                    class={fileMode === "diff" ? "active" : ""}
                    aria-pressed={fileMode === "diff"}
                    title={zh ? "仓库此刻的差异，不是历史快照" : "The repository's diff now, not a historical snapshot"}
                    onClick={() => setFileMode(saved.selected, "diff")}
                  >
                    {zh ? "当前 Git 差异" : "Current Git diff"}
                  </button>
                  <code title={saved.selected}>{saved.selected}</code>
                  <button
                    aria-label={zh ? (contentMaximized ? "恢复文件布局" : "最大化文件") : (contentMaximized ? "Restore file layout" : "Maximize file")}
                    title={zh ? "最大化 / 恢复（Esc）" : "Maximize / restore (Esc)"}
                    aria-pressed={contentMaximized}
                    onClick={() => setContentMaximized(v => !v)}
                  >{contentMaximized ? "⤡" : "⤢"}</button>
              </div>
              {fileMode === "diff" ? (
                <FileGitDiff key={saved.selected} session={session}
                  path={saved.selected} version={version} />
              ) : fileMode === "edit" ? (
                <WorkbenchEditor
                  key={saved.selected}
                  session={session}
                  path={saved.selected}
                  draft={saved.drafts[saved.selected]}
                  onDraft={(draft) => {
                    const path = saved.selected;
                    setSaved((old) => ({
                      ...old,
                      drafts: { ...old.drafts, [path]: draft },
                    }));
                  }}
                  onSaved={(revision, original) => {
                    const path = saved.selected;
                    setSaved((old) => {
                      const draft = old.drafts[path];
                      return !draft
                        ? old
                        : {
                            ...old,
                            drafts: {
                              ...old.drafts,
                              [path]: { ...draft, revision, original },
                            },
                          };
                    });
                    if (alive.current) setVersion((v) => v + 1);
                  }}
                />
              ) : (
                <FileContent
                  key={saved.selected}
                  session={session}
                  path={saved.selected}
                  draftText={readOnly ? undefined : saved.drafts[saved.selected]?.text}
                  position={saved.positions[saved.selected] || 0}
                  onPosition={(value) =>
                    setSaved((old) => ({
                      ...old,
                      positions: { ...old.positions, [saved.selected]: value },
                    }))
                  }
                />
              )}
            </>
          ) : (
            <p class="workbench-empty workbench-list-hint">
              {readOnly
                ? zh ? "选择文件查看，最大 2 MiB。" : "Select a file to view (up to 2 MiB)."
                : zh ? "选择文件预览或编辑，最大 2 MiB。" : "Select a file to preview or edit (up to 2 MiB)."}
            </p>
          )}
        </>
      ) : tab === "git" ? (
        <WorkbenchGit session={session} version={version} onOpen={(path) => openFile(path, "content")}
          readOnly={readOnly}
          requested={gitRequest?.sessionId === session ? gitRequest : undefined}
          maximized={contentMaximized} onMaximize={() => setContentMaximized(v => !v)}
          onRestore={() => setContentMaximized(false)} />
      ) : !terminalsAllowed ? null : (
        <>
          <div class="workbench-terminal-actions">
            <button disabled={busy} onClick={createTerminal}>
              ＋ {zh ? "新建终端" : "New terminal"}
            </button>
            <small>
              {zh
                ? "在运行 AtomCode 的主机上执行"
                : "Runs on the AtomCode host"}
            </small>
          </div>
          <div class="workbench-tabs">
            {saved.terminals.map((id, index) => (
              <div key={id} class={saved.selected === id ? "active" : ""}>
                <button onClick={() => update({ selected: id })}>
                  {zh ? "终端" : "Terminal"} {index + 1}
                </button>
                <button
                  aria-label={
                    (zh ? "关闭终端 " : "Close terminal ") + (index + 1)
                  }
                  onClick={() => closeTerminal(id)}
                >
                  ×
                </button>
              </div>
            ))}
          </div>
          {saved.terminals.includes(saved.selected) ? (
            <Suspense fallback={<div class="workbench-empty">…</div>}>
              <TerminalView
                key={saved.selected}
                session={session}
                id={saved.selected}
                onRestart={async () => { if (await closeTerminal(saved.selected)) await createTerminal(); }}
              />
            </Suspense>
          ) : (
            <div class="workbench-empty">
              <strong>{zh ? "项目终端" : "Project terminal"}</strong>
              <p>
                {zh
                  ? "新建终端以运行命令。关闭面板不会结束进程；关闭终端页签会结束进程。15 分钟未访问将自动回收。"
                  : "Create a terminal to run commands. Closing this panel keeps processes; closing a terminal ends it. Unattended terminals expire after 15 minutes."}
              </p>
            </div>
          )}
        </>
      )}
    </aside>
  );
}
