import { type ConnectionChoice, routeTag, prepareDevice, isDevice, forgetDevice } from './rememberDevice.ts';
import { canReplacePairing } from './relayDraft.ts';
import { previewSeason } from './festive.ts';

/** Explicit API credentials. Never put them in query strings or localStorage. */
export interface RelayCredentials { route: string; token: string }
const STORAGE_KEY = 'atomcode.webuiRelay.v1';
const credential = /^[A-Za-z0-9._-]{16,256}$/;

export function validRelayCredentials(value: unknown): value is RelayCredentials {
  const v = value as Partial<RelayCredentials> | null;
  return !!v && typeof v.route === 'string' && credential.test(v.route)
    && typeof v.token === 'string' && credential.test(v.token);
}

/** Short fragment keys encode lowercase hex credential bytes as Base64URL. */
function compactHex(value: string | null): string | null {
  if (!value || !/^[A-Za-z0-9_-]{11,171}$/.test(value) || value.length % 4 === 1) return null;
  try {
    const bytes = atob(value.replace(/-/g, '+').replace(/_/g, '/'));
    const canonical = btoa(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
    if (canonical !== value) return null;
    return Array.from(bytes, ch => ch.charCodeAt(0).toString(16).padStart(2, '0')).join('');
  } catch { return null; }
}

function hasPairing(params: URLSearchParams): boolean {
  return params.has('relay') || params.has('r') || params.has('t');
}

export function loadRelayCredentials(
  hash: string,
  storage?: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>,
): RelayCredentials | null {
  const params = new URLSearchParams(hash.replace(/^#/, ''));
  if (hasPairing(params)) {
    const short = params.has('r') || params.has('t');
    const value = short
      ? { route: compactHex(params.get('r')), token: compactHex(params.get('t')) }
      : { route: params.get('relay'), token: params.get('token') };
    const mixed = short && (params.has('relay') || params.has('token'));
    // A replacement pairing must never silently reuse the old machine.
    try { storage?.removeItem(STORAGE_KEY); } catch { /* private mode */ }
    if (mixed || !validRelayCredentials(value)) return null;
    try { storage?.setItem(STORAGE_KEY, JSON.stringify(value)); } catch { /* memory-only */ }
    return value;
  }
  try {
    const saved: unknown = JSON.parse(storage?.getItem(STORAGE_KEY) ?? 'null');
    return validRelayCredentials(saved) ? saved : null;
  } catch { return null; }
}

/** Only scrub the pairing fragment after this tab can actually restore it.
 * Private mode/quota/read-only storage must not turn a working link into an
 * unrecoverable page after a browser reload or mobile page eviction. */
export function relayPairingSaved(
  credentials: RelayCredentials | null,
  storage?: Pick<Storage, 'getItem'>,
): boolean {
  if (!credentials || !storage) return false;
  try {
    const saved: unknown = JSON.parse(storage.getItem(STORAGE_KEY) ?? 'null');
    return validRelayCredentials(saved)
      && saved.route === credentials.route && saved.token === credentials.token;
  } catch { return false; }
}

// Accept a terminal link, never navigate to an arbitrary pasted URL or
// carry over a session locator from the previous machine.
export function relayPairingTarget(link: string, origin: string): string | null {
  let url: URL;
  try { url = new URL(link.trim()); } catch { return null; }
  if (url.origin !== origin || url.username || url.password || url.pathname !== '/webui/') return null;
  const pair = loadRelayCredentials(url.hash);
  if (!pair) return null;
  const query = new URLSearchParams();
  if (url.searchParams.get('sync') === '1') query.set('sync', '1');
  const festive = previewSeason(url.search);
  if (festive) query.set('festive', festive);
  return `/webui/${query.toString() ? '?' + query : ''}#relay=${pair.route}&token=${pair.token}`;
}

export const relayPage = typeof location !== 'undefined' && location.pathname.startsWith('/webui/');
let relay: RelayCredentials | null = null;
const explicitPairing = relayPage && hasPairing(new URLSearchParams(location.hash.slice(1)));
if (relayPage) {
  // A pasted URL differing only by its fragment does not restart the app.
  // Reload so the new transport and all subscriptions use the same pairing.
  window.addEventListener('hashchange', async () => {
    const { hash } = location;
    if (!hasPairing(new URLSearchParams(hash.slice(1)))) return;
    if (await canReplacePairing()) location.reload();
    // A link pasted meanwhile asks its own question.
    else if (location.hash === hash) history.replaceState(null, '', location.pathname + location.search);
  });
  let storage: Storage | undefined;
  try { storage = sessionStorage; } catch { /* memory-only */ }
  relay = loadRelayCredentials(location.hash, storage);
  if (hasPairing(new URLSearchParams(location.hash.slice(1))) && relayPairingSaved(relay, storage)) {
    history.replaceState(null, '', location.pathname + location.search);
  }
}

/** Never send either credential to another origin, or attach ambient cookies. */
export function relayRequest(
  credentials: RelayCredentials,
  input: RequestInfo | URL,
  init?: RequestInit,
): [string, RequestInit] {
  if (typeof input !== 'string' || !input.startsWith('/') || input.startsWith('//') || input.includes('\\')) {
    throw new TypeError('Relay requests must use a local API path');
  }
  const headers = new Headers(init?.headers);
  headers.set('X-Atom-Token', credentials.route);
  headers.set('Authorization', 'Bearer ' + credentials.token);
  return ['/api' + input, { ...init, headers, credentials: 'omit', redirect: 'error' }];
}

/** Fetch did not receive an HTTP response from the WebUI transport endpoint.
 * It says nothing about provider health or whether an accepted turn has stopped.
 * Do not include the URL, credentials or raw browser error in this message.
 */
export class ApiTransportError extends Error {
  readonly code = 'webui_transport_unreachable';
  readonly endpoint: 'local' | 'relay';
  constructor(endpoint: 'local' | 'relay') {
    super(endpoint === 'local'
      ? 'Cannot reach the AtomCode local service. Check the AtomCode process and service address, then refresh. / 无法访问 AtomCode 本地服务，请检查 AtomCode 进程和服务地址，恢复后刷新页面。'
      : 'Cannot reach the WebUI relay. Check the relay connection and the AtomCode host, then reconnect. / 无法访问 WebUI 中继，请检查中继连接和 AtomCode 宿主，恢复后重新连接。');
    this.name = 'ApiTransportError';
    this.endpoint = endpoint;
  }
}

/** The response arrived, but its body stopped arriving before the reader finished. */
export class ApiStreamInterruptedError extends Error {
  constructor() {
    super(relayPage
      ? 'The WebUI relay connection dropped while receiving a reply. Reconnect and refresh to check the turn. / 正在接收回复时，WebUI 中继连接中断。重新连接后刷新页面，查看当前回合状态。'
      : 'The connection to the AtomCode service dropped while receiving a reply. Refresh after reconnecting to check the turn. / 正在接收回复时，与 AtomCode 服务的连接中断。连接恢复后刷新页面，查看当前回合状态。');
    this.name = 'ApiStreamInterruptedError';
  }
}

/** An unpaired relay page must ask for a fresh link instead of falling back
 * to endpoints on the relay server as though it were the local daemon. */
export function createApiFetch(
  remote: boolean,
  credentials: RelayCredentials | null,
  fetchFn: typeof fetch = (input, init) => fetch(input, init),
): typeof fetch {
  return async (input, init) => {
    if (remote && !credentials) return Promise.resolve(Response.json({
      error: 'Relay is not paired. Open a fresh pairing link or scan the QR code again. / 中继未配对，请重新打开配对链接或扫码。',
      code: 'relay_unpaired',
    }, { status: 401 }));
    const args = credentials ? relayRequest(credentials, input, init) : [input, init] as const;
    try {
      return await fetchFn(...args);
    } catch (error) {
      // User cancellation is not an outage. HTTP failures remain Responses and
      // keep their normal status-based handling; never relabel a provider error.
      if (init?.signal?.aborted || (error instanceof Error && error.name === 'AbortError')) throw error;
      if (error instanceof TypeError || (error instanceof Error && error.name === 'NetworkError')) {
        throw new ApiTransportError(remote || credentials !== null ? 'relay' : 'local');
      }
      throw error;
    }
  };
}

export const UNAUTHORIZED_EVENT = 'atomcode:unauthorized';

let transport = createApiFetch(relayPage, relay);
export const apiFetch: typeof fetch = (input, init) => transport(input, init);

export function pairedDevice(): boolean { return !!relay && isDevice(relay.token); }

export let connectionChoices: ConnectionChoice[] = [];

export async function prepareRelayPairing() {
  if (!relayPage || location.protocol !== 'https:' || (!relay && location.hash)) return;
  const before = location.hash;
  const url = new URL(location.href);
  const expected = explicitPairing ? null : url.searchParams.get('device');
  const pair = await prepareDevice(relay, fetch, expected, choices => { connectionChoices = choices; });
  if (before !== location.hash) return;
  if (!validRelayCredentials(pair)) {
    relay = null;
    transport = createApiFetch(true, null);
    return;
  }
  if (!isDevice(pair.token)) return;
  const tag = await routeTag(pair.route);
  if (before !== location.hash) return;
  relay = {route:pair.route,token:pair.token};
  transport = createApiFetch(true,relay);
  try {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify(relay));
    if (relayPairingSaved(relay, sessionStorage)) {
      if (tag) url.searchParams.set('device', tag);
      history.replaceState(null, '', url.pathname + url.search);
    }
  } catch { /* tab remains usable */ }
}

export async function forgetRelayPairing() {
  if (!relay || !pairedDevice() || !(await canReplacePairing())) return;
  await forgetDevice(relay);
  try { sessionStorage.removeItem(STORAGE_KEY); } catch { /* memory-only */ }
  // Never auto-open another computer saved by a newer tab.
  location.replace('/webui/#forgotten');
}

/** UI may explain a rejected existing link without exposing either secret. */
export function hasRelayPairing(): boolean { return relay !== null; }

// Compare the route across a full reload without copying a credential
// into draft storage. Without Web Crypto, require manual recovery.
export async function relayRouteTag(): Promise<string | null> {
  return relay ? routeTag(relay.route) : null;
}

// Retry only explicit startup reads. Never replay chat, stop, or a live stream.
export function createStartupRead(fetchFn: typeof fetch, remote: boolean,
  pause = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms))) {
  return async (path: string, init: Pick<RequestInit, 'headers' | 'signal'>): Promise<Response> => {
    const read = () => fetchFn(path, { ...init, method: 'GET' });
    if (!remote) return read();
    for (const delay of [250, 750]) {
      try {
        const response = await read();
        if (![502, 503, 504].includes(response.status)) return response;
        void response.body?.cancel().catch(() => {});
      } catch (error) {
        if (!(error instanceof ApiTransportError)) throw error;
      }
      init.signal?.throwIfAborted();
      await pause(delay);
      init.signal?.throwIfAborted();
    }
    return read();
  };
}

export const startupRead = createStartupRead(apiFetch, relayPage);
