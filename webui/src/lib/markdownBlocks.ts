import { Lexer } from 'marked';

/** Below this a whole re-render costs less than keeping track of the pieces. */
const MIN_CHUNK = 2000;

/**
 * Cuts a long document between its top-level blocks into pieces that render on
 * their own, joining back to the same page.
 *
 * A reply grows at its end, so every piece but the last keeps its exact text
 * from one update to the next: the caller can reuse what it already parsed and
 * sanitized, and the browser keeps those nodes (and any selection in them).
 *
 * Some documents only make sense whole, and come back as one piece: a link
 * definition applies to text anywhere, and raw HTML may open an element that a
 * later block closes.
 */
export function splitMarkdown(content: string): string[] {
  if (content.length < MIN_CHUNK * 2) return [content];
  const lexer = new Lexer();
  // Blocks only: inline text is read when its piece is rendered.
  const tokens = lexer.blockTokens(content.replace(/\r\n|\r/g, '\n'), []);
  if (Object.keys(lexer.tokens.links).length > 0 || tokens.some(token => token.type === 'html')) return [content];
  const pieces: string[] = [];
  let piece = '';
  for (const token of tokens) {
    piece += token.raw;
    if (piece.length >= MIN_CHUNK) { pieces.push(piece); piece = ''; }
  }
  if (piece.trim()) pieces.push(piece);
  return pieces.length > 1 ? pieces : [content];
}
