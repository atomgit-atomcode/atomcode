// Shared path helpers for the webui directory browsers (FilePicker,
// CwdPicker). Windows hands out backslash paths (the daemon serializes
// `PathBuf` and the OS uses `\`), while every breadcrumb/concat here used to
// assume `/` — which is what turned `C:\Users\…` into `/C:\Users\…` and made
// `/fs/list` fail with `os error 123` on Windows.
//
// Whether `\` may be rewritten is a property of the DAEMON's host platform,
// not of the path's shape: on a POSIX host `/tmp/a\b` is one directory and
// `/C:/work` is a legal absolute path. Callers pass `windowsHost` from the
// `/fs/list` response (`os` field, `std::env::consts::OS`). The flag is
// optional and defaults to true so the legacy Windows-shaped forms
// (`C:\…`, `\\server\…`, the `/C:\…` artifact) still normalize when the
// caller has no response yet — the browser running on Windows reports the
// same platform via navigator, which is what most callers fall back to.

export interface Crumb {
  label: string;
  fullPath: string;
}

/** Does this look like a Windows drive or UNC path? These are the only shapes
 *  whose separators may be rewritten (and only on a Windows host). */
function isWindowsShaped(path: string): boolean {
  // `C:\…`, `C:/…`, `C:`, and the concatenation artifact `/C:\…`.
  if (/^\/?[A-Za-z]:([\\/]|$)/.test(path)) return true;
  // UNC: `\\server\share` or its already-normalized `//server/share` form.
  return path.startsWith('\\\\') || path.startsWith('//');
}

/** Turn backslashes into forward slashes and drop the `/C:/…` artifact that
 *  prepending a POSIX root to a Windows path used to produce. POSIX paths are
 *  returned untouched. `windowsHost` comes from the daemon's `/fs/list` `os`
 *  field; when unknown, fall back to the browser's own platform. */
export function normalizeSeparators(path: string, windowsHost?: boolean): string {
  const isWin = windowsHost ?? (typeof navigator !== 'undefined' && /^Win/.test(navigator.platform || ''));
  if (!isWin || !isWindowsShaped(path)) return path;
  const s = path.includes('\\') ? path.replace(/\\/g, '/') : path;
  // `/C:/Users` → `C:/Users`: a POSIX root in front of a drive letter is a
  // concatenation artifact, not a real path.
  if (/^\/[A-Za-z]:(\/|$)/.test(s)) return s.slice(1);
  return s;
}

/** Split a display path into clickable breadcrumbs. Accepts POSIX paths,
 *  `~`-prefixed paths, Windows drive paths, UNC paths, and mixed separators.
 *  `windowsHost`: see {@link normalizeSeparators}. */
export function parseBreadcrumb(raw: string, windowsHost?: boolean): Crumb[] {
  // Trim trailing slashes, but never collapse a bare UNC root (`//`) to `/`.
  let clean = normalizeSeparators(raw, windowsHost);
  while (clean.length > 1 && clean.endsWith('/') && clean !== '//') {
    clean = clean.slice(0, -1);
  }
  if (!clean || clean === '/') return [{ label: '/', fullPath: '/' }];

  // UNC: `//server/share/folder`. The server+share prefix is one browsable
  // root — truncating it to `/server/share` would escape the network share.
  if (clean.startsWith('//')) {
    const segs = clean.slice(2).split('/').filter(Boolean);
    if (segs.length === 0) return [{ label: '//', fullPath: '//' }];
    const root = '//' + segs.slice(0, Math.min(2, segs.length)).join('/');
    const crumbs: Crumb[] = [{ label: root, fullPath: root }];
    for (let i = 2; i < segs.length; i++) {
      crumbs.push({ label: segs[i], fullPath: root + '/' + segs.slice(2, i + 1).join('/') });
    }
    return crumbs;
  }

  // Windows drive: the crumb must point at `C:/`, not `C:`. A bare `C:` is a
  // drive-relative path on Windows (the shell's per-drive cwd), not the root.
  const driveOnly = /^([A-Za-z]:)$/.exec(clean);
  if (driveOnly) return [{ label: driveOnly[1], fullPath: driveOnly[1] + '/' }];
  const drive = /^([A-Za-z]:)\/(.*)$/.exec(clean);
  if (drive) {
    const crumbs: Crumb[] = [{ label: drive[1], fullPath: drive[1] + '/' }];
    const parts = drive[2].split('/').filter(Boolean);
    for (let i = 0; i < parts.length; i++) {
      crumbs.push({ label: parts[i], fullPath: drive[1] + '/' + parts.slice(0, i + 1).join('/') });
    }
    return crumbs;
  }

  // Home-relative: keep `~` as the first crumb.
  if (clean.startsWith('~')) {
    const parts = clean.split('/').filter((p) => p && p !== '~');
    const crumbs: Crumb[] = [{ label: '~', fullPath: '~' }];
    for (let i = 0; i < parts.length; i++) {
      crumbs.push({ label: parts[i], fullPath: '~/' + parts.slice(0, i + 1).join('/') });
    }
    return crumbs;
  }

  // POSIX absolute or relative fallback.
  const parts = clean.split('/').filter(Boolean);
  const crumbs: Crumb[] = clean.startsWith('/') ? [{ label: '/', fullPath: '/' }] : [];
  for (let i = 0; i < parts.length; i++) {
    const acc = parts.slice(0, i + 1).join('/');
    crumbs.push({ label: parts[i], fullPath: (clean.startsWith('/') ? '/' : '') + acc });
  }
  return crumbs;
}

/** Join a base directory and a child entry name. Separators are normalized
 *  only for Windows-shaped bases on a Windows host, so a POSIX directory name
 *  may keep its `\`. */
export function joinPath(base: string, name: string, windowsHost?: boolean): string {
  let b = normalizeSeparators(base, windowsHost);
  // Trim trailing slashes, but never collapse a bare UNC root (`//`) or the
  // POSIX root (`/`).
  while (b.length > 1 && b.endsWith('/') && b !== '//') {
    b = b.slice(0, -1);
  }
  if (!b) return name;
  // A base that already ends with the separator (`/`, `//`) joins directly;
  // everything else — including a bare drive (`C:` → `C:/name`, never the
  // drive-relative `C:name`) — gets one slash between base and name.
  return b.endsWith('/') ? b + name : b + '/' + name;
}
