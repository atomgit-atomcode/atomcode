interface GoalState { control_id?: string; round?: number; condition?: string; active: boolean }
interface RoundMessage { role: string; parts: readonly unknown[] }

/** What a starting turn adds to the conversation when the goal opened it itself.
 *
 * Nobody typed that turn, so no `user` event announces it: without this its
 * reply has nowhere to go in an empty conversation, and runs on from the
 * previous reply in any other. `opened` is the round already on screen. */
export function goalRoundOpening(goal: GoalState | null, opened: string | null, messages: readonly RoundMessage[]): {
  round: string; prompt?: string;
} | null {
  if (!goal?.active || !goal.control_id) return null;
  const round = goalRoundKey(goal);
  if (round === opened) return null;
  const last = messages[messages.length - 1];
  // A message sent meanwhile opened this turn, and its reply is waiting.
  if (last && (last.role === 'user' || last.role === 'assistant' && last.parts.length === 0)) return null;
  return { round, prompt: goal.round ? undefined : goal.condition };
}

export function goalRoundKey(goal: GoalState): string { return `${goal.control_id}:${goal.round ?? 0}`; }
