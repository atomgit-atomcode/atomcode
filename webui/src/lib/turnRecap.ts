/** How long the page has to have been out of sight, with nothing running, before
 *  the conversation is recapped: counted from the later of the two. */
export const RECAP_AWAY_MS = 180_000;
/** How many times a person has to have spoken before there is a thread to lose. */
export const RECAP_PROMPTS = 3;

export interface RecapClock {
  set(run: () => void, ms: number): unknown;
  clear(timer: unknown): void;
}

/** Decides when a finished turn is recapped by itself: once, and only after the
 *  person has been away for a while. A page in sight asks for nothing — what was
 *  said is there to be read. */
export class RecapWait {
  private due?: () => void;
  private timer: unknown;
  private hidden: () => boolean;
  private clock: RecapClock;

  constructor(hidden: () => boolean, clock: RecapClock = {
    set: (run, ms) => setTimeout(run, ms),
    clear: (timer) => clearTimeout(timer as ReturnType<typeof setTimeout>),
  }) {
    this.hidden = hidden;
    this.clock = clock;
  }

  /** A turn ended; `ask` sends for its recap. Nothing to ask for: a turn that
   *  gets none, which also puts down the one before it. */
  turnEnded(ask?: () => void): void {
    this.back();
    this.due = ask;
    this.left();
  }

  /** The page went out of sight. */
  left(): void {
    if (!this.due || !this.hidden()) return;
    this.back();
    this.timer = this.clock.set(() => {
      const ask = this.due;
      this.due = undefined;
      this.timer = undefined;
      ask?.();
    }, RECAP_AWAY_MS);
  }

  /** The page is in sight again: a wait that is not over is called off. */
  back(): void {
    if (this.timer === undefined) return;
    this.clock.clear(this.timer);
    this.timer = undefined;
  }
}
