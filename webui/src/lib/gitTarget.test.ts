import assert from 'node:assert/strict';
import test from 'node:test';
import { repositoryMoved } from './gitTarget.ts';

test('git init in the same directory is not a move, however git writes the path', () => {
  assert.equal(repositoryMoved({ root: null, working_dir: 'C:\\x' }, { root: 'C:/x', working_dir: 'C:\\x' }), false);
  assert.equal(repositoryMoved({ root: '/x', working_dir: '/x' }, { root: '', working_dir: '/x' }), false);
});

test('another repository or directory is a move', () => {
  assert.equal(repositoryMoved({ root: '/a', working_dir: '/a' }, { root: '/b', working_dir: '/b' }), true);
  assert.equal(repositoryMoved({ working_dir: '/a' }, { working_dir: '/b' }), true);
  assert.equal(repositoryMoved({ working_dir: '/a' }, { root: '/b', working_dir: '/b' }), true);
  assert.equal(repositoryMoved({ root: '/a', working_dir: '/a' }, { root: '/a', working_dir: '/a/sub' }), false);
});
