// Git source-control panel (P4 webui side).
//
// The repository on disk is the authority: this component holds no git state
// beyond the last response, and every action re-reads `/git/status`. It fits
// the existing `.modal-overlay` / `.modal-card` family, so the narrow-screen
// rule turns it into the same bottom drawer as every other panel.

import { useEffect, useRef, useState } from 'preact/hooks';
import { repositoryMoved } from '../lib/gitTarget';
import {
  ApiCallError,
  gitStatus,
  gitInit,
  gitStage,
  gitUnstage,
  gitCommit,
  gitPull,
  gitPush,
  gitClone,
  gitDiff,
  changeDir,
  listGitCredentials,
  storeGitCredential,
  removeGitCredential,
  GitStatus,
  GitCredential,
  GitDiffKind,
  GitDiffResult,
  CdResponse,
} from '../api';
import { useT } from '../settings';
import { ModalOverlay } from './ModalOverlay';
import { WorkingMark } from './Loading';
import { DiffLines } from './CodeLines';
import { BranchIcon, CloseIcon, RefreshIcon } from './icons';
import { needsCleartextWarning, schemeFor } from '../lib/gitCredentialScheme';
import { showToast } from '../lib/toast';

/** Turn anything thrown by the API client into one readable line. */
function errText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function targetChanged(error: unknown): boolean {
  return error instanceof ApiCallError && error.status === 409 && error.code === 'git_target_changed';
}

interface SourceControlProps {
  sessionId?: string;
  onClose: () => void;
  onPick: (path: string, sessionId?: string) => void;
}

