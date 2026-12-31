import { execFile } from 'child_process';
import { createHash } from 'crypto';
import * as fs from 'fs';
import { createRequire } from 'module';
import * as os from 'os';
import * as path from 'path';
import { promisify } from 'util';
import type { ExpectedDaemonIdentity } from './identity';

export type FallbackReason = 'missing' | 'unverified' | 'unavailable' | { globalVersion: string };

export interface DaemonBinary {
  source: 'global' | 'bundled' | 'configured' | 'standalone';
  fallback?: FallbackReason;
  path: string;
  cli: boolean;
  expected: ExpectedDaemonIdentity;
}

export function globalCliPaths(platform = process.platform, env = process.env, home = os.homedir()): string[] {
  const win = platform === 'win32';
  const paths = win ? path.win32 : path.posix;
  // Never search the current directory implicitly (as Windows "where" does).
  const dirs = (env.PATH ?? '').split(paths.delimiter).map(dir => dir.replace(/^"(.*)"$/, '$1'));
  if (win && env.LOCALAPPDATA) dirs.push(paths.join(env.LOCALAPPDATA, 'AtomCode'));
  dirs.push(paths.join(home, '.local', 'bin'), paths.join(home, '.atomcode', 'bin'), paths.join(home, '.cargo', 'bin'));
  if (!win) dirs.push('/usr/local/bin', '/opt/homebrew/bin');
  return [...new Set(dirs.filter(dir => paths.isAbsolute(dir))
    .map(dir => paths.join(dir, win ? 'atomcode.exe' : 'atomcode')))];
}

async function firstExecutable(paths: string[]): Promise<string | undefined> {
  for (const file of paths) {
    try {
      if (!(await fs.promises.stat(file)).isFile()) continue;
      await fs.promises.access(file, fs.constants.X_OK);
      return file;
    } catch { /* missing or inaccessible */ }
  }
  return undefined;
}

// npm puts a Node script on PATH that starts the program from a package beside it.
// The daemon reports the hash of that program, so it is the one to check and start.
async function npmProgram(file: string): Promise<string> {
  try {
    const script = await fs.promises.realpath(file);
    if (path.basename(script) !== 'atomcode.js') return file;
    const os = process.platform as string === 'openharmony' ? 'ohos' : process.platform;
    const manifest = createRequire(script).resolve(`@atomgit.com/atomcode-${os}-${process.arch}/package.json`);
    return await firstExecutable([path.join(path.dirname(manifest), 'bin', 'atomcode')]) ?? file;
  } catch { return file; }
}

async function binaryHash(file: string): Promise<string> {
  // A configured path can point to a device or FIFO that never reaches EOF.
  if (!(await fs.promises.stat(file)).isFile()) throw new Error('Expected a regular executable file');
  const hash = createHash('sha256');
  for await (const chunk of fs.createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
}

// Resolve once per connection attempt. Never probe one executable and launch another.
export async function* daemonBinaries(
  configured: string, bundled: string | undefined, version: string, paths = globalCliPaths(),
): AsyncGenerator<DaemonBinary> {
  if (configured && fs.existsSync(configured)) {
    yield { source: 'configured', path: configured, cli: !path.basename(configured).includes('daemon'), expected: {} };
    return;
  }
  const found = bundled && !version ? undefined : await firstExecutable(paths);
  const global = found && await npmProgram(found);
  if (global && !bundled) {
    yield { source: 'global', path: global, cli: true, expected: {} };
    return;
  }
  if (!bundled) return;
  let fallback: FallbackReason = version && !global ? 'missing' : 'unverified';
  if (global) {
    try {
      const { stdout } = await promisify(execFile)(global, ['--version'], {
        timeout: 2500, killSignal: 'SIGKILL', maxBuffer: 4096, windowsHide: true, cwd: os.homedir(),
      });
      const match = /^atomcode (\S+)(?: \([^)]+\))?$/.exec(stdout.trim());
      if (match && match[1] !== version) fallback = { globalVersion: match[1] };
      if (match?.[1] === version) {
        yield { source: 'global', path: global, cli: true, expected: { version, binaryHash: await binaryHash(global) } };
        fallback = 'unavailable';
      }
    } catch {
      console.warn('[AtomCode] Cannot verify global CLI, using bundled daemon.');
    }
  }
  const expected: ExpectedDaemonIdentity = { version: version || undefined };
  try { expected.binaryHash = await binaryHash(bundled); }
  catch { console.warn('[AtomCode] Could not hash bundled daemon, falling back to version check'); }
  yield { source: 'bundled', fallback, path: bundled, cli: false, expected };
}

// /health exposes a build hash, not the process executable path. A custom
// configuration can connect to a different, already running daemon.
export async function matchedBinary(binary: DaemonBinary | undefined, hash?: string): Promise<DaemonBinary | undefined> {
  if (!binary || !hash) return undefined;
  const local = binary.expected.binaryHash ?? await binaryHash(binary.path).catch(() => undefined);
  return local === hash ? binary : undefined;
}
