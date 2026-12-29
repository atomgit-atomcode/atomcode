// Tool approval card rendered in the shared composer interaction dock.

import { useState } from 'preact/hooks';
import { respondPermission } from '../api';
import { useT } from '../settings';
import { InteractionDock } from './InteractionDock';
import { CloseIcon } from './icons';
import { approvalParts } from '../lib/approvalView';
import { toolKind } from '../lib/toolRuns';

interface PermissionRequest {
  session_id: string;
  tool_name: string;
  reason: string;
  call_id: string;
  approval_id?: string;
  arguments: unknown;
  /** True only for a non-sensitive bash call: the backend says the session-wide
   *  "allow all Bash (incl. destructive)" button may be offered. A sensitive
   *  target leaves it false, so the floor is drawn server-side, not here. */
  allow_all_bash?: boolean;
  /** This call needs an answer of its own, so nothing that promises more is offered. */
  once?: boolean;
  project_rule?: { rule: string; file: string };
}

interface PermissionCardProps {
  req: PermissionRequest;
  onCancelCommand?: () => void;
  onDone: () => void;
  /** Optional override for the decision action. When provided, replaces the
   *  default respondPermission call. Used by live-session approval (POST /live/permission)
   *  so the non-sync /chat path is unchanged. */
  onDecide?: (decision: 'allow' | 'deny' | 'always_allow' | 'allow_persist' | 'allow_all_bash' | 'allow_project', toolName?: string) => Promise<boolean>;
}

export function PermissionCard({ req, onDone, onDecide, onCancelCommand }: PermissionCardProps) {
  const t = useT();
  const [expired, setExpired] = useState(false);
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);

  async function decide(decision: 'allow' | 'deny' | 'always_allow' | 'allow_persist' | 'allow_all_bash' | 'allow_project') {
    if (loading) return;
    setLoading(true);
    setFailed(null);
    try {
      const accepted = onDecide
        ? await onDecide(decision, req.tool_name)
        : (await respondPermission(req.session_id, decision, req.tool_name, req.call_id, req.approval_id)).success;
      if (typeof accepted !== 'boolean') throw new Error(t('perm.invalidResponse'));
      if (!accepted) {
        setExpired(true);
        return;
      }
    } catch (error) {
      // The answer never reached the daemon. Closing here used to read as
      // "approved" while the turn kept waiting with nothing left on screen to
      // answer it — so the card stays, says why, and can be answered again.
      setLoading(false);
      setFailed(String(error instanceof Error ? error.message : error));
      return;
    }
    setLoading(false);
    onDone();
  }

  if (expired) {
    return (
      <div role="status">
        {t('perm.requestExpired')}
        <button class="btn" onClick={onDone} aria-label={t('attach.dismissError')}><CloseIcon /></button>
      </div>
    );
  }

  const kind = toolKind(req.tool_name);

  return (
    <InteractionDock
      title={t(kind === 'run' ? 'perm.titleRun' : kind === 'edit' ? 'perm.titleEdit' : 'perm.title')}
      tag={req.tool_name}
      icon={
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none">
          <rect
            x="6.4"
            y="6.4"
            width="11.2"
            height="11.2"
            rx="2.6"
            transform="rotate(45 12 12)"
            stroke="currentColor"
            stroke-width="1.8"
          />
        </svg>
      }
      footer={
        <>
          <button class="btn" disabled={loading} onClick={() => decide('deny')}>
            {t('perm.deny')}
          </button>
          <button class="btn btn-primary" disabled={loading} onClick={() => decide('allow')}>
            {t('perm.approve')}
          </button>
          {onCancelCommand && <button class="btn" onClick={onCancelCommand}>{t('common.cancel')}</button>}
          {!onCancelCommand && !req.once && <button class="btn" disabled={loading} onClick={() => decide('always_allow')}>
            {t('perm.alwaysAllow')}
          </button>}
          {req.project_rule && <button class="btn" disabled={loading} onClick={() => decide('allow_project')}>{t('perm.saveProject')}</button>}
          {req.allow_all_bash && (
            <button class="btn btn-danger" disabled={loading} onClick={() => decide('allow_all_bash')}>
              {t('perm.allowAllBash')}
            </button>
          )}
          {!onCancelCommand && !req.once && req.tool_name.startsWith('mcp__') && (
            <button class="btn" disabled={loading} onClick={() => decide('allow_persist')}>
              {t('perm.allowPersist')}
            </button>
          )}
        </>
      }
    >
      {req.reason && <p class="permission-lead">{req.reason}</p>}
      {req.project_rule && <div class="field-group"><span class="modal-label">{t('perm.projectRule')}</span><pre class="tool-body-row-content">{req.project_rule.rule}{'\n'}{req.project_rule.file}</pre><p>{t('perm.projectRuleActivation')}</p></div>}
      {failed && <p class="permission-lead permission-failed">{t('perm.sendFailed', { error: failed })}</p>}
      {approvalParts(req.tool_name, req.arguments).map((part, i) => {
        if (part.kind === 'file') return <code key={i} class="approval-file">{part.path}</code>;
        if (part.kind === 'command') return <pre key={i} class="approval-code approval-command">{part.text}</pre>;
        if (part.kind === 'change') return <pre key={i} class="approval-code">{part.lines.map((line, n) =>
          <span key={n} class={line.mark === '+' ? 'approval-line added' : line.mark === '-' ? 'approval-line removed' : 'approval-line'}>{line.mark} {line.text}{'\n'}</span>)}</pre>;
        return part.value.includes('\n') || part.value.length > 80 || !part.name
          ? <div key={i} class="field-group">{part.name && <span class="approval-name">{part.name}</span>}<pre class="approval-code">{part.value}</pre></div>
          : <div key={i} class="approval-field"><span class="approval-name">{part.name}</span><code>{part.value}</code></div>;
      })}
    </InteractionDock>
  );
}
