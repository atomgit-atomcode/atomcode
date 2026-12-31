/** What closes on Escape, or waits for an answer: it takes the key before the
 * running turn does. */
const OCCUPIES_ESCAPE = 'dialog[open], [role=dialog], [role=menu], [role=listbox], [aria-modal=true], .modal-overlay,'
  + ' .interaction-dock-card, .capability-page, .slash-popover, .at-popover, .attach-popover, .model-dropdown, .item-menu,'
  + ' .group-by-menu, .search-bar-input, .info-over .session-info, .input-box [aria-expanded=true],'
  + ' [aria-haspopup][aria-expanded=true]';
const TYPING_ELSEWHERE = 'input, select, textarea:not(.message-input), [contenteditable=true], .xterm, iframe';

export type StopKey = Pick<KeyboardEvent, 'key' | 'repeat' | 'defaultPrevented' | 'isComposing' | 'keyCode' | 'altKey' | 'ctrlKey' | 'shiftKey' | 'metaKey'>;

export function isPlainEscape(event: StopKey): boolean {
  return event.key === 'Escape' && !event.repeat && !event.defaultPrevented && !event.isComposing && event.keyCode !== 229
    && !event.altKey && !event.ctrlKey && !event.shiftKey && !event.metaKey;
}

/** Escape stops the running turn from the conversation or from an unfocused
 * page. Decided before anything reacts to the key, since a menu that closes on
 * it is gone afterwards and its Escape would stop the turn as well. */
export function connectEscapeStop(stop: () => void): () => void {
  function key(event: KeyboardEvent) {
    if (!isPlainEscape(event)) return;
    const target = event.target instanceof Element ? event.target : document.body;
    if (target !== document.body && !target.closest('[data-conversation-region]')) return;
    if (target.closest(TYPING_ELSEWHERE)) return;
    if ([...document.querySelectorAll(OCCUPIES_ESCAPE)].some(element => element.getClientRects().length)) return;
    event.preventDefault();
    stop();
  }
  window.addEventListener('keydown', key, true);
  return () => window.removeEventListener('keydown', key, true);
}
