import type { WebSourceUpdate } from './webSources.ts';
import type { DiffStats, ImageData, ToolCallInfo, ToolResultInfo } from '../api.ts';

// Tool-row model + the dedup primitive shared by the chat view.
//
// Tool calls render as rows under an assistant message. The bug this guards
// against: a tool_start event for one logical call (same `id`/call_id) can reach
// the handler more than once — e.g. a leaked /live broadcast subscription
// re-delivers the whole turn — and naive appending then shows the SAME call as
// several identical rows. Dedup is by `id` (the kernel call_id), so genuinely
// distinct calls (different ids, even same name+args across goal rounds) stay
// separate, while a replayed event is coalesced. Mirrors the tuix
// coalesce-by-call_id fix (commit 80d6540f).

export interface ToolRow {
  id: string;
  name: string;
  args: string;
  /** Pre-resolved compact label for stateful tools such as todowrite. */
  detail?: string;
  /**
   * The one-line reason the model gave for this call, when it gave one.
   *
   * Rides in the call's own arguments (see `atomcode-coding`'s `tool_intent`);
   * the row shows it as its heading, exactly as the TUI does. Absent on every
   * call from a model that did not say, and then the row keeps its name+detail
   * shape.
   */
  intent?: string;
  status: 'pending' | 'done' | 'error' | 'incomplete' | 'waiting_approval';
  duration_ms?: number;
  output?: string;
  /** Older session responses can supply just the first-line preview. */
  outputIsSummary?: boolean;
  dshPresentation?: import('../api').DshPresentation;
  webSource?: WebSourceUpdate;
  images?: ImageData[];
  /** Lines a successful `edit_file` added and removed, as the daemon counted them. */
  diffStats?: DiffStats;
  /** Ephemeral latest activity for a long-running tool. Replaced in place, never persisted. */
  progress?: string;
}

/** The reason a call's own arguments carry, if the model wrote one.
 *
 * `intent` is an argument like any other, which is what makes a per-call reason
 * need no protocol and no stored field: the tool strips it before running, so
 * the arguments a front end reads still hold it. Mirrors the TUI's
 * `content.rs::reason`, including returning `undefined` for absent, blank and
 * non-string values — the caller then draws the plain name+detail row.
 */
export function toolIntent(argsJson: string): string | undefined {
  if (!argsJson) return undefined;
  let parsed: unknown;
  try {
    parsed = JSON.parse(argsJson);
  } catch {
    return undefined;
  }
  if (parsed === null || typeof parsed !== 'object') return undefined;
  const raw = (parsed as Record<string, unknown>).intent;
  if (typeof raw !== 'string') return undefined;
  const text = raw.replace(/\s+/g, ' ').trim();
  return text || undefined;
}

/** A card may read the display payload produced by its approved package revision. */
export function presentationFor(tool: ToolRow, owner: string, digest?: string): unknown {
  const receipt = tool.dshPresentation;
  return tool.status === 'done' && digest && receipt?.owner === owner && receipt.digest === digest
    ? receipt.meta : undefined;
}

/** One ordered conversation segment: a run of assistant text, one tool call, or a
 *  structured notice (e.g. "conversation compacted"). Arrival order is
 *  preserved so the text→tool→notice interleaving matches the TUI. */
export type MsgPart =
  | { kind: 'text'; text: string }
  | { kind: 'tool'; tool: ToolRow }
  | { kind: 'notice'; text: string; tone?: 'info' | 'warning' | 'error'; reason?: string }
  | { kind: 'rate_limited'; text: string };

/**
 * Append `tool` as a new tool part, OR — when a tool part with the SAME `tool.id`
 * already exists — update that part in place (merging incoming fields over the
 * existing ones). Idempotent: replaying the same `tool_start` never adds a second
 * row. Pure; returns a new array (no mutation) for React state updates.
 */
export function upsertToolPart(parts: MsgPart[], tool: ToolRow): MsgPart[] {
  const idx = parts.findIndex((p) => p.kind === 'tool' && p.tool.id === tool.id);
  if (idx < 0) return [...parts, { kind: 'tool', tool }];
  const existing = (parts[idx] as { kind: 'tool'; tool: ToolRow }).tool;
  const next = parts.slice();
  const merged = { ...existing, ...tool };
  if (merged.status !== 'pending') delete merged.progress;
  next[idx] = { kind: 'tool', tool: merged };
  return next;
}

export function updateToolProgress(
  parts: MsgPart[],
  id: string,
  progress: string,
): MsgPart[] {
  if (!id) return parts;
  const index = parts.findIndex(part => part.kind === 'tool' && part.tool.id === id);
  const part = parts[index];
  if (part?.kind !== 'tool' || part.tool.status !== 'pending' || part.tool.progress === progress) return parts;
  const next = parts.slice();
  next[index] = { kind: 'tool', tool: { ...part.tool, progress } };
  return next;
}

/** tool_output has no call ID. Only one open call can safely own a chunk.
 * The subsequent keyed result always replaces the provisional output. */
export function appendToolOutput(parts: MsgPart[], chunk: string): MsgPart[] {
  if (!chunk) return parts;
  let index = -1;
  for (let i = 0; i < parts.length; i++) {
    const part = parts[i];
    if (part.kind !== 'tool' || (part.tool.status !== 'pending' && part.tool.status !== 'waiting_approval')) continue;
    if (index !== -1) return parts;
    index = i;
  }
  const part = parts[index];
  if (part?.kind !== 'tool') return parts;
  const next = parts.slice();
  next[index] = { kind: 'tool', tool: { ...part.tool, output: (part.tool.output ?? '') + chunk } };
  return next;
}

export function toolResultStatus(success: boolean, output: string): ToolRow['status'] {
  if (success) return 'done';
  return output.startsWith('Code review incomplete') ? 'incomplete' : 'error';
}

/** An authoritative turn terminal cannot leave a tool visually running, even
 * when its individual result was interrupted or never reached this client. */
export function settlePendingToolParts(parts: MsgPart[]): MsgPart[] {
  return parts.map(part => {
    if (part.kind !== 'tool' || !['pending', 'waiting_approval'].includes(part.tool.status)) return part;
    const tool: ToolRow = { ...part.tool, status: 'incomplete' };
    delete tool.progress;
    return { kind: 'tool', tool };
  });
}

/** One result projection shared by live updates and persisted history. */
export function completedToolPatch(success: boolean, output: string, images?: ImageData[], duration_ms?: number, diffStats?: DiffStats): Partial<ToolRow> {
  return { status: toolResultStatus(success, output), output, outputIsSummary: undefined, duration_ms,
    images: images?.length ? images : undefined, diffStats: success ? diffStats : undefined, progress: undefined };
}

/** A historical call proves only that the tool was requested. Its separate
 * result, if present, supplies both the outcome and the display payload. */
export function historyToolRow(call: ToolCallInfo): ToolRow {
  const args = call.arguments || call.display || '';
  return { id: call.id, name: call.name, args, intent: toolIntent(args), status: 'incomplete' };
}

export function historyToolPatch(result: ToolResultInfo, content?: string): Partial<ToolRow> {
  const output = content || result.summary || '';
  const patch = completedToolPatch(result.success, output, result.images, undefined, result.diff_stats);
  if (!content && result.summary) patch.outputIsSummary = true;
  return patch;
}
