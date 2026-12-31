import { Fragment } from 'preact';
import { CloseIcon, FolderIcon, PlusIcon } from './icons';
import { ModalOverlay } from './ModalOverlay';
// Task 15b — Working directory picker modal

import { useEffect, useRef, useState } from 'preact/hooks';
import { listDir, getProjects, changeDir, deleteProject, updateProject, mkdir, ProjectInfo } from '../api';
import { useT } from '../settings';
import { parseBreadcrumb, joinPath } from '../lib/parseBreadcrumb';

interface CwdPickerProps {
  current: string;
  /** Opened to add a workspace, rather than to move the current conversation. */
  adding?: boolean;
  onPick: (path: string, sessionId?: string) => void;
  onClose: () => void;
}

export function CwdPicker({ current, adding, onPick, onClose }: CwdPickerProps) {
  const t = useT();
  const [inputPath, setInputPath] = useState(current || '~');
  const [browsePath, setBrowsePath] = useState(current || '~');
  const [dirs, setDirs] = useState<string[]>([]);
  const [dirLoading, setDirLoading] = useState(false);
  const [dirError, setDirError] = useState<string | null>(null);
  const [projects, setProjects] = useState<ProjectInfo[]>([]);
  const [confirming, setConfirming] = useState(false);
  const [confirmError, setConfirmError] = useState<string | null>(null);
  // Typed but not gone to yet: the listing below is still of another folder.
  const [typed, setTyped] = useState(false);
  const [creating, setCreating] = useState(false);
  const [newFolder, setNewFolder] = useState('');
  const [mkdirError, setMkdirError] = useState<string | null>(null);
  const [windowsHost, setWindowsHost] = useState<boolean | undefined>(undefined);
  const inputRef = useRef<HTMLInputElement>(null);

  // Load directory listing when browsePath changes
  useEffect(() => {
    let cancelled = false;
    setDirLoading(true);
    setDirError(null);
    listDir(browsePath)
      .then((result) => {
        // 迟到的旧请求不得覆盖新路径的加载状态（快速连点面包屑时）。
        if (cancelled) return;
        setWindowsHost(result.os === 'windows');
        setBrowsePath(result.path); // server may normalize the path
        setDirs(result.dirs);
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setDirError(e instanceof Error ? e.message : String(e));
        setDirs([]);
      })
      .finally(() => {
        if (!cancelled) setDirLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [browsePath]);

  // Load recent projects once
  useEffect(() => {
    getProjects()
      .then(setProjects)
      .catch(() => setProjects([]));
  }, []);

  function goTo(path: string) {
    setBrowsePath(path);
    setInputPath(path);
    setTyped(false);
  }

  function handleJump() {
    const p = inputPath.trim();
    if (p) goTo(p);
  }

  async function handleDeleteProject(hash: string, e: MouseEvent) {
    e.stopPropagation();
    setConfirmError(null);
    try {
      await deleteProject(hash);
      setProjects((prev) => prev.filter((p) => p.hash !== hash));
    } catch (error) {
      setConfirmError(error instanceof Error ? error.message : String(error));
    }
  }

  async function handleCreateFolder() {
    const name = newFolder.trim();
    if (!name) return;
    setMkdirError(null);
    try {
      const result = await mkdir(browsePath.replace(/\/+$/, '') + '/' + name);
      goTo(result.path);
      setNewFolder('');
      setCreating(false);
    } catch (e: unknown) {
      setMkdirError(`${t('cwd.createFailed')}: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  async function handleConfirm() {
    const finalPath = (typed && inputPath.trim()) || browsePath.trim();
    if (!finalPath) return;
    setConfirming(true);
    setConfirmError(null);
    try {
      // The daemon's answer decides: it is where the session will actually
      // work. Switching the page anyway — what this did on a refusal — left
      // the page showing one directory while the daemon stayed in another.
      const res = await changeDir(finalPath);
      if (!res.success) {
        setConfirmError(res.message);
        return;
      }
      // The daemon has moved: failing to list the project must not keep the page behind.
      if (res.project_hash) await updateProject(res.project_hash, { hidden: false }).catch(() => {});
      onPick(res.current_dir || finalPath, res.session_id);
      onClose();
    } catch (error) {
      setConfirmError(String(error instanceof Error ? error.message : error));
    } finally {
      setConfirming(false);
    }
  }

  const crumbs = parseBreadcrumb(browsePath, windowsHost);

  return (
    <ModalOverlay>
      <div class="modal-card cwd-picker">
        <div class="modal-header">
          <h3>{t(adding ? 'sidebar.addWorkspace' : 'cwd.title')}</h3>
          {!adding && <span class="modal-sub">{t('cwd.affectsSession')}</span>}
          <button type="button" class="ghost-btn modal-close" onClick={onClose} aria-label={t('settings.close')}><CloseIcon size={16} /></button>
        </div>

        <div class="modal-body">
          <div class="field-group">
            <div class="field-row">
              <input
                ref={inputRef}
                type="text"
                class="menu-input"
                aria-label={t('cwd.path')}
                value={inputPath}
                onInput={(e) => { setInputPath((e.target as HTMLInputElement).value); setTyped(true); }}
                onKeyDown={(e) => {
                  // 忽略输入法组字阶段的回车（选词确认），避免误触发跳转。
                  if (e.isComposing || e.keyCode === 229) return;
                  if (e.key === 'Enter') handleJump();
                }}
                placeholder="~/..."
              />
              <button type="button" class="btn" onClick={handleJump} disabled={!typed}>{t('cwd.jump')}</button>
            </div>
            <p class="field-hint">{t('cwd.hint')}</p>
          </div>

          <div class="dir-browser">
            <div class="dir-breadcrumb">
              {crumbs.map((crumb, i) => (
                <Fragment key={i}>
                  {i > 0 && crumbs[i - 1].label !== '/' && <span aria-hidden="true">/</span>}
                  <button
                    type="button"
                    onClick={() => goTo(crumb.fullPath)}
                    class={'dir-crumb' + (i === crumbs.length - 1 ? ' current' : '')}
                  >
                    {crumb.label}
                  </button>
                </Fragment>
              ))}
              <button type="button" class="ghost-btn dir-new" aria-expanded={creating} title={t('cwd.newFolder')} aria-label={t('cwd.newFolder')}
                onClick={() => { setCreating(!creating); setNewFolder(''); setMkdirError(null); }}><PlusIcon size={14} /></button>
            </div>

            {creating && <div class="cwd-newfolder">
              <input
                type="text"
                class="menu-input"
                ref={(el) => { if (el && !el.dataset.focused) { el.dataset.focused = '1'; el.focus(); } }}
                placeholder={t('cwd.folderName')}
                aria-label={t('cwd.folderName')}
                value={newFolder}
                onInput={(e) => {
                  setNewFolder((e.target as HTMLInputElement).value);
                  setMkdirError(null);
                }}
                onKeyDown={(e) => {
                  if (e.isComposing || e.keyCode === 229) return;
                  if (e.key === 'Enter') handleCreateFolder();
                }}
              />
              <button type="button" class="btn" onClick={handleCreateFolder} disabled={!newFolder.trim()}>{t('cwd.create')}</button>
            </div>}
            {mkdirError && <div class="dir-note error" role="alert">{mkdirError}</div>}

            <div class="dir-list">
              {dirLoading && <div class="dir-note">{t('cwd.loading')}</div>}
              {dirError && <div class="dir-note error" role="alert">{dirError}</div>}
              {!dirLoading && !dirError && dirs.length === 0 && (
                <div class="dir-note">{t('cwd.noSubdirs')}</div>
              )}
              {!dirLoading &&
                dirs.map((d) => (
                  <button type="button" key={d} class="dir-item" onClick={() => goTo(joinPath(browsePath, d, windowsHost))}>
                    <span class="dir-row-icon"><FolderIcon /></span>
                    <span>{d}</span>
                  </button>
                ))}
            </div>
          </div>

          {projects.some(p => !p.hidden) && (
            <div class="field-group">
              <span class="modal-label">{t('cwd.recentProjects')}</span>
              <div class="cwd-recent-list">
                {projects.filter(p => !p.hidden).slice(0, 6).map((p) => (
                  <div key={p.hash} class={'list-row' + (p.working_dir === browsePath ? ' active' : '')}>
                    <button type="button" class="cwd-recent-pick mono" title={p.working_dir} onClick={() => goTo(p.working_dir)}>{p.working_dir}</button>
                    {p.working_dir === current && <span class="cwd-current">{t('cwd.current')}</span>}
                    <button
                      type="button"
                      class="ghost-btn"
                      title={t('workspace.remove')}
                      aria-label={t('workspace.remove')}
                      onClick={(e) => handleDeleteProject(p.hash, e)}
                    >
                      <CloseIcon size={12} />
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>

        {confirmError && <div class="dir-note error" role="alert">{confirmError}</div>}
        <div class="modal-footer">
          <button class="btn" onClick={onClose}>
            {t('cwd.cancel')}
          </button>
          <button class="btn btn-primary" onClick={handleConfirm} disabled={confirming}>
            {t(adding ? 'cwd.confirmAdd' : 'cwd.confirm')}
          </button>
        </div>
      </div>
    </ModalOverlay>
  );
}
