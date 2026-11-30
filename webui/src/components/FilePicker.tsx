import { ModalOverlay } from './ModalOverlay';
// Server-side file picker modal. The browser's native file input can't expose
// an absolute path (security), so we browse the daemon's filesystem via
// /fs/list (dirs + files) and return the chosen file's absolute path for
// insertion into the chat input. Reuses CwdPicker's modal/dir-browser styles.

import { useEffect, useRef, useState } from 'preact/hooks';
import { listDir } from '../api';
import { useT } from '../settings';
import { parseBreadcrumb, joinPath } from '../lib/parseBreadcrumb';

interface FilePickerProps {
  /** Initial directory to browse (typically the current cwd). */
  current: string;
  /** Called with the selected file's absolute path. */
  onPick: (path: string) => void;
  onClose: () => void;
}

export function FilePicker({ current, onPick, onClose }: FilePickerProps) {
  const t = useT();
  const [browsePath, setBrowsePath] = useState(current || '~');
  const [dirs, setDirs] = useState<string[]>([]);
  const [files, setFiles] = useState<string[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [windowsHost, setWindowsHost] = useState<boolean | undefined>(undefined);
  // 用于拼接选中文件的绝对路径：始终用服务端归一化后的 browsePath。
  const resolvedPath = useRef(current || '');
  // 当前 browsePath 的列表是否已成功加载。只有成功响应能置 true，任何一次
  // 新请求开始或失败都立即置 false——插入路径类操作只能针对服务端确认过的
  // 目录，不靠字符串比较推断（那会在首次加载前或根路径 `/` 上误判）。
  const [resolvedOk, setResolvedOk] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    setResolvedOk(false);
    listDir(browsePath)
      .then((result) => {
        // 迟到的旧请求不得覆盖新路径的加载状态（快速连点面包屑时）。
        if (cancelled) return;
        resolvedPath.current = result.path;
        setWindowsHost(result.os === 'windows');
        if (result.path !== browsePath) setBrowsePath(result.path);
        setDirs(result.dirs);
        setFiles(result.files ?? []);
        setResolvedOk(true);
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setError(e instanceof Error ? e.message : String(e));
        setDirs([]);
        setFiles([]);
        setResolvedOk(false);
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [browsePath]);

  function enterDir(name: string) {
    if (!resolvedOk) return;
    setBrowsePath(joinPath(resolvedPath.current, name, windowsHost));
  }

  function pickFile(name: string) {
    if (!resolvedOk) return;
    onPick(joinPath(resolvedPath.current, name, windowsHost));
    onClose();
  }

  // 选择当前目录：交给调用方一个目录引用（尾随 `/` 与 @ 语法的目录形态一致）。
  function pickCurrentDir() {
    if (!resolvedOk) return;
    onPick(resolvedPath.current.replace(/\/+$/, '') + '/');
    onClose();
  }

  // 面包屑导航本身是安全的（点击只是换 browsePath，不读 resolvedPath），
  // 失败时保持可点，用户才能点父目录从不可读目录中恢复。只有「插入路径」类
  // 操作（enterDir/pickFile/pickCurrentDir）要求当前目录已成功加载。
  const crumbs = parseBreadcrumb(browsePath, windowsHost);

  return (
    <ModalOverlay>
      <div class="modal-card">
        <div class="modal-header">
          <span>📄</span>
          <h3>{t('filepicker.title')}</h3>
          <button type="button" class="ghost-btn modal-close" onClick={onClose} aria-label={t('settings.close')}>×</button>
        </div>

        <div class="modal-body">
          <div class="dir-browser">
            <div class="dir-breadcrumb">
              {crumbs.map((crumb, i) => (
                <span key={i}>
                  <span
                    onClick={() => setBrowsePath(crumb.fullPath)}
                    class={'dir-crumb' + (i === crumbs.length - 1 ? ' current' : '')}
                  >
                    {crumb.label}
                  </span>
                  {i < crumbs.length - 1 && <span> / </span>}
                </span>
              ))}
            </div>

            <div class="dir-list">
              {loading && <div class="dir-note">{t('filepicker.loading')}</div>}
              {error && <div class="dir-note error">{error}</div>}
              {!loading && !error && dirs.length === 0 && files.length === 0 && (
                <div class="dir-note">{t('filepicker.empty')}</div>
              )}
              {!loading &&
                dirs.map((d) => (
                  <button key={'d:' + d} class="dir-item" onClick={() => enterDir(d)}>
                    <span>📁</span>
                    <span>{d}</span>
                  </button>
                ))}
              {!loading &&
                files.map((f) => (
                  <button key={'f:' + f} class="dir-item file-item" onClick={() => pickFile(f)}>
                    <span>📄</span>
                    <span>{f}</span>
                  </button>
                ))}
            </div>
          </div>
        </div>

        <div class="modal-footer">
          <button class="btn" onClick={onClose}>
            {t('common.cancel')}
          </button>
          <button class="btn btn-primary" onClick={pickCurrentDir} disabled={!resolvedOk} aria-busy={loading}>
            {t('filepicker.pickDir')}
          </button>
        </div>
      </div>
    </ModalOverlay>
  );
}
