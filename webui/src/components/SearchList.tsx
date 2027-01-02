import { ComponentChildren } from 'preact';
import { useId, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { SearchIcon } from './icons';

/** A list to search and pick from, inside a form. The keyboard stays in the
 * search box: arrows light a row, Enter takes it. */
export function SearchList<T>({
  label,
  placeholder,
  items,
  keyOf,
  matches,
  onPick,
  picked,
  blocked = () => false,
  multiple = false,
  focus = false,
  empty,
  tools,
  row,
}: {
  label: string;
  placeholder: string;
  items: readonly T[];
  keyOf: (item: T) => string;
  matches: (item: T, query: string) => boolean;
  onPick: (item: T) => void;
  picked: (item: T) => boolean;
  /** Shown, but not to be picked. */
  blocked?: (item: T) => boolean;
  /** Several can be picked: a pick is part of what the form holds. */
  multiple?: boolean;
  /** Start in the search box. */
  focus?: boolean;
  empty: string;
  /** Under the search box, for the rows it left. */
  tools?: (visible: T[]) => ComponentChildren;
  row: (item: T) => ComponentChildren;
}) {
  const id = useId();
  const [query, setQuery] = useState('');
  const [lit, setLit] = useState<string | null>(null);
  const search = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const visible = items.filter((item) => matches(item, query));
  const at = Math.max(0, visible.findIndex((item) => keyOf(item) === lit));

  useLayoutEffect(() => {
    // On a phone the keyboard would cover the list nobody asked to search yet.
    if (focus && !window.matchMedia('(pointer: coarse)').matches) search.current?.focus({ preventScroll: true });
  }, []);

  const light = (index: number) => {
    if (!visible[index]) return;
    setLit(keyOf(visible[index]));
    const box = list.current;
    const option = box?.children[index] as HTMLElement | undefined;
    // Only the list moves, never the page around it.
    if (box && option) box.scrollTop = Math.min(option.offsetTop, Math.max(box.scrollTop, option.offsetTop + option.offsetHeight - box.clientHeight));
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.key === 'Escape' && query) {
      e.stopPropagation();
      setQuery('');
      setLit(null);
    } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      light(at + (e.key === 'ArrowDown' ? 1 : -1));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (visible[at] && !blocked(visible[at])) onPick(visible[at]);
    }
  };

  return (
    <div class="search-list">
      <label class="model-menu-search">
        <SearchIcon />
        <input ref={search} type="text" value={query} placeholder={placeholder} aria-label={placeholder}
          role="combobox" aria-expanded="true" aria-controls={id} autocomplete="off" spellcheck={false}
          aria-activedescendant={visible[at] ? `${id}-${at}` : undefined}
          onKeyDown={onKeyDown}
          onInput={(e) => {
            // Searching changes nothing in the form around it.
            e.stopPropagation();
            setQuery(e.currentTarget.value);
            setLit(null);
            list.current?.scrollTo({ top: 0 });
          }} />
      </label>
      {tools?.(visible)}
      <div class="search-list-rows" id={id} role="listbox" aria-label={label} aria-multiselectable={multiple} ref={list}>
        {visible.map((item, index) => (
          <button key={keyOf(item)} id={`${id}-${index}`} type="button" role="option" tabIndex={-1}
            class={'search-list-row' + (index === at ? ' lit' : '')} aria-selected={picked(item)}
            disabled={blocked(item)} data-edits={multiple || undefined}
            onPointerMove={(e) => { if (e.pointerType === 'mouse' && index !== at) setLit(keyOf(item)); }}
            onClick={() => { setLit(keyOf(item)); onPick(item); }}>
            {row(item)}
          </button>
        ))}
      </div>
      {visible.length === 0 && <p class="field-hint" role="status">{empty}</p>}
    </div>
  );
}
