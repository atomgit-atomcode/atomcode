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

test('windows drive path splits into C: / Users / …', () => {
  assert.deepEqual(parseBreadcrumb('C:\\Users\\26036\\Downloads'), [
    { label: 'C:', fullPath: 'C:' },
    { label: 'Users', fullPath: 'C:/Users' },
    { label: '26036', fullPath: 'C:/Users/26036' },
    { label: 'Downloads', fullPath: 'C:/Users/26036/Downloads' },
  ]);
});

test('mixed separators are normalized before splitting', () => {
  assert.deepEqual(parseBreadcrumb('C:\\Users/x\\y'), [
    { label: 'C:', fullPath: 'C:' },
    { label: 'Users', fullPath: 'C:/Users' },
    { label: 'x', fullPath: 'C:/Users/x' },
    { label: 'y', fullPath: 'C:/Users/x/y' },
  ]);
});

test('the /C:\\… concatenation artifact is unwound', () => {
  // What the old FilePicker produced when fed a backslash path.
  assert.deepEqual(parseBreadcrumb('/C:\\Users\\26036\\Downloads'), [
    { label: 'C:', fullPath: 'C:' },
    { label: 'Users', fullPath: 'C:/Users' },
    { label: '26036', fullPath: 'C:/Users/26036' },
    { label: 'Downloads', fullPath: 'C:/Users/26036/Downloads' },
  ]);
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

test('normalizeSeparators leaves posix paths untouched', () => {
  assert.equal(normalizeSeparators('/home/u'), '/home/u');
  assert.equal(normalizeSeparators('~/x'), '~/x');
});

test('joinPath normalizes the base and uses forward slashes', () => {
  assert.equal(joinPath('C:\\Users\\x', 'a.txt'), 'C:/Users/x/a.txt');
  assert.equal(joinPath('/home/u/', 'a.txt'), '/home/u/a.txt');
});
