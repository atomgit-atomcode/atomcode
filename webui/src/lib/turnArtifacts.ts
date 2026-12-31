import type { MsgPart } from './toolRows';
import { selfStartedTurns } from './turnBoundary.ts';

export interface TurnFile {
  path: string;
  additions: number;
  deletions: number;
  binary: boolean;
}

export type TurnFiles =
  | { status: 'measured'; files: TurnFile[] }
  /** Measured, but too many files to list: only the totals were recorded. */
  | { status: 'summarized'; count: number; additions: number; deletions: number; binary: number }
  | { status: 'unavailable' };

export interface TurnArtifact {
  measured?: TurnFile;
  path: string;
  label: string;
}

/** Display workspace-relative paths without trimming a sibling's prefix. */
export function artifactDisplayPath(path: string, cwd?: string): string {
  const normalized = path.replace(/\\/g, '/');
  const root = cwd?.replace(/\\/g, '/').replace(/\/+$/, '');
  if (root) {
    const windows = /^[a-z]:\//i.test(root);
    const comparable = windows ? normalized.toLowerCase() : normalized;
    const prefix = (windows ? root.toLowerCase() : root) + '/';
    if (comparable.startsWith(prefix)) return normalized.slice(root.length + 1);
  }
  return normalized.replace(/^\.\//, '');
}

/**
 * The workspace-relative path the Workbench can open, or null when the path
 * leaves the workspace (absolute outside `cwd`, `~`) or has any `..` segment.
 * `..` is never collapsed lexically — a symlinked parent makes that wrong — so
 * callers pass the raw path on and the daemon canonicalizes it.
 */
export function workspaceRelativePath(path: string, cwd?: string): string | null {
  const normalized = path.replace(/\\/g, '/');
  const absolute = normalized.startsWith('/') || /^[a-z]:\//i.test(normalized);
  const relative = artifactDisplayPath(normalized, cwd);
  if (absolute && /^\/|^[a-z]:\//i.test(relative)) return null;
  if (!absolute && normalized.startsWith('~')) return null;
  const segments: string[] = [];
  for (const segment of relative.split('/')) {
    if (!segment || segment === '.') continue;
    if (segment === '..') return null;
    segments.push(segment);
  }
  return segments.length ? segments.join('/') : null;
}

interface ArtifactMessage {
  replyId?: string;
  selfStarted?: boolean;
  turnId?: number;
  ts?: number;
  retainedHistory?: boolean;
  archiveArtifacts?: TurnArtifact[];
  role: 'user' | 'assistant' | 'system';
  parts: MsgPart[];
}

const SINGLE_FILE_MUTATORS = new Set(['write_file', 'edit_file']);

function basename(path: string): string {
  const normalized = path.replace(/\\/g, '/').replace(/\/+$/, '');
  return normalized.slice(normalized.lastIndexOf('/') + 1) || path;
}

function searchReplacePaths(output: string): string[] {
  const paths: string[] = [];
  for (const line of output.split(/\r?\n/)) {
    // `search_replace` reports one authoritative line per file after all writes:
    // "  /path/to/file (3 replacements)". Do not infer paths from its requested
    // root/glob because a successful no-match call must produce no artifact.
    const match = /^\s{2}(.+) \(\d+ replacements\)$/.exec(line);
    if (match?.[1]?.trim()) paths.push(match[1].trim());
  }
  return paths;
}

function successfulMutationPaths(parts: MsgPart[]): string[] {
  const paths: string[] = [];
  for (const part of parts) {
    // A history snapshot can contain the assistant call without its matching
    // tool-result record. `status` used to default to done during hydration, so
    // require the authoritative result payload as well as the success status.
    if (
      part.kind !== 'tool' ||
      part.tool.status !== 'done' ||
      part.tool.output === undefined
    ) continue;
    let args: unknown;
    try {
      args = JSON.parse(part.tool.args);
    } catch {
      continue;
    }
    if (!args || typeof args !== 'object') continue;
    const record = args as Record<string, unknown>;
    if (SINGLE_FILE_MUTATORS.has(part.tool.name)) {
      if (typeof record.file_path === 'string' && record.file_path.trim()) {
        paths.push(record.file_path.trim());
      }
      continue;
    }
    if (part.tool.name === 'search_replace') {
      paths.push(...searchReplacePaths(part.tool.output));
      continue;
    }
    if (part.tool.name === 'parallel_edit_files' && Array.isArray(record.files)) {
      for (const file of record.files) {
        if (!file || typeof file !== 'object') continue;
        const path = (file as Record<string, unknown>).path;
        if (typeof path === 'string' && path.trim()) paths.push(path.trim());
      }
    }
  }
  return paths;
}

/**
 * The absolute path of an artifact, given the working directory it belongs to.
 *
 * Tool calls usually carry absolute paths, but a model working in the workspace
 * may have written `notes.md`. The daemon resolves a relative path against the
 * session's workspace itself; the phone's viewer cannot, because `FileProvider`
 * refuses anything that is not absolute. A `~` path is left alone for the daemon:
 * the page does not know the agent's HOME.
 */
export function resolveArtifactPath(path: string, cwd: string): string {
  const trimmed = path.trim();
  if (!trimmed || trimmed.startsWith('/') || trimmed.startsWith('~')) return trimmed;
  if (!cwd) return trimmed;
  return cwd.replace(/\/+$/, '') + '/' + trimmed;
}

/**
 * Associate every assistant message with the successful file mutations from its
 * complete user turn. System notices are transparent, matching Chat's turn grouping.
 */
export function artifactsByAssistantIndex(messages: ArtifactMessage[]): Map<number, TurnArtifact[]> {
  const result = new Map<number, TurnArtifact[]>();
  const selfStarted = selfStartedTurns(messages);
  let assistantIndexes: number[] = [];
  let paths: string[] = [];

  const flush = () => {
    if (assistantIndexes.length === 0) return;
    const seen = new Set<string>();
    const artifacts = paths
      .filter((path) => {
        if (seen.has(path)) return false;
        seen.add(path);
        return true;
      })
      .map((path) => ({ path, label: basename(path) }));
    for (const index of assistantIndexes) result.set(index, artifacts);
    assistantIndexes = [];
    paths = [];
  };

  messages.forEach((message, index) => {
    if (message.role === 'user') {
      flush();
    } else if (message.role === 'assistant') {
      if (selfStarted.has(index)) flush();
      assistantIndexes.push(index);
      paths.push(...(message.archiveArtifacts?.map(artifact => artifact.path) ?? successfulMutationPaths(message.parts)));
    }
  });
  flush();
  return result;
}

type RecordedTurn = { turn_id: number; started_at?: number; undone: boolean; file_changes?: TurnFiles };

/** A live user input carries the server ID. A restored input may carry only
 * its recorded start time. Never attribute a diff by prompt text or order. */
export function filesByAssistantIndex(messages: ArtifactMessage[], turns: RecordedTurn[]) {
  const result = new Map<number, TurnFiles>();
  const ids = new Map<number, RecordedTurn>();
  const times = new Map<number, RecordedTurn | undefined>();
  for (const turn of turns) {
    if (turn.undone) continue;
    ids.set(turn.turn_id, turn);
    if (turn.started_at != null) {
      times.set(turn.started_at, times.has(turn.started_at) ? undefined : turn);
    }
  }
  let files: TurnFiles | undefined;
  // Each message sent into a running turn is answered on its own. What the turn
  // changed is one list, and belongs under the last of those answers.
  let answered: number[] = [], earlier: number[] = [], turnId: number | undefined;
  const selfStarted = selfStartedTurns(messages);
  messages.forEach((message, index) => {
    if (selfStarted.has(index)) { files = undefined; turnId = undefined; }
    if (message.role === 'user') {
      earlier = message.turnId != null && message.turnId === turnId ? [...earlier, ...answered] : [];
      answered = []; turnId = message.turnId;
      const turn = message.turnId != null ? ids.get(message.turnId)
        : message.ts != null ? times.get(message.ts) : undefined;
      files = message.retainedHistory ? undefined : turn?.file_changes;
    } else if (message.role === 'assistant' && files) {
      for (const before of earlier) {
        if (files.status === 'measured') result.set(before, { ...files, files: [] }); else result.delete(before);
      }
      earlier = []; answered.push(index);
      result.set(index, files);
    }
  });
  return result;
}

export function recordedArtifacts(files: TurnFiles | undefined, legacy: TurnArtifact[]): TurnArtifact[] {
  // Keep successful tool links in non-Git workspaces. Only a measured
  // empty diff can tell us there was no net change.
  if (files?.status !== 'measured') return legacy;
  return files.files.map(measured => ({ path: measured.path, label: basename(measured.path), measured }));
}
