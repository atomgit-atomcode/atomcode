/** Coalesce streaming reply fragments into one transcript update per window.
 *
 * `Chat.tsx` appends every SSE `text` fragment to the last assistant message,
 * which re-renders that message, and `Markdown` re-parses AND re-sanitizes the
 * whole reply on each render. The fragment rate is the model's, so a long reply
 * pays one full parse per fragment for text that grew by a few characters.
 *
 * Buffering here decouples the two: at most one update per `windowMs`, so the
 * transcript commits settle to a fixed rate (default 50 ms ⇒ ≤ 20/s) however
 * fine-grained the stream is.
 *
 * Ordering and ownership stay the caller's:
 * - `flush()` before anything that must land after the buffered text (tool row,
 *   approval card, terminal event) — the caller's loop does this for every
 *   non-text event;
 * - `discard()` when the destination changes (session switch, unmount, abort),
 *   so buffered text can never be appended to another session's transcript.
 * Never time a window on a fragment count instead: the point is that cost stops
 * following the model's chunking. */

export const STREAM_TEXT_WINDOW_MS = 50;

/** Timer seam so the window can be exercised without real waiting. */
export type StreamTextClock = {
  set: (callback: () => void, ms: number) => unknown;
  clear: (handle: unknown) => void;
};

const systemClock: StreamTextClock = {
  set: (callback, ms) => globalThis.setTimeout(callback, ms),
  clear: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof globalThis.setTimeout>),
};

export class StreamTextFlush {
  private pending = '';
  private handle: unknown = null;
  private readonly emit: (text: string) => void;
  private readonly windowMs: number;
  private readonly clock: StreamTextClock;

  constructor(
    emit: (text: string) => void,
    windowMs = STREAM_TEXT_WINDOW_MS,
    clock: StreamTextClock = systemClock,
  ) {
    this.emit = emit;
    this.windowMs = windowMs;
    this.clock = clock;
  }

  /** Buffer one fragment, arming the window on the first one. */
  push(text: string) {
    if (!text) return;
    this.pending += text;
    if (this.handle !== null) return;
    this.handle = this.clock.set(() => {
      this.handle = null;
      this.emitPending();
    }, this.windowMs);
  }

  /** Commit what is buffered now (synchronously) and disarm the window. */
  flush() {
    this.cancel();
    this.emitPending();
  }

  /** Throw the buffer away — the transcript it was headed for is gone. */
  discard() {
    this.cancel();
    this.pending = '';
  }

  /** Text waiting for the next commit (empty when nothing is buffered). */
  get buffered() {
    return this.pending;
  }

  private cancel() {
    if (this.handle === null) return;
    this.clock.clear(this.handle);
    this.handle = null;
  }

  private emitPending() {
    if (!this.pending) return;
    const text = this.pending;
    this.pending = '';
    this.emit(text);
  }
}
