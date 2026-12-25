import { useMemo } from 'preact/hooks';
import { highlightCode, highlightLines, languageOf, MAX_HIGHLIGHT, type Token } from '../lib/highlightCode';
import { parseDiff } from '../lib/diffLines';

const draw = (tokens: Token[]) => tokens.map(({ kind, text }, index) =>
  kind === 'plain' ? text : <span key={index} class={`hl-${kind}`}>{text}</span>);

/** A file with numbered, coloured lines. The numbers are drawn by the
 *  stylesheet, so copying a selection copies the source alone. */
export function CodeLines({ text, path }: { text: string; path: string }) {
  // One element per line is only worth it for a file somebody reads through.
  const lines = useMemo(() => text.length > MAX_HIGHLIGHT * 4 ? null
    : highlightLines(text.replace(/\n$/, ''), languageOf(path)), [text, path]);
  if (!lines) return <pre tabIndex={0}>{text}</pre>;
  return <pre class="code-lines" tabIndex={0}>
    {lines.map((tokens, index) => <span class="code-line" key={index}>{draw(tokens)}{'\n'}</span>)}
  </pre>;
}

/** A unified diff: coloured by what changed, numbered by the file's own lines. */
export function DiffLines({ text, label, busy }: { text: string; label: string; busy?: boolean }) {
  const lines = useMemo(() => parseDiff(text), [text]);
  const colored = text.length <= MAX_HIGHLIGHT * 2;
  return <pre class="workbench-diff" aria-label={label} aria-busy={busy} tabIndex={0}>
    {lines.map(({ kind, text: line, line: number, language }, index) => {
      const code = colored && (kind === 'added' || kind === 'removed' || kind === 'context');
      return <span key={index} class={`diff-${kind}`} data-line={number}>
        {code && line ? <>{line[0]}{draw(highlightCode(line.slice(1), language))}</> : line}{'\n'}
      </span>;
    })}
  </pre>;
}
