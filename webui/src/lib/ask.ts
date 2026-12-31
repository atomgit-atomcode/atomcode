/** A yes/no question asked from code that is not a component's render. */
export interface Question { title: string; body: string; confirmLabel: string; cancelLabel: string }
type Pending = Question & { answer: (yes: boolean) => void };

let pending: Pending | null = null;
let host: ((question: Pending | null) => void) | null = null;

/** Resolves `false` when it is dismissed, or replaced by a newer question. */
export function ask(question: Question): Promise<boolean> {
  pending?.answer(false);
  return new Promise(resolve => {
    const mine: Pending = { ...question, answer(yes) {
      if (pending === mine) { pending = null; host?.(null); }
      resolve(yes);
    } };
    pending = mine;
    // With nothing on the page to ask in, the safe answer is no.
    if (host) host(mine); else mine.answer(false);
  });
}

export function hostQuestions(next: (question: Pending | null) => void): () => void {
  host = next;
  return () => { if (host === next) { host = null; pending?.answer(false); } };
}
