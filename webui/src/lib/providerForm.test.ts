import { test } from 'node:test';
import assert from 'node:assert';
import {
  parseTokens,
  providerHost,
  formatTokens,
  apiKeyProblem,
  validAccountId,
  validBaseUrl,
  providerConnection,
  switchConnectionUrl,
  firstBlocker,
  modelsBlocker,
  modelBody,
  adoptPicked,
  updateModelDraft,
  emptyModelDraft,
  reasoningFrom,
  toggleLevel,
  reasoningEditBody,
  type ProviderDraft,
} from './providerForm.ts';

test('switching vendor protocols preserves billing routes and custom endpoints', () => {
  const openai = ['https://taotoken.net/api/v1', 'https://api.taotoken.net/coding/v1', 'https://api.taotoken.net/token/v1'];
  const anthropic = ['https://taotoken.net/api', 'https://api.taotoken.net/coding', 'https://api.taotoken.net/token'];
  for (let i = 0; i < openai.length; i++) {
    assert.equal(switchConnectionUrl(` ${openai[i]}/ `, openai, anthropic), anthropic[i]);
    assert.equal(switchConnectionUrl(anthropic[i], anthropic, openai), openai[i]);
  }
  assert.equal(switchConnectionUrl('', openai, anthropic), anthropic[0]);
  assert.equal(switchConnectionUrl('https://custom.example/team/v1', openai, anthropic), 'https://custom.example/team/v1');
  assert.equal(switchConnectionUrl(openai[1], openai, []), openai[1]);
});

test('token counts are read the way people write them', () => {
  assert.equal(parseTokens(''), undefined);
  assert.equal(parseTokens('128000'), 128000);
  assert.equal(parseTokens('128K'), 128000);
  assert.equal(parseTokens('256k'), 256000);
  assert.equal(parseTokens('1M'), 1000000);
  assert.equal(parseTokens('1.5m'), 1500000);
  assert.equal(parseTokens('1,000,000'), 1000000);
  assert.equal(parseTokens('0'), null);
  assert.equal(parseTokens('-5'), null);
  assert.equal(parseTokens('1.5'), null, 'not a whole number of tokens');
  assert.equal(parseTokens('big'), null);
});

test('token counts are shown compactly and round-trip', () => {
  assert.equal(formatTokens(1000000), '1M');
  assert.equal(formatTokens(1500000), '1.5M');
  assert.equal(formatTokens(128000), '128K');
  assert.equal(formatTokens(4097), '4097');
  for (const n of [1000000, 128000, 32768]) assert.equal(parseTokens(formatTokens(n)), n);
});

test('a pasted key is caught when it is an env line, quoted, or spaced', () => {
  assert.equal(apiKeyProblem(''), null);
  assert.equal(apiKeyProblem('sk-abc123'), null);
  assert.equal(apiKeyProblem('  sk-abc123  '), null, 'surrounding space is trimmed');
  assert.equal(apiKeyProblem('OPENAI_API_KEY=sk-abc'), 'env_line');
  assert.equal(apiKeyProblem('"sk-abc"'), 'quoted');
  assert.equal(apiKeyProblem('sk abc'), 'whitespace');
  assert.equal(apiKeyProblem('sk-密钥'), 'non_ascii');
});

test('account ids and base URLs follow the daemon rules', () => {
  assert.ok(validAccountId('my-gw'));
  assert.ok(validAccountId('gw.2'));
  assert.ok(!validAccountId('-gw'));
  assert.ok(!validAccountId('my gw'));
  assert.ok(!validAccountId('a/b'));
  assert.ok(validBaseUrl('https://api.example.com/v1'));
  assert.ok(validBaseUrl('http://localhost:11434'));
  assert.ok(!validBaseUrl('ftp://x'));
  assert.ok(!validBaseUrl('https://user:pw@x.example'));
  assert.ok(!validBaseUrl('not a url'));
});

const ctx = { takenIds: ['deepseek', 'Mine'], hasDefaultEndpoint: false, requiresKey: true };

function draft(over: Partial<ProviderDraft> = {}): ProviderDraft {
  return {
    mode: 'custom',
    provider: 'openai-compatible',
    id: 'gw',
    displayName: '',
    baseUrl: 'https://gw.example/v1',
    apiKey: 'sk-1',
    models: [emptyModelDraft('m1')],
    ...over,
  };
}

