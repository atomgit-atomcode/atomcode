import { messages, type Lang, type MsgKey } from '../i18n.ts';

const KEYS: Record<number, MsgKey> = {
  401: 'http.denied', 403: 'http.denied', 404: 'http.missing', 408: 'http.timeout', 413: 'http.tooLarge',
  429: 'http.busy', 502: 'http.unreachable', 503: 'http.unreachable', 504: 'http.timeout',
};

function pageLang(): Lang {
  return typeof document !== 'undefined' && document.documentElement?.lang?.startsWith('en') ? 'en' : 'zh';
}

/** A sentence in the page's language, for errors raised outside a component. */
export function pageText(key: MsgKey): string {
  return messages[pageLang()][key];
}

/** An error whose message is a sentence for the person. Most panels show
 *  `String(error)`, which would otherwise put the class name before it. */
export class SaidError extends Error {
  toString(): string { return this.message; }
}

/** What a refusal that came without a word of its own means. The status stays
 *  at the end: it is what a bug report needs. */
export function httpFailureText(status: number, lang: Lang = pageLang()): string {
  const key = KEYS[status] ?? (status >= 500 ? 'http.failed' : 'http.refused');
  return messages[lang][key].replace('{status}', String(status));
}
