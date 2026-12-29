export interface TextSelection {
  start: number;
  end: number;
}

/**
 * Run the browser's own cut, copy or paste on the composer, as the keyboard
 * shortcut would. The page keeps the text when the clipboard refuses a cut, the
 * edit can be undone, and a paste arrives as a `paste` event with its files —
 * `navigator.clipboard.read()` never offers the files copied in a file manager.
 *
 * False when the host does not let the page run the command.
 */
export function runEditCommand(
  doc: Pick<Document, 'execCommand'>,
  input: Pick<HTMLTextAreaElement, 'focus' | 'setSelectionRange'> | null,
  selection: TextSelection | null,
  command: 'cut' | 'copy' | 'paste',
): boolean {
  if (!input) return false;
  input.focus();
  if (selection) input.setSelectionRange(selection.start, selection.end);
  try {
    return doc.execCommand(command);
  } catch {
    return false;
  }
}

/** The keys of "paste text only" as this machine's keyboard names them. */
export function pasteTextOnlyKeys(userAgent: string): string {
  return /Mac/i.test(userAgent) ? '⇧⌘V' : 'Ctrl+Shift+V';
}
