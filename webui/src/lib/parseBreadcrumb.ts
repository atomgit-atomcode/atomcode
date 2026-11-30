// Shared path helpers for the webui directory browsers (FilePicker,
// CwdPicker). Windows hands out backslash paths (the daemon serializes
// `PathBuf` and the OS uses `\`), while every breadcrumb/concat here used to
// assume `/` — which is what turned `C:\Users\…` into `/C:\Users\…` and made
// `/fs/list` fail with `os error 123` on Windows. Normalize separators FIRST,
// then split or join.

export interface Crumb {
  label: string;
  fullPath: string;
}

/** Turn backslashes into forward slashes and drop the `/C:/…` artifact that
 *  prepending a POSIX root to a Windows path used to produce. */
export function normalizeSeparators(path: string): string {
  if (!path.includes('\\')) return path;
  const s = path.replace(/\\/g, '/');
  // `/C:/Users` → `C:/Users`: a leading slash before a drive letter is never
  // a valid path on any platform, so it must be a concatenation artifact.
  if (s.length > 2 && s.startsWith('/') && /[A-Za-z]/.test(s[1]) && s[2] === ':') {
    return s.slice(1);
  }
  return s;
}

/** Split a display path into clickable breadcrumbs. Accepts POSIX paths,
 *  `~`-prefixed paths, Windows drive paths, and mixed separators. */
export function parseBreadcrumb(raw: string): Crumb[] {
  const clean = normalizeSeparators(raw).replace(/\/+$/, '');
  if (!clean || clean === '/') return [{ label: '/', fullPath: '/' }];

  // Windows drive: `C:` is its own crumb (clicking it lists the drive root).
  const drive = /^([A-Za-z]:)\/(.*)$/.exec(clean);
  if (drive) {
    const crumbs = [{ label: drive[1], fullPath: drive[1] }];
    const parts = drive[2].split('/').filter(Boolean);
    for (let i = 0; i < parts.length; i++) {
      crumbs.push({ label: parts[i], fullPath: drive[1] + '/' + parts.slice(0, i + 1).join('/') });
    }
    return crumbs;
  }

  // Home-relative: keep `~` as the first crumb.
  if (clean.startsWith('~')) {
    const parts = clean.split('/').filter((p) => p && p !== '~');
    const crumbs = [{ label: '~', fullPath: '~' }];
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

/** Join a base directory (server-normalized, any separator style) and a child
 *  entry name, using forward slashes after normalization. */
export function joinPath(base: string, name: string): string {
  return normalizeSeparators(base).replace(/\/+$/, '') + '/' + name;
}
