import test from 'node:test';
import assert from 'node:assert/strict';
import { highlightCode, highlightLines, languageOf, MAX_HIGHLIGHT } from './highlightCode.ts';

const of = (code: string, language: string, kind: string) => highlightCode(code, language).filter(t => t.kind === kind).map(t => t.text);

test('the source is never altered', () => {
  const samples: [string, string][] = [
    ['const a = "x\\"y"; // 注释\nlet b = `t\n${c}` + 0x1F;', 'ts'], ["fn f<'a>(x: &'a str) -> char { 'c' }", 'rust'],
    ['echo "$#" # done\nfoo#bar', 'bash'], ['<a href="x">it\'s</a><!-- c', 'html'], ['.a { color: #fff; }', 'css'],
    ['"unclosed\\', 'js'], ['/* open', 'c'], ['中文 😀', 'py'], ['x', 'constructor'], ['', 'js'],
  ];
  for (const [code, language] of samples) {
    assert.equal(highlightCode(code, language).map(t => t.text).join(''), code);
    assert.equal(highlightLines(code, language).map(line => line.map(t => t.text).join('')).join('\n'), code);
  }
});

test('comments, strings, numbers and keywords are told apart', () => {
  assert.deepEqual(of('return "a // b"; // c', 'js', 'comment'), ['// c']);
  assert.deepEqual(of('return "a // b"; // c', 'js', 'string'), ['"a // b"']);
  assert.deepEqual(of('returned = 1.5e3', 'py', 'keyword'), []);
  assert.deepEqual(of('returned = 1.5e3', 'py', 'number'), ['1.5e3']);
  assert.deepEqual(of('SELECT a FROM t -- x', 'sql', 'keyword'), ['SELECT', 'FROM']);
  assert.deepEqual(of('.a:hover {\n  width: 20px;\n}', 'css', 'keyword'), ['width']);
});

test('an unpaired quote does not colour what follows it', () => {
  assert.deepEqual(of("let it's = 1;\nlet y = 1;", 'js', 'string'), []);
  assert.deepEqual(of("fn f<'a>(x: &'a str) -> char { 'c' }", 'rust', 'string'), ["'c'"]);
});

test('unknown languages and very large files stay plain', () => {
  assert.equal(highlightCode('if (x) {}', 'nonesuch').length, 1);
  assert.equal(highlightCode('if '.repeat(MAX_HIGHLIGHT), 'js').length, 1);
});

test('a file names its language', () => {
  assert.equal(languageOf('src/app.TSX'), 'tsx');
  assert.equal(languageOf('deploy/Dockerfile'), 'dockerfile');
  assert.equal(languageOf('LICENSE'), '');
});