export function SourceControl({ sessionId, onClose, onPick }: SourceControlProps) {
  const t = useT();
  const [status, setStatus] = useState<GitStatus | null>(null);
  const [loading, setLoading] = useState(true);
  // Label of the command currently in flight ('' = none). Disables the buttons
  // so two operations cannot race on the same index.
  const [busy, setBusy] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [output, setOutput] = useState('');
  const [message, setMessage] = useState('');
  const [cloneUrl, setCloneUrl] = useState('');
  const [cloneDir, setCloneDir] = useState('');
  // Credentials: hosts + accounts only; the token is write-only.
  const [credentials, setCredentials] = useState<GitCredential[]>([]);
  const [credentialError, setCredentialError] = useState<string | null>(null);
  const [credentialHost, setCredentialHost] = useState('');
  const [credentialUser, setCredentialUser] = useState('');
  const [credentialToken, setCredentialToken] = useState('');
  // Off by default. Storing a token under `http` is the one thing here that can
  // put it on the wire in cleartext, so it is a deliberate per-host choice
  // rather than something inferred from what the person typed.
  const [credentialInsecure, setCredentialInsecure] = useState(false);
  const [diffKey, setDiffKey] = useState<string | null>(null);
  const [diff, setDiff] = useState<GitDiffResult | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [diffError, setDiffError] = useState<string | null>(null);
  const diffRequest = useRef(0);
  const closed = useRef(false);
  // Bind every action (including inline diffs) to the status the person saw.
  const repo = { session_id: sessionId, expected_root: status?.root ?? '' };
  const directory = { session_id: sessionId, expected_working_dir: status?.working_dir ?? '' };

  function clearDiff() {
    setDiffKey(null);
    setDiff(null);
    setDiffError(null);
    setDiffLoading(false);
  }

  async function reload() {
    diffRequest.current += 1;
    clearDiff();
    try {
      const next = await gitStatus(sessionId);
      if (closed.current) return;
      const supported = !!next.working_dir && (!next.repo || !!next.root);
      const moved = status && repositoryMoved(status, next);
      if (moved || !supported) {
        setMessage('');
        setCloneUrl('');
        setCloneDir('');
        setError(t('scm.targetChanged'));
      }
      setStatus(next);
    } catch (failure) {
      if (closed.current) return;
      setStatus(null);
      setError(targetChanged(failure) ? t('scm.targetChanged') : errText(failure));
    } finally {
      if (!closed.current) setLoading(false);
    }
  }

  async function reloadCredentials() {
    try {
      setCredentials(await listGitCredentials());
      setCredentialError(null);
    } catch (failure) {
      setCredentialError(errText(failure));
    }
  }

  useEffect(() => {
    let live = true;
    void reload();
    listGitCredentials()
      .then((next) => {
        if (live) setCredentials(next);
      })
      .catch((failure) => {
        if (live) setCredentialError(errText(failure));
      });
    return () => {
      live = false;
      closed.current = true;
      diffRequest.current += 1;
    };
  }, []);

  /** Run one git action, then re-read the repository and the credential list. */
  async function run(label: string, action: () => Promise<{ output?: string }>) {
    if (busy) return false;
    setBusy(label);
    diffRequest.current += 1;
    clearDiff();
    setError(null);
    setNotice(null);
    setOutput('');
    try {
      const result = await action();
      setOutput(result?.output ?? '');
      await reload();
      await reloadCredentials();
      return true;
    } catch (failure) {
      setError(targetChanged(failure) ? t('scm.targetChanged') : errText(failure));
      // A failed command may still have changed the repository (a conflict, a
      // half-completed pull), so never leave the panel showing stale status.
      await reload();
      return false;
    } finally {
      setBusy('');
    }
  }

  async function toggleDiff(path: string, kind: GitDiffKind) {
    const key = `${kind}:${path}`;
    if (diffKey === key) {
      diffRequest.current += 1;
      clearDiff();
      return;
    }
    const request = ++diffRequest.current;
    setDiffKey(key);
    setDiff(null);
    setDiffError(null);
    setDiffLoading(true);
    try {
      const result = await gitDiff(path, kind, repo);
      if (diffRequest.current === request) setDiff(result);
    } catch (failure) {
      if (diffRequest.current !== request) return;
      if (targetChanged(failure)) {
        setError(t('scm.targetChanged'));
        setBusy(t('scm.refresh'));
        try {
          await reload();
        } finally {
          setBusy('');
        }
      } else {
        setDiffError(errText(failure));
      }
    } finally {
      if (diffRequest.current === request) setDiffLoading(false);
    }
  }

  function renderDiffResult(result: GitDiffResult) {
    return (
      <div class="scm-diff-result">
        {result.binary && <p class="scm-note">{t('scm.binaryDiff')}</p>}
        {!result.binary && (
          result.patch ? <DiffLines text={result.patch.replace(/\n$/, '')} label={result.path} /> : <p class="scm-note">{t('scm.emptyDiff')}</p>
        )}
        {result.truncated && <p class="scm-hint">{t('scm.truncatedDiff')}</p>}
      </div>
    );
  }

  const changes = status?.changes ?? [];
  const conflicts = changes.filter((change) => change.conflicted);
  const staged = changes.filter((change) => change.staged);
  const unstaged = changes.filter((change) => change.unstaged);
  const hasRepo = status?.repo === true;
  const hasRemotes = (status?.remotes.length ?? 0) > 0;
  const targetReady = !!status?.working_dir && (!status?.repo || !!status.root);
  const disabled = busy !== '';
  const actionsDisabled = disabled || !targetReady;

  async function handleCommit() {
    const text = message.trim();
    if (!text) {
      setError(t('scm.commitEmpty'));
      return;
    }
    const ok = await run(t('scm.commit'), () => gitCommit(text, repo));
    if (ok) {
      setMessage('');
      setNotice(t('scm.commitDone'));
    }
  }

  async function handleInit() {
    const ok = await run(t('scm.init'), () => gitInit(directory));
    if (ok) setNotice(t('scm.initDone'));
  }

  async function handleClone() {
    const url = cloneUrl.trim();
    if (!url) {
      setError(t('scm.cloneUrlRequired'));
      return;
    }
    if (busy) return;
    setBusy(t('scm.clone'));
    setError(null);
    setNotice(null);
    setOutput('');
    try {
      const cloned = await gitClone(url, cloneDir.trim() || undefined, directory);
      // Closed meanwhile: say where it is, and leave the person where they are.
      if (closed.current) {
        showToast(t('scm.clonedTo', { root: cloned.root }), 'success');
        return;
      }
      setOutput(cloned.output);
      let opened: CdResponse;
      try {
        opened = await changeDir(cloned.root);
      } catch (failure) {
        setError(t('scm.cloneCdFailed', { root: cloned.root, error: errText(failure) }));
        return;
      }
      if (!opened.success) {
        setError(t('scm.cloneCdFailed', { root: cloned.root, error: opened.message }));
        return;
      }
      setCloneUrl('');
      setCloneDir('');
      onPick(opened.current_dir || cloned.root, opened.session_id);
      onClose();
    } catch (failure) {
      setError(targetChanged(failure) ? t('scm.targetChanged') : errText(failure));
      if (targetChanged(failure)) await reload();
    } finally {
      setBusy('');
    }
  }

  async function handleAddCredential() {
    const host = credentialHost.trim();
    const username = credentialUser.trim();
    const token = credentialToken.trim();
    if (!host || !username || !token) {
      setCredentialError(t('scm.credentialRequired'));
      return;
    }
    setBusy(t('scm.saveCredential'));
    setCredentialError(null);
    setNotice(null);
    try {
      const saved = await storeGitCredential(
        host,
        username,
        token,
        schemeFor(credentialInsecure),
      );
      // Never keep the token in component state after it is stored.
      setCredentialToken('');
      setCredentialHost('');
      setCredentialUser('');
      setCredentialInsecure(false);
      await reloadCredentials();
      setNotice(t('scm.credentialSaved', { host: saved.host }));
    } catch (failure) {
      setCredentialError(errText(failure));
    } finally {
      setBusy('');
    }
  }

  async function handleRemoveCredential({ host, username }: GitCredential) {
    setBusy(t('scm.removeCredential'));
    setCredentialError(null);
    setNotice(null);
    try {
      await removeGitCredential(host, username);
      await reloadCredentials();
    } catch (failure) {
      setCredentialError(errText(failure));
    } finally {
      setBusy('');
    }
  }

  function renderChange(path: string, code: string, kind: GitDiffKind, orig?: string) {
    const key = `${kind}:${path}`;
    const expanded = diffKey === key;
    return (
      <div class="scm-change" key={key}>
        <div class="scm-row">
          <span class="scm-row-code" title={code}>
            {code.trim() || '·'}
          </span>
          <button
            type="button"
            class="scm-row-path scm-diff-trigger"
            title={path}
            aria-expanded={expanded}
            disabled={actionsDisabled}
            onClick={() => void toggleDiff(path, kind)}
          >
            {path}
            {orig && <span class="scm-row-orig"> ← {orig}</span>}
          </button>
          {kind !== 'conflict' && (
            <button
              type="button"
              class="btn scm-row-action"
              disabled={actionsDisabled}
              onClick={() =>
                void run(
                  kind === 'staged' ? t('scm.unstage') : t('scm.stage'),
                  // A staged rename is two entries: the old name leaves with the new one.
                  () => (kind === 'staged' ? gitUnstage(orig ? [orig, path] : [path], repo) : gitStage([path], repo)),
                )
              }
            >
              {kind === 'staged' ? t('scm.unstage') : t('scm.stage')}
            </button>
          )}
        </div>
        {expanded && (
          <div class="scm-diff">
            {diffLoading && <p class="scm-note" role="status">{t('scm.diffLoading')}</p>}
            {diffError && <p class="scm-note scm-error" role="alert">{diffError}</p>}
            {diff && renderDiffResult(diff)}
          </div>
        )}
      </div>
    );
  }

  function gitButton(label: string, action: () => Promise<{ output?: string }>, off: boolean) {
    return (
      <button type="button" class="btn" disabled={actionsDisabled || off} onClick={() => void run(label, action)}>
        {busy === label ? t('scm.working') : label}
      </button>
    );
  }

  const noRemoteBranch = !hasRemotes || !status?.branch;

  return (
    <ModalOverlay>
      <div class="modal-card source-control" role="dialog" aria-modal="true" aria-labelledby="scm-title">
        <div class="modal-header">
          <BranchIcon />
          <h3 id="scm-title">{t('scm.title')}</h3>
          {status && <span class="modal-sub" title={status.root || status.working_dir}>{status.root || status.working_dir}</span>}
          <button type="button" class="ghost-btn modal-close" onClick={onClose} aria-label={t('scm.close')}>
            <CloseIcon size={16} />
          </button>
        </div>

        {hasRepo && status && (
          <div class="scm-repo-row">
            <span class="scm-branch" title={status.branch || t('scm.detached')}>{status.branch || t('scm.detached')}</span>
            <span class="scm-upstream" title={status.upstream || undefined}>
              {status.upstream || t('scm.noUpstream')}
              {status.upstream && ` ↑${status.ahead} ↓${status.behind}`}
            </span>
            {gitButton(t('scm.pull'), () => gitPull(repo), noRemoteBranch)}
            {gitButton(t('scm.push'), () => gitPush(repo), noRemoteBranch)}
            <button
              type="button"
              class="ghost-btn"
              title={t('scm.refresh')}
              aria-label={t('scm.refresh')}
              disabled={disabled}
              onClick={() => void run(t('scm.refresh'), () => Promise.resolve({ output: '' }))}
            >
              <RefreshIcon size={15} />
            </button>
          </div>
        )}

        {/* Above the scrolling list: what the commit box at the bottom led to is always in view. */}
        {(error || notice || output) && (
          <div class="scm-messages">
            {error && <p class="scm-note scm-error" role="alert">{error}</p>}
            {notice && <p class="scm-note scm-ok" role="status">{notice}</p>}
            {output && <pre class="scm-output">{output}</pre>}
          </div>
        )}

        <div class="modal-body">
          {loading && <p class="modal-loading" role="status"><WorkingMark />{t('scm.loading')}</p>}

          {!loading && status && !hasRepo && (
            <>
              <section class="scm-section">
                <strong>{status.error || t('scm.notRepo')}</strong>
                <p class="scm-hint">{t('scm.notRepoHint')}</p>
              </section>
              <section class="scm-choice">
                <span>{t('scm.startHere')}</span>
                <button type="button" class="btn" disabled={actionsDisabled} onClick={() => void handleInit()}>
                  {busy === t('scm.init') ? t('scm.working') : t('scm.init')}
                </button>
              </section>
              <section class="scm-section">
                <div class="scm-fields">
                  <label class="scm-wide">
                    <span>{t('scm.cloneUrl')}</span>
                    <input
                      class="menu-input"
                      type="text"
                      value={cloneUrl}
                      placeholder="https://atomgit.com/owner/repo.git"
                      onInput={(event) => setCloneUrl((event.target as HTMLInputElement).value)}
                      onKeyDown={(event) => {
                        if (event.isComposing) return;
                        if (event.key === 'Enter') void handleClone();
                      }}
                    />
                  </label>
                  <label class="scm-wide">
                    <span>{t('scm.cloneDirLabel')}</span>
                    <input
                      class="menu-input"
                      type="text"
                      value={cloneDir}
                      placeholder={t('scm.cloneDir')}
                      onInput={(event) => setCloneDir((event.target as HTMLInputElement).value)}
                    />
                  </label>
                </div>
                <div class="scm-actions scm-actions-end">
                  <button type="button" class="btn btn-primary" disabled={actionsDisabled || !cloneUrl.trim()} onClick={() => void handleClone()}>
                    {busy === t('scm.clone') ? t('scm.working') : t('scm.clone')}
                  </button>
                </div>
              </section>
            </>
          )}

          {hasRepo && status && (
            <>
              {conflicts.length > 0 && (
                <section class="scm-section scm-conflicts">
                  <h4>{t('scm.conflicts')} <small>{conflicts.length}</small></h4>
                  {conflicts.map((change) =>
                    renderChange(change.path, change.status, 'conflict', change.orig_path),
                  )}
                </section>
              )}

              <section class="scm-section">
                <h4>{t('scm.staged')} <small>{staged.length}</small></h4>
                {staged.length === 0 && <p class="scm-note">{t('scm.noStaged')}</p>}
                {staged.map((change) =>
                  renderChange(change.path, change.status, 'staged', change.orig_path),
                )}
              </section>

              <section class="scm-section">
                <h4>
                  {t('scm.changes')} <small>{unstaged.length}</small>
                  {unstaged.length > 1 && gitButton(t('scm.stageAll'), () => gitStage(unstaged.map((change) => change.path), repo), false)}
                </h4>
                {unstaged.length === 0 && <p class="scm-note">{t('scm.noChanges')}</p>}
                {unstaged.map((change) =>
                  renderChange(
                    change.path,
                    change.status,
                    change.untracked ? 'untracked' : 'worktree',
                    change.orig_path,
                  ),
                )}
              </section>

              <details class="scm-more">
                <summary>{t('scm.remotes')}<small>{status.remotes.length === 0 ? t('scm.noRemotes') : status.remotes.map((remote) => remote.name).join(', ')}</small></summary>
                {status.remotes.map((remote) => (
                  <div class="scm-row" key={remote.name}>
                    <span class="scm-remote-name">{remote.name}</span>
                    <span class="scm-row-path" title={remote.url}>{remote.url}</span>
                  </div>
                ))}
              </details>
            </>
          )}

          <details class="scm-more">
            <summary>{t('scm.credentials')}<small>{credentials.length === 0 ? t('scm.noCredentials') : t('scm.savedCount', { n: credentials.length })}</small></summary>
            <p class="scm-hint">{t('scm.credentialsHint')}</p>
            {credentials.map((credential) => (
              <div class="scm-row" key={`${credential.scheme}://${credential.username}@${credential.host}`}>
                <span class="scm-remote-name">{credential.host}</span>
                <span class="scm-row-path">{credential.username}</span>
                {needsCleartextWarning(credential.scheme) && (
                  <span class="scm-credential-warning">
                    {t('scm.insecureScheme')}
                  </span>
                )}
                <button
                  type="button"
                  class="btn scm-row-action"
                  disabled={disabled}
                  onClick={() => void handleRemoveCredential(credential)}
                >
                  {t('scm.removeCredential')}
                </button>
              </div>
            ))}
            <div class="scm-fields">
              <label class="scm-wide">
                <span>{t('scm.host')}</span>
                <input
                  class="menu-input"
                  type="text"
                  value={credentialHost}
                  onInput={(event) => setCredentialHost((event.target as HTMLInputElement).value)}
                />
              </label>
              <label>
                <span>{t('scm.username')}</span>
                <input
                  class="menu-input"
                  type="text"
                  value={credentialUser}
                  onInput={(event) => setCredentialUser((event.target as HTMLInputElement).value)}
                />
              </label>
              <label>
                <span>{t('scm.token')}</span>
                <input
                  class="menu-input"
                  type="password"
                  value={credentialToken}
                  autocomplete="off"
                  onInput={(event) => setCredentialToken((event.target as HTMLInputElement).value)}
                  onKeyDown={(event) => {
                    if (event.isComposing) return;
                    if (event.key === 'Enter') void handleAddCredential();
                  }}
                />
              </label>
            </div>
            <label class="scm-credential-insecure">
              <input
                type="checkbox"
                checked={credentialInsecure}
                onChange={(event) =>
                  setCredentialInsecure((event.target as HTMLInputElement).checked)
                }
              />
              <span>{t('scm.httpOnly')}</span>
            </label>
            {credentialInsecure && (
              <p class="scm-hint scm-credential-warning">{t('scm.httpWarning')}</p>
            )}
            {credentialError && <p class="scm-note scm-error" role="alert">{credentialError}</p>}
            <div class="scm-actions">
              <button
                type="button"
                class="btn"
                disabled={disabled || !credentialHost.trim() || !credentialUser.trim() || !credentialToken.trim()}
                onClick={() => void handleAddCredential()}
              >
                {t('scm.saveCredential')}
              </button>
            </div>
          </details>
        </div>

        {hasRepo && status && (
          <div class="modal-footer scm-commit">
            <textarea
              class="menu-input scm-message"
              rows={2}
              value={message}
              aria-label={t('scm.commitMessage')}
              placeholder={t('scm.commitMessage')}
              onInput={(event) => setMessage((event.target as HTMLTextAreaElement).value)}
            />
            <span class="scm-hint">
              {conflicts.length > 0 ? t('scm.commitConflictHint') : staged.length === 0 ? t('scm.commitHint') : ''}
            </span>
            <button
              type="button"
              class="btn btn-primary"
              disabled={actionsDisabled || !message.trim() || staged.length === 0 || conflicts.length > 0}
              onClick={() => void handleCommit()}
            >
              {busy === t('scm.commit') ? t('scm.working') : t('scm.commit')}
            </button>
          </div>
        )}
      </div>
    </ModalOverlay>
  );
}
