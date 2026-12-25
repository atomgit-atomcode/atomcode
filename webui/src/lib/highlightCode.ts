/**
 * Colours for code shown in a reply or a file. One small scanner over comments,
 * strings, numbers and keywords: enough to read by, with no grammar to ship.
 * It only ever splits the text, so what is shown is always exactly the source.
 */
export type TokenKind = 'comment' | 'string' | 'number' | 'keyword' | 'plain';
export interface Token { kind: TokenKind; text: string }

const C_LIKE = 'break case catch class const continue default do else enum export extends false finally for function if implements import in instanceof interface let new null return static super switch this throw true try type typeof undefined var void while async await yield as from of private protected public readonly abstract namespace package go func chan defer range struct map select fallthrough goto fn impl mut pub use mod crate self Self match loop move ref trait where unsafe dyn int long short char float double bool boolean unsigned signed sizeof union extern inline virtual override template typename using string final native val fun object when is';
const PYTHON = 'and as assert async await break class continue def del elif else except False finally for from global if import in is lambda None nonlocal not or pass raise return True try while with yield match case self';
const SHELL = 'if then else elif fi for while until do done case esac function in return exit export local readonly set unset source echo cd sudo';
const SQL = 'select from where insert into values update set delete create table alter drop index view join left right inner outer on as and or not null primary key foreign references group by order having limit offset distinct union all exists between like is in case when then else end begin commit rollback default unique constraint';
const words = (list: string) => new Set(list.split(' '));

interface Grammar { keywords: Set<string>; line: string[]; block: boolean; hash?: boolean; css?: boolean; markup?: boolean; insensitive?: boolean; triple?: boolean }
const cLike: Grammar = { keywords: words(C_LIKE), line: ['//'], block: true };
const python: Grammar = { keywords: words(PYTHON), line: ['#'], block: false, triple: true };
const shell: Grammar = { keywords: words(SHELL), line: ['#'], block: false, hash: true };
const data: Grammar = { keywords: words('true false null yes no on off'), line: ['#'], block: false, hash: true };
const css: Grammar = { keywords: new Set(), line: [], block: true, css: true };
const markup: Grammar = { keywords: new Set(), line: [], block: false, markup: true };
const sql: Grammar = { keywords: words(SQL), line: ['--'], block: true, insensitive: true };

const GRAMMARS: Record<string, Grammar> = {};
for (const [grammar, names] of [
  [cLike, 'js jsx ts tsx mjs cjs mts cts javascript typescript java c h cc cpp cxx hpp cs csharp go golang rs rust kt kotlin kts swift scala dart php proto json json5 jsonc'],
  [python, 'py python rb ruby'],
  [shell, 'sh bash zsh shell console dockerfile makefile mk'],
  [data, 'yaml yml toml ini conf env properties'],
  [css, 'css scss less'],
  [markup, 'html htm xml svg vue svelte'],
  [sql, 'sql'],
] as [Grammar, string][]) for (const name of names.split(' ')) GRAMMARS[name] = grammar;

/** Colouring runs again as a reply streams in; past this it is not worth it. */
export const MAX_HIGHLIGHT = 60_000;

