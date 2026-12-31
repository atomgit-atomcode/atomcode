// Each elected package document receives only its own matched command.
interface Binding {id:string; code:string; modifiers:string[]; regions:string[]; observe?:boolean; interval?:number}
const owners = new Map<MessagePort,{session:string; rows:Binding[]}>();

const catalogChanges = new EventTarget();

export function watchConversationStop(session: string, activate: () => () => void): () => void {
  let owner: MessagePort | undefined;
  let release: (() => void) | undefined;
  const refresh = () => {
    const next = conversationStopOwner(session);
    if (owner === next) return;
    release?.();
    owner = next;
    release = owner ? activate() : undefined;
  };
  catalogChanges.addEventListener('change', refresh);
  refresh();
  return () => { catalogChanges.removeEventListener('change', refresh); release?.(); };
}

// The isolated frame owns command resolution. Recheck the pinned DSH Web
// profile here because the keyboard event is consumed in the parent document.
export function acceptsWebShortcut(code:string, modifiers:string[], device:string): boolean {
  if (!/^(?:Key[A-Z]|Digit[0-9]|F(?:[1-9]|1[0-9]|2[0-4])|Slash|Comma|Period|Backslash|Backquote|Minus|Equal|BracketLeft|BracketRight|Semicolon|Quote|Enter|Escape|Space|Tab|Backspace|Delete|Arrow(?:Up|Down|Left|Right))$/.test(code)) return false;
  if (new Set(modifiers).size !== modifiers.length ||
      !modifiers.every(mod => ['control','alt','shift','meta'].includes(mod))) return false;
  const mac = /darwin|mac|iphone|ipad/i.test(device);
  const primary = modifiers.includes(mac ? 'meta' : 'control');
  if (mac || /win/i.test(device)) {
    if (modifiers.length >= 3) return true;
    if (modifiers.length === 1 && (primary && ['Comma','Backslash'].includes(code) ||
        code === 'Backquote' && modifiers.includes('control'))) return true;
    if (modifiers.length === 2 && primary && (modifiers.includes('alt') || modifiers.includes('shift'))) return true;
  }
  return primary && (modifiers.length === 1 && code === 'Slash' ||
    modifiers.length === 2 && modifiers.includes('shift') && ['Comma','Period'].includes(code));
}

function isConversationStop(row: Binding): boolean {
  return row.id === 'response.stop' && row.code === 'Escape' && !row.modifiers.length && !row.regions.length;
}

/** The plugin that defined its own way to stop this conversation, if one did. */
export function conversationStopOwner(session: string): MessagePort | undefined {
  let owner: MessagePort | undefined;
  for (const [port, entry] of owners) {
    if (entry.session !== session || !entry.rows.some(isConversationStop)) continue;
    if (owner) return;
    owner = port;
  }
  return owner;
}

function stopInterval(port: MessagePort): number {
  const interval = owners.get(port)?.rows.find(isConversationStop)?.interval;
  return typeof interval === 'number' && Number.isInteger(interval) && interval > 0 && interval <= 2147483646 ? interval : 500;
}

const modal = 'dialog[open], [role=dialog], [aria-modal=true], .interaction-dock-card';
function watchModals(active: () => boolean, reset: () => void) {
  const containsModal = (node: Node) => node instanceof Element && (node.matches(modal) || node.querySelector(modal) !== null);
  function changed(records: MutationRecord[]) {
    if (!active()) return;
    if (records.some(record => record.type === 'attributes'
      ? containsModal(record.target) || record.oldValue === 'true' || record.oldValue === 'dialog' ||
        record.attributeName === 'open' && record.target instanceof HTMLDialogElement
      : [...record.addedNodes, ...record.removedNodes].some(containsModal))) reset();
  }
  const observer = new MutationObserver(changed);
  observer.observe(document.documentElement, {subtree:true,childList:true,attributes:true,
    attributeFilter:['role','aria-modal','open'],attributeOldValue:true});
  return { flush: () => changed(observer.takeRecords()), dispose: () => observer.disconnect() };
}

