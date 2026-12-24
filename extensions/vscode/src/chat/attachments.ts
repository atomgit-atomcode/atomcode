import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { randomBytes } from 'crypto';

/** Helpers for turning attached file bytes into a context/follow-up form. */

/**
 * Binary files (xlsx, pdf, archives, …) cannot be inlined as UTF-8 text:
 * decoding them would only produce garbage for the model.
 */
export function isBinaryBuffer(bytes: Uint8Array): boolean {
  const limit = Math.min(bytes.length, 8192);
  for (let index = 0; index < limit; index += 1) {
    if (bytes[index] === 0) return true;
  }
  return false;
}

/** Reduce an arbitrary pasted name to one safe path segment. */
export function sanitizePastedFileName(name: string): string {
  const base = path.basename(name.replace(/\\/g, '/'));
  const cleaned = base.replace(/[\u0000-\u001f<>:"/\\|?*]/g, '_').trim();
  if (!cleaned || cleaned === '.' || cleaned === '..') return 'pasted-file';
  return cleaned.slice(0, 120);
}

/**
 * Persist pasted file bytes to a temp file so the agent can access it even when
 * neither the webview nor the extension host can recover the original path
 * (remote extension hosts, sandboxed file objects, clipboard unavailable).
 */
export async function savePastedAttachment(fileName: string, base64: string): Promise<string | null> {
  try {
    const dir = path.join(os.tmpdir(), 'atomcode-pasted-files');
    await fs.promises.mkdir(dir, { recursive: true });
    const target = path.join(dir, `${Date.now()}-${randomBytes(4).toString('hex')}-${sanitizePastedFileName(fileName)}`);
    await fs.promises.writeFile(target, Buffer.from(base64, 'base64'));
    return target;
  } catch {
    return null;
  }
}
