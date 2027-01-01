import { ChatMessage } from '../state/types';

export interface DisplayTurn {
  key: string;
  user?: ChatMessage;
  assistants: ChatMessage[];
  errors: ChatMessage[];
}

export type DisplayItem =
  | { kind: 'turn'; turn: DisplayTurn }
  | { kind: 'message'; message: ChatMessage };

function turnKey(turnId: string): string {
  return `turn-${turnId}`;
}

/**
 * Group messages into Q&A turns strictly by their explicit `turnId`.
 *
 * A turn's assistants are the only messages folded together, so a later turn
 * (or a standalone assistant notice with its own turn id) can never move an
 * earlier turn's answer into its process fold.
 */
export function groupDisplayTurns(messages: ChatMessage[]): DisplayItem[] {
  const items: DisplayItem[] = [];
  const turns = new Map<string, DisplayTurn>();
  let current: DisplayTurn | null = null;

  const openTurn = (key: string, user?: ChatMessage): DisplayTurn => {
    let turn = turns.get(key);
    if (!turn) {
      turn = { key, user, assistants: [], errors: [] };
      turns.set(key, turn);
      items.push({ kind: 'turn', turn });
    } else if (user && !turn.user) {
      turn.user = user;
    }
    current = turn;
    return turn;
  };

  for (const message of messages) {
    if (message.role === 'user') {
      const key = turnKey(message.turnId ?? message.id);
      // A second real user message always opens a new turn even if an older
      // message reused the id; turns are keyed by that user message's id.
      if (turns.has(key) && turns.get(key)?.user) {
        const freshKey = turnKey(`${message.id}-${items.length}`);
        turns.set(key, openTurn(freshKey, message));
      } else {
        openTurn(key, message);
      }
      continue;
    }

    if (message.role === 'assistant' || message.role === 'error') {
      const explicitKey = message.turnId ? turnKey(message.turnId) : undefined;
      let turn: DisplayTurn | null;
      if (explicitKey) {
        turn = turns.get(explicitKey) ?? null;
        if (!turn) turn = openTurn(explicitKey);
      } else if (current) {
        turn = current;
      } else {
        if (message.role === 'error') {
          items.push({ kind: 'message', message });
          continue;
        }
        turn = openTurn(turnKey(message.id));
      }
      if (message.role === 'assistant') turn.assistants.push(message);
      else turn.errors.push(message);
      continue;
    }

    items.push({ kind: 'message', message });
  }

  return items;
}
