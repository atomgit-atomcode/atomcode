import { messages, type Lang, type MsgKey } from '../i18n.ts';

const KEYS: Record<number, MsgKey> = {
  401: 'http.denied', 403: 'http.denied', 404: 'http.missing', 408: 'http.timeout', 413: 'http.tooLarge',
  429: 'http.busy', 502: 'http.unreachable', 503: 'http.unreachable', 504: 'http.timeout',
};

function pageLang(): Lang {
  return typeof document !== 'undefined' && document.documentElement?.lang?.startsWith('en') ? 'en' : 'zh';
}

/** What a refusal that came without a word of its own means. The status stays
 *  at the end: it is what a bug report needs. */
export function httpFailureText(status: number, lang: Lang = pageLang()): string {
  const key = KEYS[status] ?? (status >= 500 ? 'http.failed' : 'http.refused');
  return messages[lang][key].replace('{status}', String(status));
}
