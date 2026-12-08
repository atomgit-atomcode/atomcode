import assert from 'node:assert/strict';
import { test } from 'node:test';

import type { MsgPart } from './toolRows.ts';
import { visibleWebSources, webSourceUpdate, webSourceUpdates, webSourcesByTurnEnd } from './webSources.ts';

function tool(id: string, name: string, output: string, args = '{}', status: 'done' | 'error' = 'done'): MsgPart {
  return { kind: 'tool', tool: { id, name, output, args, status } };
}

test('sources span rounds, deduplicate by URL and exclude both sides of a confirmed 404', () => {
  const archived = webSourceUpdates([
    tool('s1', 'web_search', 'Title: First\nURL: https://example.com/first\nTitle: Old\nURL: https://example.com/old'),
  ]);
  const sources = webSourcesByTurnEnd([
    { role: 'user', parts: [] },
    { role: 'assistant', parts: [], archiveWebSources: archived },
    { role: 'assistant', parts: [
      tool('s2', 'web_search', 'Search results for topic\n1. Duplicate\n   https://example.com/first\n2. Second\n   https://example.com/second\n3. Missing\n   https://example.com/missing'),
      tool('f1', 'web_fetch', 'web_fetch: HTTP 404 Not Found from https://example.com/missing', '{"url":"https://example.com/old"}', 'error'),
      tool('f2', 'web_fetch', 'web_fetch: HTTP 503 from https://example.com/second', '{}', 'error'),
    ] },
    { role: 'assistant', parts: [{ kind: 'text', text: 'Answer' }] },
    { role: 'user', parts: [] },
    { role: 'assistant', parts: [] },
  ]);
  assert.deepEqual([...sources], [[3, [
    { url: 'https://example.com/first', title: 'First' },
    { url: 'https://example.com/second', title: 'Second' },
  ]]]);
});

test('source display skips mentioned and unsafe URLs, then limits the visible list', () => {
  const parts: MsgPart[] = [tool('s1', 'web_search', [
    'Title: Unsafe\nURL: javascript:alert(1)',
    'Title: Credentials\nURL: https://user:password@example.com',
    ...Array.from({length: 15}, (_, index) => `Title: Link ${index}\nURL: https://example.com/${index}`),
  ].join('\n'))];
  const sources = webSourcesByTurnEnd([{ role: 'assistant', parts }]).get(0)!;
  assert.equal(sources.length, 15);
  const visible = visibleWebSources(sources, '[Already cited](https://example.com/0), [another](https://example.com/1-extra).');
  assert.equal(visible.length, 12);
  assert.equal(visible[0].title, 'Link 1');
  assert.equal(visible[11].title, 'Link 12');
  assert.equal(webSourceUpdate('read', '{}', 'Title: Not a web result\nURL: https://example.com', true), undefined);
  assert.deepEqual(webSourceUpdate('web_fetch', '{}', 'Content from https://example.com/page:\n\nBody', true),
    { kind: 'fetched', url: 'https://example.com/page' });
});
