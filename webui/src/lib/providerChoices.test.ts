import { test } from 'node:test';
import assert from 'node:assert/strict';
import { CUSTOM, matchesProvider, suggestAccountId, type ProviderChoice } from './providerChoices.ts';
import { validAccountId } from './providerForm.ts';

const choice = (id: string, name: string, host = ''): ProviderChoice => ({ id, name, host, added: false });

test('a vendor is found by its name, its address and what people call it', () => {
  const zhipu = choice('zhipu-coding', 'Zhipu AI Coding Plan', 'open.bigmodel.cn');
  for (const typed of ['', 'zhipu', 'ZHIPU', 'bigmodel', '智谱', 'glm', 'zhipu plan', ' 智谱 coding ']) {
    assert.ok(matchesProvider(zhipu, typed), typed);
  }
  assert.ok(!matchesProvider(zhipu, 'zhipu token'));
  assert.ok(matchesProvider(choice('volcengine', 'Volcengine Ark'), '豆包'));
  assert.ok(matchesProvider(choice('aliyun-token-plan', 'Alibaba Cloud Token Plan'), '阿里'));
  assert.ok(!matchesProvider(choice('taotoken', 'TaoToken', 'taotoken.net'), '阿里'));
});

test('an address of one\'s own stays on offer whatever is typed', () => {
  assert.ok(matchesProvider(choice(CUSTOM, 'Custom API'), 'no such vendor'));
});

test('a custom address names its account', () => {
  const named: [string, string][] = [
    ['https://api.acme.com/v1', 'acme'],
    ['https://gateway.example/v1', 'gateway'],
    ['https://llm.corp.acme.com.cn/v1', 'acme'],
    ['http://localhost:8000/v1', 'localhost'],
    ['http://192.168.1.5:8000/v1', '192-168-1-5'],
    ['http://[::1]:8000', '1'],
    ['https://my_host.internal', 'my_host'],
  ];
  for (const [url, id] of named) {
    assert.equal(suggestAccountId(url, []), id, url);
    assert.ok(validAccountId(id), id);
  }
  for (const url of ['', 'gateway', 'https://']) assert.equal(suggestAccountId(url, []), '', url);
});

test('a name already in use gets a number, whatever its case', () => {
  assert.equal(suggestAccountId('https://api.acme.com', ['Acme']), 'acme-2');
  assert.equal(suggestAccountId('https://api.acme.com', ['acme', 'acme-2']), 'acme-3');
});
