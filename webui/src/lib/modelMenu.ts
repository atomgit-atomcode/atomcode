// What the composer's model menu lists, and what a typed model name means.
// No DOM and no requests, so each rule is judged by a test. The terminal's
// `/model` follows the same rules (`atomcode-tui/src/providers.rs`).

import type { ModelInfo } from '../api';

export interface ModelGroup {
  /** The account's id, or its name when the daemon is too old to send one. */
  id: string;
  label: string;
  models: ModelInfo[];
}

export function modelName(model: ModelInfo): string {
  return model.display_name?.trim() || model.model;
}

/** An older daemon sends no account: the selection id less the model's name
 * (`AtomGit-deepseek-v4` → `AtomGit`) is the closest thing to one. */
function guessedAccount(model: ModelInfo): string {
  const at = model.provider.indexOf(model.model);
  if (at < 0) return model.provider;
  return (model.provider.slice(0, at) + model.provider.slice(at + model.model.length))
    .replace(/^[-_/\s]+|[-_/\s]+$/g, '');
}

function accountOf(model: ModelInfo): { id: string; label: string } {
  const id = model.account ?? guessedAccount(model);
  return { id, label: model.account_label?.trim() || id };
}

/** What to call each model's account: its name, with the id beside it when two
 * accounts go by the same one. */
function accountNames(models: readonly ModelInfo[]): Map<string, string> {
  const accounts = new Map(models.map((model) => { const { id, label } = accountOf(model); return [id, label]; }));
  const uses = new Map<string, number>();
  for (const label of accounts.values()) uses.set(label, (uses.get(label) ?? 0) + 1);
  return new Map([...accounts].map(([id, label]) =>
    [id, uses.get(label)! > 1 && label !== id ? `${label} (${id})` : label]));
}

/** The account to name beside a model, when its own name does not tell it from
 * another account's. Empty when the name alone is enough. */
export function accountHint(models: readonly ModelInfo[], model: ModelInfo): string {
  const name = modelName(model);
  const alike = models.filter((other) => modelName(other) === name).length;
  return alike > 1 ? accountNames(models).get(accountOf(model).id) ?? '' : '';
}

function matches(model: ModelInfo, account: string, query: string): boolean {
  return [model.provider, model.model, model.display_name ?? '', model.account ?? '', account]
    .some((text) => text.toLowerCase().includes(query));
}

/** The models by account. The one in use leads, with its account: it is what a
 * person opening the menu looks for first. */
export function groupModels(models: readonly ModelInfo[], query: string, inUse?: string | null): ModelGroup[] {
  const q = query.trim().toLowerCase();
  const names = accountNames(models);
  const lead = models.find((model) => model.provider === inUse);
  const groups = new Map<string, ModelGroup>();
  for (const model of lead ? [lead, ...models.filter((other) => other !== lead)] : models) {
    const { id } = accountOf(model);
    const label = names.get(id) ?? id;
    if (q && !matches(model, label, q)) continue;
    const group = groups.get(id);
    if (group) group.models.push(model);
    else groups.set(id, { id, label, models: [model] });
  }
  return [...groups.values()];
}

/** What a name typed after `/model` turned out to be: a whole id or model name
 * first, then any part of one. */
export function namedModel(models: readonly ModelInfo[], typed: string): ModelInfo | 'several' | 'none' {
  const wanted = typed.trim();
  if (!wanted) return 'none';
  const exact = models.find((model) => model.provider === wanted);
  if (exact) return exact;
  const whole = models.filter((model) => model.model === wanted || model.display_name === wanted);
  const found = whole.length ? whole : groupModels(models, wanted).flatMap((group) => group.models);
  return found.length === 1 ? found[0] : found.length ? 'several' : 'none';
}
