import type { MsgKey } from '../i18n.ts';
import type { MsgPart, ToolRow } from './toolRows.ts';

interface BackgroundPresentation {
  title?: MsgKey;
  detail?: string;
  cls: 'pending' | 'background' | 'neutral' | 'success' | 'error' | 'warning';
  label: MsgKey;
  params?: Record<string, string | number>;
}

function argsOf(tool: ToolRow): Record<string, unknown> | undefined {
  try {
    const args: unknown = JSON.parse(tool.args);
    return args !== null && typeof args === 'object' && !Array.isArray(args)
      ? args as Record<string, unknown> : undefined;
  } catch { return undefined; }
}

function safeJobId(value: unknown): string | undefined {
  return typeof value === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(value)
    ? value : undefined;
}

function startedJob(tool: ToolRow): string | undefined {
  return /^Started background job ([a-zA-Z0-9._-]+)\. Collect output with bash_poll /.exec(tool.output ?? '')?.[1];
}

/** How a finished command failed: the code it exited with, or -1 when a signal
 * ended it. The tool did its job by running it, so the call itself is `done`.
 * The same reading as `failed_exit` in the bash tool, which writes the line:
 * the last one that opens like a status is the tool's, and any before it is what
 * the command printed. */
function failedExit(tool: ToolRow): number | undefined {
  // Asked of every step of a conversation: a long output is not searched whole.
  const output = `\n${tool.output ?? ''}`.slice(-8192);
  const at = Math.max(output.lastIndexOf('\n[exit code '), output.lastIndexOf('\n[process terminated by signal]'));
  if (at < 0) return undefined;
  const said = /^\[(?:exit code (-?\d+)|process terminated by signal)\](?:$|\n\n|\n\[hint\] )/.exec(output.slice(at + 1));
  const code = said && Number(said[1] ?? -1);
  return code || undefined;
}

/** Presentation only: a successful status read is not a successful process exit.
 * Inspect the final status line only for our known poll tool, never arbitrary
 * output from file reads, shell commands or MCP tools. Unknown formats stay neutral. */