function withCredentials() {
  const initial = draft({ mode: 'preset', provider: 'vendor-a', baseUrl: '', apiKey: '' });
  const { draft: bound } = providerConnection(initial, 'https://gw.example/v1', 'openai');
  return {
    ...bound,
    apiKey: 'fixture-key',
    headers: [{ name: 'Authorization', value: 'Bearer fixture' }, { name: 'X-Private', value: 'fixture' }],
  };
}

test('another vendor or custom protocol cannot inherit credentials even on a shared gateway', () => {
  const original = withCredentials();
  for (const next of [{ provider: 'vendor-b' }, { mode: 'custom' as const }]) {
    const { draft: moved, request } = providerConnection({ ...original, ...next }, 'https://gw.example/v1', 'openai');
    assert.equal(moved.apiKey, '');
    assert.equal(moved.headers, undefined);
    assert.deepEqual(JSON.parse(JSON.stringify(request)), { type: 'openai', base_url: 'https://gw.example/v1', headers: {} });
  }
});

test('Ollama discovery uses only headers entered for this target', () => {
  const url = 'http://localhost:11434';
  const initial = providerConnection({ ...withCredentials(), provider: 'ollama' }, url, 'ollama');
  assert.deepEqual(initial.request, { type: 'ollama', base_url: url, api_key: undefined, headers: {} });
  const local = { ...initial.draft, headers: [{ name: 'X-Token', value: 'local-only' }] };
  assert.deepEqual(providerConnection(local, url, 'ollama').request.headers, { 'x-token': 'local-only' });
  assert.deepEqual(providerConnection(local, 'http://localhost:11435', 'ollama').request.headers, {});
});

test('only the normalized HTTP origin can keep credentials across path, model and protocol changes', () => {
  const original = withCredentials();
  const same = providerConnection({ ...original, models: [emptyModelDraft('other')] }, 'https://GW.example:443/api', 'anthropic');
  assert.equal(same.request.api_key, 'fixture-key');
  assert.deepEqual(same.request.headers, { authorization: 'Bearer fixture', 'x-private': 'fixture' });
  for (const url of ['https://gw.example:8443/v1', 'http://gw.example', 'https://other.example', 'https://user@gw.example', 'bad', '']) {
    const moved = providerConnection(original, url, 'openai');
    assert.equal(moved.request.api_key, undefined, url);
    assert.deepEqual(moved.request.headers, {}, url);
    const back = providerConnection(moved.draft, 'https://gw.example/v1', 'openai');
    assert.equal(back.request.api_key, undefined);
    assert.deepEqual(back.request.headers, {});
  }
});

test('the form names the first thing that blocks it, in order', () => {
  assert.equal(firstBlocker(draft(), ctx), null);
  assert.deepEqual(firstBlocker(draft({ provider: '' }), ctx), { kind: 'provider' });
  assert.deepEqual(firstBlocker(draft({ id: '' }), ctx), { kind: 'id' });
  assert.deepEqual(firstBlocker(draft({ id: 'mine' }), ctx), { kind: 'id_taken' }, 'case-insensitive');
  assert.deepEqual(firstBlocker(draft({ baseUrl: '' }), ctx), { kind: 'base_url' });
  assert.deepEqual(firstBlocker(draft({ apiKey: 'K=v' }), ctx), { kind: 'api_key', problem: 'env_line' });
  assert.deepEqual(firstBlocker(draft({ apiKey: '' }), ctx), { kind: 'api_key', problem: 'missing' });
  assert.deepEqual(firstBlocker(draft({ models: [] }), ctx), { kind: 'no_models' });
  // Two problems at once: only the first is reported.
  assert.deepEqual(firstBlocker(draft({ id: '', baseUrl: '' }), ctx), { kind: 'base_url' }, 'the address names the account');
  assert.deepEqual(firstBlocker(draft({ id: '', apiKey: '' }), ctx), { kind: 'id' });
});

test('a preset needs no id and no endpoint when it has its own', () => {
  const preset = draft({ mode: 'preset', provider: 'deepseek', id: '', baseUrl: '' });
  assert.equal(firstBlocker(preset, { ...ctx, hasDefaultEndpoint: true }), null);
  assert.equal(firstBlocker({ ...preset, apiKey: '' }, { ...ctx, hasDefaultEndpoint: true, requiresKey: false }), null);
});

