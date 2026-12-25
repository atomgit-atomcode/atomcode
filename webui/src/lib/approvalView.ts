import { toolKind } from './toolRuns.ts';

export type ApprovalPart =
  | { kind: 'command'; text: string }
  | { kind: 'file'; path: string }
  | { kind: 'change'; lines: { mark: '+' | '-' | ' '; text: string }[] }
  | { kind: 'field'; name: string; value: string };

/** Characters that would make a command read differently from what runs:
 *  controls (a carriage return included), blanks of no width and direction
 *  marks are spelled out. */
export function visibleText(text: string): string {
  return text.replace(/[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u00ad\u034f\u061c\u115f\u1160\u17b4\u17b5\u180b-\u180e\u200b-\u200f\u2028-\u202e\u2060-\u206f\u3164\ufeff\uffa0\u{e0000}-\u{e007f}]/gu,
    char => `\\u{${char.codePointAt(0)!.toString(16).padStart(4, '0')}}`);
}

/** Old and new text as one change; the lines both begin and end with stay plain. */
function change(before: string, after: string): ApprovalPart {
  // Windows line ends on both sides are not part of the change; a difference in them is.
  const ends = (text: string) => /\r\n/.test(text) && !/(^|[^\r])\n/.test(text);
  const plainEnds = (ends(before) || !before.includes('\n')) && (ends(after) || !after.includes('\n'));
  const lines = (text: string) => text === '' ? [] : visibleText(plainEnds ? text.replace(/\r\n/g, '\n') : text).split('\n');
  const a = lines(before);
  const b = lines(after);
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  let tail = 0;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const plain = (text: string) => ({ mark: ' ' as const, text });
  return { kind: 'change', lines: [
    ...a.slice(0, head).map(plain),
    ...a.slice(head, a.length - tail).map(text => ({ mark: '-' as const, text })),
    ...b.slice(head, b.length - tail).map(text => ({ mark: '+' as const, text })),
    ...a.slice(a.length - tail).map(plain),
  ] };
}

/** On one line while that is easy to read. */
function written(value: unknown): string {
  const line = JSON.stringify(value);
  return line.length <= 60 ? line : JSON.stringify(value, null, 2);
}

/** What a tool call would do, laid out to be judged. Every argument appears:
 *  the ones a tool is known for first and in their own form, the rest by name. */
export function approvalParts(tool: string, args: unknown): ApprovalPart[] {
  let value = args;
  if (typeof value === 'string') {
    try { value = JSON.parse(value); } catch { /* shown as it came */ }
  }
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    const text = typeof value === 'string' ? value : JSON.stringify(value, null, 2);
    return text ? [{ kind: 'field', name: '', value: visibleText(text) }] : [];
  }
  const rest = { ...value as Record<string, unknown> };
  const parts: ApprovalPart[] = [];
  const kind = toolKind(tool);
  if (kind === 'run' && typeof rest.command === 'string') {
    parts.push({ kind: 'command', text: visibleText(rest.command) });
    delete rest.command;
  }
  if (kind === 'edit' && typeof rest.file_path === 'string') {
    parts.push({ kind: 'file', path: visibleText(rest.file_path) });
    delete rest.file_path;
  }
  for (const [before, after] of [['old_string', 'new_string'], ['search', 'replace']]) {
    if (kind !== 'edit' || typeof rest[before] !== 'string' || typeof rest[after] !== 'string') continue;
    parts.push(change(rest[before] as string, rest[after] as string));
    delete rest[before];
    delete rest[after];
  }
  for (const [name, item] of Object.entries(rest)) {
    parts.push({ kind: 'field', name: visibleText(name), value: visibleText(typeof item === 'string' ? item : written(item)) });
  }
  return parts;
}
