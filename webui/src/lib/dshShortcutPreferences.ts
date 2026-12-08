// IndexedDB serializes profile edits across tabs, including on HTTP origins.
const namespace = 'atomcode.dsh.shortcuts.';
const storeName = 'profiles';

async function profile(key: string, edit?: {expected: string | null; raw: string; signal?: AbortSignal}) {
  const db = await new Promise<IDBDatabase>((resolve,reject) => {
    const open = indexedDB.open('atomcode.dsh.shortcuts',1);
    open.onupgradeneeded = () => open.result.createObjectStore(storeName);
    open.onerror = () => reject(open.error);
    open.onsuccess = () => resolve(open.result);
  });
  try {
    edit?.signal?.throwIfAborted();
    return await new Promise<string | null | boolean>((resolve,reject) => {
      const tx = db.transaction(storeName, 'readwrite');
      const rows = tx.objectStore(storeName);
      let result: string | null | boolean;
      const abort = () => tx.abort();
      edit?.signal?.addEventListener('abort',abort,{once:true});
      tx.onabort = () => { edit?.signal?.removeEventListener('abort',abort); reject(tx.error ?? Error('Shortcut write cancelled')); };
      tx.oncomplete = () => { edit?.signal?.removeEventListener('abort',abort); resolve(result); };
      const get = rows.get(key);
      get.onsuccess = () => {
        // Import profiles saved by earlier WebUI builds on first access.
        const value: string | null = get.result === undefined ? localStorage.getItem(key) : get.result;
        if (get.result === undefined && value !== null) rows.put(value,key);
        if (!edit) { result = value; return; }
        result = value === edit.expected;
        if (result) rows.put(edit.raw,key);
      };
    });
  } finally { db.close(); }
}

export function shortcutPreferences(packageName: string) {
  const key = namespace + packageName;
  return {
    read: async () => await profile(key) as string | null,
    async write(expected: string | null, raw: string, signal?: AbortSignal) {
      if (typeof raw !== 'string' || raw.length > 256 * 1024) throw Error('Invalid shortcut document');
      const saved = await profile(key,{expected,raw,signal}) === true;
      if (saved) {
        const updates = new BroadcastChannel(key);
        updates.postMessage('changed');
        updates.close();
      }
      return saved;
    },
    subscribe(listener: () => void) {
      const updates = new BroadcastChannel(key);
      updates.onmessage = listener;
      return () => updates.close();
    },
  };
}

export function serveShortcutPreferences(frame: {current: HTMLIFrameElement | null}, token: string, packageName: string) {
  const store = shortcutPreferences(packageName);
  let release: (() => void) | undefined;
  const connect = (event: MessageEvent) => {
    if (event.data?.type !== 'atomcode.dsh.shortcut-storage' || event.data.token !== token ||
        !frame.current || event.source !== frame.current.contentWindow || event.origin !== 'null' || event.ports.length !== 1) return;
    release?.();
    const port = event.ports[0];
    const lifecycle = new AbortController();
    const unsubscribe = store.subscribe(() => port.postMessage({changed:true}));
    release = () => { lifecycle.abort(); unsubscribe(); port.postMessage({closed:true}); port.close(); };
    port.onmessage = async ({data}) => {
      try {
        if (!Number.isSafeInteger(data?.id)) return;
        let value: string | null | boolean;
        if (data.op === 'read') value = await store.read();
        else if (data.op === 'write' && (data.expected === null || typeof data.expected === 'string')) {
          value = await store.write(data.expected,data.raw,lifecycle.signal);
        } else throw Error('Invalid shortcut storage operation');
        if (!lifecycle.signal.aborted) port.postMessage({id:data.id,value});
      } catch {
        if (!lifecycle.signal.aborted) port.postMessage({id:data?.id,error:true});
      }
    };
  };
  window.addEventListener('message',connect);
  return () => { window.removeEventListener('message',connect); release?.(); };
}
