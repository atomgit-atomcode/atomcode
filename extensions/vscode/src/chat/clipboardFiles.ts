import * as child_process from 'child_process';
import * as fs from 'fs';
import * as path from 'path';

function isAbsoluteFilePath(candidate: string): boolean {
  return /^[A-Za-z]:[\\/]/.test(candidate)
    || /^\\\\[^\\]+\\/.test(candidate)
    || /^\/[^/]/.test(candidate);
}

/** Parse one-path-per-line stdout from a clipboard file-list reader. */
export function parseClipboardFileList(stdout: string): string[] {
  return stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && isAbsoluteFilePath(line));
}

/** Convert `text/uri-list` file entries into local filesystem paths. */
export function fileUriLinesToPaths(uriList: string): string[] {
  const paths: string[] = [];
  for (const rawLine of uriList.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith('#') || !line.startsWith('file://')) continue;
    try {
      const url = new URL(line);
      let pathname = decodeURIComponent(url.pathname);
      if (/^\/[A-Za-z]:[\\/]/.test(pathname)) {
        pathname = pathname.slice(1);
      } else if (url.host && url.host !== 'localhost') {
        pathname = `//${url.host}${pathname}`;
      }
      if (pathname && !pathname.endsWith('/') && !pathname.endsWith('\\')) paths.push(pathname);
    } catch {
      // Ignore malformed URI entries.
    }
  }
  return paths;
}

/** The file name of `candidate`, read by the path's own form and not the machine's. */
function fileNameOf(candidate: string): string {
  const windowsPath = /^(?:[A-Za-z]:[\\/]|\\\\)/.test(candidate);
  return (windowsPath ? path.win32 : path).basename(candidate);
}

/**
 * Match pasted file names to absolute paths from the OS clipboard file list.
 * Consumes each path once and compares names case-insensitively on Windows.
 */
export function matchClipboardPaths(
  fileNames: string[],
  clipboardPaths: string[],
  caseInsensitive = process.platform === 'win32',
): { matched: Array<{ name: string; path: string }>; unmatchedNames: string[] } {
  const remaining = clipboardPaths.slice();
  const matched: Array<{ name: string; path: string }> = [];
  const unmatchedNames: string[] = [];
  for (const name of fileNames) {
    const target = caseInsensitive ? name.toLowerCase() : name;
    const index = remaining.findIndex((candidate) => {
      const base = fileNameOf(candidate);
      return (caseInsensitive ? base.toLowerCase() : base) === target;
    });
    if (index < 0) {
      unmatchedNames.push(name);
      continue;
    }
    const [filePath] = remaining.splice(index, 1);
    matched.push({ name, path: filePath });
  }
  return { matched, unmatchedNames };
}

function powershellExecutable(): string {
  const root = process.env.SystemRoot || process.env.windir || 'C:\\Windows';
  const bundled = path.join(root, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
  return fs.existsSync(bundled) ? bundled : 'powershell.exe';
}

function runClipboardCommand(
  command: string,
  args: string[],
  timeout = 2500,
  extraOptions: child_process.ExecFileOptions = {},
): Promise<string | null> {
  return new Promise((resolve) => {
    child_process.execFile(
      command,
      args,
      { encoding: 'utf8', timeout, maxBuffer: 1024 * 1024, ...extraOptions },
      (error, stdout) => resolve(
        error ? null : (typeof stdout === 'string' ? stdout : stdout ? stdout.toString('utf8') : null),
      ),
    );
  });
}

function readWindowsClipboardPaths(): Promise<string[]> {
  const script = [
    '[Console]::OutputEncoding = [System.Text.Encoding]::UTF8',
    'Add-Type -AssemblyName System.Windows.Forms',
    '$files = [System.Windows.Forms.Clipboard]::GetFileDropList()',
    'foreach ($f in $files) { [Console]::Out.WriteLine($f) }',
  ].join('; ');
  return runClipboardCommand(
    powershellExecutable(),
    ['-NoProfile', '-NonInteractive', '-STA', '-Command', script],
    4000,
    { windowsHide: true },
  ).then((stdout) => (stdout ? parseClipboardFileList(stdout) : []));
}

async function readMacClipboardPaths(): Promise<string[]> {
  const script = [
    'ObjC.import("AppKit");',
    'var pb = $.NSPasteboard.generalPasteboard;',
    'var urls = pb.readObjectsForClassesOptions($([$.NSURL]), $({}));',
    'var out = [];',
    'if (urls) {',
    '  for (var i = 0; i < urls.count; i++) {',
    '    var u = urls.objectAtIndex(i);',
    '    if (!u.isFileURL) continue;',
    '    var p = ObjC.unwrap(u.path);',
    '    if (p) out.push(p);',
    '  }',
    '}',
    'out.join("\\n");',
  ].join(' ');
  const stdout = await runClipboardCommand('osascript', ['-l', 'JavaScript', '-e', script], 4000);
  return stdout ? parseClipboardFileList(stdout) : [];
}

async function readLinuxClipboardPaths(): Promise<string[]> {
  const wl = await runClipboardCommand('wl-paste', ['--no-newline', '--type', 'text/uri-list'], 2000);
  const waylandPaths = wl ? fileUriLinesToPaths(wl) : [];
  if (waylandPaths.length > 0) return waylandPaths;
  const xclip = await runClipboardCommand(
    'xclip',
    ['-selection', 'clipboard', '-target', 'text/uri-list', '-out'],
    2000,
  );
  return xclip ? fileUriLinesToPaths(xclip) : [];
}

/**
 * Read absolute paths of files currently on the local system clipboard.
 *
 * The VS Code webview sandbox strips File.path and text/uri-list from pasted
 * OS files, so the extension host reads the platform clipboard:
 * Windows CF_HDROP, macOS NSPasteboard file URLs, Linux text/uri-list.
 * Returns an empty list on unsupported platforms, remote hosts where the local
 * clipboard is elsewhere, or when the clipboard holds no files.
 */
export function readClipboardFilePaths(platform: NodeJS.Platform = process.platform): Promise<string[]> {
  switch (platform) {
    case 'win32':
      return readWindowsClipboardPaths();
    case 'darwin':
      return readMacClipboardPaths();
    case 'linux':
      return readLinuxClipboardPaths();
    default:
      return Promise.resolve([]);
  }
}
