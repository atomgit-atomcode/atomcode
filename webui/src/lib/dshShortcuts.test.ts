import assert from 'node:assert/strict';
import test from 'node:test';
import {acceptsWebShortcut,connectShortcuts} from './dshShortcuts.ts';

test('only the unique live owner receives a matching composer command', async () => {
  const host = new EventTarget();
  let focused:string | null = null;
  class Editor {
    getAttribute() { return focused; }
    closest(selector:string) { return (selector.startsWith('textarea') || selector === '[data-conversation-session]' && focused !== null) ? this : null; }
  }
  const descriptors = Object.getOwnPropertyDescriptors(globalThis);
  const globals:Record<string,unknown> = {window:host,Element:Editor,document:Object.assign(new EventTarget(),{querySelectorAll:() => []}),navigator:{platform:'MacIntel'}};
  for (const [key,value] of Object.entries(globals)) Object.defineProperty(globalThis,key,{value,configurable:true});
  const channels = [new MessageChannel(),new MessageChannel()];
  const row = {id:'fixture.open',code:'KeyP',regions:['editable'],modifiers:['meta','shift']};
  const disconnect = channels.map(channel => connectShortcuts(channel.port1,'first',[row]));
  function press(code:string) {
    const event = Object.assign(new Event('keydown',{cancelable:true}),{code,metaKey:true,shiftKey:true,getModifierState:()=>false});
    Object.defineProperty(event,'target',{value:new Editor()});
    host.dispatchEvent(event);
    return event.defaultPrevented;
  }
  try {
    assert.equal(press('KeyP'),false);
    for (const regions of [['terminal'],[]]) {
      const changed = new Promise<void>(resolve => channels[1].port1.addEventListener('message',() => resolve(),{once:true}));
      channels[1].port2.postMessage({type:'atomcode.dsh.shortcuts',rows:[{...row,id:'fixture.other',regions}]});
      await changed;
      assert.equal(press('KeyP'),false);
    }
    disconnect[1]();
    disconnect[1] = connectShortcuts(channels[1].port1,'second',[row]);
    assert.equal(press('KeyP'),false);
    focused = 'unbound';
    assert.equal(press('KeyP'),false);
    for (const [index,session] of ['first','second'].entries()) {
      focused = session;
      const received = new Promise(resolve => { channels[index].port2.onmessage = event => resolve(event.data); });
      assert.equal(press('KeyP'),true);
      assert.equal((await received as {id:string}).id,row.id);
    }
    disconnect[1]();
    focused = null;
    assert.equal(press('KeyX'),false);
    document.dispatchEvent(new Event('compositionstart'));
    assert.equal(press('KeyP'),false);
    document.dispatchEvent(new Event('compositionend'));
    assert.equal(press('KeyP'),false);
    const result = new Promise(resolve => { channels[0].port2.onmessage = event => resolve(event.data); });
    assert.equal(press('KeyP'),true);
    assert.deepEqual(await result,{type:'atomcode.dsh.shortcut-run',id:row.id,code:row.code,region:'editable',modifiers:row.modifiers});
    const changed = new Promise<void>(resolve => channels[0].port1.addEventListener('message',() => resolve(),{once:true}));
    channels[0].port2.postMessage({type:'atomcode.dsh.shortcuts',rows:[{...row,code:'Comma'}]});
    await changed;
    assert.equal(press('KeyP'),false);
    assert.equal(press('Comma'),true);
    disconnect[0]();
    assert.equal(press('Comma'),false);
  } finally {
    disconnect.forEach(off => off());
    channels.forEach(channel => { channel.port1.close(); channel.port2.close(); });
    for (const key of Object.keys(globals)) {
      if (descriptors[key]) Object.defineProperty(globalThis,key,descriptors[key]);
      else Reflect.deleteProperty(globalThis,key);
    }
  }
});

test('platform profiles admit punctuation, function keys and three-modifier chords', () => {
  assert.ok(acceptsWebShortcut('Backquote',['control'],'MacIntel'));
  assert.ok(acceptsWebShortcut('F12',['control','shift','alt'],'MacIntel'));
  assert.ok(acceptsWebShortcut('Digit1',['control','alt'],'Win32'));
  assert.ok(acceptsWebShortcut('Comma',['meta'],'iPad'));
  assert.ok(acceptsWebShortcut('Slash',['control'],'Linux x86_64'));
  assert.equal(acceptsWebShortcut('KeyV',['control'],'Win32'),false);
  assert.equal(acceptsWebShortcut('KeyA',['shift'],'MacIntel'),false);
  assert.equal(acceptsWebShortcut('F12',['control','shift','alt'],'Linux'),false);
  assert.equal(acceptsWebShortcut('F25',['control','alt'],'Win32'),false);
  assert.equal(acceptsWebShortcut('Enter',['meta','meta','meta'],'MacIntel'),false);
});
