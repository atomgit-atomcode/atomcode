import { sessionLabel } from '../lib/sessionLabel';
import { SkeletonRows } from './Loading';
import { showToast } from '../lib/toast';
import { relayPage } from '../lib/transport';
import { QuotaRing, useQuota } from './QuotaRing';
import { SessionHoverCard } from './SessionHoverCard';
import { ModalOverlay } from './ModalOverlay';
import { WorkspaceActionDialog } from './WorkspaceActions';
import { visibleWorkspaces, applyWorkspacePreference } from '../lib/workspaceActions';
import { BranchIcon, GearIcon, PackageIcon, ScheduleIcon, PencilIcon, SparklesIcon } from './icons';
import { SETTINGS_SECTIONS } from './SettingsShell';
import { BrandMark } from './BrandMark';
// Session sidebar (Claude-Code-inspired: brand + collapse at top, CC-style
// new-conversation row, live-filtered session list, settings at the bottom;
// collapses to an icon rail).

import { useSkills, refreshSkills } from '../skills';
import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { createPortal } from 'preact/compat';
import { listSessions, listProjectSessions, searchSessions, getSession, getProjects, setSessionUnread, updateProject, SessionMetaWithProject, ProjectInfo } from '../api';
import { useT, useSettings, type SettingsSection } from '../settings';
import { type MsgKey } from '../i18n';
import { RenameDialog, DeleteDialog } from './SessionDialogs';
import { useAuth } from './LoginButton';
import { mergeOptimisticSession } from '../lib/sessionList';
import { sessionMessagesToMarkdownLines } from '../lib/historyMessages';
import { mergeSessionActivity, pollSessionActivity, sessionActivityBadge } from '../lib/sessionActivity';
import { sidebarRelativeTime } from '../lib/sidebarTime';
import {
  loadSidebarViewMode,
  saveSidebarViewMode,
  sidebarProjectScopes,
  decrementProjectSessionCount,
  SidebarViewMode,
} from '../lib/sidebarView';

interface SidebarProps {
  runningSessionId?: string | null;
  activeSessionId: string | null;
  onSelect: (session: SessionMetaWithProject) => void;
  onNew: () => void;
  /** Start a new session in a SPECIFIC project's working directory (the per-row
   *  `+` in the workspace tree). Wired to the same "switch cwd + open" path as
   *  the project switcher. */
  onNewInProject?: (workingDir: string) => void;
  /** Open the settings dialog on a page. */
  onOpenSettings: (section: SettingsSection) => void;
  /** Open the runtime packages page, where the host has one. */
  onOpenPackages?: () => void;
  /** Mobile drawer open state */
  open?: boolean;
  /** Desktop collapsed (icon rail) state */
  collapsed?: boolean;
  /** Toggle the desktop collapsed/expanded state */
  onToggleCollapse?: () => void;
  /** Bump to force a session-list reload (e.g. after a new session is created) */
  reloadKey?: number;
  /** 乐观会话：首条消息发出瞬间即时插入列表（后端空会话不入列表）。
   *  一旦后端列表出现同 id 的真实会话，即被其覆盖（按 id 去重，真实条目优先）。 */
  optimisticSession?: SessionMetaWithProject | null;
  /** 列表（重新）加载后回传当前会话的真实元数据，供顶部标题头同步自动命名后的标题。 */
  onActiveSessionMeta?: (session: SessionMetaWithProject) => void;
  /** Current working directory, for display + as the fallback session scope. */
  cwd?: string;
  /** Physical session-bucket hash of the current project. When set, the list is
   *  scoped to sessions in THIS bucket (robust against `working_dir` restamping);
   *  sessions lacking a hash fall back to matching `cwd`. Empty = scope by cwd. */
  projectHash?: string;
  /** Called after a session is renamed (id + new name). */
  onSessionRenamed?: (id: string, name: string) => void;
  /** A name the live stream just announced: its row takes it without a reload. */
  announcedName?: { id: string; name: string } | null;
  /** Called after a session is deleted. */
  onSessionDeleted?: (id: string) => void;
  /** Which of the main column's own pages is open, and how to open one. */
  page?: 'automation' | 'skills' | 'mcp' | null;
  onOpenPage?: (page: 'automation' | 'skills' | 'mcp') => void;
  mcpCount?: number;
  /** Open the working-directory picker (to switch to / start a project in any dir). */
  onOpenCwd?: () => void;
  /** Open the git source-control panel for the current working directory. */
  onOpenSourceControl?: () => void;
  /** Counts up each time another part of the page asks to sign in. */
  signInRequest?: number;
}

type Translate = (key: MsgKey, params?: Record<string, string | number>) => string;

/** 把时间戳格式化为 YYYY-MM-DD（本地时区），供跨工作区搜索结果分组。 */
function dateKey(ts: number): string {
  const ms = ts < 1e12 ? ts * 1000 : ts;
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

/** 跨工作区搜索弹窗的友好日期标题。 */
function friendlyDateLabel(key: string, t: Translate): string {
  const today = dateKey(Date.now());
  if (key === today) return t('sidebar.dateToday');
  const yMs = Date.now() - 86400000;
  if (key === dateKey(yMs)) return t('sidebar.dateYesterday');
  const [y, m, d] = key.split('-');
  const sameYear = String(new Date().getFullYear()) === y;
  return sameYear ? `${m}-${d}` : key;
}

/** 把 unix 时间戳（秒或毫秒）格式化为相对时间。 */
function formatTime(ts: number, t: Translate, now = Date.now()): string {
  if (!ts) return '';
  const { unit, n } = sidebarRelativeTime(ts, now);
  if (unit === 'now') return t('sidebar.timeNow');
  const key = `sidebar.time${unit[0].toUpperCase()}${unit.slice(1)}` as MsgKey;
  return t(key, { n });
}

function shortDir(p: string): string {
  if (p.startsWith('/Users/') || p.startsWith('/home/')) {
    const parts = p.split('/');
    if (parts.length >= 3) {
      return '~/' + parts.slice(3).join('/');
    }
  }
  return p;
}

function dirName(p: string): string {
  const trimmed = (p || '').replace(/[\\/]+$/, '');
  return trimmed.split(/[\\/]/).pop() || trimmed;
}

function sidebarStorage(): Storage | null {
  try {
    return typeof window === 'undefined' ? null : window.localStorage;
  } catch {
    return null;
  }
}

/** Inline panel-collapse glyph (monochrome, uses currentColor). */
function PanelIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <rect x="1.5" y="2.5" width="13" height="11" rx="1.5" stroke="currentColor" stroke-width="1.2" />
      <line x1="6" y1="2.5" x2="6" y2="13.5" stroke="currentColor" stroke-width="1.2" />
    </svg>
  );
}

/** Chevron-down glyph (for the Skills action's caret). */
function ChevronDownIcon() {
  return (
    <svg width="12" height="12" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M4 6l4 4 4-4" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

/** Folder glyph for the project selector. */
function FolderIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M1.75 4c0-.55.45-1 1-1h3l1.5 1.5h5c.55 0 1 .45 1 1V12c0 .55-.45 1-1 1h-10c-.55 0-1-.45-1-1V4z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" />
    </svg>
  );
}

function PlusIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <line x1="8" y1="3" x2="8" y2="13" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
      <line x1="3" y1="8" x2="13" y2="8" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
    </svg>
  );
}

/** Checkmark glyph for the active menu item. */
function CheckIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M3.5 8.5l3 3 6-7" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

/** Compact sliders glyph for choosing the sidebar list layout. */
function SlidersIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M2.5 4h11M2.5 8h11M2.5 12h11" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
      <circle cx="5" cy="4" r="1.35" fill="var(--app-sidebar-background)" stroke="currentColor" stroke-width="1.2" />
      <circle cx="10.5" cy="8" r="1.35" fill="var(--app-sidebar-background)" stroke="currentColor" stroke-width="1.2" />
      <circle cx="7" cy="12" r="1.35" fill="var(--app-sidebar-background)" stroke="currentColor" stroke-width="1.2" />
    </svg>
  );
}

/** Kebab (vertical three-dot) glyph for the per-session menu. */
function KebabIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
      <circle cx="8" cy="3" r="1.4" />
      <circle cx="8" cy="8" r="1.4" />
      <circle cx="8" cy="13" r="1.4" />
    </svg>
  );
}

function TrashIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M3 4.5h10M6.2 4.5V3h3.6v1.5M4.8 4.5l.6 8.5h5.2l.6-8.5" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

/** Download / export glyph for the export-markdown menu item. */
function DownloadIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M8 2v8M4.5 7.5L8 10.5l3.5-3" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round" />
      <path d="M2.5 12.5h11" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
    </svg>
  );
}

/** MCP / plug glyph (plug-connector for MCP servers). */
function McpIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M6.5 1.5v5a2.5 2.5 0 0 0 5 0v-5" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round" />
      <line x1="4" y1="9" x2="9" y2="9" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
      <path d="M4 9v4.5a1 1 0 0 0 1 1h3a1 1 0 0 0 1-1V9" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

/** Git branch glyph for the source-control action. */
function PinIcon() {
  return (
    <svg width="12" height="12" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M5.5 2h5l-.7 4 2.7 2.5v1.3h-9V8.5L6.2 6zM8 9.8V14" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

/** Search (magnifying glass) glyph. */
function SearchIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <circle cx="6.8" cy="6.8" r="4.3" stroke="currentColor" stroke-width="1.3" />
      <line x1="10" y1="10" x2="14" y2="14" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
    </svg>
  );
}

/** Account glyph (head + shoulders). */
function AccountGlyph() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <circle cx="8" cy="5.5" r="2.5" stroke="currentColor" stroke-width="1.2" />
      <path d="M3.5 13.5a4.5 4.5 0 0 1 9 0" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
    </svg>
  );
}

/** How often the open groups' session activity is re-read. */
const SESSION_ACTIVITY_POLL_MS = 5_000;

