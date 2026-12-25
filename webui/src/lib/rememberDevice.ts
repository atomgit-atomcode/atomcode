type Pair = { route: string; token: string };
type Grant = Pair & { expires: number };
export const isDevice = (token: string) => /^dev1_[a-f0-9]{32}$/.test(token);

async function timed(fetchFn: typeof fetch, path: string, init: RequestInit) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 3000);
  try {
    const res = await fetchFn(path, { redirect:'error', cache:'no-store', ...init, signal:controller.signal });
    if (!res.ok) throw new Error('Device request failed');
    return res.status === 204 ? null : await res.json();
  } finally { clearTimeout(timer); }
}

// Only this same-origin endpoint uses browser cookies. The relay proxy and
// daemon continue to require two independent, explicit credentials.
function deviceRequest(fetchFn: typeof fetch, body: object) {
  return timed(fetchFn, '/relay/device', {
    method:'POST', credentials:'same-origin',
    headers:{'X-AtomCode-Device':'1','Content-Type':'application/json'},
    body:JSON.stringify(body),
  });
}

function valid(value: Grant | null): value is Grant {
  return !!value && /^[a-zA-Z0-9._-]{16,256}$/.test(value.route)
    && isDevice(value.token) && Number.isSafeInteger(value.expires);
}

export type ConnectionChoice = { device: string; project: string };

export async function routeTag(route: string): Promise<string | null> {
  try {
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(route));
    return btoa(String.fromCharCode(...new Uint8Array(digest)));
  } catch { return null; }
}

export async function prepareDevice(
  pair: Pair | null, fetchFn: typeof fetch = fetch, expected: string | null = null,
  onChoices?: (choices: ConnectionChoice[]) => void,
): Promise<Pair | null> {
  // A tab may carry the previous connection in sessionStorage when navigating
  // to a different bookmark. Never probe or enroll that previous connection.
  if (pair && expected !== null && await routeTag(pair.route) !== expected) pair = null;
  if (pair && isDevice(pair.token)) return pair;
  try {
    const device = pair ? await routeTag(pair.route) : expected;
    const saved = await deviceRequest(fetchFn, {action:'restore', device});
    if (saved?.version !== 1) return pair;
    const previous = valid(saved.grant) ? saved.grant : null;
    if (!pair) {
      if (previous && expected !== null && await routeTag(previous.route) !== expected) return null;
      if (!previous && expected === null && Array.isArray(saved.choices)) {
        onChoices?.(saved.choices.filter((c: ConnectionChoice) =>
          typeof c?.project === 'string' && /^[A-Za-z0-9+/]{43}=$/.test(c.device)));
      }
      return previous;
    }
    const headers: Record<string,string> = {
      'X-Atom-Token':pair.route, Authorization:'Bearer '+pair.token,
      'X-AtomCode-Client':'webui',
    };
    // Reopening an original link must still prove the owner token. Reuse only
    // an unexpired grant for this route, verified again by the same daemon.
    if (previous?.route === pair.route) headers['X-AtomCode-Previous-Device'] = previous.token;
    const issued = await timed(fetchFn, '/api/tunnel/devices', {method:'POST', credentials:'omit', headers});
    const grant = {route:pair.route,token:issued?.token,expires:issued?.expires,project:issued?.project};
    if (!valid(grant)) return pair;
    if (grant.route !== previous?.route || grant.token !== previous.token) {
      // A blocked cookie must not break the current tab. Never keep using the
      // owner's token after successful delegation, even if saving fails.
      await deviceRequest(fetchFn, {action:'save',...grant}).catch(() => {});
    }
    return grant;
  } catch { return pair; } // Older relay or daemon: keep tab-only pairing.
}

export async function forgetDevice(pair: Pair) {
  // Delete only this tab's device, never a newer pairing from another tab.
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 5000);
  const forgotten = await fetch('/relay/device', {
    signal:controller.signal,
    method:'POST', credentials:'same-origin', redirect:'error', cache:'no-store',
    headers:{'X-AtomCode-Device':'1','Content-Type':'application/json'},
    body:JSON.stringify({action:'forget',token:pair.token}),
  }).finally(() => clearTimeout(timeout));
  if (!forgotten.ok && forgotten.status !== 409) throw new Error('Device removal failed');
  await timed(fetch,'/api/tunnel/forget',{method:'DELETE',credentials:'omit',
    headers:{'X-Atom-Token':pair.route,Authorization:'Bearer '+pair.token}}).catch(() => {});
}
