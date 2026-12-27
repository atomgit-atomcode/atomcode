import type { MsgPart, ToolRow } from './toolRows.ts';
import { backgroundPresentation } from './backgroundTools.ts';
import { cacheSession } from './timelineMemory.ts';

/** What a step did, in the few words a summary can count. */
export type ToolKind = 'read' | 'search' | 'edit' | 'run' | 'web' | 'list' | 'other';

export function toolKind(name: string): ToolKind {
  switch (name) {
    case 'read_file': case 'read_symbol': case 'list_symbols': case 'file_dependencies':
      return 'read';
    case 'grep': case 'glob': case 'find_references': case 'trace_callees': case 'trace_callers':
    case 'trace_chain': case 'blast_radius':
      return 'search';
    case 'edit_file': case 'write_file': case 'create_file': case 'search_replace':
    case 'parallel_edit_files': case 'apply_patch':
      return 'edit';
    case 'bash': case 'bash_start': case 'powershell': case 'pwsh_start':
      return 'run';
    case 'web_fetch': case 'web_search':
      return 'web';
    case 'list_directory': case 'change_dir':
      return 'list';
    default:
      return 'other';
  }
}

/** The file one call names, so ten edits of one file count as one file. */
function fileOf(tool: ToolRow): string | undefined {
  try {
    const args = JSON.parse(tool.args) as Record<string, unknown> | null;
    const path = args?.file_path ?? args?.path;
    return typeof path === 'string' && path ? path : undefined;
  } catch {
    return undefined;
  }
}

export interface RunSummary {
  /** In the order each kind first happened. */
  counts: { kind: ToolKind; count: number }[];
  failed: number;
}

export function summarizeRun(tools: readonly ToolRow[]): RunSummary {
  const seen = new Map<ToolKind, Set<string>>();
  let failed = 0;
  for (const tool of tools) {
    const kind = toolKind(tool.name);
    const things = seen.get(kind) ?? new Set<string>();
    // Reads and edits count files; everything else counts calls.
    things.add((kind === 'read' || kind === 'edit') && fileOf(tool) || `call:${tool.id}`);
    seen.set(kind, things);
    if (stepFailed(tool)) failed++;
  }
  return { counts: [...seen].map(([kind, things]) => ({ kind, count: things.size })), failed };
}

export interface ToolRuns {
  /** Use the first row itself as key. Call ids can repeat in other turns. */
  byFirst: Map<ToolRow, ToolRow[]>;
  /** Steps drawn by their run instead of where they were called. */
  hidden: Set<ToolRow>;
}
export const NO_RUNS: ToolRuns = { byFirst: new Map(), hidden: new Set() };

/**
 * Consecutive steps with nothing said between them, across model rounds: a
 * stored conversation keeps every round as its own message, and one line per
 * round is not a summary.
 *
 * `cuts` are positions where the messages given are not neighbours in the
 * conversation (`0` and `messages.length` are its ends). A run touching one is
 * only partly here, so it stays as rows rather than claiming a wrong count.
 */
export function groupToolRuns(messages: readonly { role: string; parts: readonly MsgPart[]; archiveKey?: string }[],
  skip: (tool: ToolRow) => boolean, cuts: ReadonlySet<number> = new Set()): ToolRuns {
  const runs: ToolRuns = { byFirst: new Map(), hidden: new Set() };
  let run: ToolRow[] = [];
  let partial = false;
  const flush = () => {
    if (run.length > 1 && !partial) {
      runs.byFirst.set(run[0], run);
      for (const tool of run.slice(1)) runs.hidden.add(tool);
    }
    run = [];
    partial = false;
  };
  messages.forEach((message, index) => {
    if (cuts.has(index)) { partial = true; flush(); partial = true; }
    if (message.role !== 'assistant' || message.archiveKey) { flush(); return; }
    for (const part of message.parts) {
      if (part.kind === 'text' && !part.text.trim()) continue;
      if (part.kind !== 'tool') { flush(); continue; }
      if (!skip(part.tool)) run.push(part.tool);
    }
  });
  if (cuts.has(messages.length)) partial = true;
  flush();
  return runs;
}

/** A successful poll can report an unsuccessful process. Leave its actual status intact. */
export function stepFailed(tool: ToolRow): boolean {
  return tool.status === 'error' || tool.status === 'incomplete'
    || (tool.name === 'bash_poll' && backgroundPresentation(tool)?.cls === 'error');
}

/** Rows kept when the run is folded or the live view is compact. */
export function needsAttention(tool: ToolRow): boolean {
  if (tool.status !== 'done') return true;
  if (tool.name !== 'bash_poll') return false;
  const cls = backgroundPresentation(tool)?.cls;
  return cls === 'error' || cls === 'warning';
}

/** Manual choices survive window eviction and rehydration, which replace row objects. */
export function createRunChoices(limit = 512) {
  const choices = new Map<string, boolean>();
  const key = (session: string | null, turn: string, tool: ToolRow) => JSON.stringify([session, turn, tool.id]);
  return {
    get(session: string | null, turn: string, tools: readonly ToolRow[]) {
      if (!choices.size) return;
      for (const tool of tools) {
        const choice = choices.get(key(session, turn, tool));
        if (choice !== undefined) return choice;
      }
    },
    set(session: string | null, turn: string, tools: readonly ToolRow[], open: boolean) {
      if (limit <= 0) return;
      for (const tool of tools) cacheSession(choices, key(session, turn, tool), open, limit);
    },
  };
}
