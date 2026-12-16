import {sessionReferenceTokens, type SessionReferenceToken} from './sessionReferences.ts';

// Text can survive navigation in the native editor. Once two sessions have
// contributed to a nonempty draft, neither session's plugins may read it.
export interface ComposerDraft {
  text: string;
  revision: number;
  owner: string | null;
  references: (SessionReferenceToken & {occurrenceId:number})[];
  nextOccurrenceId: number;
}

export function emptyComposerDraft(owner: string | null): ComposerDraft {
  return {text:'', owner, revision:0, references:[], nextOccurrenceId:1};
}

export function editComposerDraft(previous: ComposerDraft, session: string | null, text: string, caretAfter?: number): ComposerDraft {
  if (previous.text === text) return previous;
  const owner = !previous.text || !text || previous.owner === session ? session : null;
  const tokens = text.includes('@[') ? sessionReferenceTokens(text) : [];
  let nextOccurrenceId = previous.nextOccurrenceId;
  const preserved = new Map<number,number>();
  if (tokens.length && previous.references.length) {
    // Find the untouched prefix and suffix in textarea (UTF-16) coordinates.
    // The caret disambiguates insertion/deletion among identical neighbours.
    const before = previous.text;
    const commonLimit = Math.min(before.length, text.length);
    let suffix = 0;
    const afterCaret = caretAfter === undefined ? 0 : Math.min(commonLimit, text.length - caretAfter);
    while (suffix < afterCaret && before[before.length - 1 - suffix] === text[text.length - 1 - suffix]) suffix++;
    let prefix = 0;
    const prefixLimit = Math.min(commonLimit - suffix, caretAfter ?? commonLimit);
    while (prefix < prefixLimit && before[prefix] === text[prefix]) prefix++;
    while (suffix < commonLimit - prefix &&
      before[before.length - 1 - suffix] === text[text.length - 1 - suffix]) suffix++;
    for (const old of previous.references) {
      if (old.end <= prefix) preserved.set(old.start, old.occurrenceId);
      else if (old.start >= before.length - suffix)
        preserved.set(old.start + text.length - before.length, old.occurrenceId);
    }
  }
  const references = tokens.map(token => ({...token, occurrenceId:preserved.get(token.start) ?? nextOccurrenceId++}));
  return {text, owner, revision:previous.revision + 1, references, nextOccurrenceId};
}

export interface DraftAttachment<T> {
  value: T;
  id: string;
  owner: string | null;
}

export function draftAttachments<T>(values: readonly T[], owner: string | null): DraftAttachment<T>[] {
  return values.map(value => ({
    value, owner,
    id:Array.from(crypto.getRandomValues(new Uint32Array(4)), n => n.toString(16).padStart(8, '0')).join(''),
  }));
}

// A partial list would misrepresent the editor. Withhold the whole zone
// until all remaining attachments belong to the session receiving it.
export function sessionAttachmentIds<T>(entries: readonly DraftAttachment<T>[], session: string): string[] | null {
  return entries.every(entry => entry.owner === session) ? entries.map(entry => entry.id) : null;
}
