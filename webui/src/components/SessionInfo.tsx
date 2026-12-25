import type { ComponentChildren } from 'preact';
import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { getGitBranch, postCommand, type GitBranchState } from '../api';
import { useT } from '../settings';
import { compactTokens, infoPlacement, type InfoPlacement } from '../lib/sessionInfo';
import type { TodoItem } from '../lib/todoState';
import type { MsgKey } from '../i18n';
import { ChevronDown, CloseIcon, FolderIcon } from './icons';
import { TodoGuidanceSources } from './TodoGuidanceSources';
import './SessionInfo.css';

/** What only the conversation knows about itself. */
export interface ConversationInfo {
  sessionId: string | null;
  todos: TodoItem[];
  todoRevision: number;
  provider: string | null;
}

interface Usage { used: number; window: number }

function Section({ title, count, children }: { title: string; count?: string; children: ComponentChildren }) {
  const [open, setOpen] = useState(true);
  return <section class="session-info-section">
    <button type="button" class="session-info-heading" aria-expanded={open} onClick={() => setOpen(value => !value)}>
      <span>{title}</span>{count && <span class="session-info-count">{count}</span>}<ChevronDown />
    </button>
    {open && children}
  </section>;
}

/** Directory, tasks, team and context use of the bound conversation, beside it
 *  where there is room and over it where there is not. */
export function SessionInfo({ sessionId, projectHash, cwd, info, running, teamCount, onTeamHost, onPlacement, onClose }: {
  sessionId: string;
  projectHash: string;
  cwd: string;
  info: ConversationInfo | null;
  running: boolean;
  teamCount: number;
  /** Where the team's own component draws its members. */
  onTeamHost: (host: HTMLElement | null) => void;
  onPlacement: (placement: InfoPlacement | null) => void;
  onClose: () => void;
}) {
  const t = useT();
  const panel = useRef<HTMLElement>(null);
  const [placement, setPlacement] = useState<InfoPlacement | null>(null);
  const [branch, setBranch] = useState<GitBranchState | null>(null);
  const [usage, setUsage] = useState<Usage | null>(null);
  const [usageFailed, setUsageFailed] = useState(false);
  const mine = info?.sessionId === sessionId ? info : null;
  const todos = mine?.todos ?? [];
  const provider = mine?.provider ?? undefined;

  useLayoutEffect(() => {
    const column = panel.current?.parentElement;
    if (!column) return;
    const measure = () => {
      // Zero while the column is hidden: keep the last answer.
      if (column.offsetWidth) setPlacement(infoPlacement(column.offsetWidth));
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(column);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => { onPlacement(placement); }, [placement]);
  useLayoutEffect(() => () => onPlacement(null), []);

  // Over the conversation it behaves like a menu; beside it, it stays.
  useLayoutEffect(() => {
    if (placement !== 'over') return;
    const outside = (event: PointerEvent) => {
      const target = event.target as Element;
      if (!panel.current?.contains(target) && !target.closest?.('.session-info-toggle')) onClose();
    };
    // Taken before the composer sees it, where Escape would stop the turn.
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing) return;
      event.preventDefault();
      event.stopPropagation();
      onClose();
    };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('keydown', escape, true);
    return () => { document.removeEventListener('pointerdown', outside); document.removeEventListener('keydown', escape, true); };
  }, [placement, onClose]);

  // Both can change during a turn and are settled once it ends.
  useEffect(() => {
    const controller = new AbortController();
    setBranch(current => current?.working_dir === cwd ? current : null);
    if (cwd) getGitBranch(cwd, controller.signal).then(next => { if (!controller.signal.aborted) setBranch(next); }).catch(() => {});
    return () => controller.abort();
  }, [cwd, running]);
  useEffect(() => { setUsage(null); }, [sessionId, provider]);
  useEffect(() => {
    let stale = false;
    postCommand({ command: 'context', arg: '', session_id: sessionId, working_dir: cwd || undefined, project_hash: projectHash || undefined, provider })
      .then(result => {
        if (stale) return;
        if (result.kind !== 'context') { setUsageFailed(true); return; }
        setUsage({ used: result.used_tokens, window: result.ctx_window });
        setUsageFailed(false);
      })
      .catch(() => { if (!stale) setUsageFailed(true); });
    return () => { stale = true; };
  }, [sessionId, projectHash, cwd, provider, running]);

  const done = todos.filter(item => item.status === 'completed').length;
  const percent = usage?.window ? Math.min(100, Math.round(usage.used / usage.window * 100)) : null;
  const branchName = branch?.branch ?? branch?.label;
  return <aside class="session-info" ref={panel} aria-label={t('info.title')}>
    <button type="button" class="session-info-close" onClick={onClose} aria-label={t('settings.close')}><CloseIcon size={14} /></button>
    <Section title={t('info.environment')}>
      <div class="session-info-row" title={cwd}><FolderIcon size={14} /><span class="session-info-path"><bdi>{cwd || '—'}</bdi></span></div>
      {branchName && <div class="session-info-row" title={branchName}><BranchIcon /><span class="session-info-text">{branchName}</span></div>}
    </Section>
    {todos.length > 0 && <Section title={t('todo.panel.title')} count={`${done}/${todos.length}`}>
      <ol class="session-info-todos">
        {todos.map((item, index) => <li key={`${index}-${item.content}`} class={item.status}>
          <span class="session-info-mark" role="img" aria-label={t(`todo.panel.status.${item.status}` as MsgKey)} />
          <span>{item.content}</span>
        </li>)}
      </ol>
      {projectHash && <TodoGuidanceSources projectHash={projectHash} sessionId={sessionId} items={todos} revision={mine?.todoRevision ?? 0} />}
    </Section>}
    {teamCount > 0 && <Section title={t('team.title')} count={String(teamCount)}><div ref={onTeamHost} /></Section>}
    <Section title={t('info.context')} count={usage?.used && percent !== null ? `${percent}%` : undefined}>
      {usage?.used ? <>
        {percent !== null && <div class="session-info-meter" role="progressbar" aria-label={t('info.context')} aria-valuemin={0} aria-valuemax={100} aria-valuenow={percent}>
          <i class={percent >= 85 ? 'is-high' : undefined} style={{ width: `${percent}%` }} /></div>}
        <p class="session-info-note">{usage.window
          ? t('info.contextUsed', { used: compactTokens(usage.used), window: compactTokens(usage.window) })
          : t('info.contextUsedOnly', { used: compactTokens(usage.used) })}</p>
      </> : <p class="session-info-note">{t(usage ? 'info.contextNone' : usageFailed ? 'info.contextFailed' : 'sidebar.loading')}</p>}
    </Section>
  </aside>;
}

function BranchIcon() {
  return <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <circle cx="4.5" cy="3.9" r="1.6" /><circle cx="4.5" cy="12.1" r="1.6" /><circle cx="11.5" cy="5.9" r="1.6" /><path d="M4.5 5.5v5M11.5 7.500c0 2.500-3.500 2-6 3.600" />
  </svg>;
}
