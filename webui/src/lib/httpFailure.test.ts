import test from 'node:test';
import assert from 'node:assert/strict';
import { httpFailureText } from './httpFailure.ts';

test('a status without a message is explained, and still named', () => {
  for (const status of [400, 401, 404, 418, 429, 500, 502, 504]) {
    for (const lang of ['zh', 'en'] as const) {
      const text = httpFailureText(status, lang);
      assert.match(text, new RegExp(`HTTP ${status}`));
      assert.doesNotMatch(text, /[{}]|https?:/);
    }
  }
  assert.notEqual(httpFailureText(404, 'zh'), httpFailureText(500, 'zh'));
});

test('an API error shown as text is its sentence alone', async () => {
  Object.defineProperty(globalThis, 'location', { value: new URL('http://localhost/'), configurable: true });
  const { ApiCallError } = await import('../api.ts');
  assert.equal(String(new ApiCallError('disk on fire', 500)), 'disk on fire');
});
