import { CheckIcon, GearIcon, InfoIcon, SearchIcon } from './icons';
import { ComponentChildren } from 'preact';
import { useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { ModelInfo } from '../api';
import { groupModels, modelName } from '../lib/modelMenu';
import { formatTokens } from '../lib/providerForm';
import { useT } from '../settings';

/** The menu over the composer's model button: every model by provider, the
 * reasoning effort of the one in use, and the way to the provider settings.
 *
 * The keyboard stays in the search box: arrows light a row, Enter takes it. */
export function ModelMenu({
  models,
  current,
  initialQuery,
  waiting,
  style,
  onPick,
  onCard,
  onManage,
  onClose,
  children,
}: {
  models: ModelInfo[];
  current?: ModelInfo;
  initialQuery: string;
  /** Why there are no models to list yet. */
  waiting?: string;
  style?: Record<string, string>;
  onPick: (model: ModelInfo) => void;
  onCard: (model: ModelInfo) => void;
  onManage?: () => void;
  onClose: () => void;
  /** The effort control of the model in use, when it has one. */
  children?: ComponentChildren;
}) {
  const t = useT();
  const [query, setQuery] = useState(initialQuery);
  // The order is settled when the menu opens: a pick must not send the row
  // just clicked to the top from under the pointer.
  const [lead] = useState(current?.provider);
  const groups = useMemo(() => groupModels(models, query, lead), [models, query, lead]);
  const rows = groups.flatMap((group) => group.models);
  const [lit, setLit] = useState<string | null>(null);
  const at = Math.max(0, rows.findIndex((model) => model.provider === lit));
  const list = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const inUse = (model: ModelInfo) => model.provider === current?.provider && model.model === current?.model;

  useLayoutEffect(() => {
    // On a phone the keyboard would cover the list nobody asked to search yet.
    if (!window.matchMedia('(pointer: coarse)').matches) search.current?.focus();
  }, []);

  const light = (index: number) => {
    const row = rows[index];
    if (!row) return;
    setLit(row.provider);
    list.current?.querySelector(`[data-row="${index}"]`)?.scrollIntoView({ block: 'nearest' });
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.key === 'Escape') {
      // What was typed goes first, then the menu.
      e.stopPropagation();
      if (query) { setQuery(''); setLit(null); } else onClose();
      return;
    }
    if (e.target !== search.current) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      light(Math.min(rows.length - 1, Math.max(0, at + (e.key === 'ArrowDown' ? 1 : -1))));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (rows[at]) onPick(rows[at]);
    }
  };

  let index = -1;
  return (
    <div class="model-dropdown model-menu" style={style} role="dialog" aria-label={t('model.label')} onKeyDown={onKeyDown}>
      <label class="model-menu-search">
        <SearchIcon />
        <input ref={search} type="text" value={query} placeholder={t('model.search')} aria-label={t('model.search')}
          role="combobox" aria-expanded="true" aria-controls="model-menu-list" autocomplete="off" spellcheck={false}
          aria-activedescendant={rows[at] ? `model-menu-row-${at}` : undefined}
          onInput={(e) => { setQuery(e.currentTarget.value); setLit(null); list.current?.scrollTo({ top: 0 }); }} />
      </label>
      <div class="model-choice-list" id="model-menu-list" role="listbox" aria-label={t('model.label')} ref={list}>
        {groups.map((group) => (
          <div key={group.id} role="group" aria-label={group.label}>
            <div class="model-menu-account" aria-hidden="true">{group.label}</div>
            {group.models.map((model) => {
              const row = ++index;
              const facts = [
                model.supports_vision && t('providers.vision'),
                model.context_window ? formatTokens(model.context_window) : '',
              ].filter(Boolean);
              return (
                <div class={'model-card-row' + (row === at ? ' lit' : '')} key={model.provider} data-row={row}
                  onPointerMove={(e) => { if (e.pointerType === 'mouse' && row !== at) setLit(model.provider); }}>
                  <button class={'model-item' + (inUse(model) ? ' active' : '')} type="button" role="option" tabIndex={-1}
                    id={`model-menu-row-${row}`} aria-selected={inUse(model)} title={model.provider} onClick={() => onPick(model)}>
                    <span class="menu-item-text">
                      <span class="model-item-model">{modelName(model)}</span>
                      {modelName(model) !== model.model && <span class="mode-item-desc">{model.model}</span>}
                    </span>
                    {facts.length > 0 && <span class="model-item-facts">{facts.join(' · ')}</span>}
                    <span class="menu-item-check">{inUse(model) && <span class="model-choice-check"><CheckIcon size={16} /></span>}</span>
                  </button>
                  <button type="button" class="model-card-info" tabIndex={row === at ? 0 : -1}
                    aria-label={`${t('cards.open')}: ${model.model}`} title={t('cards.open')} onClick={() => onCard(model)}>
                    {model.model_card_status === 'no_public_data' ? t('cards.noPublicBadge') : <InfoIcon size={14} />}
                  </button>
                </div>
              );
            })}
          </div>
        ))}
        {rows.length === 0 && <p class="model-menu-empty" role="status">{waiting ?? t('model.noMatch')}</p>}
      </div>
      {children}
      {onManage && (
        <button class="model-menu-manage" type="button" onClick={onManage}><GearIcon size={14} />{t('model.manage')}</button>
      )}
    </div>
  );
}

/** The same menu with nothing to choose from: how to get a first model. */
export function NoModelMenu({ style, onAdd, onSignIn, onClose }: {
  style?: Record<string, string>;
  onAdd?: () => void;
  onSignIn?: () => void;
  onClose: () => void;
}) {
  const t = useT();
  const first = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => first.current?.focus(), []);
  return (
    <div class="model-dropdown model-menu model-menu-none" style={style} role="dialog" aria-label={t('model.label')}
      onKeyDown={(e) => { if (e.key === 'Escape') { e.stopPropagation(); onClose(); } }}>
      <strong>{t('model.noneTitle')}</strong>
      <p>{t('model.noneBody')}</p>
      <div class="model-menu-none-actions">
        {onSignIn && <button ref={first} class="btn btn-primary" type="button" onClick={onSignIn}>{t('model.signIn')}</button>}
        {onAdd && <button class="btn" type="button" onClick={onAdd}>{t('providers.addProvider')}</button>}
      </div>
    </div>
  );
}
