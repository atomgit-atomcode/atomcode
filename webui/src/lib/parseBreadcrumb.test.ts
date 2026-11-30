import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseBreadcrumb, normalizeSeparators, joinPath } from './parseBreadcrumb.ts';

test('posix absolute path splits on slashes', () => {
  assert.deepEqual(parseBreadcrumb('/home/u/work', false), [
    { label: '/', fullPath: '/' },
    { label: 'home', fullPath: '/home' },
    { label: 'u', fullPath: '/home/u' },
    { label: 'work', fullPath: '/home/u/work' },
  ]);
});

test('windows drive path splits into C: / Users / … with C:/ as the root target', () => {
  const crumbs = parseBreadcrumb('C:\\Users\\26036\\Downloads', true);
  assert.deepEqual(crumbs, [
    { label: 'C:', fullPath: 'C:/' },
    { label: 'Users', fullPath: 'C:/Users' },
    { label: '26036', fullPath: 'C:/Users/26036' },
    { label: 'Downloads', fullPath: 'C:/Users/26036/Downloads' },
  ]);
});

test('mixed separators are normalized before splitting', () => {
  assert.deepEqual(parseBreadcrumb('C:\\Users/x\\y', true), [
    { label: 'C:', fullPath: 'C:/' },
    { label: 'Users', fullPath: 'C:/Users' },
    { label: 'x', fullPath: 'C:/Users/x' },
    { label: 'y', fullPath: 'C:/Users/x/y' },
  ]);
});

test('the /C:\\… concatenation artifact is unwound', () => {
  // What the old FilePicker produced when fed a backslash path.
  assert.deepEqual(parseBreadcrumb('/C:\\Users\\26036\\Downloads', true), [
    { label: 'C:', fullPath: 'C:/' },
    { label: 'Users', fullPath: 'C:/Users' },
    { label: '26036', fullPath: 'C:/Users/26036' },
    { label: 'Downloads', fullPath: 'C:/Users/26036/Downloads' },
  ]);
});

test('a bare drive crumb points at the drive root, not a drive-relative path', () => {
  assert.deepEqual(parseBreadcrumb('C:', true), [{ label: 'C:', fullPath: 'C:/' }]);
});

test('home-relative paths keep ~ as the first crumb', () => {
  assert.deepEqual(parseBreadcrumb('~/work/notes', false), [
    { label: '~', fullPath: '~' },
    { label: 'work', fullPath: '~/work' },
    { label: 'notes', fullPath: '~/work/notes' },
  ]);
});

test('root and empty inputs collapse to a single root crumb', () => {
  assert.deepEqual(parseBreadcrumb('/', false), [{ label: '/', fullPath: '/' }]);
  assert.deepEqual(parseBreadcrumb('', false), [{ label: '/', fullPath: '/' }]);
});

test('UNC paths keep //server/share as one root crumb', () => {
  assert.deepEqual(parseBreadcrumb('\\\\server\\share\\folder', true), [
    { label: '//server/share', fullPath: '//server/share' },
    { label: 'folder', fullPath: '//server/share/folder' },
  ]);
  // Already-normalized input and the bare share root must round-trip.
  assert.deepEqual(parseBreadcrumb('//server/share/folder', true), [
    { label: '//server/share', fullPath: '//server/share' },
    { label: 'folder', fullPath: '//server/share/folder' },
  ]);
  assert.deepEqual(parseBreadcrumb('//server/share', true), [
    { label: '//server/share', fullPath: '//server/share' },
  ]);
});

test('posix paths containing backslashes are left untouched', () => {
  // On a POSIX host, `\` is a legal filename character — normalization must
  // not split `/tmp/a\b` into two segments.
  assert.deepEqual(parseBreadcrumb('/tmp/a\\b', false), [
    { label: '/', fullPath: '/' },
    { label: 'tmp', fullPath: '/tmp' },
    { label: 'a\\b', fullPath: '/tmp/a\\b' },
  ]);
});

test('a POSIX host never rewrites drive-looking paths', () => {
  // `/C:/work` is a legal absolute path on Unix; the old shape-guessing
  // turned it into `C:/work` and dropped the leading slash.
  assert.deepEqual(parseBreadcrumb('/C:/work', false), [
    { label: '/', fullPath: '/' },
    { label: 'C:', fullPath: '/C:' },
    { label: 'work', fullPath: '/C:/work' },
  ]);
  assert.equal(normalizeSeparators('/C:\\work', false), '/C:\\work');
});

test('normalizeSeparators only rewrites windows-shaped paths on a windows host', () => {
  assert.equal(normalizeSeparators('/home/u', true), '/home/u');
  assert.equal(normalizeSeparators('~/x', true), '~/x');
  assert.equal(normalizeSeparators('/tmp/a\\b', false), '/tmp/a\\b');
  assert.equal(normalizeSeparators('C:\\Users\\x', true), 'C:/Users/x');
});

test('joinPath normalizes the base and uses forward slashes', () => {
  assert.equal(joinPath('C:\\Users\\x', 'a.txt', true), 'C:/Users/x/a.txt');
  assert.equal(joinPath('/home/u/', 'a.txt', false), '/home/u/a.txt');
  assert.equal(joinPath('//server/share', 'sub', true), '//server/share/sub');
});
