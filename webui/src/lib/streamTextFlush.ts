// Coalesce streamed assistant text before it reaches the transcript.
//
// Every SSE `text` frame used to call `setMessages`, which re-rendered the turn
// and re-parsed its whole Markdown (see issue #1830). A long reply therefore
// paid a full marked + DOMPurify pass per chunk. A short flush window collapses
// that burst into one update per window.
//
// 50 ms keeps text visibly live (20 updates/s) while cutting the parse count
// far more than a frame-based scheduler would (that still allows 60 passes/s).
export const STREAM_TEXT_FLUSH_MS = 50;

/** Timer seam so tests drive the schedule without real clock waits. */
export interface StreamTextScheduler {
  schedule(callback: () => void, delayMs: number): unknown;
  cancel(handle: unknown): void;
}

const defaultScheduler: StreamTextScheduler = {
  schedule: (callback, delayMs) => setTimeout(callback, delayMs),
  cancel: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
};

/**
 * Accumulates text chunks and hands them to `flush` as one string.
 *
 * Ordering is the caller's job: call `flushNow` before any frame or terminal
 * that must not be overtaken by buffered text (tools, approvals, done, errors).
 */
export class StreamTextBuffer {
  private pending = '';
  private handle: unknown = null;
  private disposed = false;
  private readonly flush: (text: string) => void;
  private readonly intervalMs: number;
  private readonly scheduler: StreamTextScheduler;

  constructor(
    flush: (text: string) => void,
    intervalMs: number = STREAM_TEXT_FLUSH_MS,
    scheduler: StreamTextScheduler = defaultScheduler,
  ) {
    this.flush = flush;
    this.intervalMs = intervalMs;
    this.scheduler = scheduler;
  }

  /** Buffer one chunk. Schedules the next flush on the first chunk of a burst. */
  push(chunk: string): void {
    if (this.disposed || chunk.length === 0) return;
    this.pending += chunk;
    if (this.handle !== null) return;
    this.handle = this.scheduler.schedule(() => {
      this.handle = null;
      this.flushPending();
    }, this.intervalMs);
  }

  /** Write what is buffered now. Safe when nothing is buffered. */
  flushNow(): void {
    if (this.handle !== null) {
      this.scheduler.cancel(this.handle);
      this.handle = null;
    }
    this.flushPending();
  }

  /** Drop buffered text and stop scheduling. Used when the view unmounts. */
  dispose(): void {
    if (this.handle !== null) {
      this.scheduler.cancel(this.handle);
      this.handle = null;
    }
    this.pending = '';
    this.disposed = true;
  }

  private flushPending(): void {
    const text = this.pending;
    this.pending = '';
    if (text.length > 0) this.flush(text);
  }
}
