import { languageOf } from './highlightCode.ts';

export interface DiffLine {
  kind: 'header' | 'hunk' | 'added' | 'removed' | 'context';
  /** The line as Git wrote it, with its leading mark. */
  text: string;
  /** Its number in the new file, or in the old one for a removed line. */
  line?: number;
  /** Language of the file this line belongs to. */
  language: string;
}

/** Split a unified diff into lines that know what they are. A hunk's own counts
 *  decide where it ends, so a removed `-- x` is not taken for a file header. */
export function parseDiff(diff: string): DiffLine[] {
  const lines = diff.split('\n');
  if (lines[lines.length - 1] === '') lines.pop();
  let language = '';
  let oldLine = 0, newLine = 0, oldLeft = 0, newLeft = 0;
  return lines.map(text => {
    if (oldLeft > 0 || newLeft > 0) {
      if (text[0] === '+') { newLeft--; return { kind: 'added', text, line: newLine++, language }; }
      if (text[0] === '-') { oldLeft--; return { kind: 'removed', text, line: oldLine++, language }; }
      // An empty context line may arrive without its leading space.
      if (text[0] === ' ' || text === '') { oldLeft--; newLeft--; oldLine++; return { kind: 'context', text, line: newLine++, language }; }
    }
    const hunk = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(text);
    if (hunk) {
      oldLine = Number(hunk[1]); oldLeft = Number(hunk[2] ?? 1);
      newLine = Number(hunk[3]); newLeft = Number(hunk[4] ?? 1);
      return { kind: 'hunk', text, language };
    }
    const file = /^(?:\+\+\+|---) (?!\/dev\/null)"?(?:[ab]\/)?(.*?)"?\t?$/.exec(text);
    if (file) language = languageOf(file[1]);
    return { kind: 'header', text, language };
  });
}
