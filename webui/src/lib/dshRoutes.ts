import { callDshBrowserCommand, openDshCommandHistory, openDshRoute } from '../api';

type Binding = Parameters<typeof callDshBrowserCommand>[0];
interface Watch {
  controller: AbortController;
  result: Promise<unknown>;
  readers: number;
}
const watches = new Map<string,Watch>();

// Share the wait across frames. Each frame revalidates its own binding before
// receiving a revision. Only the wakeup uses the first reader's connection.
async function nextRevision(binding: Binding, after: number, signal: AbortSignal) {
  if (!Number.isSafeInteger(after) || after < 0) throw Error('Invalid command revision');
  const key = JSON.stringify([binding.session,binding.generation,after]);
  let watch = watches.get(key);
  if (!watch) {
    const controller = new AbortController();
    watch = {controller,readers:0,result:callDshBrowserCommand(binding,{method:'watch',after},controller.signal)};
    watches.set(key,watch);
    const settled = () => { if (watches.get(key) === watch) watches.delete(key); };
    void watch.result.then(settled,settled);
  }
  watch.readers++;
  let abort: () => void = () => {};
  try {
    const cancelled = new Promise<never>((_,reject) => { abort = () => reject(signal.reason); });
    signal.addEventListener('abort',abort,{once:true});
    signal.throwIfAborted();
    await Promise.race([watch.result,cancelled]);
    const current = await callDshBrowserCommand(binding,{method:'watch',after:null},signal);
    return current;
  } finally {
    signal.removeEventListener('abort',abort);
    if (--watch.readers === 0) {
      watch.controller.abort();
      if (watches.get(key) === watch) watches.delete(key);
    }
  }
}

// Only the iframe owns the caller-supplied HTTP fields. Session, package and
// digest come from the parent's current rendered document.
export function serveDshRoutes(frame: {current: HTMLIFrameElement | null}, token: string,
  session: string, generation:string, packageName: string, digest: string, getCommand?:() => {name:string; instance:string; lifetime?:AbortSignal; allowHistory:boolean} | undefined) {
  const pending = new Set<AbortController>();
  const receive = (event: MessageEvent) => {
    const msg = event.data;
    const command = getCommand?.();
    if (!frame.current || event.source !== frame.current.contentWindow || event.origin !== 'null' ||
        !(msg?.type === 'atomcode.dsh.command' || msg?.type === 'atomcode.dsh.fetch' || (command?.allowHistory && command.lifetime && !command.lifetime.aborted && msg?.type === 'atomcode.dsh.command-history')) || msg.token !== token || event.ports.length !== 1) return;
    const port = event.ports[0];
    const controller = new AbortController();
    const selectedCall = msg.type === 'atomcode.dsh.command' && msg.action?.method === 'execute' && command?.name === msg.action.name;
    const lifetime = msg.type === 'atomcode.dsh.command-history' || selectedCall ? command?.lifetime : undefined;
    const revoke = () => controller.abort();
    lifetime?.addEventListener('abort',revoke,{once:true});
    pending.add(controller);
    let pull: (() => void) | undefined;
    let wanted = false;
    port.onmessage = ({data}) => {
      if (data === 'cancel') controller.abort();
      if (data === 'pull') { wanted = true; pull?.(); }
    };
    const wake = () => pull?.();
    controller.signal.addEventListener('abort',wake,{once:true});
    void (async () => {
      if (msg.type === 'atomcode.dsh.command') {
        if (msg.agentId !== session) throw Error('Command session unavailable');
        if (selectedCall && (!lifetime || lifetime.aborted || msg.action.instance !== command?.instance))
          throw Error('Selected command changed');
        const binding = {session,generation,packageName,digest};
        const value = msg.action?.method === 'events/next'
          ? await nextRevision(binding,msg.action.after,controller.signal)
          : await callDshBrowserCommand(binding,msg.action,controller.signal);
        port.postMessage({value});
        return;
      }
      const {method,path,headers,body} = msg;
      const history = msg.type === 'atomcode.dsh.command-history';
      if (history && (msg.session !== session || !['page','follow'].includes(msg.operation))) throw Error('Invalid command history binding');
      const response = history ? await openDshCommandHistory({session,generation,packageName,digest},{
        operation:msg.operation,maxMessages:msg.maxMessages,turnWindow:msg.turnWindow,
        beforeSeq:msg.beforeSeq,throughSeq:msg.throughSeq,
      },controller.signal) : await openDshRoute({session,generation,packageName,digest,method,path,headers,body},controller.signal);
      const reader = response.body!.pipeThrough(new TextDecoderStream()).getReader();
      let buffer = '';
      try {
        while (true) {
          const newline = buffer.indexOf('\n');
          if (newline < 0) {
            const next = await reader.read();
            if (next.done) throw Error('Plugin response interrupted');
            buffer += next.value;
            continue;
          }
          const row = JSON.parse(buffer.slice(0,newline));
          buffer = buffer.slice(newline+1);
          if (row.error) throw Error(row.error);
          if (row.done) { port.postMessage(history ? row : {done:true}); return; }
          if (history || typeof row.data === 'string') {
            if (!wanted && !controller.signal.aborted) await new Promise<void>(resolve => {pull=resolve;});
            controller.signal.throwIfAborted();
            pull = undefined;
            wanted = false;
          }
          port.postMessage(row);
        }
      } finally { reader.releaseLock(); }
    })().catch(error => port.postMessage({error:String(error)})).finally(() => {
      controller.abort();
      port.close();
      lifetime?.removeEventListener('abort',revoke);
      pending.delete(controller);
    });
  };
  window.addEventListener('message',receive);
  return () => {
    window.removeEventListener('message',receive);
    for (const controller of pending) controller.abort();
  };
}
