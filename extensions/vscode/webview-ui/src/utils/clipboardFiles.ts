/** Helpers for turning what an OS clipboard paste carries into file paths. */

/** Decode a `file://` URI into a local filesystem path (Windows or POSIX). */
export function fileUriToPath(uri: string): string | null {
  if (!uri.startsWith('file://')) return null;
  try {
    const url = new URL(uri);
    let pathname = decodeURIComponent(url.pathname);
    // Windows drive letter survives as `/D:/...`.
    if (/^\/[A-Za-z]:[\\/]/.test(pathname)) {
      pathname = pathname.slice(1);
    } else if (url.host && !/^[A-Za-z]:$/.test(url.host)) {
      // UNC share (`file://server/share/…`); `file://D:/…` has an empty host.
      pathname = `//${url.host}${pathname}`;
    }
    return pathname || null;
  } catch {
    return null;
  }
}

/** The file-name part of either a Windows or POSIX path. */
export function pathBasename(filePath: string): string {
  const trimmed = filePath.replace(/[\\/]+$/, '');
  const index = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
  return index >= 0 ? trimmed.slice(index + 1) : trimmed;
}

/** Absolute file paths carried by a `text/uri-list` clipboard payload. */
export function uriListPaths(uriList: string): string[] {
  return uriList
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.startsWith('file://'))
    .map(fileUriToPath)
    .filter((path): path is string => path !== null && !path.endsWith('/') && !path.endsWith('\\'));
}

/** Absolute paths a legacy Electron File object may still expose. */
export function fileObjectPath(file: unknown): string | null {
  const path = (file as { path?: unknown } | null | undefined)?.path;
  return typeof path === 'string' && path.trim() ? path : null;
}

/**
 * Path-like lines in a `text/plain` clipboard payload. Only consulted when the
 * clipboard actually carried file items: Windows file managers often put the
 * full path in `text/plain` instead of `text/uri-list`.
 */
export function plainTextFilePaths(text: string): string[] {
  const lines = text
    .split(/\r?\n/)
    .map((line) => line.trim().replace(/^"(.*)"$/, '$1').trim())
    .filter(Boolean);
  if (lines.length === 0) return [];
  return lines.filter((line) =>
    /^[A-Za-z]:[\\/]/.test(line)
    || /^\\\\[^\\]+\\/.test(line)
    || /^\/[^/]/.test(line));
}

/**
 * Assign each pasted file item the absolute path it came from, by matching
 * name against the URI/path candidates. Unmatched items stay without a path.
 */
export function matchPastedFilePaths<T extends { name: string }>(
  files: T[],
  candidates: string[],
): { files: Array<{ file: T; path: string | null }>; unmatchedCandidates: string[] } {
  const remaining = candidates.slice();
  const matched = files.map((file) => {
    const index = remaining.findIndex((candidate) => pathBasename(candidate) === file.name);
    if (index < 0) return { file, path: null };
    const [path] = remaining.splice(index, 1);
    return { file, path };
  });
  return { files: matched, unmatchedCandidates: remaining };
}