// Focus in the main document belongs to the host conversation. The isolated
// package document handles its own keyboard events through the DSH service.
export function connectConversationStop(session: string, stop: () => void): () => void {
  let first: { port: MessagePort; region: Element; at: number } | undefined;
  const reset = () => { first = undefined; };
  const modalWatch = watchModals(() => Boolean(first), reset);
  let pending: number | undefined;
  let guarded = false;
  function capture(event: KeyboardEvent) {
    if (pending !== undefined || event.code !== 'Escape') reset();
    window.clearTimeout(pending);
    guarded = composing || compositionEnded || deadKey;
    pending = window.setTimeout(() => { pending = undefined; reset(); }, 0);
  }
  function key(event: KeyboardEvent) {
    window.clearTimeout(pending);
    pending = undefined;
    modalWatch.flush();
    const port = conversationStopOwner(session);
    const target = event.composedPath().find((item): item is Element => item instanceof Element);
    const region = target?.closest('[data-conversation-region]');
    if (!port || !region || target?.closest('[data-conversation-session]')?.getAttribute('data-conversation-session') !== session ||
        event.code !== 'Escape' || event.repeat || event.defaultPrevented || event.isComposing || event.keyCode === 229 ||
        guarded || event.altKey || event.ctrlKey || event.shiftKey || event.metaKey ||
        target.closest('.xterm, [inert], iframe, input[type=password], [data-approval-key]') ||
        [...document.querySelectorAll(modal)].some(el => el.getClientRects().length)) {
      reset();
      return;
    }
    event.preventDefault();
    const now = performance.now();
    if (first?.port === port && first.region === region && now - first.at <= stopInterval(port)) {
      reset();
      stop();
    } else {
      first = { port, region, at: now };
    }
  }
  window.addEventListener('keydown', capture, true);
  window.addEventListener('keydown', key);
  window.addEventListener('blur', reset);
  const resets = ['compositionstart', 'compositionend', 'focusin', 'pointerdown'];
  for (const type of resets) document.addEventListener(type, reset, true);
  return () => {
    modalWatch.dispose();
    window.clearTimeout(pending);
    window.removeEventListener('keydown', capture, true);
    window.removeEventListener('keydown', key);
    window.removeEventListener('blur', reset);
    for (const type of resets) document.removeEventListener(type, reset, true);
    reset();
  };
}

function bindings(value:unknown): Binding[] {
  return Array.isArray(value) ? value.filter(row => row && typeof row.id === 'string' &&
    typeof row.code === 'string' && Array.isArray(row.regions) && Array.isArray(row.modifiers) &&
    row.secondCode === undefined && (acceptsWebShortcut(row.code,row.modifiers,navigator.platform) || isConversationStop(row))) : [];
}

let composing = false;
let compositionEnded = false;
let deadKey = false;
function startComposition() { composing = true; }
function endComposition() { composing = false; compositionEnded = true; }
function releaseComposition() { compositionEnded = false; }
function resetKeyboard() { composing = false; compositionEnded = false; deadKey = false; }

let lastFixed: { port: MessagePort; target: Element } | undefined;
let fixedModals: ReturnType<typeof watchModals> | undefined;
let missedKey: ReturnType<typeof setTimeout> | undefined;
function resetFixed() {
  lastFixed?.port.postMessage({type:'atomcode.dsh.shortcut-fixed',reset:true});
  lastFixed = undefined;
  fixedModals?.dispose();
  fixedModals = undefined;
}
function captureKey() {
  if (!lastFixed) return;
  if (missedKey !== undefined) resetFixed();
  clearTimeout(missedKey);
  missedKey = setTimeout(() => { missedKey = undefined; resetFixed(); },0);
}

