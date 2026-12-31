import test from 'node:test';
import assert from 'node:assert/strict';
import {
  fileObjectPath,
  fileUriToPath,
  matchPastedFilePaths,
  pathBasename,
  plainTextFilePaths,
  uriListPaths,
} from '../src/utils/clipboardFiles';
import {
  fileUriLinesToPaths,
  matchClipboardPaths,
  parseClipboardFileList,
  readClipboardFilePaths,
} from '../../src/chat/clipboardFiles';
import { isBinaryBuffer, sanitizePastedFileName } from '../../src/chat/attachments';

test('file URIs decode Windows drive and POSIX paths', () => {
  assert.equal(fileUriToPath('file:///D:/notes/todo.txt'), 'D:/notes/todo.txt');
  assert.equal(fileUriToPath('file:///D:/My%20Docs/a%20b.txt'), 'D:/My Docs/a b.txt');
  assert.equal(fileUriToPath('file:///home/me/a.txt'), '/home/me/a.txt');
  assert.equal(fileUriToPath('file://server/share/a.txt'), '//server/share/a.txt');
  assert.equal(fileUriToPath('https://example.test/a.txt'), null);
});

test('uri lists keep only absolute file entries', () => {
  assert.deepEqual(
    uriListPaths('# comment\r\nfile:///D:/a/b.txt\r\nfile:///D:/dir/\r\nhttps://x.test\r\n'),
    ['D:/a/b.txt'],
  );
});

test('path basenames work for both Windows and POSIX separators', () => {
  assert.equal(pathBasename('D:/a/b/c.txt'), 'c.txt');
  assert.equal(pathBasename('D:\\a\\b\\c.txt'), 'c.txt');
  assert.equal(pathBasename('/home/me/c.txt'), 'c.txt');
});

test('plain-text paths are only taken when they look absolute', () => {
  assert.deepEqual(
    plainTextFilePaths('D:\\docs\\a.txt\r\njust some prose\r\n'),
    ['D:\\docs\\a.txt'],
  );
  assert.deepEqual(plainTextFilePaths('not a path'), []);
});

test('pasted files pair with candidate paths by name, including cross-drive', () => {
  const files = [{ name: 'b.txt' }, { name: 'other.txt' }];
  const { files: matched, unmatchedCandidates } = matchPastedFilePaths(
    files,
    ['D:/another-drive/b.txt', 'D:/another-drive/leftover.txt'],
  );
  assert.deepEqual(matched, [
    { file: { name: 'b.txt' }, path: 'D:/another-drive/b.txt' },
    { file: { name: 'other.txt' }, path: null },
  ]);
  assert.deepEqual(unmatchedCandidates, ['D:/another-drive/leftover.txt']);
});

test('a File object exposing its own path is used directly', () => {
  assert.equal(fileObjectPath({ path: 'D:\\x\\y.txt' }), 'D:\\x\\y.txt');
  assert.equal(fileObjectPath({}), null);
});

test('plain-text paths tolerate quoted Windows copy-as-path output', () => {
  assert.deepEqual(
    plainTextFilePaths('"E:\\docs\\NCR原因分类原则.xlsx"\r\n'),
    ['E:\\docs\\NCR原因分类原则.xlsx'],
  );
});

test('clipboard file-list output keeps absolute paths from any drive', () => {
  assert.deepEqual(
    parseClipboardFileList('E:\\docs\\NCR原因分类原则.xlsx\r\nnot a path\r\nC:\\tmp\\a.txt\r\n'),
    ['E:\\docs\\NCR原因分类原则.xlsx', 'C:\\tmp\\a.txt'],
  );
});

test('pasted names match clipboard paths one-to-one including other drives', () => {
  const { matched, unmatchedNames } = matchClipboardPaths(
    ['NCR原因分类原则.xlsx', 'missing.xlsx'],
    ['E:\\reports\\NCR原因分类原则.xlsx'],
    true,
  );
  assert.deepEqual(matched, [{ name: 'NCR原因分类原则.xlsx', path: 'E:\\reports\\NCR原因分类原则.xlsx' }]);
  assert.deepEqual(unmatchedNames, ['missing.xlsx']);
});

test('a path is named by its own form, whatever machine reads it', () => {
  const paths = ['\\\\server\\share\\报表.xlsx', 'D:/x/a.txt', '/home/me/b.txt'];
  const { matched } = matchClipboardPaths(['报表.xlsx', 'a.txt', 'b.txt'], paths);
  assert.deepEqual(matched.map((item) => item.path), paths);
});

test('clipboard reader is a no-op on unsupported platforms', async () => {
  assert.deepEqual(await readClipboardFilePaths('freebsd'), []);
});

test('POSIX clipboard file-list output is accepted for macOS/Linux hosts', () => {
  assert.deepEqual(
    parseClipboardFileList('/Users/me/报表.xlsx\r\n/Users/me/.hidden\r\n'),
    ['/Users/me/报表.xlsx', '/Users/me/.hidden'],
  );
});

test('Linux Wayland/X11 file URI lists decode to local paths', () => {
  assert.deepEqual(
    fileUriLinesToPaths('# copied files\r\nfile:///home/me/%E6%8A%A5%E8%A1%A8.xlsx\r\nfile:///tmp/dir/\r\nhttps://x.test/a\r\n'),
    ['/home/me/报表.xlsx'],
  );
  assert.deepEqual(fileUriLinesToPaths('file:///D:/x/a.txt'), ['D:/x/a.txt']);
});

test('binary detection flags files containing NUL bytes', () => {
  assert.equal(isBinaryBuffer(new Uint8Array([0x50, 0x4b, 0x00, 0x04])), true);
  assert.equal(isBinaryBuffer(new TextEncoder().encode('plain text')), false);
});

test('pasted file names are reduced to a safe temp-file basename', () => {
  assert.equal(sanitizePastedFileName('E:\\docs\\NCR原因分类原则.xlsx'), 'NCR原因分类原则.xlsx');
  assert.equal(sanitizePastedFileName('../../etc/passwd'), 'passwd');
  assert.equal(sanitizePastedFileName('a<b>:"c.txt'), 'a_b___c.txt');
  assert.equal(sanitizePastedFileName('..'), 'pasted-file');
});