export function Sidebar({
  runningSessionId,
  activeSessionId,
  onSelect,
  onNew,
  onNewInProject,
  onOpenSettings,
  onOpenPackages,
  open,
  collapsed,
  onToggleCollapse,
  reloadKey,
  optimisticSession,
  onActiveSessionMeta,
  cwd,
  projectHash,
  onSessionRenamed,
  announcedName,
  onSessionDeleted,
  page = null,
  onOpenPage,
  mcpCount = 0,
  onOpenCwd,
  onOpenSourceControl,
  signInRequest = 0,
}: SidebarProps) {
  const t = useT();
  const { lang } = useSettings();
  const auth = useAuth();
  const signedIn = auth.loggedIn && !auth.expired;
  // Asked for elsewhere on the page. It runs here so that what the sign-in is
  // waiting on, or why it failed, keeps its one place.
  const signInHandled = useRef(signInRequest);
  useEffect(() => {
    if (signInHandled.current === signInRequest) return;
    signInHandled.current = signInRequest;
    void auth.startLogin();
  }, [signInRequest]);
  const accountName = auth.user?.name || auth.user?.username || t('sidebar.settings');
  const quota = useQuota(signedIn ? auth.user?.username ?? '' : null, !!runningSessionId);
  const avatar = (
    <span class="login-avatar" aria-hidden="true">
      {accountName.slice(0, 1).toUpperCase()}
      {auth.user?.avatar_url && (
        <img class="login-avatar-img" src={auth.user.avatar_url} alt="" referrerpolicy="no-referrer"
          key={auth.user.avatar_url} onError={e => { e.currentTarget.style.display = 'none'; }} />
      )}
    </span>
  );
  // Bottom-bar login button's idle label: distinct copy when credentials are
  // present-but-dead vs signed-out. Shared by the tooltip and the visible text
  // (they only diverge while a login is in flight).
  const loginIdleLabel = auth.expired ? auth.labels.expired : auth.labels.signIn;
  const [sessions, setSessions] = useState<SessionMetaWithProject[]>([]);
  const [loading, setLoading] = useState(true);
  const sessionListBodyRef = useRef<HTMLDivElement | null>(null);
  const activeSessionItemRef = useRef<HTMLDivElement | null>(null);
  // Selection is an explicit navigation intent, unlike a background reload.
  // Keep it pending across a cross-project fetch until the destination row
  // actually exists; ordinary reloads must not steal the user's scroll.
  const pendingCenterSessionIdRef = useRef<string | null>(activeSessionId);
  const previousActiveSessionIdRef = useRef<string | null>(activeSessionId);
  const [projects, setProjects] = useState<ProjectInfo[]>([]);
  const [workspaceMenu, setWorkspaceMenu] = useState<{ project: ProjectInfo; top?: number; bottom?: number; right: number } | null>(null);
  const workspaceMenuRef = useRef<HTMLDivElement | null>(null);
  const [workspaceAction, setWorkspaceAction] = useState<{ project: ProjectInfo; action: 'remove' | 'clear' } | null>(null);
  const [workspaceError, setWorkspaceError] = useState<string | null>(null);
  const [pinning, setPinning] = useState(false);
  const [catalogReady, setCatalogReady] = useState(false);
  const [projectCatalogFailed, setProjectCatalogFailed] = useState(false);
  const [viewMode, setViewMode] = useState<SidebarViewMode>(() =>
    loadSidebarViewMode(sidebarStorage()),
  );
  const [expandedProjects, setExpandedProjects] = useState<Set<string>>(
    () => new Set(projectHash ? [projectHash] : []),
  );
  const [loadedProjects, setLoadedProjects] = useState<Set<string>>(new Set());
  const [loadingProjects, setLoadingProjects] = useState<Set<string>>(new Set());
  const [failedProjects, setFailedProjects] = useState<Set<string>>(new Set());
  const [viewMenuOpen, setViewMenuOpen] = useState(false);
  const viewMenuRef = useRef<HTMLDivElement | null>(null);
  // Relative labels (for example, 59min -> 1h) update without refetching sessions.
  const [timeNow, setTimeNow] = useState(() => Date.now());
  // The count badge; the list itself is the skills page.
  const { items: skills } = useSkills(false);
  // Per-session kebab menu: which session, and where to anchor the fixed menu.
  const [menuFor, setMenuFor] = useState<string | null>(null);
  // top XOR bottom: `top` opens the menu downward below the kebab; `bottom`
  // opens it upward above the kebab (used when there isn't room below, so the
  // 2-row menu isn't clipped by the viewport edge).
  const [menuPos, setMenuPos] = useState<
    { top?: number; bottom?: number; right: number } | null
  >(null);
  // Session search: a centered modal dialog (same .modal-overlay/.modal-card
  // family as the rename/delete dialogs), closed by its button or Escape: a search
  // holds nothing to lose, unlike the dialogs `ModalOverlay` protects.
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  // Cross-project search results (the sidebar list itself is per-project, so the
  // search modal hits the dedicated all-projects endpoint instead of filtering
  // the loaded list — which would only ever see the current project).
  const [searchResults, setSearchResults] = useState<SessionMetaWithProject[]>([]);
  const [searchBusy, setSearchBusy] = useState(false);
  const [includeUnavailable, setIncludeUnavailable] = useState(false);
  const [historyPreview, setHistoryPreview] = useState<{ title: string; text: string } | null>(null);
  const previewGeneration = useRef(0);

  async function previewUnavailableSession(session: SessionMetaWithProject) {
    const generation = ++previewGeneration.current;
    setHistoryPreview({ title: session.name, text: t('sidebar.searching') });
    setSearchOpen(false);
    try {
      const detail = await getSession(session.project_hash, session.id);
      if (generation !== previewGeneration.current) return;
      setHistoryPreview({ title: session.name, text: sessionMessagesToMarkdownLines(detail.messages, detail.name).join('\n') });
    } catch (error) {
      if (generation !== previewGeneration.current) return;
      setHistoryPreview({ title: session.name, text: t('sidebar.historyLoadFailed', { error: String(error) }) });
    }
  }

  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const [renameTarget, setRenameTarget] = useState<SessionMetaWithProject | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<SessionMetaWithProject | null>(null);
  // Account menu, fixed-anchored above its button.
  const [accountMenuOpen, setAccountMenuOpen] = useState(false);
  const [accountMenuPos, setAccountMenuPos] = useState<{ left: number; bottom: number } | null>(null);
  const itemMenuRef = useRef<HTMLDivElement | null>(null);
  const accountMenuRef = useRef<HTMLDivElement | null>(null);

  // Guards against out-of-order reloads and lazy bucket responses after a mode
  // switch. Workspace mode loads only expanded project buckets.
  const loadEpochRef = useRef(0);
  const catalogAbort = useRef<AbortController | null>(null);
  function invalidateCatalog() {
    loadEpochRef.current += 1;
    catalogAbort.current?.abort();
    catalogAbort.current = null;
  }
  useEffect(() => invalidateCatalog, []);
  const projectRequestRef = useRef(new Map<string, number>());
  // 纯作用域切换（projectHash 变化）且目标 bucket 已加载过时，跳过整表重载：
  // 直接展开已有数据，避免每次点击其他项目的会话都清空列表重刷闪动。
  const previousProjectHashRef = useRef(projectHash);
  const previousReloadKeyRef = useRef(reloadKey);
  const loadedProjectsRef = useRef(loadedProjects);
  loadedProjectsRef.current = loadedProjects;
  // flat 模式的全局列表成功加载过才允许跳过作用域切换的重载：加载失败时保留
  // 「下次切换即重试」的路径。
  const flatLoadedRef = useRef(false);
  // For the poll below, which outlives a change of session.
  const openSession = useRef({ id: activeSessionId, report: onActiveSessionMeta });
  openSession.current = { id: activeSessionId, report: onActiveSessionMeta };

  function replaceProjectSessions(hash: string, list: SessionMetaWithProject[]) {
    setSessions((current) => [
      ...current.filter((session) => session.project_hash !== hash),
      ...list,
    ]);
  }

  async function loadProjectBucket(hash: string, epoch = loadEpochRef.current) {
    const request = (projectRequestRef.current.get(hash) ?? 0) + 1;
    projectRequestRef.current.set(hash, request);
    setLoadingProjects((current) => new Set(current).add(hash));
    setFailedProjects((current) => {
      const next = new Set(current);
      next.delete(hash);
      return next;
    });
    try {
      const list = await listProjectSessions(hash, catalogAbort.current?.signal);
      if (epoch !== loadEpochRef.current || projectRequestRef.current.get(hash) !== request) return;
      replaceProjectSessions(hash, list);
      setLoadedProjects((current) => new Set(current).add(hash));
      if (activeSessionId) {
        const found = list.find((session) => session.id === activeSessionId);
        if (found) onActiveSessionMeta?.(found);
      }
    } catch {
      if (epoch !== loadEpochRef.current || projectRequestRef.current.get(hash) !== request) return;
      setFailedProjects((current) => new Set(current).add(hash));
    } finally {
      // Clear THIS load's spinner whenever it is still the latest request for
      // the hash — even if a newer `loadSessions` bumped the epoch. The epoch
      // bump correctly orphans the DATA write above (stale sessions must not
      // overwrite a re-scoped view), but gating the spinner-clear on it too
      // left a permanent "加载中" zombie on any bucket whose expand got
      // superseded by a reload (the reported stuck-loading rows). A newer
      // request for the SAME hash still supersedes this cleanup (it owns the
      // spinner), so only the genuinely-latest request clears it.
      if (projectRequestRef.current.get(hash) === request) {
        setLoadingProjects((current) => {
          const next = new Set(current);
          next.delete(hash);
          return next;
        });
      }
    }
  }

  function loadSessions() {
    invalidateCatalog();
    const epoch = loadEpochRef.current;
    const controller = new AbortController();
    catalogAbort.current = controller;
    setLoading(true);
    setLoadingProjects(new Set());
    flatLoadedRef.current = false;
    const load = viewMode === 'workspace'
      ? (async () => {
          // 先重置 loaded/failed 标记再启动目标 bucket：若目标先于 getProjects
          // 完成，其「重新标记」不会被随后才执行的清空抹掉；各 bucket 完成后
          // 自行重新标记，过期「已加载」不能抑制展开/切换时的必要拉取。
          setLoadedProjects(new Set());
          setFailedProjects(new Set());
          // 目标 bucket 不等 getProjects：立即开始加载，避免切换作用域后先出现
          // 空窗、再延迟出「加载中」的闪动；但保留该 promise，让本次 load 的
          // 收尾等它落定。目录请求失败时仍保留已加载的会话。
          const target = projectHash ? loadProjectBucket(projectHash, epoch) : Promise.resolve();
          let nextProjects: ProjectInfo[];
          try {
            nextProjects = await getProjects(controller.signal);
          } catch (error) {
            // Wait for the independent bucket read even when the catalog fails.
            await target.catch(() => {});
            throw error;
          }
          if (epoch !== loadEpochRef.current) return null;
          setProjects(nextProjects);
          setCatalogReady(true);
          setProjectCatalogFailed(false);
          // 清理已不存在的项目 bucket，但不整表清空 —— 可见列表保持原样就地
          // 更新，避免重载/删除时整表刷新闪动。
          const hashes = new Set(nextProjects.map((project) => project.hash));
          setSessions((current) =>
            current.filter((session) => !session.project_hash || hashes.has(session.project_hash)),
          );
          const normalizedCwd = (cwd || '').replace(/\/+$/, '');
          const currentHash = projectHash || nextProjects.find(
            (project) => project.working_dir.replace(/\/+$/, '') === normalizedCwd,
          )?.hash || '';
          const retainedExpanded = projectHash && !expandedProjects.has(projectHash)
            ? []
            : [...expandedProjects];
          const projectScopes = sidebarProjectScopes(
            'workspace',
            [currentHash, ...retainedExpanded],
          );
          const started = projectHash ? new Set([projectHash]) : new Set<string>();
          await Promise.all([
            target,
            ...projectScopes
              .filter((hash) => !started.has(hash))
              .map((hash) => loadProjectBucket(hash, epoch)),
          ]);
          return null;
        })()
      : listSessions(controller.signal);
    load
      .then((list) => {
        if (epoch !== loadEpochRef.current) return; // superseded by a newer load
        if (list === null) return;
        setSessions(list);
        flatLoadedRef.current = true;
        // 回合落盘后这次刷新会带出已自动命名的当前会话 → 回传给 App 更新标题头。
        if (activeSessionId) {
          const found = list.find((s) => s.id === activeSessionId);
          if (found) onActiveSessionMeta?.(found);
        }
      })
      .catch(() => {
        if (epoch !== loadEpochRef.current) return;
        if (viewMode === 'workspace') {
          // Catalog presentation facts outlive a failed refresh. In particular,
          // do not resurrect a hidden current workspace via its fallback row.
          setProjectCatalogFailed(true);
        } else {
          setSessions([]);
        }
      })
      .finally(() => {
        if (epoch === loadEpochRef.current) setLoading(false);
      });
  }

  useEffect(() => {
    const scopeChanged = projectHash !== previousProjectHashRef.current;
    const reloadKeyChanged = reloadKey !== previousReloadKeyRef.current;
    previousProjectHashRef.current = projectHash;
    previousReloadKeyRef.current = reloadKey;
    // flat 模式的列表是全局的（/sessions，不按项目过滤）—— 纯作用域切换且
    // 列表已成功加载过时无需重载，跳过以避免整表刷新闪动；reloadKey 变化或
    // 上次加载失败（flatLoadedRef 为 false）时仍走重载/重试。
    if (scopeChanged && !reloadKeyChanged && viewMode === 'flat' && flatLoadedRef.current) return;
    // workspace 纯作用域切换（projectHash 变化）且目标 bucket 已加载过：直接
    // 展开已有数据，跳过整表重载 —— 否则每次点击其他项目的会话都会清空列表
    // 重刷。flat 模式不走这里（loadedProjects 可能是 workspace 时期的旧值，
    // 且列表全局性由上面的 flatLoadedRef 路径决定）。
    if (
      scopeChanged &&
      !reloadKeyChanged &&
      viewMode === 'workspace' &&
      projectHash != null &&
      loadedProjectsRef.current.has(projectHash)
    ) {
      // 使在途加载失效，避免旧响应覆盖已展开的 bucket。
      invalidateCatalog();
      setLoading(false);
      return;
    }
    loadSessions();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reloadKey, viewMode, projectHash]);

  // A session another runtime holds — a TUI in another terminal — starts and
  // ends turns, and gets a name, without telling this page. Re-read just that
  // for the open groups' rows, so they never jump or flash a spinner.
  useEffect(() => {
    if (viewMode !== 'workspace' || collapsed) return;
    const hashes = [...expandedProjects].filter((hash) => loadedProjects.has(hash));
    if (hashes.length === 0) return;
    return pollSessionActivity({
      hashes,
      delay: relayPage ? 15_000 : SESSION_ACTIVITY_POLL_MS,
      hidden: () => document.hidden,
      load: listProjectSessions,
      apply: (hash, list) => {
        setSessions((current) => mergeSessionActivity(current, hash, list));
        const open = list.find((session) => session.id === openSession.current.id);
        if (open) openSession.current.report?.({ ...open, project_hash: hash });
      },
      schedule: (task, delay) => {
        const run = () => {
          window.clearTimeout(timer);
          document.removeEventListener('visibilitychange', visible);
          task();
        };
        const visible = () => { if (!document.hidden) run(); };
        const timer = window.setTimeout(run, delay);
        if (relayPage) document.addEventListener('visibilitychange', visible);
        return () => {
          window.clearTimeout(timer);
          document.removeEventListener('visibilitychange', visible);
        };
      },
    });
  }, [viewMode, collapsed, expandedProjects, loadedProjects]);

  useEffect(() => {
    if (!announcedName) return;
    const { id, name } = announcedName;
    setSessions((current) => current.some((session) => session.id === id && session.name !== name)
      ? current.map((session) => session.id === id ? { ...session, name } : session) : current);
  }, [announcedName]);

  // A real project switch makes the new working directory the sole expanded
  // group. Other projects remain visible as collapsed peer rows.
  useEffect(() => {
    setExpandedProjects(new Set(projectHash ? [projectHash] : []));
  }, [projectHash]);

  useEffect(() => {
    const reload = (event: Event) => {
      const { hash, patch } = (event as CustomEvent<{ hash: string; patch: { pinned?: boolean; hidden?: boolean } }>).detail;
      const fallback = hash === projectHash ? {
        hash, name: dirName(cwd || ''), working_dir: cwd || '', session_count: 0, created_at: 0, last_updated: 0,
      } : undefined;
      setProjects(current => applyWorkspacePreference(current, hash, patch, fallback));
      loadSessions();
    };
    window.addEventListener('atomcode:projects-changed', reload);
    return () => window.removeEventListener('atomcode:projects-changed', reload);
  }, [cwd, projectHash, viewMode, expandedProjects]);

  useEffect(() => {
    if (!workspaceMenu) return;
    const close = () => setWorkspaceMenu(null);
    const outside = (event: MouseEvent) => {
      const el = event.target as HTMLElement;
      if (!workspaceMenuRef.current?.contains(el) && !el.closest?.('.sidebar-project-more')) close();
    };
    const key = (event: KeyboardEvent) => { if (event.key === 'Escape') close(); };
    document.addEventListener('mousedown', outside);
    document.addEventListener('keydown', key);
    window.addEventListener('scroll', close, true);
    window.addEventListener('resize', close);
    return () => {
      document.removeEventListener('mousedown', outside);
      document.removeEventListener('keydown', key);
      window.removeEventListener('scroll', close, true);
      window.removeEventListener('resize', close);
    };
  }, [workspaceMenu]);

  function openWorkspaceMenu(event: MouseEvent, project: ProjectInfo) {
    event.stopPropagation();
    setMenuFor(null);
    setWorkspaceError(null);
    if (workspaceMenu?.project.hash === project.hash) { setWorkspaceMenu(null); return; }
    const rect = (event.currentTarget as HTMLElement).getBoundingClientRect();
    const right = Math.max(8, window.innerWidth - rect.right);
    setWorkspaceMenu(window.innerHeight - rect.bottom < 160
      ? { project, bottom: window.innerHeight - rect.top + 4, right }
      : { project, top: rect.bottom + 4, right });
  }

  async function toggleWorkspacePin(project: ProjectInfo) {
    if (pinning) return;
    setPinning(true);
    setWorkspaceError(null);
    try {
      await updateProject(project.hash, { pinned: !project.pinned });
      setWorkspaceMenu(null);
    } catch (error) {
      setWorkspaceError(t('workspace.failed', { error: error instanceof Error ? error.message : String(error) }));
    } finally { setPinning(false); }
  }

  useEffect(() => {
    if (activeSessionId !== previousActiveSessionIdRef.current) {
      pendingCenterSessionIdRef.current = activeSessionId;
      previousActiveSessionIdRef.current = activeSessionId;
    }
  }, [activeSessionId]);

  useEffect(() => {
    const pendingId = pendingCenterSessionIdRef.current;
    if (loading || collapsed || !pendingId || pendingId !== activeSessionId) return;
    const container = sessionListBodyRef.current;
    const item = activeSessionItemRef.current;
    if (!container || !item || !container.contains(item)) return;
    // 用户刚点开的行必然在可视区内：仅在行确实滚出容器可视区时才滚动，且用
    // nearest（最小滚动量）而非 center —— 否则每次点击都会把整列平滑滚动到
    // 居中，看起来像整表刷新闪动。外部切换（TUI /resume、live 事件）时行可能
    // 在屏幕外，此时仍会定位到可见位置。
    const containerRect = container.getBoundingClientRect();
    const itemRect = item.getBoundingClientRect();
    const visible =
      itemRect.top >= containerRect.top && itemRect.bottom <= containerRect.bottom;
    if (!visible) {
      item.scrollIntoView({ behavior: 'smooth', block: 'nearest', inline: 'nearest' });
    }
    pendingCenterSessionIdRef.current = null;
  }, [activeSessionId, collapsed, loading, sessions, expandedProjects]);

  // Flat mode does not need project buckets for rendering, but retaining the
  // project catalog keeps switching back to workspace immediate.
  useEffect(() => {
    if (viewMode === 'workspace') return;
    getProjects()
      .then(next => { setProjects(next); setCatalogReady(true); setProjectCatalogFailed(false); })
      .catch(() => setProjectCatalogFailed(true));
  }, [reloadKey, viewMode]);

  useEffect(() => {
    if (!viewMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (!viewMenuRef.current?.contains(e.target as Node)) setViewMenuOpen(false);
    };
    document.addEventListener('mousedown', onDown);
    return () => document.removeEventListener('mousedown', onDown);
  }, [viewMenuOpen]);

  useEffect(() => {
    const timer = window.setInterval(() => setTimeNow(Date.now()), 60_000);
    return () => window.clearInterval(timer);
  }, []);

  function chooseViewMode(mode: SidebarViewMode) {
    setViewMode(mode);
    saveSidebarViewMode(mode, sidebarStorage());
    setViewMenuOpen(false);
  }

  // The kebab menu is fixed-positioned (so the list's overflow can't clip it);
  // close it on outside click, scroll, or resize since it won't track anchors.
  useEffect(() => {
    if (!menuFor) return;
    const close = () => setMenuFor(null);
    const onDown = (e: MouseEvent) => {
      const el = e.target as HTMLElement;
      if (itemMenuRef.current?.contains(el)) return;
      // Clicks on a kebab button are handled by its own toggle.
      if (el.closest?.('.session-item-kebab')) return;
      close();
    };
    document.addEventListener('mousedown', onDown);
    window.addEventListener('resize', close);
    window.addEventListener('scroll', close, true);
    return () => {
      document.removeEventListener('mousedown', onDown);
      window.removeEventListener('resize', close);
      window.removeEventListener('scroll', close, true);
    };
  }, [menuFor]);

  function openItemMenu(e: MouseEvent, id: string) {
    setWorkspaceMenu(null);
    e.preventDefault();
    e.stopPropagation();
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    if (menuFor === id) {
      setMenuFor(null);
      return;
    }
    const right = window.innerWidth - rect.right;
    // 3 rows (rename + export + delete); estimate generously so we flip up a touch
    // early rather than let the last item clip off the bottom edge.
    const MENU_EST_HEIGHT = 144;
    const spaceBelow = window.innerHeight - rect.bottom;
    if (spaceBelow < MENU_EST_HEIGHT + 8) {
      // Not enough room below → open upward, anchored above the kebab.
      setMenuPos({ bottom: window.innerHeight - rect.top + 4, right });
    } else {
      setMenuPos({ top: rect.bottom + 4, right });
    }
    setMenuFor(id);
  }

  function handleRenamed(id: string, name: string) {
    loadSessions();
    onSessionRenamed?.(id, name);
  }

  function handleDeleted(session: SessionMetaWithProject) {
    // The DELETE response is authoritative for this row. Removing it locally
    // avoids an O(N) catalog reload after every deletion, which made clearing a
    // large history progressively slow. Invalidate any older in-flight list
    // response so it cannot resurrect the deleted row; normal reload triggers
    // still reconcile the complete list later.
    invalidateCatalog();
    setLoading(false);
    setSessions((current) => current.filter((item) => item.id !== session.id));
    setSearchResults((current) => current.filter((item) => item.id !== session.id));
    setProjects((current) => decrementProjectSessionCount(current, session.project_hash));
    onSessionDeleted?.(session.id);
  }

  /** Export a session's conversation as a Markdown file and trigger a browser download. */
  async function handleExportMarkdown(session: SessionMetaWithProject) {
    setMenuFor(null);
    try {
      const detail = await getSession(session.project_hash, session.id);
      const title = detail.name || detail.id.slice(0, 8);
      const lines = sessionMessagesToMarkdownLines(detail.messages, title);
      const mdContent = lines.join('\n');
      // Trigger browser download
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
    }
  }

  // Close the account menu on outside click, scroll, resize or Escape.
  useLayoutEffect(() => {
    if (!accountMenuOpen) return;
    const close = () => setAccountMenuOpen(false);
    const onScroll = (e: Event) => {
      if (!(e.target instanceof Node && accountMenuRef.current?.contains(e.target))) close();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        close();
        document.querySelector<HTMLElement>('.sidebar-account, .rail-btn-account')?.focus();
      }
    };
    const onOutside = (e: Event) => {
      const el = e.target as HTMLElement;
      if (accountMenuRef.current?.contains(el)) return;
      // Clicks on the trigger are handled by its own toggle.
      if (el.closest?.('.sidebar-account, .rail-btn-account')) return;
      close();
    };
    document.addEventListener('pointerdown', onOutside);
    document.addEventListener('focusin', onOutside);
    window.addEventListener('resize', close);
    window.addEventListener('scroll', onScroll, true);
    document.addEventListener('keydown', onKey);
    if (document.activeElement?.matches(':focus-visible')) accountMenuRef.current?.querySelector('button')?.focus({ preventScroll: true });
    return () => {
      document.removeEventListener('pointerdown', onOutside);
      document.removeEventListener('focusin', onOutside);
      window.removeEventListener('resize', close);
      window.removeEventListener('scroll', onScroll, true);
      document.removeEventListener('keydown', onKey);
    };
  }, [accountMenuOpen]);

  function toggleAccountMenu(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    if (accountMenuOpen) {
      setAccountMenuOpen(false);
      return;
    }
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    // Anchor the menu's bottom just above the button (it opens upward).
    setAccountMenuPos({ left: Math.max(8, Math.min(rect.left, window.innerWidth - 256)), bottom: window.innerHeight - rect.top + 4 });
    setAccountMenuOpen(true);
  }

  useEffect(() => {
    void refreshSkills();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Focus the input on open; reset query/results on close so a reopen starts
  // fresh instead of flashing the previous search's stale results.
  useEffect(() => {
    if (searchOpen) {
      searchInputRef.current?.focus();
    } else {
      setSearchQuery('');
      setSearchResults([]);
      setSearchBusy(false);
    }
  }, [searchOpen]);

  // Cross-project search: debounce the query and hit the all-projects endpoint.
  // Empty query → clear (the modal then shows the current project's list).
  useEffect(() => {
    if (!searchOpen) return;
    const q = searchQuery.trim();
    if (!q && !includeUnavailable) {
      setSearchResults([]);
      setSearchBusy(false);
      return;
    }
    setSearchBusy(true);
    let cancelled = false;
    const timer = setTimeout(() => {
      searchSessions(q, includeUnavailable)
        .then((r) => {
          if (!cancelled) setSearchResults(r);
        })
        .catch(() => {
          if (!cancelled) setSearchResults([]);
        })
        .finally(() => {
          if (!cancelled) setSearchBusy(false);
        });
    }, 200);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [searchQuery, searchOpen, includeUnavailable]);

  function openSettings(section: SettingsSection) {
    setAccountMenuOpen(false);
    onOpenSettings(section);
  }

  // The account popup. Portaled to <body>: on mobile the sidebar is a
  // `transform`ed drawer, which would otherwise position and clip it.
  // It lists the settings pages themselves: the gear beside it already opens
  // settings as a whole.
  const renderAccountMenu = () => accountMenuOpen && accountMenuPos && createPortal(
    <div class="item-menu account-menu" ref={accountMenuRef}
      style={{ left: `${accountMenuPos.left}px`, bottom: `${accountMenuPos.bottom}px`, maxHeight: `calc(100vh - ${accountMenuPos.bottom + 8}px)` }}>
      <div class="settings-account">
        {avatar}
        <div>
          <div class="login-name" title={accountName}>{accountName}</div>
          {quota.plan && <div class="login-name settings-plan">{quota.plan}</div>}
        </div>
      </div>
      <div class="settings-menu-divider" />
      {SETTINGS_SECTIONS.map(({ id, label, icon: Icon }) => (
        <button key={id} type="button" class="item-menu-row" onClick={() => openSettings(id)}>
          <Icon />
          <span>{t(label)}</span>
        </button>
      ))}
      {onOpenPackages && (
        <button type="button" class="item-menu-row" onClick={() => { setAccountMenuOpen(false); onOpenPackages(); }}>
          <PackageIcon />
          <span>{t('pkg.title')}</span>
        </button>
      )}
      <div class="settings-menu-divider" />
      <button class="item-menu-row" onClick={() => { setAccountMenuOpen(false); auth.doLogout(); }}>
        <AccountGlyph />
        <span>{auth.labels.signOut}</span>
      </button>
    </div>,
    document.body,
  );

  // 乐观会话并入列表：仅当后端列表尚无对应条目时置顶插入。后端落盘后列表刷新带出
  // 真实会话，此处便不再插入，真实条目（含自动命名标题）自然取而代之。注意乐观条目
  // 与落盘条目的 id 可能不同（live 快照的会话 id ≠ /sessions 列出的 core .json id），
  // 故 mergeOptimisticSession 在 id 不匹配时按「同目录 + 名字互为前缀」兜底去重，
  // 避免出现两条相同会话（刷新才消失）。
  const merged = mergeOptimisticSession(optimisticSession ?? null, sessions);

  // Workspace mode groups every uncapped project bucket. A just-created optimistic
  // row may not have its hash yet, so assign it to the current project by cwd/hash.
  const normDir = (p: string) => (p || '').replace(/\/+$/, '');
  const cwdNorm = normDir(cwd || '');
  const optimisticId = optimisticSession?.id;
  const sessionProjectHash = (s: SessionMetaWithProject): string => {
    if (s.project_hash) return s.project_hash;
    if (s.id === optimisticId && projectHash) return projectHash;
    const dir = normDir(s.working_dir);
    return projects.find((project) => normDir(project.working_dir) === dir)?.hash
      || (dir === cwdNorm ? projectHash || '' : '');
  };

  // Selection only highlights a row; only a newly created optimistic row is prepended.
  const filtered = merged;

  const sessionsByProject = new Map<string, SessionMetaWithProject[]>();
  for (const session of filtered) {
    const hash = sessionProjectHash(session);
    if (!hash) continue;
    const bucket = sessionsByProject.get(hash) ?? [];
    bucket.push(session);
    sessionsByProject.set(hash, bucket);
  }
  // A missing catalog cannot tell us whether this workspace was hidden.
  const fallbackHash = catalogReady && projectHash && !projects.some(project => project.hash === projectHash)
    ? projectHash : null;
  const availableProjects = fallbackHash && projectHash
    ? [{
        hash: projectHash,
        name: dirName(cwd || ''),
        working_dir: cwd || '',
        session_count: sessionsByProject.get(projectHash)?.length ?? 0,
        created_at: 0,
        last_updated: 0,
      } as ProjectInfo, ...projects]
    : projects;
  const activeProjectHash = filtered.find(s => s.id === activeSessionId);
  const selectedProjectHash = activeProjectHash ? sessionProjectHash(activeProjectHash) : projectHash;
  const workspaceProjects = visibleWorkspaces(availableProjects, selectedProjectHash);
  const currentWorkspaceHash = projectHash || projects.find(
    (project) => normDir(project.working_dir) === cwdNorm,
  )?.hash || '';
  const currentProjectSessions = sessionsByProject.get(currentWorkspaceHash) ?? [];

  const toggleProject = (hash: string) => {
    setExpandedProjects((current) => {
      const next = new Set(current);
      if (next.has(hash)) next.delete(hash);
      else {
        next.add(hash);
        if (!loadedProjects.has(hash) && !loadingProjects.has(hash)) void loadProjectBucket(hash);
      }
      return next;
    });
  };

  function markUnread(session: SessionMetaWithProject, unread: boolean) {
    setSessions(current => current.map(item => item.id === session.id ? { ...item, unread } : item));
    // Refused or lost: the next poll shows what is stored, and asks again then.
    setSessionUnread(session.project_hash, session.id, unread).catch(() => {});
  }
  // The session on the page is being read. It can be marked while it is open —
  // its turn just ended, or it ended in a tab nobody had in front.
  const seen = sessions.find(session => session.id === activeSessionId && session.unread);
  useEffect(() => {
    if (!seen) return;
    const read = () => { if (!document.hidden) markUnread(seen, false); };
    read();
    document.addEventListener('visibilitychange', read);
    return () => document.removeEventListener('visibilitychange', read);
  }, [seen?.id]);

  const renderItem = (s: SessionMetaWithProject) => {
    const active = s.id === activeSessionId;
    const unread = s.unread === true && !active;
    const label = sessionLabel(s, t('mention.unnamedSession'));
    const activity = sessionActivityBadge(s.activity, s.id === runningSessionId, active);
    return (
      <div
        key={s.id}
        ref={active ? activeSessionItemRef : undefined}
        class={
          'session-item' +
          (active ? ' active' : '') +
          (unread ? ' unread' : '') +
          (menuFor === s.id ? ' menu-open' : '')
        }
      >
        <SessionHoverCard title={label} directory={s.working_dir} onSelect={() => onSelect(s)}>
          <span class="session-item-name">{s.scheduled && <span class="session-automation-mark" title={t('sidebar.automation')} aria-label={t('sidebar.automation')}>◷</span>}{label}</span>
          {activity === 'running' && <span class="session-running-mark session-running-dot" role="img" title={t('browse.running')} aria-label={t('browse.running')} />}
          {activity === 'waiting' && <span class="session-running-mark">{t('browse.waiting')}</span>}
          {/* This page holds its own session open; only another holder is news. */}
          {activity === 'open' && <span class="session-running-mark session-open-mark" title={t('browse.openElsewhereHint')}>{t('browse.openElsewhere')}</span>}
          {unread && activity !== 'running' && activity !== 'waiting' && <span class="session-unread-dot" role="img" title={t('browse.unread')} aria-label={t('browse.unread')} />}
          {activity !== 'running' && <span class="session-item-meta">
            {formatTime(s.updated_at || s.created_at, t, timeNow)}
          </span>}
        </SessionHoverCard>
        <button
          class="session-item-kebab"
          onClick={(e) => openItemMenu(e as unknown as MouseEvent, s.id)}
          title={t('sidebar.itemMenu')}
          aria-label={t('sidebar.itemMenu')}
        >
          <KebabIcon />
        </button>
      </div>
    );
  };

  const menuSession = menuFor
    ? filtered.find((s) => s.id === menuFor) ?? sessions.find((s) => s.id === menuFor) ?? null
    : null;

  const ring = signedIn && (quota.windows?.length || quota.failed) ? <QuotaRing key={auth.user?.username} quota={quota} /> : null;
  const accountButton = signedIn && (
    <button type="button" class={collapsed ? 'rail-btn rail-btn-account' : 'sidebar-account'}
      onClick={e => toggleAccountMenu(e as unknown as MouseEvent)}
      title={accountName} aria-label={`${accountName} · ${t('sidebar.account')}`} aria-expanded={accountMenuOpen}>
      {avatar}
      {!collapsed && <span class="login-name">{accountName}</span>}
    </button>
  );
  const settingsButton = (
    <button type="button" class={collapsed ? 'rail-btn rail-btn-settings' : 'sidebar-icon-btn sidebar-settings-btn'}
      onClick={() => openSettings('general')} title={t('sidebar.settings')} aria-label={t('sidebar.settings')}>
      <GearIcon />
    </button>
  );

  // Rail (collapsed desktop): a narrow icon rail instead of hiding the sidebar.
  if (collapsed) {
    return (
      <aside class="session-list app-sidebar collapsed">
        <nav class="sidebar-rail">
          <span class="rail-brand"><BrandMark /></span>
          <button
            class="rail-btn"
            onClick={onToggleCollapse}
            title={t('sidebar.expand')}
            aria-label={t('sidebar.expand')}
          >
            <PanelIcon />
          </button>
          <button
            class="rail-btn"
            onClick={onNew}
            title={t('sidebar.newChat')}
            aria-label={t('sidebar.newChat')}
          >
            <PlusIcon />
          </button>
          <button class="rail-btn" onClick={() => onOpenPage?.('automation')} aria-current={page === 'automation' ? 'page' : undefined} title={lang === 'zh' ? '自动化任务' : 'Automations'} aria-label={lang === 'zh' ? '自动化任务' : 'Automations'}><ScheduleIcon/></button>
          <button
            class="rail-btn"
            onClick={() => onOpenPage?.('skills')}
            aria-current={page === 'skills' ? 'page' : undefined}
            title={t('sidebar.skills')}
            aria-label={t('sidebar.skills')}
          >
            <SparklesIcon />
          </button>
          <button
            class="rail-btn"
            onClick={() => onOpenPage?.('mcp')}
            aria-current={page === 'mcp' ? 'page' : undefined}
            title={t('sidebar.mcp')}
            aria-label={t('sidebar.mcp')}
          >
            <McpIcon />
          </button>
          {onOpenSourceControl && (
            <button
              class="rail-btn"
              onClick={onOpenSourceControl}
              title={t('sidebar.sourceControl')}
              aria-label={t('sidebar.sourceControl')}
            >
              <BranchIcon />
            </button>
          )}
        </nav>
        <div class="sidebar-rail-bottom">
          {ring}
          {accountButton}
          {settingsButton}
        </div>
        {renderAccountMenu()}
      </aside>
    );
  }

  const skillCount = skills?.length ?? 0;

  return (
    <aside class={'session-list app-sidebar' + (open ? ' open' : '') + (page ? ' on-page' : '')}>
      <div class="sidebar-brand-row">
        <span class="sidebar-brand">
          <BrandMark />
          <span class="sidebar-brand-name">AtomCode</span>
        </span>
        <span class="sidebar-brand-btns">
          <button
            class="sidebar-collapse-btn"
            onClick={onToggleCollapse}
            title={t('sidebar.collapse')}
            aria-label={t('sidebar.collapse')}
          >
            <PanelIcon />
          </button>
        </span>
      </div>

      <div class="sidebar-actions">
        <button class="sidebar-action sidebar-action-new" onClick={onNew}>
          <span class="sidebar-action-icon"><PlusIcon /></span>
          <span class="sidebar-action-label">{t('sidebar.newChat')}</span>
        </button>
        <button class="sidebar-action" onClick={() => onOpenPage?.('automation')} aria-current={page === 'automation' ? 'page' : undefined}>
          <span class="sidebar-action-icon"><ScheduleIcon /></span>
          <span class="sidebar-action-label">{lang === 'zh' ? '自动化任务' : 'Automations'}</span>
        </button>
        <button class="sidebar-action" onClick={() => onOpenPage?.('skills')} aria-current={page === 'skills' ? 'page' : undefined}>
          <span class="sidebar-action-icon"><SparklesIcon /></span>
          <span class="sidebar-action-label">{t('sidebar.skills')}</span>
          {skillCount > 0 && <span class="sidebar-action-badge">{skillCount}</span>}
        </button>
        <button class="sidebar-action" onClick={() => onOpenPage?.('mcp')} aria-current={page === 'mcp' ? 'page' : undefined}>
          <span class="sidebar-action-icon"><McpIcon /></span>
          <span class="sidebar-action-label">{t('sidebar.mcp')}</span>
          {mcpCount > 0 && <span class="sidebar-action-badge">{mcpCount}</span>}
        </button>
      </div>

      <div class="session-group-header">
        <span class="session-group-label">
          {t(viewMode === 'workspace' ? 'sidebar.workspace' : 'sidebar.sessions')}
        </span>
        {onOpenSourceControl && (
          <button
            class="group-by-btn"
            onClick={() => { setViewMenuOpen(false); onOpenSourceControl(); }}
            title={t('sidebar.sourceControl')}
            aria-label={t('sidebar.sourceControl')}
          >
            <BranchIcon />
          </button>
        )}
        <button
          class="group-by-btn sidebar-search-btn"
          onClick={() => { setViewMenuOpen(false); setSearchOpen(true); setSearchQuery(''); }}
          title={t('sidebar.search')}
          aria-label={t('sidebar.search')}
        >
          <SearchIcon />
        </button>
        <div class="group-by-control" ref={viewMenuRef}>
          <button
            class={'group-by-btn' + (viewMenuOpen ? ' on' : '')}
            onClick={() => setViewMenuOpen((open) => !open)}
            title={t('sidebar.groupBy')}
            aria-label={t('sidebar.groupBy')}
            aria-haspopup="menu"
            aria-expanded={viewMenuOpen}
          >
            <SlidersIcon />
          </button>
          {viewMenuOpen && (
            <div class="group-by-menu" role="menu">
              <div class="group-by-menu-title">{t('sidebar.groupBy')}</div>
              <button class="group-by-item" role="menuitemradio" aria-checked={viewMode === 'workspace'} onClick={() => chooseViewMode('workspace')}>
                <span>{t('sidebar.groupWorkspace')}</span>
                {viewMode === 'workspace' && <CheckIcon />}
              </button>
              <button class="group-by-item" role="menuitemradio" aria-checked={viewMode === 'flat'} onClick={() => chooseViewMode('flat')}>
                <span>{t('sidebar.groupFlat')}</span>
                {viewMode === 'flat' && <CheckIcon />}
              </button>
            </div>
          )}
        </div>
        {onOpenCwd && (
          <button
            class="group-by-btn"
            onClick={() => {
              setViewMenuOpen(false);
              onOpenCwd();
            }}
            title={t('sidebar.addWorkspace')}
            aria-label={t('sidebar.addWorkspace')}
          >
            <PlusIcon />
          </button>
        )}
      </div>

      <div
        class="session-list-body"
        ref={sessionListBodyRef}
        aria-busy={loading}
      >
        {loading && filtered.length === 0 && (viewMode === 'flat' || workspaceProjects.length === 0) && (
          <SkeletonRows label={t('sidebar.loading')} count={3} />
        )}
        {!loading && merged.length === 0 && (viewMode === 'flat' || workspaceProjects.length === 0) && (
          <div class="session-empty">{t(viewMode === 'flat' ? 'sidebar.empty' : 'sidebar.emptyInCwd')}</div>
        )}
        {projectCatalogFailed && viewMode === 'workspace' && <button class="sidebar-project-retry" onClick={() => loadSessions()}>{t('sidebar.loadFailedRetry')}</button>}
        {viewMode === 'flat' && filtered.map(renderItem)}
        {!loading && viewMode === 'workspace' && workspaceProjects.length === 0 && merged.length > 0 && <div class="session-empty">{t('workspace.noneVisible')}</div>}
        {viewMode === 'workspace' && workspaceProjects.map((project) => {
          const projectSessions = sessionsByProject.get(project.hash) ?? [];
          const expanded = expandedProjects.has(project.hash);
          const projectLoading = loadingProjects.has(project.hash);
          const projectFailed = failedProjects.has(project.hash);
          return (
            <section class="sidebar-project" key={project.hash}>
              <div class={'sidebar-project-row' + (project.hash === projectHash ? ' current' : '')}>
                <button
                  class="sidebar-project-expand"
                  onClick={() => toggleProject(project.hash)}
                  title={t(expanded ? 'sidebar.collapseWorkspace' : 'sidebar.expandWorkspace')}
                  aria-label={t(expanded ? 'sidebar.collapseWorkspace' : 'sidebar.expandWorkspace')}
                  aria-expanded={expanded}
                >
                  <span class={'sidebar-project-expand-icon' + (expanded ? ' open' : '')}>
                    <ChevronDownIcon />
                  </span>
                </button>
                <button
                  class="sidebar-project-btn"
                  onClick={() => toggleProject(project.hash)}
                  title={project.working_dir}
                  aria-expanded={expanded}
                >
                  <span class="sidebar-project-icon"><FolderIcon /></span>
                  <span class="sidebar-project-name">{project.name || dirName(project.working_dir)}</span>
                  <span class="sidebar-project-count">{project.hash === fallbackHash && !loadedProjects.has(project.hash)
                    ? '…' : project.session_count}</span>
                </button>
                {project.pinned && <span class="sidebar-project-pinned" title={t('workspace.pinned')} aria-label={t('workspace.pinned')}><PinIcon /></span>}
                <button
                  class="sidebar-project-new sidebar-project-more"
                  onClick={(event) => openWorkspaceMenu(event, project)}
                  title={t('workspace.actions')}
                  aria-label={t('workspace.actions')}
                  aria-haspopup="menu"
                  aria-expanded={workspaceMenu?.project.hash === project.hash}
                ><KebabIcon /></button>
                <button
                  class="sidebar-project-new"
                  onClick={(e) => {
                    e.stopPropagation();
                    onNewInProject?.(project.working_dir);
                  }}
                  title={t('sidebar.newInProject')}
                  aria-label={t('sidebar.newInProject')}
                >
                  <PlusIcon />
                </button>
              </div>
              {expanded && (
                <div class="sidebar-project-sessions">
                  {projectLoading && projectSessions.length === 0 && (
                    <SkeletonRows label={t('sidebar.loading')} count={3} />
                  )}
                  {projectFailed && !projectLoading && (
                    <button class="sidebar-project-retry" onClick={() => void loadProjectBucket(project.hash)}>
                      {t('sidebar.loadFailedRetry')}
                    </button>
                  )}
                  {!projectLoading && !projectFailed && loadedProjects.has(project.hash) && projectSessions.length === 0 && (
                    <div class="session-empty">{t('sidebar.emptyInCwd')}</div>
                  )}
                  {projectSessions.map(renderItem)}
                </div>
              )}
            </section>
          );
        })}
      </div>

      {(auth.pending || auth.problem) && (
        <div class={auth.problem ? 'login-status login-status--problem' : 'login-status'} role="status">
          {auth.pending && (
            <>
              <p>{auth.pending.blocked ? auth.labels.blocked : auth.labels.waiting}</p>
              <div class="login-status-actions">
                <a
                  href={auth.pending.url}
                  target="_blank"
                  rel="noopener noreferrer"
                  onClick={(e) => {
                    e.preventDefault();
                    auth.reopenLogin();
                  }}
                >
                  {auth.pending.blocked ? auth.labels.openAgain : auth.labels.notSeen}
                </a>
                <button type="button" class="login-status-cancel" onClick={auth.cancelLogin}>
                  {auth.labels.cancel}
                </button>
              </div>
            </>
          )}
          {auth.problem && (
            <div class="login-status-actions">
              <p>{auth.problem}</p>
              <button type="button" class="login-status-cancel" onClick={auth.dismissProblem}>
                ×
              </button>
            </div>
          )}
        </div>
      )}
      <div class="sidebar-bottom">
        {!signedIn && (
          <button
            class={auth.expired ? 'sidebar-account-btn sidebar-account-btn--expired' : 'sidebar-account-btn'}
            onClick={auth.startLogin}
            disabled={auth.busy}
            title={auth.busy ? auth.labels.hint : loginIdleLabel}
          >
            <AccountGlyph />
            <span class="login-name">{auth.busy ? auth.labels.signingIn : loginIdleLabel}</span>
          </button>
        )}
        {accountButton}
        {ring}
        {settingsButton}
      </div>
      {renderAccountMenu()}

      {/* Session search dialog (centered modal) */}
      {searchOpen && createPortal(
        <ModalOverlay>
          <div class="modal-card search-modal-card">
            <div class="search-input-row">
              <SearchIcon />
              <input
                ref={searchInputRef}
                class="search-input"
                type="text"
                placeholder={t('sidebar.searchPlaceholder')}
                value={searchQuery}
                onInput={(e) => setSearchQuery((e.target as HTMLInputElement).value)}
                onKeyDown={(e) => { if (e.key === 'Escape' && !e.isComposing) setSearchOpen(false); }}
                autofocus
              />
              <button type="button" class="ghost-btn modal-close" onClick={() => setSearchOpen(false)} aria-label={t('settings.close')}>×</button>
            </div>
            <label style={{ display: 'block', padding: '8px 16px' }}>
              <input type="checkbox" checked={includeUnavailable} onChange={(e) => {
                setSearchResults([]);
                setSearchBusy(true);
                setIncludeUnavailable((e.target as HTMLInputElement).checked);
              }} /> {t('sidebar.includeUnavailable')}
            </label>
            <div class="search-results">
              {(() => {
                const q = searchQuery.trim();
                // Non-empty query → cross-project results from the endpoint;
                // empty → only the current project's already-loaded history.
                const remoteSearch = !!q || includeUnavailable;
                const results = remoteSearch ? searchResults : currentProjectSessions;
                const currentProjectLoading = !remoteSearch && loadingProjects.has(currentWorkspaceHash);
                if ((remoteSearch && searchBusy && results.length === 0) || currentProjectLoading) {
                  return <div class="search-empty">{t('sidebar.searching')}</div>;
                }
                if (!remoteSearch && failedProjects.has(currentWorkspaceHash)) {
                  return (
                    <button
                      class="sidebar-project-retry"
                      onClick={() => void loadProjectBucket(currentWorkspaceHash)}
                    >
                      {t('sidebar.loadFailedRetry')}
                    </button>
                  );
                }
                if (results.length === 0) {
                  return <div class="search-empty">{t('sidebar.noMatch')}</div>;
                }
                // 日期分组
                const groups: { key: string; items: typeof results }[] = [];
                for (const s of results) {
                  const key = dateKey(s.updated_at || s.created_at);
                  const last = groups[groups.length - 1];
                  if (last && last.key === key) {
                    last.items.push(s);
                  } else {
                    groups.push({ key, items: [s] });
                  }
                }
                return groups.map((g) => (
                  <div key={g.key} class="search-date-group">
                    <div class="search-date-label">{friendlyDateLabel(g.key, t)}</div>
                    {g.items.map((s) => {
                      const label = sessionLabel(s, t('mention.unnamedSession'));
                      const dir = shortDir(s.working_dir);
                      return (
                        <button
                          key={s.id}
                          class={'search-result-item' + (s.id === activeSessionId ? ' active' : '')}
                          onClick={() => {
                            if (s.working_directory_available === false) void previewUnavailableSession(s);
                            else { onSelect(s); setSearchOpen(false); }
                          }}
                        >
                          <span class="search-result-name">{label}</span>
                          <span class="search-result-dir">{dir}{s.working_directory_available === false && ` · ${t('sidebar.unavailableWorkspace')}`}</span>
                          <span class="search-result-time">{formatTime(s.updated_at || s.created_at, t, timeNow)}</span>
                        </button>
                      );
                    })}
                  </div>
                ));
              })()}
            </div>
          </div>
        </ModalOverlay>,
        document.body,
      )}

      {historyPreview && createPortal(
        <ModalOverlay>
          <div class="modal-card" role="dialog" aria-modal="true" aria-label={historyPreview.title} style={{ width: 'min(900px, 90vw)' }}>
            <div class="modal-header"><h3>{historyPreview.title}</h3><button onClick={() => { ++previewGeneration.current; setHistoryPreview(null); }} aria-label={t('sidebar.closeHistory')}>×</button></div>
            <p style={{ padding: '0 16px' }}>{t('sidebar.unavailableWorkspace')}</p>
            <pre style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', overflow: 'auto', maxHeight: '65vh', padding: '16px' }}>{historyPreview.text}</pre>
          </div>
        </ModalOverlay>, document.body,
      )}

      {workspaceAction && createPortal(<WorkspaceActionDialog
        key={`${workspaceAction.project.hash}:${workspaceAction.action}`}
        project={workspaceAction.project} action={workspaceAction.action}
        runningSessionId={runningSessionId} runningProjectHash={projectHash} onDeleted={handleDeleted}
        onDone={() => { if (workspaceAction.action === 'clear') loadSessions(); }} onClose={() => setWorkspaceAction(null)}
      />, document.body)}
      {workspaceMenu && createPortal(
        <div class="item-menu" ref={workspaceMenuRef} role="menu" aria-label={t('workspace.actions')}
          style={{ top: workspaceMenu.top, bottom: workspaceMenu.bottom, right: workspaceMenu.right }}>
          <button class="item-menu-row" role="menuitem" disabled={pinning} onClick={() => void toggleWorkspacePin(workspaceMenu.project)}>
            {t(workspaceMenu.project.pinned ? 'workspace.unpin' : 'workspace.pin')}
          </button>
          <button class="item-menu-row danger" role="menuitem" disabled={pinning} onClick={() => {
            setWorkspaceAction({ project: workspaceMenu.project, action: 'clear' }); setWorkspaceMenu(null);
          }}>{t('workspace.clear')}</button>
          <button class="item-menu-row danger" role="menuitem" disabled={pinning} onClick={() => {
            setWorkspaceAction({ project: workspaceMenu.project, action: 'remove' }); setWorkspaceMenu(null);
          }}>{t('workspace.remove')}</button>
          {workspaceError && <div class="modal-error" role="alert">{workspaceError}</div>}
        </div>, document.body,
      )}
      {/* Per-session actions menu. Fixed + portaled to <body> so neither the
          scroll container nor the mobile drawer's transform/overflow clips it. */}
      {menuSession && menuPos && createPortal(
        <div
          class="item-menu"
          ref={itemMenuRef}
          style={{
            top: menuPos.top != null ? `${menuPos.top}px` : undefined,
            bottom: menuPos.bottom != null ? `${menuPos.bottom}px` : undefined,
            right: `${menuPos.right}px`,
          }}
        >
          <button
            class="item-menu-row"
            onClick={() => {
              setRenameTarget(menuSession);
              setMenuFor(null);
            }}
          >
            <PencilIcon />
            <span>{t('sidebar.rename')}</span>
          </button>
          {menuSession.id !== activeSessionId && <button
            class="item-menu-row"
            onClick={() => {
              markUnread(menuSession, !menuSession.unread);
              setMenuFor(null);
            }}
          >
            <span>{t(menuSession.unread ? 'sidebar.markRead' : 'sidebar.markUnread')}</span>
          </button>}
          <button
            class="item-menu-row"
            onClick={() => handleExportMarkdown(menuSession)}
          >
            <DownloadIcon />
            <span>{t('sidebar.exportMarkdown')}</span>
          </button>
          <button
            class="item-menu-row danger"
            onClick={() => {
              setDeleteTarget(menuSession);
              setMenuFor(null);
            }}
          >
            <TrashIcon />
            <span>{t('sidebar.delete')}</span>
          </button>
        </div>,
        document.body,
      )}

      {renameTarget && createPortal(
        <RenameDialog
          session={renameTarget}
          onClose={() => setRenameTarget(null)}
          onDone={(name) => handleRenamed(renameTarget.id, name)}
        />,
        document.body,
      )}
      {deleteTarget && createPortal(
        <DeleteDialog
          session={deleteTarget}
          onClose={() => setDeleteTarget(null)}
          onDone={() => handleDeleted(deleteTarget)}
        />,
        document.body,
      )}
    </aside>
  );
}