function keyboard(event:KeyboardEvent) {
  clearTimeout(missedKey);
  missedKey = undefined;
  fixedModals?.flush();
  const commandDeadKey = event.key === 'Dead' && event.code === 'KeyN' &&
    /darwin|mac|iphone|ipad/i.test(navigator.platform) && event.metaKey && event.altKey && !event.ctrlKey && !event.shiftKey;
  const guarded = composing || compositionEnded || deadKey || event.isComposing || event.keyCode === 229;
  compositionEnded = false;
  deadKey = event.key === 'Dead';
  if (event.defaultPrevented || event.repeat || guarded || (deadKey && !commandDeadKey) ||
      event.getModifierState('AltGraph') || !(event.metaKey || event.ctrlKey || event.altKey)) return resetFixed();
  const path = event.composedPath().filter((item):item is Element => item instanceof Element);
  const target = path[0] ?? (event.target instanceof Element ? event.target : document.activeElement);
  if (!target || [target,...path].some(el => el.closest('input[type=password]')) ||
      [...document.querySelectorAll('[role=dialog],[aria-modal=true],dialog[open],.interaction-dock-card')].some(el => el.getClientRects().length)) return resetFixed();
  const region = [target,...path].some(el => el.closest('.xterm')) ? 'terminal' :
    target.closest('textarea,input,select,[contenteditable=true],[contenteditable=""]') ? 'editable' : 'page';
  const mods = [event.ctrlKey && 'control',event.altKey && 'alt',event.shiftKey && 'shift',event.metaKey && 'meta'].filter(Boolean);
  const matches = [];
  const occurrence = target.closest('[data-conversation-session]');
  const session = occurrence?.getAttribute('data-conversation-session');
  // Outside a conversation, application shortcuts have a destination only
  // when every participating document belongs to the same session.
  if (!occurrence && new Set(Array.from(owners.values(), owner => owner.session)).size > 1) return resetFixed();
  for (const [port,owner] of owners) {
    if (occurrence && owner.session !== session) continue;
    for (const row of owner.rows) {
      if (row.code === event.code && row.modifiers.length === mods.length &&
          mods.every(mod => row.modifiers.includes(String(mod)))) matches.push({port,row});
    }
  }
  if (!matches.length) return resetFixed();
  const {port,row} = matches[0];
  // A fixed sequence can reserve the same key twice, or share its prefix
  // across multiple bindings for the same action.
  if (matches.slice(1).some(match => match.port !== port || !row.observe || !match.row.observe ||
      row.id !== match.row.id)) return resetFixed();
  if (row.observe === true && !row.regions.length) {
    if (lastFixed && (lastFixed.port !== port || lastFixed.target !== target)) resetFixed();
    event.preventDefault();
    if (commandDeadKey) deadKey = false;
    lastFixed = {port,target};
    fixedModals ??= watchModals(() => Boolean(lastFixed),resetFixed);
    port.postMessage({type:'atomcode.dsh.shortcut-fixed',id:row.id,code:row.code,modifiers:row.modifiers,region});
    return;
  }
  resetFixed();
  if (!row.regions.includes(region)) return;
  event.preventDefault();
  if (commandDeadKey) deadKey = false;
  port.postMessage({type:'atomcode.dsh.shortcut-run',id:row.id,code:row.code,modifiers:row.modifiers,region});
}

export function connectShortcuts(port:MessagePort,session:string,initial:unknown) {
  if (!owners.size) {
    document.addEventListener('compositionstart',startComposition,true);
    document.addEventListener('compositionend',endComposition,true);
    document.addEventListener('keyup',releaseComposition,true);
    window.addEventListener('blur',resetKeyboard);
    window.addEventListener('keydown',captureKey,true);
    window.addEventListener('keydown',keyboard);
    for (const type of ['focusin','pointerdown','compositionstart','compositionend']) document.addEventListener(type,resetFixed,true);
    window.addEventListener('blur',resetFixed);
  }
  owners.set(port,{session,rows:bindings(initial)});
  catalogChanges.dispatchEvent(new Event('change'));
  function update({data}:MessageEvent) {
    if (data?.type === 'atomcode.dsh.shortcuts') {
      if (lastFixed?.port === port) resetFixed();
      owners.set(port,{session,rows:bindings(data.rows)});
      catalogChanges.dispatchEvent(new Event('change'));
    }
  }
  port.addEventListener('message',update);
  port.start();
  return () => {
    port.removeEventListener('message',update);
    if (lastFixed?.port === port) resetFixed();
    owners.delete(port);
    catalogChanges.dispatchEvent(new Event('change'));
    if (!owners.size) {
      clearTimeout(missedKey);
      missedKey = undefined;
      for (const type of ['focusin','pointerdown','compositionstart','compositionend']) document.removeEventListener(type,resetFixed,true);
      window.removeEventListener('blur',resetFixed);
      window.removeEventListener('keydown',captureKey,true);
      window.removeEventListener('keydown',keyboard);
      window.removeEventListener('blur',resetKeyboard);
      document.removeEventListener('compositionstart',startComposition,true);
      document.removeEventListener('compositionend',endComposition,true);
      document.removeEventListener('keyup',releaseComposition,true);
      resetKeyboard();
    }
  };
}
