export type ApprovalMode = 'build' | 'plan' | 'bypass' | 'accept_edits';

export interface ApprovalModeState {
  confirmedMode: ApprovalMode;
  displayMode: ApprovalMode;
  pendingMode?: ApprovalMode;
}

export function initModeState(mode: ApprovalMode): ApprovalModeState {
  return {
    confirmedMode: mode,
    displayMode: mode,
  };
}

export function beginModeSwitch(
  state: ApprovalModeState,
  requested: ApprovalMode,
): ApprovalModeState {
  if (state.pendingMode || requested === state.displayMode) return state;
  return {
    confirmedMode: state.confirmedMode,
    displayMode: requested,
    pendingMode: requested,
  };
}

export function completeModeSwitch(
  state: ApprovalModeState,
  confirmed: ApprovalMode,
): ApprovalModeState {
  if (!state.pendingMode) return state;
  return {
    confirmedMode: confirmed,
    displayMode: confirmed,
  };
}

export function failModeSwitch(state: ApprovalModeState): ApprovalModeState {
  if (!state.pendingMode) return state;
  return {
    confirmedMode: state.confirmedMode,
    displayMode: state.confirmedMode,
  };
}

/**
 * Freeze the approval mode for a queued prompt only when it is authoritative.
 * A pending selection is merely optimistic UI state; returning undefined lets
 * queue draining use the daemon-confirmed (or rolled-back) mode at that time.
 */
export function modeForQueuedPrompt(state: ApprovalModeState): ApprovalMode | undefined {
  return state.pendingMode ? undefined : state.confirmedMode;
}

/** One page view owns both the startup read and any pending change. Re-entering
 * the same id creates a new view. A new selection also supersedes a late GET. */
export class ModeRequests {
  private revision = 0;

  invalidate() {
    this.revision++;
  }

  async load(read: () => Promise<ApprovalMode>, accept: (mode: ApprovalMode) => void) {
    const revision = ++this.revision;
    const mode = await read();
    if (revision === this.revision) accept(mode);
  }

  async change<T extends { mode: ApprovalMode }>(
    current: () => boolean,
    effort: () => Promise<string | null>,
    post: (beforeEffort: string | null) => Promise<T>,
    accept: (result: T, beforeEffort: string | null) => void,
    reject: (reason: unknown) => void,
  ) {
    const revision = ++this.revision;
    const valid = () => revision === this.revision && current();
    try {
      const beforeEffort = await effort();
      if (!valid()) return;
      const result = await post(beforeEffort);
      if (valid()) accept(result, beforeEffort);
    } catch (error) {
      if (valid()) reject(error);
    }
  }
}
