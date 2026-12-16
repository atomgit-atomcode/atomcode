// Both local and host-triggered recovery must respect a newly focused control.
export function restoreChatInput(doc: Document, input: HTMLTextAreaElement | null) {
  if (input && (doc.activeElement === doc.body || doc.activeElement === input)) {
    input.focus();
  }
}

// A bare Alt may reach the webview before the host observes the OS window blur.
export function mountChatInputFocus(
  win: Window,
  textareaRef: { readonly current: HTMLTextAreaElement | null },
  postMessage: (message: unknown) => void,
) {
  const windowsClient = /Windows/i.test(win.navigator.userAgent);
  if (!windowsClient) return;
  let altHeld = false;
  let inputHeldFocusAtBlur = false;
  const isInputAlt = (event: KeyboardEvent) =>
    event.target === textareaRef.current
    && !event.ctrlKey && !event.shiftKey && !event.metaKey
    && !event.getModifierState('AltGraph');
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Alt') {
      altHeld = isInputAlt(event);
      if (altHeld) event.preventDefault();
    } else if (event.key !== 'Tab') {
      altHeld = false;
    }
  };
  const onKeyUp = (event: KeyboardEvent) => {
    if (event.key === 'Alt') {
      if (isInputAlt(event)) event.preventDefault();
      altHeld = false;
    }
  };
  const reportBlur = () => {
    const focused = textareaRef.current !== null && win.document.activeElement === textareaRef.current;
    inputHeldFocusAtBlur = focused;
    postMessage({
      type: 'chatInputFocusState',
      focused,
      windowsClient,
      altHeld,
    });
  };
  // Restore before the delayed Alt keyup can open the workbench menu.
  // Consume the gesture even when another control has focus or keyup never arrives.
  const onWindowFocus = () => {
    const restore = inputHeldFocusAtBlur && altHeld;
    inputHeldFocusAtBlur = false;
    altHeld = false;
    if (restore) restoreChatInput(win.document, textareaRef.current);
  };
  win.addEventListener('keydown', onKeyDown);
  win.addEventListener('keyup', onKeyUp);
  win.addEventListener('blur', reportBlur);
  win.addEventListener('focus', onWindowFocus);
  return () => {
    win.removeEventListener('keydown', onKeyDown);
    win.removeEventListener('keyup', onKeyUp);
    win.removeEventListener('blur', reportBlur);
    win.removeEventListener('focus', onWindowFocus);
  };
}
