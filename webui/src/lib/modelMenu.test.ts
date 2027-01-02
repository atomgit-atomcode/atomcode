import test from 'node:test';
import assert from 'node:assert/strict';
import { accountHint, groupModels, modelName, namedModel } from './modelMenu.ts';
import type { ModelInfo } from '../api.ts';

const row = (provider: string, model: string, account?: string, account_label?: string): ModelInfo => ({
  provider, model, account, account_label, provider_type: 'openai', is_default: false,
  effort_applicable: false, reasoning_effort: null, effort_levels: [],
});
const models = [
  row('deepseek-v4-pro', 'deepseek-v4-pro', 'deepseek', 'DeepSeek'),
  row('gw-deepseek-v4-pro', 'deepseek-v4-pro', 'gateway', '公司网关'),
  row('gw-glm-5', 'glm-5', 'gateway', '公司网关'),
  row('gw-glm-5-air', 'glm-5-air', 'gateway', '公司网关'),
  row('gw-kimi-k2.6', 'kimi-k2.6', 'gateway', '公司网关'),
];
const shown = (query: string, inUse?: string) =>
  groupModels(models, query, inUse).map((group) => [group.label, group.models.map((model) => model.provider)]);

test('models are listed under the account name, the one in use first', () => {
  assert.deepEqual(shown(''), [
    ['DeepSeek', ['deepseek-v4-pro']],
    ['公司网关', ['gw-deepseek-v4-pro', 'gw-glm-5', 'gw-glm-5-air', 'gw-kimi-k2.6']],
  ]);
  assert.deepEqual(shown('', 'gw-kimi-k2.6'), [
    ['公司网关', ['gw-kimi-k2.6', 'gw-deepseek-v4-pro', 'gw-glm-5', 'gw-glm-5-air']],
    ['DeepSeek', ['deepseek-v4-pro']],
  ]);
  assert.deepEqual(shown('', 'not-listed'), shown(''));
});

test('the search finds a model by its name, its id or its account, and drops empty groups', () => {
  assert.deepEqual(shown('KIMI'), [['公司网关', ['gw-kimi-k2.6']]]);
  assert.deepEqual(shown('公司').map(([label]) => label), ['公司网关']);
  assert.deepEqual(shown('deepseek').map(([label]) => label), ['DeepSeek', '公司网关']);
  assert.deepEqual(shown('nothing'), []);
  const named = [{ ...models[2], display_name: '日常用' }];
  assert.equal(groupModels(named, '日常').length, 1);
  assert.equal(modelName(named[0]), '日常用');
});

test('the account is named beside a model only when the name alone is not enough', () => {
  assert.equal(accountHint(models, models[1]), '公司网关');
  assert.equal(accountHint(models, models[0]), 'DeepSeek', 'never the model name over again');
  assert.equal(accountHint(models, models[4]), '');
});

test('two accounts with one name are told apart by their ids', () => {
  const same = [row('a', 'glm-5', 'one', '网关'), row('b', 'glm-5', 'two', '网关')];
  assert.deepEqual(groupModels(same, '').map((group) => group.label), ['网关 (one)', '网关 (two)']);
  assert.equal(accountHint(same, same[1]), '网关 (two)');
});

test('an older daemon that names no account still groups and labels', () => {
  const old = [row('AtomGit-glm-5', 'glm-5'), row('AtomGit-kimi', 'kimi'), row('mine', 'glm-5')];
  assert.deepEqual(groupModels(old, '').map((group) => [group.label, group.models.length]), [['AtomGit', 2], ['mine', 1]]);
  assert.equal(accountHint(old, old[0]), 'AtomGit');
});

test('a typed name is a whole one before it is part of one', () => {
  assert.equal(namedModel(models, 'deepseek-v4-pro'), models[0], 'a whole id wins');
  assert.equal(namedModel(models, 'glm-5'), models[2], 'a whole model name is not "several" with glm-5-air');
  assert.equal(namedModel(models, ' Kimi '), models[4]);
  assert.equal(namedModel(models, 'air'), models[3]);
  assert.equal(namedModel(models, 'glm'), 'several');
  assert.equal(namedModel(models, 'qwen'), 'none');
  assert.equal(namedModel(models, ''), 'none');
});
