import { SaidError, pageText } from './lib/httpFailure';
import { sessionLabel } from './lib/sessionLabel';
import type { DshCardAssets, PanelPlacement } from './components/DshToolCard';
import { DshCardCatalog } from './components/DshCardCatalog';
// Two-column layout: sidebar + chat, header with cwd breadcrumb + config.
// VSCode design system: timeline messages, violet brand, floating input.

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import { AUTO_CONTINUE_SETTLE_MS, createBrowseRefresh, heldElsewhere, leavesRunning, sessionSelectionDisposition } from './lib/sessionBrowse';
import { terminalFollow } from './lib/terminalFollow';
import { Chat } from './components/Chat';
import { TeamMembers } from './components/TeamMembers';
import { Workbench, hasUnsavedWorkbenchDrafts, persistWorkbenchState } from './components/Workbench';
import { Sidebar } from './components/Sidebar';
import { RenameDialog, DeleteDialog } from './components/SessionDialogs';
import { CwdPicker } from './components/CwdPicker';
import type { ProjectState } from './api';
import { resolvePendingAfterDecision } from './lib/pendingPermission';
import { ApiCallError, getProject, getConfig, changeDir, resolveSession, createSession, getSession, getSessionActivity, postCommand, setSessionUnread, SessionMetaWithProject, type SessionActivity } from './api';
import { useT, useSettings, SettingsSection } from './settings';
import { InterruptedSessions } from './components/InterruptedSessions';
import { Notice } from './components/Notice';
import { ErrorBoundary } from './components/ErrorBoundary';
import { ListIcon, MenuIcon, RightPanelIcon } from './components/icons';
import { McpPage, SkillsPage } from './components/CapabilityPages';
import { SessionInfo, type ConversationInfo } from './components/SessionInfo';
import { infoPlacement as placeInfo, type InfoPlacement } from './lib/sessionInfo';
import { useMcp } from './mcp';
import { SettingsNavContext, type SettingsNavigation } from './components/SettingsShell';
import { showToast } from './lib/toast';
import { lazyPanel, preloadPanels } from './lib/lazyPanel';
import { loadMathEngine } from './lib/mathEngine';
import { applyConfigDefaults, initNotificationPermissionPrompt } from './lib/notifications';
import { configUnreadable } from './lib/configNotice';
import { sessionMessagesToMarkdownLines } from './lib/historyMessages';
import { ArtifactWorkspaceProvider } from './components/TurnArtifactsCard';
import { FileViewerContext, type FileViewerRoute, type FileViewerView } from './lib/fileViewer';
import { workspaceRelativePath } from './lib/turnArtifacts';

const settingsDialogs = () => import('./components/SettingsDialogs');
const DshPluginsDialog = lazyPanel(() => settingsDialogs().then(m => m.DshPluginsDialog));
const GeneralDialog = lazyPanel(() => settingsDialogs().then(m => m.GeneralDialog));
const RemoteAccessDialog = lazyPanel(() => settingsDialogs().then(m => m.RemoteAccessDialog));
const NotificationsDialog = lazyPanel(() => settingsDialogs().then(m => m.NotificationsDialog));
const ModelConfigDialog = lazyPanel(() => import('./components/ModelProviders').then(m => m.ModelConfigDialog));
const Automation = lazyPanel(() => import('./components/Automation').then(m => m.Automation));
const SourceControl = lazyPanel(() => import('./components/SourceControl').then(m => m.SourceControl));
const PackageBrowser = lazyPanel(() => import('./components/PackageBrowser').then(m => m.PackageBrowser));

// 从 URL (?session=<id>) 读取要打开的会话 id（短 id），用于刷新后恢复。
function readSessionIdFromUrl(): string | null {
  try {
    return new URLSearchParams(window.location.search).get('session');
  } catch {
    return null;
  }
}

// URL 里只放 UUID 前 8 位以缩短地址；刷新时按前缀在会话列表里还原成完整 id。
function shortSessionId(id: string): string {
  return id.slice(0, 8);
}

const SESSION_INFO_HIDDEN_KEY = 'atomcode-session-info-hidden';
function readSessionInfoHidden(): boolean {
  try { return localStorage.getItem(SESSION_INFO_HIDDEN_KEY) === '1'; } catch { return false; }
}

// Persistent sidebar width (localStorage-backed).
const SIDEBAR_WIDTH_KEY = 'atomcode-sidebar-width';
const SIDEBAR_MIN = 180;
const SIDEBAR_MAX = 500;
const SIDEBAR_MAX_RATIO = 0.35;
const SIDEBAR_COLLAPSE_AT = 140;

function readSidebarWidth(): number | null {
  try {
    const v = localStorage.getItem(SIDEBAR_WIDTH_KEY);
    if (v) {
      const n = Number(v);
      if (Number.isFinite(n) && n >= SIDEBAR_MIN && n <= SIDEBAR_MAX) return n;
    }
  } catch { /* ignore */ }
  return null;
}

/** One counter for chat→Workbench git/file requests. Workbench keeps a
 *  module-level watermark of the last seq it applied per session, so ids must
 *  never repeat across request kinds or App/Workbench remounts. */
let workbenchRequestSeq = 0;

/** How often a browsed session's holder is asked what it is doing. */
const BROWSE_ACTIVITY_POLL_MS = 3_000;