test('model rows are judged one by one, against the account too', () => {
  const rows = [emptyModelDraft('a'), { ...emptyModelDraft('b'), window: '128K' }];
  assert.equal(modelsBlocker(rows), null);
  assert.deepEqual(modelsBlocker([...rows, emptyModelDraft(' ')]), { kind: 'model_name', row: 2 });
  assert.deepEqual(modelsBlocker([...rows, emptyModelDraft('a')]), { kind: 'model_duplicate', row: 2 });
  assert.deepEqual(modelsBlocker(rows, ['b']), { kind: 'model_duplicate', row: 1 });
  assert.deepEqual(modelsBlocker([{ ...emptyModelDraft('c'), window: 'lots' }]), { kind: 'model_window', row: 0 });
  assert.deepEqual(modelsBlocker([{ ...emptyModelDraft('c'), maxTokens: '0' }]), { kind: 'model_max_tokens', row: 0 });
});

test('a model row is sent with only what was set', () => {
  assert.deepEqual(modelBody(emptyModelDraft(' m ')), { model: 'm' });
  assert.deepEqual(
    modelBody({
      model: 'm',
      displayName: 'M',
      window: '1M',
      maxTokens: '32K',
      vision: true,
      reasoning: { enabled: true, levels: ['high', 'max'], effort: 'max' },
    }),
    {
      model: 'm',
      display_name: 'M',
      context_window: 1000000,
      max_tokens: 32000,
      supports_vision: true,
      reasoning_effort_levels: ['high', 'max'],
      reasoning_effort: 'max',
    },
  );
});

const ALL = ['low', 'medium', 'high', 'xhigh', 'max'];

test('reasoning starts from what the file declares', () => {
  assert.deepEqual(reasoningFrom(null, null, ALL), { enabled: false, levels: [], effort: null });
  assert.deepEqual(
    reasoningFrom([], 'high', ALL),
    { enabled: true, levels: ALL, effort: 'high' },
    'a default with no list offers every level, so the form opens valid',
  );
  assert.deepEqual(reasoningFrom(['high', 'max'], null, ALL), { enabled: true, levels: ['high', 'max'], effort: null });
  assert.deepEqual(reasoningFrom(null, 'auto', ALL).effort, 'auto');
});

test('toggling a level keeps canonical order and drops a default no longer offered', () => {
  let r = { enabled: true, levels: ['high'], effort: 'high' as string | null };
  r = toggleLevel(r, 'low', ALL);
  assert.deepEqual(r.levels, ['low', 'high'], 'canonical order, not click order');
  r = toggleLevel(r, 'high', ALL);
  assert.deepEqual(r.levels, ['low']);
  assert.equal(r.effort, null, 'the default went with its level');
  const auto = toggleLevel({ enabled: true, levels: ['high'], effort: 'auto' }, 'low', ALL);
  assert.equal(auto.effort, 'auto', 'auto is no level and stays');
});

test('reasoning switched on needs a level, and an edit clears what was turned off', () => {
  const on = { ...emptyModelDraft('m'), reasoning: { enabled: true, levels: [], effort: null } };
  assert.deepEqual(modelsBlocker([on]), { kind: 'model_reasoning', row: 0 });
  assert.deepEqual(reasoningEditBody({ enabled: false, levels: ['high'], effort: 'high' }), {
    clear_reasoning_effort: true,
    clear_reasoning_effort_levels: true,
  });
  assert.deepEqual(reasoningEditBody({ enabled: true, levels: ['high', 'max'], effort: null }), {
    reasoning_effort_levels: ['high', 'max'],
    clear_reasoning_effort: true,
  });
});

test('a discovery pick adds new rows with what the endpoint reported, never twice', () => {
  const tuned = { ...emptyModelDraft('a'), window: '64K' };
  const rows = adoptPicked(
    [tuned, emptyModelDraft()],
    [
      { id: 'a', context_window: 128000 },
      { id: 'b', name: 'Model B', context_window: 1000000, max_tokens: 32000 },
      { id: 'c', name: 'c' },
      { id: 'old' },
    ],
    ['old'],
  );
  assert.deepEqual(rows.map((r) => r.model), ['a', 'b', 'c'], 'placeholder dropped, existing skipped');
  assert.equal(rows[0].window, '64K', 'a tuned row is left alone');
  assert.equal(rows[1].displayName, 'Model B');
  assert.equal(rows[1].window, '1M');
  assert.equal(rows[1].maxTokens, '32K');
  assert.equal(rows[2].displayName, '', 'a name equal to the id adds nothing');
});

