import type { MsgPart, ToolRow } from './toolRows.ts';
import { joinedMessages, selfStartedTurns } from './turnBoundary.ts';

export interface WebSource {
  url: string;
  title: string;
}

export type WebSourceUpdate =
  | { kind: 'search'; sources: WebSource[] }
  | { kind: 'fetched'; url: string }
  | { kind: 'missing'; urls: string[] };

function sourceUrl(value: string): string | undefined {
  const url = value.trim();
  if (!/^https?:\/\/[^/?#]+/u.test(url) || new TextEncoder().encode(url).length > 2048
    || /[\p{Cc}\s<>"\\]/u.test(url)) return;
  try {
    const parsed = new URL(url);
    if (parsed.username || parsed.password || url.split(/[/?#]/u)[2].includes('@')) return;
    return url;
  } catch {
    return;
  }
}

export function webSourceUpdate(name: string, args: string, output: string, success: boolean): WebSourceUpdate | undefined {
  if (name === 'web_fetch') {
    const firstLine = output.split(/\r?\n/u, 1)[0];
    if (success) {
      const url = sourceUrl(/^Content from (.+):$/u.exec(firstLine)?.[1] ?? '');
      return url ? { kind: 'fetched', url } : undefined;
    }
    const url = sourceUrl(/^web_fetch: HTTP 404(?: [^ ]+)*? from (.+)$/u.exec(firstLine)?.[1] ?? '');
    if (!url) return;
    const urls = [url];
    try {
      const requested = JSON.parse(args)?.url;
      const original = typeof requested === 'string' ? sourceUrl(requested) : undefined;
      if (original && original !== url) urls.push(original);
    } catch {
      // The response still identifies the missing URL.
    }
    return { kind: 'missing', urls };
  }
  if (name !== 'web_search' || !success) return;
  const sources: WebSource[] = [];
  const numbered = output.startsWith('Search results for ');
  let previous = '';
  for (const line of output.split(/\r?\n/u)) {
    const numberedTitle = numbered && line.startsWith('   ') ? /^\d+\. (.*)$/u.exec(previous)?.[1] : undefined;
    const url = line.startsWith('URL: ') ? sourceUrl(line.slice(5))
      : numberedTitle !== undefined ? sourceUrl(line) : undefined;
    if (url) {
      const title = (numberedTitle ?? /^Title: (.*)$/u.exec(previous)?.[1] ?? '').trim();
      // Search backends may repeat the URL in place of a missing title.
      const label = title === url ? '' : title.replace(/\p{Cc}/gu, '');
      sources.push({ url, title: Array.from(label).slice(0, 160).join('') });
    }
    previous = line;
  }
  return sources.length ? { kind: 'search', sources } : undefined;
}

const updatesByTool = new WeakMap<ToolRow, WebSourceUpdate | undefined>();

export function webSourceUpdates(parts: readonly MsgPart[]): WebSourceUpdate[] {
  return parts.flatMap(part => {
    if (part.kind !== 'tool' || !['done', 'error'].includes(part.tool.status)) return [];
    const tool = part.tool;
    if (!updatesByTool.has(tool)) {
      updatesByTool.set(tool, tool.webSource ?? webSourceUpdate(tool.name, tool.args, tool.output ?? '', tool.status === 'done'));
    }
    const update = updatesByTool.get(tool);
    return update ? [update] : [];
  });
}

interface SourceMessage {
  role: string;
  replyId?: string;
  selfStarted?: boolean;
  ts?: number;
  parts: MsgPart[];
  archiveWebSources?: WebSourceUpdate[];
}

/** Include intermediate rounds, even when the transcript folds or archives them. */
export function webSourcesByTurnEnd(messages: readonly SourceMessage[]): Map<number, WebSource[]> {
  const result = new Map<number, WebSource[]>();
  const sources = new Map<string, WebSource>();
  const missing = new Set<string>();
  let lastAssistant = -1;
  function flush() {
    if (lastAssistant >= 0 && sources.size) result.set(lastAssistant, [...sources.values()]);
    sources.clear();
    missing.clear();
    lastAssistant = -1;
  }
  const selfStarted = selfStartedTurns(messages), joined = joinedMessages(messages);
  messages.forEach((message, index) => {
    if ((message.role === 'user' && !joined.has(index)) || selfStarted.has(index)) flush();
    if (message.role !== 'assistant') return;
    lastAssistant = index;
    for (const update of message.archiveWebSources ?? webSourceUpdates(message.parts)) {
      if (update.kind === 'missing') {
        for (const url of update.urls) {
          missing.add(url);
          sources.delete(url);
        }
      } else if (update.kind === 'fetched') {
        missing.delete(update.url);
        if (!sources.has(update.url)) sources.set(update.url, { url: update.url, title: '' });
      } else {
        for (const source of update.sources) {
          const existing = sources.get(source.url);
          if (!missing.has(source.url) && (!existing || (!existing.title && source.title))) {
            sources.set(source.url, source);
          }
        }
      }
    }
  });
  flush();
  return result;
}

export function visibleWebSources(sources: readonly WebSource[], reply: string): WebSource[] {
  return sources.filter(({ url }) => {
    for (let i = reply.indexOf(url); i >= 0; i = reply.indexOf(url, i + url.length)) {
      const next = reply[i + url.length];
      if (!next || /[\s)\]>"`]/u.test(next)) return false;
    }
    return true;
  }).slice(0, 12);
}
