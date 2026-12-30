import { StreamTextFlush, STREAM_TEXT_WINDOW_MS, type StreamTextClock } from './streamTextFlush.ts';
import type { MsgPart } from './toolRows.ts';
import { isDuplicateTrailingNotice } from './notices.ts';

// A live subscription can survive a rejected navigation. Only an actual
// replacement (controller or snapshot) invalidates its display ownership.
type Generation = number | AbortSignal | undefined;

interface Reply {
  id: string;
  generation: Generation;
  buffer: StreamTextFlush;
  errors: Set<string>;
}

/** One timer per assistant placeholder. The /chat session generation survives
 * canonical id assignment but changes even on A → B → A. */
export class ReplyStream {
  private active?: Reply;
  private serial = 0;
  get revision() { return this.serial; }
  private generation: () => Generation;
  private emit: (id: string, text: string) => void;
  private clock?: StreamTextClock;

  constructor(generation: () => Generation, emit: (id: string, text: string) => void, clock?: StreamTextClock) {
    this.generation = generation;
    this.emit = emit;
    this.clock = clock;
  }

  get current() {
    return this.active?.generation === this.generation() ? this.active : undefined;
  }

  start(id: string): Reply {
    this.finish();
    this.serial++;
    const reply: Reply = {
      id, generation: this.generation(), errors: new Set(),
      buffer: new StreamTextFlush(text => {
        if (this.current === reply) this.emit(id, text);
      }, STREAM_TEXT_WINDOW_MS, this.clock),
    };
    this.active = reply;
    return reply;
  }

  flush() { this.current?.buffer.flush(); }
  push(text: string) { this.current?.buffer.push(text); }

  /** A late /chat finally can retire only the stream it opened. */
  finish(reply = this.active) {
    if (!reply || reply !== this.active) return;
    reply.buffer.flush();
    this.active = undefined;
  }

  discard() {
    this.active?.buffer.discard();
    this.active = undefined;
  }
}

interface ReplyMessage {
  role: 'user' | 'assistant' | 'system';
  replyId?: string;
  pendingSteerId?: string;
  chatRequestId?: string;
  parts: MsgPart[];
  ts?: number;
}

/** A rejected steer returns its input to the composer. Output observed on the
 * live subscription still belongs to the running turn, including a diagnostic
 * delivered before the HTTP rejection. Keep its target while it can stream. */
export function withoutPendingInputs<T extends ReplyMessage>(
  messages: T[], pending: ReadonlySet<string>, continuingId?: string,
): T[] {
  return messages.flatMap(message => {
    if (!message.pendingSteerId || !pending.has(message.pendingSteerId)) return [message];
    if (message.role === 'assistant' && (message.parts.length || (continuingId && message.replyId === continuingId))) {
      return [{ ...message, pendingSteerId: undefined }];
    }
    return [];
  });
}

/** A message the model never had, and the empty reply waiting under it. What a
 * reply already says (a warning) stays. */
export function withoutSend<T extends ReplyMessage>(messages: T[], id: string): T[] {
  return messages.filter(message => (message.pendingSteerId !== id && message.chatRequestId !== id)
    || (message.role === 'assistant' && message.parts.length > 0));
}

export function appendReplyText<T extends ReplyMessage>(messages: T[], id: string, text: string): T[] {
  const last = messages[messages.length - 1];
  if (last?.role !== 'assistant' || last.replyId !== id) return messages;
  const parts = last.parts.slice();
  const tail = parts[parts.length - 1];
  if (tail?.kind === 'text') parts[parts.length - 1] = { kind: 'text', text: tail.text + text };
  else parts.push({ kind: 'text', text });
  return [...messages.slice(0, -1), { ...last, parts }];
}

type NoticePart = Extract<MsgPart, { kind: 'notice' }>;

/** Keep diagnostics separate from Markdown. Remember causes across timeline
 * splits, even if the segment containing the first error has been archived. */
export function replyNotice(reply: Reply | undefined, notice: NoticePart) {
  const cause = (notice.reason ?? (notice.tone === 'error' ? notice.text : undefined))?.trim();
  if (cause && reply?.errors.has(cause)) return;
  const id = reply?.id;
  return (messages: ReplyMessage[]): ReplyMessage[] => {
    if (cause && reply?.errors.has(cause)) return messages;
    const remember = () => {
      if (cause && reply && notice.tone === 'error') reply.errors.add(cause);
    };
    const last = messages[messages.length - 1];
    if (!id || last?.role !== 'assistant' || last.replyId !== id) {
      if (isDuplicateTrailingNotice(messages, notice.text, false, cause)) return messages;
      remember();
      return [...messages, { role: 'system', parts: [notice], ts: Date.now() }];
    }
    const tail = last.parts[last.parts.length - 1];
    // A terminal may explain the same cause just shown as a warning.
    const tailCause = tail?.kind === 'notice'
      ? (tail.reason ?? (tail.tone === 'error' || tail.tone === 'warning' ? tail.text : undefined))?.trim()
      : undefined;
    const replace = cause && tailCause === cause;
    const parts = replace ? last.parts.slice(0, -1) : last.parts;
    remember();
    return [...messages.slice(0, -1), { ...last, parts: [...parts, notice] }];
  };
}