test('a manual output limit overrides discovery and stays in the daemon format', () => {
  const [picked] = adoptPicked([], [{ id: 'gpt-6.3-astra', max_tokens: 128000 }]);
  assert.equal(picked.maxTokens, '128K');
  const edited = updateModelDraft(picked, { maxTokens: '32K' });
  assert.deepEqual(modelBody(edited), { model: 'gpt-6.3-astra', max_tokens: 32000 });
  assert.deepEqual(modelBody(updateModelDraft(edited, { maxTokens: '' })), { model: 'gpt-6.3-astra' });
});

test('discovery carries declared vision, reasoning and capacities into the saved model', () => {
  const [row] = adoptPicked([emptyModelDraft()], [{
    id: 'flash', name: 'Flash', context_window: 1048576, max_tokens: 393216,
    supports_vision: true, reasoning_effort_levels: ['low', 'high', 'max'], reasoning_effort: 'high',
  }]);
  assert.equal(row.vision, true);
  assert.deepEqual(row.reasoning, { enabled: true, levels: ['low', 'high', 'max'], effort: 'high' });
  const body = modelBody(row);
  assert.equal(body.context_window, 1048576);
  assert.equal(body.max_tokens, 393216);
  assert.equal(body.supports_vision, true);
  assert.deepEqual(body.reasoning_effort_levels, ['low', 'high', 'max']);
  const [unknown] = adoptPicked([], [{ id: 'unknown' }]);
  assert.equal(unknown.vision, null);
  assert.equal(unknown.reasoning.enabled, false);
});

test('changing a picked model ID drops its automatic specs and keeps fields the user edited', () => {
  const [picked] = adoptPicked([], [{
    id: 'old', name: 'Old model', context_window: 1000000, max_tokens: 131072,
    supports_vision: true, reasoning_effort_levels: ['high'], reasoning_effort: 'high',
  }]);
  assert.equal(modelBody(updateModelDraft(picked, { model: ' old ' })).max_tokens, 131072);
  const edited = updateModelDraft(picked, { window: '64K', vision: false });
  assert.deepEqual(modelBody(updateModelDraft(edited, { model: 'new' })), {
    model: 'new', context_window: 64000, supports_vision: false,
  });
});

test('explicitly disabling discovered reasoning prevents save-time catalog restoration', () => {
  const [picked] = adoptPicked([], [{
    id: 'example', reasoning_effort_levels: ['high'], reasoning_effort: 'high',
  }]);
  const clearEffort = updateModelDraft(picked, { reasoning: { ...picked.reasoning, effort: null } });
  assert.deepEqual(modelBody(clearEffort), { model: 'example', reasoning_effort_levels: ['high'] });
  assert.deepEqual(modelBody(updateModelDraft(clearEffort, { model: 'different' })), { model: 'different' });
  const disabled = updateModelDraft(picked, { reasoning: { ...picked.reasoning, enabled: false } });
  assert.deepEqual(modelBody(disabled), { model: 'example', reasoning_effort_levels: [] });
  assert.deepEqual(modelBody(updateModelDraft(disabled, { model: 'different' })), {
    model: 'different', reasoning_effort_levels: [],
  });
});

test('changing model keeps explicitly selected levels and clears a default inherited from discovery', () => {
  const [picked] = adoptPicked([], [{
    id: 'old', reasoning_effort_levels: ['high', 'xhigh'], reasoning_effort: 'high',
  }]);
  const tuned = updateModelDraft(picked, { reasoning: { ...picked.reasoning, levels: ['high'] } });
  const moved = updateModelDraft(tuned, { model: 'new' });
  assert.deepEqual(modelBody(moved), { model: 'new', reasoning_effort_levels: ['high'] });
});

test('changing model keeps an explicit default without treating inherited levels as user choices', () => {
  const [picked] = adoptPicked([], [{
    id: 'old', reasoning_effort_levels: ['high', 'xhigh'], reasoning_effort: 'high',
  }]);
  const tuned = updateModelDraft(picked, { reasoning: { ...picked.reasoning, effort: 'xhigh' } });
  const moved = updateModelDraft(tuned, { model: 'new' });
  assert.deepEqual(moved.reasoning, { enabled: true, levels: [], effort: 'xhigh' });
  assert.deepEqual(modelsBlocker([moved]), { kind: 'model_reasoning', row: 0 });
});

test('provider labels show the actual host without paths or credentials', () => {
  assert.equal(providerHost('https://api.deepseek.com/v1'), 'api.deepseek.com');
  assert.equal(providerHost('https://user:secret@proxy.example:8443/path?key=hidden'), 'proxy.example:8443');
  assert.equal(providerHost(''), '');
  assert.equal(providerHost('invalid'), '');
});
