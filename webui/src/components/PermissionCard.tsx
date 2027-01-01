// Tool approval card rendered in the shared composer interaction dock.

import { useState } from 'preact/hooks';
import { respondPermission, type PermissionDecision } from '../api';
import { useT } from '../settings';
import { InteractionDock } from './InteractionDock';
import { CloseIcon } from './icons';
import { approvalParts, visibleText } from '../lib/approvalView';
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
  can_edit_command?: boolean;
  project_rule?: { rule: string; file: string };
}

interface PermissionCardProps {
  req: PermissionRequest;
  onCancelCommand?: () => void;
  onDone: () => void;
  /** Optional override for the decision action. When provided, replaces the
   *  default respondPermission call. Used by live-session approval (POST /live/permission)
   *  so the non-sync /chat path is unchanged. */
  onDecide?: (decision: PermissionDecision, toolName?: string, command?: string) => Promise<boolean>;
}

export function PermissionCard({ req, onDone, onDecide, onCancelCommand }: PermissionCardProps) {
  const t = useT();
  const [expired, setExpired] = useState(false);
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);

  const [draft, setDraft] = useState<string | null>(null);
  const parts = approvalParts(req.tool_name, req.arguments);
  const original = parts.find(part => part.kind === 'command')?.text;
  const canEdit = req.can_edit_command && req.tool_name === 'bash' && original !== undefined && !onCancelCommand;
  const valid = draft !== null && draft !== original && draft.trim() !== ''
    && visibleText(draft) === draft && !/[\r\n\t]/.test(draft) && new TextEncoder().encode(draft).length <= 16384;

  async function decide(decision: PermissionDecision) {
    const command = decision === 'edit_command' && valid ? draft! : undefined;
    if (decision === 'edit_command' && (!canEdit || !command)) return;
    if (loading) return;
    setLoading(true);
    setFailed(null);
    try {
      const accepted = onDecide
        ? await onDecide(decision, req.tool_name, command)
        : (await respondPermission(req.session_id, decision, req.tool_name, req.call_id, req.approval_id, command)).success;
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
      title={t(draft !== null ? 'perm.editCommand' : kind === 'run' ? 'perm.titleRun' : kind === 'edit' ? 'perm.titleEdit' : 'perm.title')}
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
      footer={draft !== null ? <>
        <button class="btn" disabled={loading} onClick={() => setDraft(null)}>{t('common.cancel')}</button>
        <button class="btn btn-primary" disabled={loading || !valid} onClick={() => decide('edit_command')}>{t('perm.reviewCommand')}</button>
      </> : <>
          <button class="btn" disabled={loading} onClick={() => decide('deny')}>
            {t('perm.deny')}
          </button>
          <button class="btn btn-primary" disabled={loading} onClick={() => decide('allow')}>
            {t('perm.approve')}
          </button>
          {canEdit && <button class="btn" disabled={loading} onClick={() => setDraft(original)}>{t('perm.editCommand')}</button>}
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
      {draft === null && req.reason && <p class="permission-lead">{req.reason}</p>}
      {draft === null && req.project_rule && <div class="field-group"><span class="modal-label">{t('perm.projectRule')}</span><pre class="tool-body-row-content">{req.project_rule.rule}{'\n'}{req.project_rule.file}</pre><p>{t('perm.projectRuleActivation')}</p></div>}
      {failed && <p class="permission-lead permission-failed">{t('perm.sendFailed', { error: failed })}</p>}
      {parts.map((part, i) => {
        if (part.kind === 'file') return <code key={i} class="approval-file">{part.path}</code>;
        if (part.kind === 'command' && draft !== null) return <div key={i} class="field-group">
          <textarea class="approval-code approval-editor" autoFocus rows={3} spellcheck={false} autoCapitalize="off"
            aria-label={t('perm.editCommand')} value={draft} disabled={loading}
            onInput={e => setDraft(e.currentTarget.value)}
            onKeyDown={e => {
              e.stopPropagation();
              if (e.isComposing || loading) return;
              if (e.key === 'Escape') setDraft(null);
              if (e.key === 'Enter') { e.preventDefault(); void decide('edit_command'); }
            }} />
          <span class="approval-name">{t(draft !== original && !valid ? 'perm.invalidCommand' : 'perm.editCommandHint')}</span>
        </div>;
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
