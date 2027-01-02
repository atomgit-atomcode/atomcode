// What the add form offers as providers, and what it can work out by itself.
// No DOM and no requests, so each rule is judged by a test.

/** One line of the provider list. */
export interface ProviderChoice {
  /** The preset's id; `CUSTOM` for an address of the person's own. */
  id: string;
  name: string;
  /** Where its requests go. */
  host: string;
  /** An account with it is set up already. */
  added: boolean;
}

/** No preset has an empty id. */
export const CUSTOM = '';

/** What people call a vendor besides the name on its preset. Matched by the
 * start of the id, so a vendor's plans share its line. */
const ALSO_CALLED: [string, string][] = [
  ['deepseek', '深度求索'],
  ['zhipu', '智谱 glm z.ai'],
  ['minimax', '稀宇 海螺'],
  ['moonshot', '月之暗面 kimi'],
  ['kimi', '月之暗面 moonshot'],
  ['aliyun', '阿里云 百炼 通义 千问 qwen bailian'],
  ['xiaomi', '小米'],
  ['longcat', '美团 龙猫'],
  ['volcengine', '火山引擎 方舟 豆包 doubao 字节'],
  ['tencent', '腾讯云 混元 hunyuan'],
  ['siliconflow', '硅基流动'],
  ['anthropic', 'claude'],
  ['openai', 'gpt chatgpt'],
  ['ollama', '本地 local'],
];

/** Whether a line answers to what was typed. Every word has to be found, and
 * the custom line always stays: it is where a vendor not listed goes. */
export function matchesProvider(choice: ProviderChoice, query: string): boolean {
  if (choice.id === CUSTOM) return true;
  const names = ALSO_CALLED.filter(([start]) => choice.id.startsWith(start)).map(([, name]) => name);
  const text = [choice.id, choice.name, choice.host, ...names].join(' ').toLowerCase();
  return query.trim().toLowerCase().split(/\s+/).every((word) => text.includes(word));
}

/** An account id for a custom address, from its host: `https://api.acme.com/v1`
 * is `acme`. Empty while there is no host to name it after. */
export function suggestAccountId(baseUrl: string, taken: readonly string[]): string {
  let host: string;
  try { host = new URL(baseUrl.trim()).hostname; } catch { return ''; }
  const parts = host.split('.').filter(Boolean);
  const numbers = /^[\d.]+$/.test(host) || host.includes(':');
  const named = numbers ? parts : parts.filter((part, i) => i < parts.length - 1 || parts.length === 1);
  // `com.cn`, `co.uk`: the last but one is no name either.
  if (!numbers && named.length > 1 && /^(com|net|org|gov|edu|co|ac)$/.test(named[named.length - 1])) named.pop();
  const base = (numbers ? parts.join('-') : named[named.length - 1] ?? '')
    .replace(/[^A-Za-z0-9_-]+/g, '-').replace(/^[^A-Za-z0-9]+|[^A-Za-z0-9]+$/g, '').toLowerCase();
  if (!base) return '';
  const used = new Set(taken.map((id) => id.toLowerCase()));
  let id = base;
  for (let n = 2; used.has(id); n++) id = `${base}-${n}`;
  return id;
}