export function App({ initialProject }: { initialProject?: ProjectState } = {}) {
  const [workbenchOpen, setWorkbenchOpen] = useState(false);
  const [retainedWorkbenches,setRetainedWorkbenches] = useState<string[]>([]);
  const retainWorkbench = useCallback((id:string,retain:boolean) => {
    setRetainedWorkbenches(current => retain === current.includes(id) ? current :
      retain ? [...current,id] : current.filter(owner => owner !== id));
  },[]);
  const [pluginRequest,setPluginRequest] = useState<import("./components/Workbench").PluginPanelRequest>();
  const [workbenchGitRequest, setWorkbenchGitRequest] = useState<{ sessionId: string; path: string; seq: number }>();
  const [workbenchFileRequest, setWorkbenchFileRequest] = useState<{ sessionId: string; path: string; seq: number }>();
  /** The browsed (historical) session whose read-only workspace is open. */
  const [historyWorkbench, setHistoryWorkbench] = useState<string | null>(null);
  const [historyRequest, setHistoryRequest] = useState<{ sessionId: string; path: string; seq: number; view: FileViewerView }>();
  /** What had focus when a chat link opened the workspace; closing returns there. */
  const viewerOpener = useRef<HTMLElement | null>(null);
  useEffect(()=>{
    const warn=(event:BeforeUnloadEvent)=>{persistWorkbenchState();if(hasUnsavedWorkbenchDrafts()){event.preventDefault();event.returnValue='';}};
    window.addEventListener('beforeunload',warn);
    return()=>window.removeEventListener('beforeunload',warn);
  },[]);
  const t = useT();
  const { lang } = useSettings();
  const [browseSession, updateBrowseSession] = useState<SessionMetaWithProject | null>(null);
  const browseNavigation = useRef(0);
  function setBrowseSession(session: SessionMetaWithProject | null) {
    browseNavigation.current++;
    updateBrowseSession(session);
  }
  // What the runtime holding the browsed session (another terminal) is doing
  // with it; re-read while browsing so the view follows it there.
  const [browseActivity, setBrowseActivity] = useState<SessionActivity | null>(null);
  const browseAtEnd = useRef(false);
  const reportReadingEnd = useCallback((atEnd: boolean) => { browseAtEnd.current = atEnd; }, []);
  const runtimeState = useRef({ shared: false, pendingWork: false, compacting: false, mayLeaveRunning: false, terminalAsks: false });
  const [newChatHeld, setNewChatHeld] = useState(false);
  const reportRuntime = useCallback((state: { shared: boolean; pendingWork: boolean; compacting: boolean; mayLeaveRunning: boolean; terminalAsks: boolean }) => {
    runtimeState.current = state;
    if (!state.shared || !state.compacting) setNewChatHeld(false);
  }, []);
  // A new conversation or directory rebinds a shared runtime that has no terminal
  // to keep the old one, which drops a running compression. Refuse before
  // anything is created, and say why.
  function heldByCompaction(): boolean {
    if (!runtimeState.current.shared || !runtimeState.current.compacting) return false;
    setNewChatHeld(true);
    setSidebarOpen(false);
    return true;
  }
  const [browseForkError, setBrowseForkError] = useState<string | null>(null);
  const [executionActive, setExecutionActive] = useState(false);
  const executionActiveRef = useRef(false);
  const reportExecution = useCallback((active: boolean) => {
    executionActiveRef.current = active;
    setExecutionActive(active);
  }, []);
  /** Whether the bound session keeps this page from opening `target` now. */
  const boundHolds = (target: SessionMetaWithProject) => executionActiveRef.current
    && !leavesRunning(runtimeState.current, target.in_terminal === true);
  // Bound runtime identity; history browsing never changes this value.
  const [sessionId, setSessionId] = useState<string | null>(null);
  const sessionIdentityRef = useRef(sessionId);
  sessionIdentityRef.current = sessionId;
  const forkingRef = useRef(false);
  const [forking, setForking] = useState(false);
  const [forkNotice, setForkNotice] = useState<{id:string;text:string}|null>(null);
  const [activeSession, setActiveSession] = useState<SessionMetaWithProject | null>(null);
  // 首条消息发出瞬间插入的「乐观会话」：让新会话即时出现在侧栏（后端空会话不入列表，
  // 真实标题也要等回合落盘后自动命名）。其 id 与真实会话对齐后，列表刷新会用真实条目
  // 覆盖它（Sidebar 按 id 去重，真实条目优先），标题随之从「前 10 字」换成自动命名。
  const [optimisticSession, setOptimisticSession] = useState<SessionMetaWithProject | null>(null);
  const [cwd, setCwd] = useState(initialProject?.working_dir ?? '');
  // Physical session-bucket hash of the current project. The sidebar scopes its
  // list by this (see Sidebar `projectHash`), not by the `cwd` string, so a
  // session whose stored `working_dir` was restamped by the daemon's global
  // working_dir can't leak into the wrong project. Tracked alongside `cwd`.
  const [projectHash, setProjectHash] = useState(initialProject?.project_hash ?? '');
  const [pending, setPending] = useState<any | null>(null);
  const [showCwd, setShowCwd] = useState<'switch' | 'add' | false>(false);
  // Skills and MCP are pages of the main column. The chat stays mounted behind.
  const [page, setPage] = useState<'automation' | 'skills' | 'mcp' | null>(null);
  const closePage = useCallback(() => setPage(null), []);
  /** A page with an unsaved draft asks before it is left. */
  const leaveGuard = useRef<((leave: () => void) => void) | null>(null);
  const leavePage = (leave: () => void) => leaveGuard.current ? leaveGuard.current(leave) : leave();
  const mcp = useMcp(browseSession?.id ?? sessionId, page === 'mcp');
  // Beside the chat it is there until someone closes it, which is remembered.
  // Where it would cover the chat it opens only when asked, like a menu.
  const [infoHidden, setInfoHidden] = useState(readSessionInfoHidden);
  const [infoOver, setInfoOver] = useState(false);
  const [infoPlacement, setInfoPlacement] = useState<InfoPlacement>('over');
  const [chatColumn, setChatColumn] = useState<HTMLElement | null>(null);
  useLayoutEffect(() => {
    if (!chatColumn) return;
    const measure = () => {
      // Zero while the column is hidden: keep the last answer.
      if (chatColumn.offsetWidth) setInfoPlacement(placeInfo(chatColumn.offsetWidth));
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(chatColumn);
    return () => observer.disconnect();
  }, [chatColumn]);
  useEffect(() => setInfoOver(false), [infoPlacement]);
  const infoOpen = infoPlacement === 'over' ? infoOver : !infoHidden;
  const [conversationInfo, setConversationInfo] = useState<ConversationInfo | null>(null);
  const [teamCount, setTeamCount] = useState(0);
  const [teamRosterHost, setTeamRosterHost] = useState<HTMLElement | null>(null);
  const closeInfo = useCallback(() => setInfoOver(false), []);
  function chooseInfo(open: boolean) {
    if (infoPlacement === 'over') { setInfoOver(open); return; }
    setInfoHidden(!open);
    try { localStorage.setItem(SESSION_INFO_HIDDEN_KEY, open ? '0' : '1'); } catch { /* optional storage */ }
  }
  // Leaving the page drops what it was still opening.
  const automationNavigation = useRef(0);
  useLayoutEffect(() => { automationNavigation.current++; }, [page]);
  const composerSequence = useRef(0);
  const [continueSession, setContinueSession] = useState<string | null>(null);
  // Moved on to another session before that one was open: no longer wanted.
  useEffect(() => setContinueSession(wanted => wanted === sessionId ? wanted : null), [sessionId]);
  const [composerInsert, setComposerInsert] = useState<{text: string; seq: number; sessionId: string} | null>(null);
  const [showSourceControl, setShowSourceControl] = useState(false);
  // 插件页现在是一个真实的路由页（`#packages`），不再是叠在对话之上的遮罩层。
  // 插件只会越来越多，它需要自己的地址、自己的返回，也要能直接从外部打开。
  const [routeHash, setRouteHash] = useState(() => window.location.hash);
  const [settingsSection, setSettingsSection] = useState<SettingsSection | null>(null);
  useEffect(() => preloadPanels([loadMathEngine]), []);
  // Moving between sections swaps the dialog but not the panel people see, so
  // only the first one arrives with the opening animation.
  const [settingsMoved, setSettingsMoved] = useState(false);
  // The model settings were opened to add a provider, not to look at them.
  const [addingProvider, setAddingProvider] = useState(false);
  const moveSettings = useCallback((section: SettingsSection) => { setSettingsMoved(true); setSettingsSection(section); }, []);
  useEffect(() => { if (!settingsSection) { setSettingsMoved(false); setAddingProvider(false); } }, [settingsSection]);
  const openModelSettings = useCallback((add: boolean) => { setAddingProvider(add); setSettingsSection('model'); }, []);
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [signInRequest, setSignInRequest] = useState(0);
  // The sidebar says how the sign-in is going, so it has to be in sight.
  const signIn = useCallback(() => { setSidebarOpen(true); setSidebarCollapsed(false); setSignInRequest((n) => n + 1); }, []);
  const [sessionListVersion, setSessionListVersion] = useState(0);
  // The last name the live stream announced, for its row in the sidebar.
  const [announcedName, setAnnouncedName] = useState<{ id: string; name: string } | null>(null);
  const [teamPanelHost, setTeamPanelHost] = useState<HTMLDivElement | null>(null);
  const [headerMenuOpen, setHeaderMenuOpen] = useState(false);
  // 表头会话菜单改用 fixed 定位，避免被祖先 overflow/层叠裁剪；记录锚点坐标。
  const [headerMenuPos, setHeaderMenuPos] = useState<{ top: number; left: number } | null>(null);

  useEffect(() => {
    const sync = () => setRouteHash(window.location.hash);
    window.addEventListener('hashchange', sync);
    return () => window.removeEventListener('hashchange', sync);
  }, []);

  // Runtime packages only run where the host ships their launcher (the Android
  // app). Asked of the daemon, not this browser: a computer may be looking at a
  // phone. Until it answers, the page neither opens nor starts its disk scan.
  const [runtimePackages, setRuntimePackages] = useState<boolean | null>(null);
  const packagesPage = routeHash === '#packages' && runtimePackages === true;
  useEffect(() => {
    if (runtimePackages === false && routeHash === '#packages') closePackages();
  }, [runtimePackages, routeHash]);

  function openPackages() {
    // 抽屉是“对话页”的导航；进了独立页再回来时它不该还开着。
    setSidebarOpen(false);
    window.location.hash = '#packages';
  }

  // 用 replaceState 而不是 back()：直接以 `#packages` 打开时，back 会退出应用。
  function closePackages() {
    const url = new URL(window.location.href);
    url.hash = '';
    window.history.replaceState(null, '', url.pathname + url.search);
    setRouteHash('');
  }
  const settingsNav = useMemo<SettingsNavigation>(() => ({
    go: moveSettings,
    openPackages: runtimePackages ? () => { setSettingsSection(null); openPackages(); } : undefined,
  }), [moveSettings, runtimePackages]);
  const [headerDialog, setHeaderDialog] = useState<'rename' | 'delete' | null>(null);
  const [headerExporting, setHeaderExporting] = useState(false);
  const headerMenuRef = useRef<HTMLDivElement>(null);
  // Chat reports whether it is showing the centered landing (empty) state, so the
  // session-title header can hide on landing (matching the design's full-bleed hero).
  const [isLanding, setIsLanding] = useState(true);
  // Skills picked from the sidebar Skills menu → bumped so Chat inserts `/name `.
  const [skillInsert, setSkillInsert] = useState<{ name: string; seq: number } | null>(null);
  // 挂载时 URL 里的（短）session id；用 ref 暂存，避免被 URL 同步 effect 清掉。
  const urlSessionRef = useRef<string | null>(readSessionIdFromUrl());
  // 跳过首次 URL 同步：此时可能正等待把短 id 还原成完整会话，别先清掉参数。
  const firstUrlSync = useRef(true);
  // 刷新时若 URL 带 session id，先进入「恢复中」态：在按短 id 还原出会话前，
  // 抑制 Chat 的新建落地页，避免「先闪一下新建页再跳到历史」的体验。
  const [restoring, setRestoring] = useState<boolean>(() => readSessionIdFromUrl() != null);

  // Keep the responsive CSS width until a stored or dragged width exists.
  const [sidebarWidth, setSidebarWidth] = useState<number | null>(readSidebarWidth);
  const resizingRef = useRef<{
    x: number; width: number; preferred: number | null; cursor: string; userSelect: string;
  } | null>(null);
  const widthRef = useRef(sidebarWidth);

  useEffect(() => {
    function onMouseMove(e: MouseEvent) {
      const drag = resizingRef.current;
      if (!drag) return;
      const requested = drag.width + e.clientX - drag.x;
      if (requested < SIDEBAR_COLLAPSE_AT) {
        // A collapse gesture must not replace the last expanded preference
        // with the temporary narrow widths crossed during the drag.
        widthRef.current = drag.preferred;
        setSidebarWidth(drag.preferred);
        finishResize();
        setSidebarCollapsed(true);
        return;
      }
      const max = Math.min(SIDEBAR_MAX, window.innerWidth * SIDEBAR_MAX_RATIO);
      const w = Math.min(max, Math.max(SIDEBAR_MIN, requested));
      widthRef.current = w;
      setSidebarWidth(w);
    }
    function finishResize() {
      const drag = resizingRef.current;
      if (!drag) return;
      resizingRef.current = null;
      document.body.style.cursor = drag.cursor;
      document.body.style.userSelect = drag.userSelect;
      if (widthRef.current !== null) {
        try { localStorage.setItem(SIDEBAR_WIDTH_KEY, String(widthRef.current)); } catch { /* optional storage */ }
      }
    }
    document.addEventListener('mousemove', onMouseMove);
    document.addEventListener('mouseup', finishResize);
    window.addEventListener('blur', finishResize);
    window.addEventListener('resize', finishResize);
    return () => {
      finishResize();
      document.removeEventListener('mousemove', onMouseMove);
      document.removeEventListener('mouseup', finishResize);
      window.removeEventListener('blur', finishResize);
      window.removeEventListener('resize', finishResize);
    };
  }, [sidebarCollapsed]);

  // 关闭表头会话菜单：外部点击 / 滚动 / 缩放（fixed 菜单不跟随锚点，故一并关闭）。
  useEffect(() => {
    if (!headerMenuOpen) return;
    const close = () => setHeaderMenuOpen(false);
    const onDown = (e: MouseEvent) => {
      if (headerMenuRef.current && !headerMenuRef.current.contains(e.target as Node)) {
        setHeaderMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') close(); };
    document.addEventListener('mousedown', onDown);
    document.addEventListener('keydown', onKey);
    window.addEventListener('resize', close);
    window.addEventListener('scroll', close, true);
    return () => {
      document.removeEventListener('mousedown', onDown);
      document.removeEventListener('keydown', onKey);
      window.removeEventListener('resize', close);
      window.removeEventListener('scroll', close, true);
    };
  }, [headerMenuOpen]);

  // Chat 完成首条消息后会回传它创建的 session id；若是新 id，刷新侧栏列表。
  function handleSessionAssigned(id: string) {
    // 把乐观条目的 id 对齐到后端真实 id（落地页发送时乐观条目用的是临时 id），
    // 这样接下来的列表刷新能按 id 去重，用真实条目（含自动命名）覆盖乐观条目。
    setOptimisticSession((prev) => (prev && prev.id !== id ? { ...prev, id } : prev));
    // The live subscription outlives the render that opened it, so `sessionId`
    // here can be one the terminal left since. Compared with that one, coming
    // back to it changed nothing and the composer stayed locked.
    if (id !== sessionIdentityRef.current) {
      setSessionId(id);
      setSessionListVersion((v) => v + 1);
    }
  }

  // 首条消息发出瞬间：用消息前 10 字做临时标题，乐观插入侧栏（即时可见）。
  // 优先复用已创建会话的 id / 目录（新建按钮、切目录会预建会话）；落地页直发时
  // 还没有 id，先用临时 id，待 done 回传真实 id 后由 handleSessionAssigned 对齐。
  function handleOptimisticSession(title: string) {
    const now = Math.floor(Date.now() / 1000);
    setOptimisticSession({
      id: activeSession?.id ?? `optimistic-${now}`,
      name: title,
      working_dir: activeSession?.working_dir ?? cwd,
      // Fall back to the current project's hash (not '') so the optimistic row
      // survives the sidebar's project_hash filter on a landing-page first send.
      project_hash: activeSession?.project_hash ?? projectHash,
      created_at: activeSession?.created_at ?? now,
      updated_at: now,
      message_count: 1,
    });
    // 顶部标题头用的是 activeSession.name；首发时同步成临时标题（已有会话元数据时），
    // 否则标题头会一直停在占位名 session-<ts>。落地页首发无 activeSession，标题头本就
    // 隐藏，待回合结束列表刷新后由 handleActiveSessionMeta 回填真实标题。
    // 但如果用户已手动重命名过会话（名称非 session-xxx 格式），则不覆盖，保护用户选择。
    setActiveSession((prev) =>
      prev
        ? {
            ...prev,
            name: prev.name.startsWith('session-') ? title : prev.name,
          }
        : prev,
    );
  }

  // 侧栏列表（重新）加载后回传当前会话的真实元数据：回合落盘后后端已自动命名，
  // 用真实标题覆盖顶部标题头的临时标题（前 10 字）。仅在仍是同一会话且标题有变时更新。
  function handleActiveSessionMeta(s: SessionMetaWithProject) {
    setActiveSession((prev) =>
      prev && prev.id === s.id && prev.name !== s.name ? { ...prev, name: s.name } : prev,
    );
  }

  // ☰：移动端专用，开/关抽屉。桌面端的收起/展开由侧栏自身的按钮处理。
  function toggleSidebar() {
    setSidebarOpen((o) => !o);
  }

  // Seed cwd from /project on mount（恢复会话时以会话目录为准，故只在仍为空时填充）
  useEffect(() => {
    let cancelled = false;
    // 立即注册首次交互监听，不能依赖 /config 返回；否则慢请求或悬挂会让
    // 用户交互永久错过授权引导。处理事件时会再次读取最新偏好。
    const disposeNotificationPrompt = initNotificationPermissionPrompt();
    // 用 /config 的 notifications 段种入偏好默认值（localStorage 未显式设置时生效），
    // 让与 TUI 共享的 enabled/min_duration_secs 对 webui 同样生效。
    getConfig()
      .then((cfg) => {
        if (cancelled) return;
        applyConfigDefaults(cfg.notifications);
      })
      .catch((error) => {
        // 继续使用前端默认值。连不上另有提示；500 是文件读不了，此时没有模型可用，要说明原因。
        if (!cancelled && error instanceof ApiCallError && error.status === 500) configUnreadable(error.message);
      });
    if (!initialProject) getProject()
      .then((p) => {
        if (cancelled) return;
        setRuntimePackages(p.runtime_packages === true);
        if (p.working_dir) setCwd((c) => c || p.working_dir);
        if (p.project_hash) setProjectHash((h) => h || p.project_hash!);
      })
      .catch(() => {
        // Ignore; cwd stays empty
      });
    return () => {
      cancelled = true;
      disposeNotificationPrompt();
    };
  }, []);

  // 把当前 session id（取前 8 位）同步进 URL，刷新后可恢复。
  useEffect(() => {
    // 跳过首次：挂载时若 URL 已带短 id 而 sessionId 尚未还原，别先把参数清掉。
    if (firstUrlSync.current) {
      firstUrlSync.current = false;
      return;
    }
    const url = new URL(window.location.href);
    if (sessionId) {
      url.searchParams.set('session', shortSessionId(sessionId));
    } else {
      url.searchParams.delete('session');
    }
    window.history.replaceState(null, '', url.pathname + url.search + url.hash);
  }, [sessionId]);

  // 刷新后用 URL 里的短 id 还原成完整记录（完整 id + project_hash + working_dir），
  // 再交给 Chat 加载历史。用 resolveSession（跨所有桶按 id 定位，不受 /sessions 的
  // 50 条上限影响），否则较旧的会话刷新后会找不到、回落到新建页。仅在挂载时执行一次。
  useEffect(() => {
    const urlSid = urlSessionRef.current;
    if (!urlSid) return;
    let cancelled = false;
    resolveSession(urlSid)
      .then((found) => {
        if (cancelled || urlSessionRef.current !== urlSid || !found) return;
        setSessionId(found.id);
        setActiveSession(found);
        if (found.working_dir) setCwd(found.working_dir);
        if (found.project_hash) setProjectHash(found.project_hash);
      })
      .catch(() => {
        /* 找不到就维持现状（回到新建页） */
      })
      .finally(() => {
        // 无论找没找到，恢复流程结束：解除抑制（找到→历史页，没找到→新建页）。
        if (!cancelled) setRestoring(false);
      });
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 当 sessionId 改变，且 activeSession 的 id 与之不匹配时，自动解析/加载该会话的元数据。
  // 解决了在 TUI 或其他端中执行 /resume 切换会话、或新建会话后，webui 无法同步更新
  // activeSession、CWD 以及 projectHash 的问题。
  useEffect(() => {
    if (!sessionId) return;
    if (activeSession && activeSession.id === sessionId) return;

    let cancelled = false;
    resolveSession(sessionId)
      .then((found) => {
        if (cancelled || !found) return;
        setActiveSession(found);
        if (found.working_dir) setCwd(found.working_dir);
        if (found.project_hash) setProjectHash(found.project_hash);
        setSessionListVersion((v) => v + 1);
      })
      .catch((err) => {
        console.warn('[syncSession] resolve session failed:', err);
      });

    return () => {
      cancelled = true;
    };
  }, [sessionId]);

  // A delayed URL lookup (including a relay retry) must not undo explicit navigation.
  // Nor may a conversation still being created replace the one chosen since.
  const navigation = useRef(0);
  function supersedeRestore() {
    navigation.current++;
    urlSessionRef.current = null;
    setRestoring(false);
  }

  // 在指定目录下创建一个新会话并切过去（落地、侧栏可见）。
  // 先重置画布回落地页给即时反馈，再异步建会话；失败则停在落地页。
  function openNewSession(targetCwd: string | undefined) {
    supersedeRestore();
    const generation = navigation.current;
    setBrowseSession(null);
    setSessionId(null);
    setActiveSession(null);
    setOptimisticSession(null);
    // 仅在同步开启（?sync=1）时让后端广播新建，使 sync 模式 TUI 跟随；
    // 关闭同步时 webui 新建对话不应牵连 TUI 新建（issue #850）。
    let sync = false;
    try { sync = new URLSearchParams(location.search).get('sync') === '1'; } catch { /* ignore */ }
    // The turn of the conversation left is not one sent from the new page. That page
    // reports for itself, but on this machine the answer can come before it does.
    if (!sync) executionActiveRef.current = false;
    // Slow over a relay: the person may have gone elsewhere, or sent a first
    // message, which without sync opens a conversation of its own.
    const waiting = () => generation === navigation.current
      && (sync || (!sessionIdentityRef.current && !executionActiveRef.current));
    createSession(targetCwd || undefined, undefined, sync)
      .then((data) => {
        if (!waiting()) return;
        if (data.project_hash) setProjectHash(data.project_hash);
        setSessionId(data.id);
        setActiveSession({
          id: data.id,
          name: data.name,
          working_dir: data.working_dir,
          project_hash: data.project_hash,
          created_at: data.created_at,
          updated_at: data.created_at,
          message_count: 0,
        });
        setSessionListVersion((v) => v + 1);
      })
      .catch((err) => {
        if (waiting()) showToast(t('sidebar.newFailed', { error: err instanceof Error ? err.message : String(err) }), 'error');
      });
  }

  function handleNewSession() {
    if (!runtimeState.current.mayLeaveRunning && heldByCompaction()) return;
    setSidebarOpen(false);
    openNewSession(cwd || undefined);
  }

  function handleSelectSession(session: SessionMetaWithProject) {
    const disposition = sessionSelectionDisposition(sessionId, session.id, boundHolds(session),
      heldElsewhere(session.activity, session.opens_in_place, runtimeState.current.shared,
        session.in_terminal === true && terminalFollow().leads()));
    if (disposition === 'return') { setBrowseSession(null); setSidebarOpen(false); return; }
    if (disposition === 'browse') {
      setBrowseSession(session); setSidebarOpen(false); return;
    }
    activateSession(session);
  }

  function activateSession(session: SessionMetaWithProject) {
    supersedeRestore();
    sessionIdentityRef.current = session.id;
    setBrowseSession(null);
    setOptimisticSession(null);
    setSessionId(session.id);
    setActiveSession(session);
    if (session.working_dir) {
      setCwd(session.working_dir);
    }
    // Scope the sidebar to the picked session's physical project bucket.
    if (session.project_hash) setProjectHash(session.project_hash);
    setSidebarOpen(false);
  }

  // 切换工作目录：复用运行时已打开的会话；独立网页服务才另外创建会话。
  // 也是「切换项目」下拉选中另一个项目时的入口（真正切进去，而非只浏览）。
  function handlePickCwd(path: string, openedSessionId?: string) {
    supersedeRestore();
    setSidebarOpen(false);
    setCwd(path);
    // A same-directory /cd can retain the current session. Keep its metadata
    // and physical bucket: the sessionId effect does not rerun for the same ID.
    if (!openedSessionId || openedSessionId !== sessionId) setProjectHash('');
    if (openedSessionId) {
      // /cd already created (or retained) the runtime's session. The metadata
      // effect resolves its physical bucket; do not create a second session.
      setOptimisticSession(null);
      setActiveSession((current) => current?.id === openedSessionId ? current : null);
      setSessionId(openedSessionId);
      setSessionListVersion((v) => v + 1);
    } else {
      openNewSession(path || undefined);
    }
  }

  // The per-project "+" in the workspace tree: open a new session in that
  // project's dir WITHOUT clearing projectHash. Clearing it (as handlePickCwd
  // does) makes the sidebar's expanded-groups effect collapse the tree for a
  // beat; here openNewSession's response re-pins projectHash directly, so an
  // already-expanded project stays open.
  function handleNewInProject(path: string) {
    if (!runtimeState.current.mayLeaveRunning && heldByCompaction()) return;
    setSidebarOpen(false);
    setCwd(path);
    openNewSession(path || undefined);
  }

  // 当从外部（TUI `/cd` 等）收到工作目录变更通知时：
  // 更新 cwd 并拉取最新的项目信息以更新 projectHash。
  function handleCwdChanged(newCwd: string) {
    setCwd(newCwd);
    getProject()
      .then((p) => {
        if (p.project_hash) {
          setProjectHash(p.project_hash);
        }
        setSessionListVersion((v) => v + 1);
      })
      .catch((err) => {
        console.warn('[cwdChanged] failed to get project state:', err);
      });
  }

  // 删除会话：若删的是当前打开的会话，回到空白新对话。
  function handleSessionDeleted(id: string) {
    retainWorkbench(id,false);
    if (browseSession?.id === id) setBrowseSession(null);
    if (id === sessionId) {
      setSessionId(null);
      setActiveSession(null);
    }
  }

  // 重命名会话：若是当前会话，同步更新标题。
  function handleSessionRenamed(id: string, name: string) {
    if (id === sessionId) {
      setActiveSession((prev) => (prev ? { ...prev, name } : prev));
    }
  }

  useEffect(() => {
    setBrowseActivity(browseSession && heldElsewhere(browseSession.activity, browseSession.opens_in_place, runtimeState.current.shared,
      browseSession.in_terminal === true && terminalFollow().leads())
      ? browseSession.activity ?? null : null);
    setBrowseForkError(null);
  }, [browseSession?.id, browseSession?.project_hash]);

  // Follow who holds the watched session. Once the bound one has finished and
  // nobody else holds this one, the read-only card has nothing left to protect:
  // open it for typing — unless the person is reading back, or has its files open.
  useEffect(() => {
    const hash = browseSession?.project_hash;
    const id = browseSession?.id;
    if (!hash || !id) return;
    const idleSince = executionActive ? null : performance.now();
    let settled = false;
    const refresh = createBrowseRefresh({
      needed: () => true,
      ready: () => !document.hidden,
      read: () => {
        // Judged when asked: an answer from before the wait proves nothing.
        settled = idleSince !== null && performance.now() - idleSince >= AUTO_CONTINUE_SETTLE_MS;
        return getSessionActivity(hash, id);
      },
      apply: ({ activity, opensInPlace, inTerminal }) => {
        const held = heldElsewhere(activity, opensInPlace, runtimeState.current.shared,
          inTerminal && terminalFollow().leads());
        setBrowseActivity(held ? activity : null);
        if (settled && !held && browseSession && !executionActiveRef.current && !runtimeState.current.pendingWork
          && browseAtEnd.current && !forkingRef.current && historyWorkbench !== id) activateSession(browseSession);
      },
    });
    const read = () => { void refresh.run(); };
    read();
    const settle = window.setTimeout(read, AUTO_CONTINUE_SETTLE_MS + 50);
    const timer = window.setInterval(read, BROWSE_ACTIVITY_POLL_MS);
    document.addEventListener('visibilitychange', read);
    return () => { refresh.stop(); window.clearTimeout(settle); window.clearInterval(timer); document.removeEventListener('visibilitychange', read); };
  }, [browseSession?.id, browseSession?.project_hash, executionActive, historyWorkbench]);

  // A read-only workspace belongs to one browsed session: leaving it (another
  // session, or back to the bound one) closes it instead of revealing it later.
  useEffect(() => {
    setHistoryWorkbench(open => open && open === browseSession?.id ? open : null);
  }, [browseSession?.id]);

  // A turn that ended in front of a person is read. The sidebar takes the mark
  // off too, but only once the list tells it, and they may have moved on by then.
  const ranHere = useRef<string | null>(null);
  useEffect(() => {
    if (executionActive) { ranHere.current = sessionId; return; }
    const ended = ranHere.current;
    ranHere.current = null;
    if (!ended || ended !== sessionId || browseSession || document.hidden) return;
    const hash = activeSession?.id === ended ? activeSession.project_hash : projectHash;
    if (hash) setSessionUnread(hash, ended, false).catch(() => {});
  }, [executionActive, sessionId]);

  const displayedSessionId = browseSession?.id ?? sessionId;
  const displayedCwd = browseSession?.working_dir || activeSession?.working_dir || cwd;
  const browsing = browseSession !== null;
  // Every local file link and artifact click lands here. Requests name the
  // session whose message or document holds the link; one for a session that
  // is no longer displayed is stale and dropped. The bound session opens its
  // own Workbench; a browsed session gets a read-only one and is never activated.
  const fileViewer = useMemo<FileViewerRoute>(() => ({
    open({ sessionId: owner, path, view }) {
      if (!owner || owner !== displayedSessionId) return;
      const request = { sessionId: owner, path: workspaceRelativePath(path, displayedCwd) ?? path, seq: ++workbenchRequestSeq };
      const focused = document.activeElement;
      if (focused instanceof HTMLElement && !focused.closest('.workbench')) viewerOpener.current = focused;
      if (browsing) {
        setHistoryRequest({ ...request, view });
        setHistoryWorkbench(owner);
        return;
      }
      if (view === 'diff') {
        setWorkbenchFileRequest(undefined);
        setWorkbenchGitRequest(request);
      } else {
        setWorkbenchGitRequest(undefined);
        setWorkbenchFileRequest(request);
      }
      setWorkbenchOpen(true);
    },
  }), [displayedSessionId, displayedCwd, browsing]);
  const openPluginPanel = useCallback((owner: string, assets: DshCardAssets, id: string, params?: unknown, placement?:PanelPlacement, resource?:import("./components/DshToolCard").PanelResource) => {
    if (browsing || owner !== sessionId || !assets.digest || !assets.generation) return;
    setPluginRequest({sessionId:owner, seq:++workbenchRequestSeq, name:assets.name, id, params, ...placement, resource, digest:assets.digest, generation:assets.generation});
    if (resource?.destination !== 'float') setWorkbenchOpen(true);
  }, [browsing, sessionId]);
  const finishPanelRequest = useCallback((seq:number) => {
    setPluginRequest(request => request?.seq === seq ? undefined : request);
  },[]);
  function restoreViewerFocus() {
    const opener = viewerOpener.current;
    viewerOpener.current = null;
    // preventScroll: returning focus must not move the chat the person was reading.
    if (opener) requestAnimationFrame(() => { if (opener.isConnected) opener.focus({ preventScroll: true }); });
  }

  // Continue a session another runtime holds as a copy of what it committed.
  async function handleForkBrowse() {
    const source = browseSession;
    if (!source || executionActiveRef.current || forkingRef.current) return;
    const navigation = browseNavigation.current;
    const stillBrowsing = () => browseNavigation.current === navigation && !executionActiveRef.current;
    forkingRef.current = true;
    setForking(true);
    setBrowseForkError(null);
    try {
      const result = await postCommand({command:'fork', arg:'', session_id:source.id, working_dir:source.working_dir, project_hash:source.project_hash});
      if (result.kind === 'error') throw new Error(result.message);
      if (result.kind !== 'fork') throw new Error(t('cmd.fork.failed'));
      const record = await resolveSession(result.session_id).catch(() => null);
      setSessionListVersion(value => value + 1);
      if (!stillBrowsing()) return;
      activateSession(record ?? {...source, id:result.session_id, name:`${source.name} (fork)`, activity:undefined});
      setForkNotice({id:result.session_id, text:t('cmd.fork.done',{source:result.source_id}) + (result.warning ? ` ${result.warning}` : '')});
    } catch (error) {
      if (stillBrowsing()) setBrowseForkError(error instanceof Error ? error.message : String(error));
    } finally { forkingRef.current = false; setForking(false); }
  }

  async function handleForkSession() {
    if (!activeSession || !sessionId || browseSession || executionActiveRef.current || forkingRef.current) throw new Error(t('cmd.fork.unavailable'));
    const source = activeSession;
    forkingRef.current = true;
    setForking(true);
    setHeaderMenuOpen(false);
    try {
      const result = await postCommand({command:'fork', arg:'', session_id:source.id, working_dir:source.working_dir, project_hash:source.project_hash});
      if (result.kind === 'error') throw new Error(result.message);
      if (result.kind !== 'fork') throw new Error(t('cmd.fork.failed'));
      // Creation/transition already committed. Metadata lookup failure must not
      // turn this into a failed operation that the person retries.
      const record = await resolveSession(result.session_id).catch(() => null);
      if (sessionIdentityRef.current === source.id || sessionIdentityRef.current === result.session_id) {
        activateSession(record ?? {...source,id:result.session_id,name:`${source.name} (fork)`});
        setSessionListVersion(value => value + 1);
        setForkNotice({id:result.session_id,text:t('cmd.fork.done',{source:result.source_id}) + (result.warning ? ` ${result.warning}` : '')});
      }
    } finally { forkingRef.current = false; setForking(false); }
  }

  /** Export the active session's conversation as a Markdown file. */
  async function handleExportMarkdown() {
    if (!activeSession) return;
    setHeaderMenuOpen(false);
    setHeaderExporting(true);
    try {
      const detail = await getSession(activeSession.project_hash, activeSession.id);
      const title = detail.name || detail.id.slice(0, 8);
      const lines = sessionMessagesToMarkdownLines(detail.messages, title);
      const mdContent = lines.join('\n');
      const blob = new Blob([mdContent], { type: 'text/markdown;charset=utf-8' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `${title.replace(/[\\/:*?"<>|]/g, '_')}.md`;
      document.body.appendChild(a);
      a.click();
      document.body.removeChild(a);
      URL.revokeObjectURL(url);
    } catch {
      showToast(t('sidebar.exportFailed'), 'error');
    } finally {
      setHeaderExporting(false);
    }
  }

  const boundHeader = activeSession?.name && !isLanding && !browseSession ? activeSession : null;
  const infoSession = infoOpen && boundHeader?.id === sessionId ? boundHeader : null;

  // 独立页面：只渲染插件页。对话仍在服务端继续，返回时按会话恢复。
  if (packagesPage) {
    return <PackageBrowser onClose={closePackages} />;
  }

  return (
    <DshCardCatalog sessionId={browseSession?.id ?? sessionId} busy={executionActive} onOpenPanel={openPluginPanel}>
    <div class="app" style={sidebarWidth === null ? undefined : { '--sidebar-width': `${sidebarWidth}px` }}>
      {/* ===== Full-height sidebar (通栏)：品牌 + 收起按钮在其顶部 ===== */}
      <Sidebar
        activeSessionId={browseSession?.id ?? sessionId}
        runningSessionId={executionActive ? sessionId : null}
        onSelect={(session) => leavePage(() => { closePage(); handleSelectSession(session); })}
        onNew={() => leavePage(() => { closePage(); handleNewSession(); })}
        onNewInProject={(dir) => leavePage(() => { closePage(); handleNewInProject(dir); })}
        open={sidebarOpen}
        collapsed={sidebarCollapsed}
        onToggleCollapse={() => setSidebarCollapsed((c) => !c)}
        onOpenSettings={(section) => setSettingsSection(section)}
        onOpenPackages={runtimePackages ? () => leavePage(openPackages) : undefined}
        reloadKey={sessionListVersion}
        announcedName={announcedName}
        optimisticSession={optimisticSession}
        onActiveSessionMeta={handleActiveSessionMeta}
        cwd={cwd}
        projectHash={projectHash}
        onSessionRenamed={handleSessionRenamed}
        onSessionDeleted={handleSessionDeleted}
        page={page}
        onOpenPage={(next) => { setSidebarOpen(false); if (next !== page) leavePage(() => setPage(next)); }}
        mcpCount={mcp.status?.servers?.length ?? 0}
        onOpenCwd={() => { if (!heldByCompaction()) setShowCwd('add'); }}
        onOpenSourceControl={() => setShowSourceControl(true)}
        signInRequest={signInRequest}
      />
      {/* Resize handle: invisible drag strip on the sidebar's right edge.
          Hidden on mobile (sidebar is a drawer) and when collapsed (icon rail). */}
      {!sidebarCollapsed && (
        <div
          class="sidebar-resize-handle"
          onMouseDown={(e) => {
            if (e.button !== 0) return;
            e.preventDefault();
            resizingRef.current = {
              x: e.clientX,
              preferred: widthRef.current,
              width: e.currentTarget.previousElementSibling?.getBoundingClientRect().width ?? 280,
              cursor: document.body.style.cursor,
              userSelect: document.body.style.userSelect,
            };
            document.body.style.cursor = 'col-resize';
            document.body.style.userSelect = 'none';
          }}
        />
      )}
      <div
        class={'sidebar-backdrop' + (sidebarOpen ? ' show' : '')}
        onClick={() => setSidebarOpen(false)}
      />

      {/* ===== Main column: sticky session-title header + chat (no top bar) ===== */}
      <div class={'main-column' + (page ? ' has-page' : '')}>
        {page === 'skills' && <SkillsPage leaveGuard={leaveGuard} onClose={() => leavePage(closePage)}
          onPick={(name) => leavePage(() => { closePage(); setBrowseSession(null); setSkillInsert({ name, seq: Date.now() }); })} />}
        {page === 'automation' && <Automation cwd={cwd} leaveGuard={leaveGuard} onCreateInChat={async () => {
          const generation = automationNavigation.current;
          let sync = false;
          try { sync = new URLSearchParams(location.search).get('sync') === '1'; } catch { /* no URL context */ }
          const data = await createSession(cwd || undefined, undefined, sync);
          if (generation !== automationNavigation.current) return;
          handleSelectSession({ id: data.id, name: data.name, working_dir: data.working_dir, project_hash: data.project_hash, created_at: data.created_at, updated_at: data.created_at, message_count: 0 });
          setComposerInsert({ seq: ++composerSequence.current, sessionId: data.id, text: lang === 'zh'
            ? '帮我创建一个自动化任务：\n任务内容：\n执行频率与时间（主机本地时区）：\n默认只读分析，每次在独立会话中运行。'
            : 'Help me create an automation:\nInstructions:\nRepeat and time (execution host local zone):\nUse read-only analysis by default, with a fresh session for each run.' });
          setSessionListVersion(version => version + 1);
          closePage();
        }} onClose={closePage} onSession={async (id, isCurrent) => {
          const generation = automationNavigation.current;
          const session = await resolveSession(id);
          if (generation !== automationNavigation.current || isCurrent?.() === false) return;
          if (!session) throw new SaidError(pageText('net.sessionGone'));
          handleSelectSession(session); closePage();
        }} />}
        {page === 'mcp' && <McpPage mcp={mcp} leaveGuard={leaveGuard} onClose={() => leavePage(closePage)} />}
        {browseSession
          // Browsing never activates the session: its workspace opens read-only.
          ? historyWorkbench !== browseSession.id && <button class="workbench-toggle" aria-expanded={false}
              onClick={() => setHistoryWorkbench(browseSession.id)}><RightPanelIcon /><span class="workbench-toggle-label">{lang === 'zh' ? '工作区' : 'Workspace'}</span></button>
          : (!workbenchOpen || !sessionId) && <button class="workbench-toggle" disabled={restoring} onClick={() => { if (!sessionId) openNewSession(cwd || undefined); setWorkbenchOpen(true); }} aria-expanded={workbenchOpen && !!sessionId}><RightPanelIcon /><span class="workbench-toggle-label">{lang === 'zh' ? '工作区' : 'Workspace'}</span></button>}
        {/* Mobile-only floating menu button (the old top bar carried the ☰; the
            redesign has no top bar, so a fixed button gives mobile drawer access). */}
        <button
          class="mobile-menu-btn"
          onClick={toggleSidebar}
          aria-label={t('header.menu')}
          title={t('header.sessionList')}
        >
          <MenuIcon />
        </button>

        {boundHeader && activeSession && (
          <header class={"session-header" + (activeSession.id === sessionId ? " has-info" : "")} ref={headerMenuRef}>
            <button
              class="session-title-btn"
              title={sessionLabel(activeSession, t('mention.unnamedSession'))}
              onClick={(e) => {
                if (headerMenuOpen) {
                  setHeaderMenuOpen(false);
                  return;
                }
                const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
                setHeaderMenuPos({ top: r.bottom + 4, left: r.left });
                setHeaderMenuOpen(true);
              }}
            >
              <span class="session-title-text">{sessionLabel(activeSession, t('mention.unnamedSession'))}</span>
              <svg
                class="session-title-chevron"
                width="11"
                height="11"
                viewBox="0 0 16 16"
                fill="none"
                aria-hidden="true"
              >
                <path
                  d="M4 6l4 4 4-4"
                  stroke="currentColor"
                  stroke-width="1.5"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </button>
            {activeSession.id === sessionId && activeSession.project_hash && (
              <TeamMembers key={`${activeSession.project_hash}/${activeSession.id}`} project={activeSession.project_hash} lead={activeSession.id} panelHost={teamPanelHost}
                rosterHost={infoSession ? teamRosterHost : null} onCount={setTeamCount} onPick={closeInfo} />
            )}
            {activeSession.id === sessionId && <button type="button" class="session-info-toggle" aria-expanded={!!infoSession}
              onClick={() => chooseInfo(!infoOpen)}><ListIcon size={16} /><span class="session-info-toggle-label">{t('info.title')}</span></button>}
            {headerMenuOpen && headerMenuPos && (
              <div
                class="item-menu"
                style={{ top: `${headerMenuPos.top}px`, left: `${headerMenuPos.left}px` }}
              >
                <button
                  class="item-menu-row"
                  onClick={() => {
                    setHeaderMenuOpen(false);
                    setHeaderDialog('rename');
                  }}
                >
                  <span>{t('sidebar.rename')}</span>
                </button>
                <button class="item-menu-row" disabled={forking || executionActive || !!browseSession}
                  onClick={() => void handleForkSession().catch(error => showToast(error instanceof Error ? error.message : String(error), 'error'))}>
                  <span>{t(forking ? 'cmd.fork.pending' : 'cmd.fork.desc')}</span>
                </button>
                <button
                  class="item-menu-row"
                  onClick={handleExportMarkdown}
                  disabled={headerExporting}
                >
                  <span>{headerExporting ? t('sidebar.exporting') : t('sidebar.exportMarkdown')}</span>
                </button>
                <button
                  class="item-menu-row danger"
                  onClick={() => {
                    setHeaderMenuOpen(false);
                    setHeaderDialog('delete');
                  }}
                >
                  <span>{t('sidebar.delete')}</span>
                </button>
              </div>
            )}
          </header>
        )}

        {browseSession && <header class="session-header session-browse-header">
          <span class="session-title-text session-browse-title" title={browseSession.name}>{browseSession.name}</span>
        </header>}
        <div class="session-body app-sidebar">
          <FileViewerContext.Provider value={fileViewer}>
          <div ref={setChatColumn} class={'session-chat-column' + (infoSession ? ` info-${infoPlacement}` : '')}>
          {infoSession && <SessionInfo sessionId={infoSession.id} projectHash={infoSession.project_hash} cwd={infoSession.working_dir || cwd}
            info={conversationInfo} running={executionActive} teamCount={teamCount} onTeamHost={setTeamRosterHost}
            placement={infoPlacement} onClose={infoPlacement === 'over' ? closeInfo : () => chooseInfo(false)} />}
          <InterruptedSessions onContinue={session => {
            const at = Math.floor(session.at / 1000);
            activateSession({ ...session, created_at: at, updated_at: at, message_count: 0 });
            setContinueSession(session.id);
          }} />
          {newChatHeld && <Notice class="session-fork-notice">{t('context.newChatHeld')}</Notice>}
          {forkNotice?.id === sessionId && <Notice class="session-fork-notice" onDismiss={() => setForkNotice(null)}>{forkNotice.text}</Notice>}
          <ArtifactWorkspaceProvider version={`${sessionListVersion}:${executionActive}:${browseActivity}`} value={{
            sessionId: displayedSessionId,
            cwd: displayedCwd,
          }}>
          <ErrorBoundary resetKey={displayedSessionId} class="view-failed-chat">
          <Chat
            browseSession={browseSession}
            onExecutionState={reportExecution}
            onReturnToBound={() => setBrowseSession(null)}
            onContinueBrowse={() => { if (browseSession && !boundHolds(browseSession)) activateSession(browseSession); }}
            browseActivity={browseActivity}
            onBrowseReadingEnd={reportReadingEnd}
            onRuntimeState={reportRuntime}
            onForkBrowse={() => void handleForkBrowse()}
            browseForking={forking}
            browseForkError={browseForkError}
            sessionId={sessionId}
            onSessionId={handleSessionAssigned}
            cwd={cwd}
            onPermission={setPending}
            pendingPermission={pending}
            onPermissionResolved={(callId, approvalId) =>
              setPending((cur: any) =>
                callId === null ? null : resolvePendingAfterDecision(cur, callId, approvalId),
              )}
            activeSession={activeSession}
            restoring={restoring}
            onLiveTurnDone={() => setSessionListVersion((v) => v + 1)}
            onOptimisticSession={handleOptimisticSession}
            onOpenCwd={() => { if (!heldByCompaction()) setShowCwd('switch'); }}
            onCwdChanged={handleCwdChanged}
            onLanding={setIsLanding}
            onConversationInfo={setConversationInfo}
            skillInsert={skillInsert}
            onOpenPage={setPage}
            onOpenModelSettings={openModelSettings}
            onSignIn={signIn}
            composerInsert={composerInsert}
            continueSession={continueSession}
            onContinued={() => setContinueSession(null)}
            onForkSession={handleForkSession}
            onSessionRenamed={(id, name) => {
              setActiveSession((prev) => prev ? { ...prev, name } : prev);
              setAnnouncedName({ id, name });
            }}
            onOpenPackages={runtimePackages ? openPackages : undefined}
          />
          </ErrorBoundary>
          </ArtifactWorkspaceProvider>
          </div>
          {Array.from(new Set([...retainedWorkbenches,...((workbenchOpen || pluginRequest?.sessionId === sessionId) && sessionId ? [sessionId] : [])])).map(owner => {
            const foreground = owner === sessionId && !browseSession;
            const expanded = foreground && workbenchOpen;
            return <div key={owner} style={{display:foreground ? 'contents' : 'none'}}>
              <Workbench session={owner} foreground={foreground} expanded={expanded} onPanelRequestHandled={finishPanelRequest} onRetainedSession={retainWorkbench} onExpand={() => setWorkbenchOpen(true)}
                cwd={foreground ? activeSession?.working_dir || cwd : ''} pluginRequest={foreground ? pluginRequest : undefined}
                gitRequest={foreground ? workbenchGitRequest : undefined} fileRequest={foreground ? workbenchFileRequest : undefined}
                onClose={() => { setWorkbenchOpen(false); restoreViewerFocus(); }} />
            </div>;
          })}
          {browseSession && historyWorkbench === browseSession.id && <Workbench key={`read-only:${browseSession.id}`} readOnly
            session={browseSession.id} cwd={browseSession.working_dir || cwd} title={browseSession.name}
            gitRequest={historyRequest?.view === 'diff' ? historyRequest : undefined}
            fileRequest={historyRequest?.view === 'content' ? historyRequest : undefined}
            onClose={() => { setHistoryWorkbench(null); restoreViewerFocus(); }} />}
          <div ref={setTeamPanelHost} class="team-panel-seat" />
          </FileViewerContext.Provider>
        </div>
      </div>

      {/* ===== Modals ===== */}
      {showCwd && (
        <CwdPicker
          current={cwd}
          adding={showCwd === 'add'}
          onPick={handlePickCwd}
          onClose={() => setShowCwd(false)}
        />
      )}
      {showSourceControl && (
        <SourceControl
          key={displayedSessionId ?? ''}
          sessionId={displayedSessionId ?? undefined}
          onPick={handlePickCwd}
          onClose={() => setShowSourceControl(false)}
        />
      )}
      <SettingsNavContext.Provider value={settingsNav}>
      <div class={settingsMoved ? 'settings-seat is-moved' : 'settings-seat'}>
      {settingsSection === 'plugins' && <DshPluginsDialog onClose={() => setSettingsSection(null)} />}
      {settingsSection === 'general' && (
        <GeneralDialog onClose={() => setSettingsSection(null)} />
      )}
      {settingsSection === 'model' && (
        <ModelConfigDialog adding={addingProvider} onClose={() => setSettingsSection(null)} />
      )}
      {settingsSection === 'remote' && (
        <RemoteAccessDialog onClose={() => setSettingsSection(null)} />
      )}
      {settingsSection === 'notifications' && (
        <NotificationsDialog onClose={() => setSettingsSection(null)} />
      )}
      </div>
      </SettingsNavContext.Provider>
      {headerDialog === 'rename' && activeSession && (
        <RenameDialog
          session={activeSession}
          onClose={() => setHeaderDialog(null)}
          onDone={(name) => {
            handleSessionRenamed(activeSession.id, name);
            setSessionListVersion((v) => v + 1);
          }}
        />
      )}
      {headerDialog === 'delete' && activeSession && (
        <DeleteDialog
          session={activeSession}
          onClose={() => setHeaderDialog(null)}
          onDone={() => {
            handleSessionDeleted(activeSession.id);
            setSessionListVersion((v) => v + 1);
          }}
        />
      )}
    </div>
    </DshCardCatalog>
  );
}
