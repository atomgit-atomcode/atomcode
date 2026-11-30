import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseBreadcrumb, normalizeSeparators, joinPath } from './parseBreadcrumb.ts';

test('posix absolute path splits on slashes', () => {
  assert.deepEqual(parseBreadcrumb('/home/u/work'), [
    { label: '/', fullPath: '/' },
    { label: 'home', fullPath: '/home' },
    { label: 'u', fullPath: '/home/u' },
    { label: 'work', fullPath: '/home/u/work' },
  ]);
});

test('windows drive path splits into C: / Users / … with C:/ as the root target', () => {
  const crumbs = parseBreadcrumb('C:\\Users\\26036\\Downloads');
  assert.deepEqual(crumbs, [
    { label: 'C:', fullPath: 'C:/' },
    { label: 'Users', fullPath: 'C:/Users' },
    { label: '26036', fullPath: 'C:/Users/26036' },
    { label: 'Downloads', fullPath: 'C:/Users/26036/Downloads' },
  ]);
});

test('mixed separators are normalized before splitting', () => {
  assert.deepEqual(parseBreadcrumb('C:\\Users/x\\y'), [
    { label: 'C:', fullPath: 'C:/' },
    { label: 'Users', fullPath: 'C:/Users' },
    { label: 'x', fullPath: 'C:/Users/x' },
    { label: 'y', fullPath: 'C:/Users/x/y' },
  ]);
});

test('the /C:\\… concatenation artifact is unwound', () => {
  // What the old FilePicker produced when fed a backslash path.
  assert.deepEqual(parseBreadcrumb('/C:\\Users\\26036\\Downloads'), [
    { label: 'C:', fullPath: 'C:/' },
    { label: 'Users', fullPath: 'C:/Users' },
    { label: '26036', fullPath: 'C:/Users/26036' },
    { label: 'Downloads', fullPath: 'C:/Users/26036/Downloads' },
  ]);
});

test('a bare drive crumb points at the drive root, not a drive-relative path', () => {
  assert.deepEqual(parseBreadcrumb('C:'), [{ label: 'C:', fullPath: 'C:/' }]);
});

test('home-relative paths keep ~ as the first crumb', () => {
  assert.deepEqual(parseBreadcrumb('~/work/notes'), [
    { label: '~', fullPath: '~' },
    { label: 'work', fullPath: '~/work' },
    { label: 'notes', fullPath: '~/work/notes' },
  ]);
});

test('root and empty inputs collapse to a single root crumb', () => {
  assert.deepEqual(parseBreadcrumb('/'), [{ label: '/', fullPath: '/' }]);
  assert.deepEqual(parseBreadcrumb(''), [{ label: '/', fullPath: '/' }]);
});

test('UNC paths keep //server/share as one root crumb', () => {
  assert.deepEqual(parseBreadcrumb('\\\\server\\share\\folder'), [
    { label: '//server/share', fullPath: '//server/share' },
    { label: 'folder', fullPath: '//server/share/folder' },
  ]);
  // Already-normalized input and the bare share root must round-trip.
  assert.deepEqual(parseBreadcrumb('//server/share/folder'), [
    { label: '//server/share', fullPath: '//server/share' },
    { label: 'folder', fullPath: '//server/share/folder' },
  ]);
  assert.deepEqual(parseBreadcrumb('//server/share'), [
    { label: '//server/share', fullPath: '//server/share' },
  ]);
});

test('posix paths containing backslashes are left untouched', () => {
  // On POSIX, `\` is a legal filename character — normalization must not
  // split `/tmp/a\b` into two segments.
  assert.deepEqual(parseBreadcrumb('/tmp/a\\b'), [
    { label: '/', fullPath: '/' },
    { label: 'tmp', fullPath: '/tmp' },
    { label: 'a\\b', fullPath: '/tmp/a\\b' },
  ]);
});

test('normalizeSeparators only rewrites windows-shaped paths', () => {
  assert.equal(normalizeSeparators('/home/u'), '/home/u');
  assert.equal(normalizeSeparators('~/x'), '~/x');
  assert.equal(normalizeSeparators('/tmp/a\\b'), '/tmp/a\\b');
  assert.equal(normalizeSeparators('C:\\Users\\x'), 'C:/Users/x');
});

test('joinPath normalizes the base and uses forward slashes', () => {
  assert.equal(joinPath('C:\\Users\\x', 'a.txt'), 'C:/Users/x/a.txt');
  assert.equal(joinPath('/home/u/', 'a.txt'), '/home/u/a.txt');
  assert.equal(joinPath('//server/share', 'sub'), '//server/share/sub');
});