export function backgroundPresentation(tool: ToolRow): BackgroundPresentation | undefined {
  if (tool.status !== 'pending' && tool.status !== 'done') return undefined;
  // A command that outlived its timeout and went on in the background: its card
  // must not read as one that finished.
  if (tool.name === 'bash' || tool.name === 'pwsh') {
    const kept = tool.status === 'done' ? startedJob(tool) : undefined;
    const failed = tool.status === 'done' && !kept ? failedExit(tool) : undefined;
    if (failed != null) return failed === -1 ? { cls: 'error', label: 'tool.failed' }
      : { cls: 'error', label: 'tool.exitCode', params: { code: failed } };
    return kept ? { title: tool.name === 'pwsh' ? 'tool.backgroundPowerShell' : 'tool.backgroundBash',
      detail: `${kept} · ${typeof argsOf(tool)?.command === 'string' ? argsOf(tool)!.command : ''}`.trim(),
      cls: 'neutral', label: 'tool.jobStarted' } : undefined;
  }
  if (!['bash_poll', 'bash_start', 'pwsh_start', 'bash_kill', 'team'].includes(tool.name)) return undefined;
  const args = argsOf(tool);
  if (tool.name === 'bash_poll') {
    const common = { title: 'tool.backgroundPoll' as const, detail: safeJobId(args?.job_id) };
    if (tool.status === 'pending') return { ...common, cls: 'pending', label: 'tool.pollWaiting' };
    // The tool's note about the exit code of a wrapped command follows the status.
    const [output] = (tool.output ?? '').split('\n[execution note: wrapped command status]');
    const status = output.trimEnd().slice(output.trimEnd().lastIndexOf('\n') + 1).trim();
    if (status === 'status: running') return { ...common, cls: 'background', label: 'tool.jobRunning' };
    if (status === 'status: killed') return { ...common, cls: 'warning', label: 'tool.jobStopped' };
    // A shell may have exited while descendants still hold its output pipe.
    const children = /^status: (?:running|exited \(code (-?\d+)\)|killed); what it started is still running and writing here — keep polling, or stop it with bash_kill$/.exec(status);
    if (children) {
      if (children[1] && children[1] !== '0') {
        return { ...common, cls: 'error', label: 'tool.jobFailedWithChildren', params: { code: children[1] } };
      }
      return { ...common, cls: 'background', label: 'tool.jobChildrenRunning' };
    }
    const exited = /^status: exited \(code (-?\d+)\)$/.exec(status);
    if (exited) return { ...common, cls: exited[1] === '0' ? 'success' : 'error', label: 'tool.jobExited', params: { code: exited[1] } };
    return { ...common, cls: 'neutral', label: 'tool.pollReturned' };
  }
  if (tool.name === 'bash_start' || tool.name === 'pwsh_start') {
    const common = { title: tool.name === 'pwsh_start' ? 'tool.backgroundPowerShell' as const : 'tool.backgroundBash' as const,
      detail: typeof args?.command === 'string' ? args.command : undefined };
    if (tool.status === 'pending') return { ...common, cls: 'pending', label: 'tool.jobStarting' };
    const started = startedJob(tool);
    return { ...common, detail: started ? `${started} · ${common.detail ?? ''}`.trim() : common.detail,
      cls: 'neutral', label: started ? 'tool.jobStarted' : 'tool.requestProcessed' };
  }
  if (tool.name === 'bash_kill') {
    return { title: 'tool.backgroundStop', detail: safeJobId(args?.job_id), cls: tool.status === 'pending' ? 'pending' : 'neutral',
      label: tool.status === 'pending' ? 'tool.jobStopping' : 'tool.stopRequestProcessed' };
  }
  if (tool.name === 'team' && tool.status === 'done') {
    const labels = { delegate: 'tool.teamDelegated', tell: 'tool.teamSent', status: 'tool.pollReturned', stop: 'tool.stopRequestProcessed' } as const;
    const action = typeof args?.action === 'string' ? args.action : '';
    if (Object.prototype.hasOwnProperty.call(labels, action)) return { cls: 'neutral', label: labels[action as keyof typeof labels],
      detail: [action, typeof args?.name === 'string' ? args.name : ''].filter(Boolean).join(' · ') };
  }
  return undefined;
}

export interface PollGroups {
  /** Only rows in this projection belong to a group. Call ids can repeat in other turns. */
  byFirst: Map<ToolRow, ToolRow[]>;
  hidden: Set<ToolRow>;
}

function emptyPollJob(tool: ToolRow): string | undefined {
  if (tool.name !== 'bash_poll' || tool.progress?.trim()) return undefined;
  if (tool.status === 'done' ? tool.output?.trim() !== 'status: running'
    : tool.status !== 'pending' || Boolean(tool.output?.trim())) return undefined;
  return safeJobId(argsOf(tool)?.job_id);
}

/** Collapse presentation across adjacent assistant rounds only. The original
 * messages, call ids, result statuses and outputs are retained without mutation. */
export function groupEmptyPolls(messages: readonly { role: string; parts: readonly MsgPart[] }[]): PollGroups {
  const groups: PollGroups = { byFirst: new Map(), hidden: new Set() };
  let streak: ToolRow[] = [];
  let job: string | undefined;
  const flush = () => {
    if (streak.length > 1) {
      groups.byFirst.set(streak[0], streak);
      for (const tool of streak.slice(1)) groups.hidden.add(tool);
    }
    streak = [];
    job = undefined;
  };
  for (const message of messages) {
    if (message.role !== 'assistant') { flush(); continue; }
    for (const part of message.parts) {
      if (part.kind === 'text' && !part.text.trim()) continue;
      const next = part.kind === 'tool' ? emptyPollJob(part.tool) : undefined;
      if (!next || next !== job) flush();
      if (next && part.kind === 'tool') { job = next; streak.push(part.tool); }
    }
  }
  flush();
  return groups;
}