/** The language of a file, by its name. */
export function languageOf(path: string): string {
  const name = path.slice(Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\')) + 1).toLowerCase();
  if (name === 'dockerfile' || name === 'makefile') return name;
  return name.includes('.') ? name.slice(name.lastIndexOf('.') + 1) : '';
}

const WORD = /[\p{L}_$][\p{L}\p{N}_$]*/uy;
const CSS_WORD = /--?[\p{L}_][\p{L}\p{N}_-]*|[\p{L}_][\p{L}\p{N}_-]*/uy;
const NUMBER = /(?:0[xX][\da-fA-F_]+|0[bB][01_]+|\d[\d_]*(?:\.\d+)?(?:[eE][+-]?\d+)?)[a-zA-Z%]*/y;
const COLOR = /#[\da-fA-F]{3,8}\b/y;
const RUST_CHAR = /'(?:\\[^']+|[^'\\])'/uy;
const TAG = /<\/?[A-Za-z][\w:.-]*/y;

export function highlightCode(code: string, language: string): Token[] {
  const grammar = Object.prototype.hasOwnProperty.call(GRAMMARS, language.toLowerCase()) ? GRAMMARS[language.toLowerCase()] : undefined;
  if (!grammar || code.length > MAX_HIGHLIGHT) return [{ kind: 'plain', text: code }];
  const tokens: Token[] = [];
  const push = (kind: TokenKind, text: string) => {
    if (!text) return;
    const last = tokens[tokens.length - 1];
    if (last?.kind === kind) last.text += text; else tokens.push({ kind, text });
  };
  const at = (pattern: RegExp, index: number) => { pattern.lastIndex = index; return pattern.exec(code)?.[0]; };
  const until = (end: string, from: number) => { const stop = code.indexOf(end, from); return stop < 0 ? code.length : stop + end.length; };
  let i = 0;
  let inTag = false;
  const rust = /^(?:rs|rust)$/i.test(language);
  while (i < code.length) {
    const char = code[i];
    let end = i;
    if (grammar.markup) {
      if (code.startsWith('<!--', i)) { end = until('-->', i + 4); push('comment', code.slice(i, end)); i = end; continue; }
      const tag = at(TAG, i);
      if (tag) { push('keyword', tag); i += tag.length; inTag = true; continue; }
      if (char === '>') inTag = false;
      if (inTag && (char === '"' || char === "'")) { end = until(char, i + 1); push('string', code.slice(i, end)); i = end; continue; }
      push('plain', char); i++; continue;
    }
    // A `#` inside a shell word (`$#`, `a#b`) or a YAML value is not a comment.
    if (grammar.line.some(mark => code.startsWith(mark, i)) && (!grammar.hash || i === 0 || /\s/.test(code[i - 1]))) {
      end = code.indexOf('\n', i); if (end < 0) end = code.length;
      push('comment', code.slice(i, end)); i = end; continue;
    }
    if (grammar.block && code.startsWith('/*', i)) { end = until('*/', i + 2); push('comment', code.slice(i, end)); i = end; continue; }
    if (grammar.triple && (code.startsWith('"""', i) || code.startsWith("'''", i))) {
      end = until(code.slice(i, i + 3), i + 3); push('string', code.slice(i, end)); i = end; continue;
    }
    if (char === "'" && rust) {
      // A character, or a lifetime such as `'a`.
      const literal = at(RUST_CHAR, i);
      push(literal ? 'string' : 'plain', literal ?? char); i += literal?.length ?? 1; continue;
    }
    if (char === '"' || char === "'" || (char === '`' && grammar === cLike)) {
      end = i + 1;
      // An unclosed quote ends with its line: an apostrophe or a Rust lifetime
      // must not colour the rest of the file.
      while (end < code.length && code[end] !== char && (char === '`' || code[end] !== '\n')) end += code[end] === '\\' ? 2 : 1;
      if (code[end] === char) { push('string', code.slice(i, end + 1)); i = end + 1; } else { push('plain', char); i++; }
      continue;
    }
    if (grammar.css) {
      const color = at(COLOR, i);
      if (color) { push('number', color); i += color.length; continue; }
    }
    const word = at(grammar.css ? CSS_WORD : WORD, i);
    if (word) {
      const property = grammar.css && /^\s*:(?!:)[^{]*(?:;|\n|$)/.test(code.slice(i + word.length, i + word.length + 200));
      push(property || grammar.keywords.has(grammar.insensitive ? word.toLowerCase() : word) ? 'keyword' : 'plain', word);
      i += word.length; continue;
    }
    const number = at(NUMBER, i);
    if (number) { push('number', number); i += number.length; continue; }
    push('plain', char); i++;
  }
  return tokens;
}

/** The same colours split at line ends, for a view that numbers its lines. */
export function highlightLines(code: string, language: string): Token[][] {
  const lines: Token[][] = [[]];
  for (const token of highlightCode(code, language)) {
    token.text.split('\n').forEach((text, index) => {
      if (index) lines.push([]);
      if (text) lines[lines.length - 1].push({ kind: token.kind, text });
    });
  }
  return lines;
}
