import { ChevronDown } from './icons';
import { relayPage } from '../lib/transport';
import { ModelCardDialog } from './ModelCardDialog';
import { ModelMenu, NoModelMenu } from './ModelMenu';
import { useState, useEffect, useLayoutEffect, useRef } from 'preact/hooks';
import { getModels, ModelInfo, postLiveReasoningEffort, ReasoningEffortError } from '../api';
import { useT } from '../settings';
import { displayedModel, type RuntimeModelIdentity } from '../lib/modelIdentity';
import { accountHint, modelName } from '../lib/modelMenu';
import { useComposerToolbarHold } from '../lib/composerFocus';
import { MsgKey } from '../i18n';

// Endpoint-declared reasoning effort levels. `null` returns to the model's
// own default while retaining its configured capability.
const EFFORT_OPTIONS: { val: string | null; key: MsgKey }[] = [
  { val: null, key: 'effort.default' },
  { val: 'low', key: 'effort.low' },
  { val: 'medium', key: 'effort.medium' },
  { val: 'high', key: 'effort.high' },
  { val: 'xhigh', key: 'effort.xhigh' },
  { val: 'max', key: 'effort.max' },
];

function areModelsEqual(a: ModelInfo[], b: ModelInfo[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const ma = a[i];
    const mb = b[i];
    if (
      ma.provider !== mb.provider ||
      ma.model !== mb.model ||
      ma.display_name !== mb.display_name ||
      ma.account !== mb.account ||
      ma.account_label !== mb.account_label ||
      ma.is_default !== mb.is_default ||
      ma.model_card_id !== mb.model_card_id ||
      ma.model_card_status !== mb.model_card_status ||
      ma.context_window !== mb.context_window ||
      ma.supports_vision !== mb.supports_vision ||
      ma.effort_applicable !== mb.effort_applicable ||
      ma.reasoning_effort !== mb.reasoning_effort ||
      (ma.effort_levels ?? []).join(',') !== (mb.effort_levels ?? []).join(',')
    ) {
      return false;
    }
  }
  return true;
}

export function ModelSelector({
  value,
  runtime,
  currentTurn,
  liveEffort,
  effortBlocked = false,
  onError,
  onChange,
  onDefaultChange,
  onEffortChange,
  openRequest,
  onOpened,
  onModels,
  onManage,
  onSignIn,
}: {
  value: string | null;
  runtime?: RuntimeModelIdentity | null;
  currentTurn?: RuntimeModelIdentity | null;
  liveEffort?: string | null;
  effortBlocked?: boolean;
  onError?: (message: string) => void;
  onChange: (p: string) => void;
  onDefaultChange?: (p: string) => void;
  onEffortChange?: (provider: string, effort: string | null) => void;
  /** Open the menu from elsewhere (`/model`), searching for `query`. */
  openRequest?: { query: string } | null;
  /** The request was taken: it must not open the menu again when the composer
   * moves and this button is built anew. */
  onOpened?: () => void;
  /** The list as the daemon last sent it. */
  onModels?: (models: ModelInfo[]) => void;
  /** Open the provider settings, on the form that adds one when `add`. */
  onManage?: (add: boolean) => void;
  onSignIn?: () => void;
}) {
  const t = useT();
  const [models, setModels] = useState<ModelInfo[]>([]);
  // Known once a list has arrived: an empty one then means nothing is set up.
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [cardModel, setCardModel] = useState<ModelInfo | null>(null);
  const [effortSaving, setEffortSaving] = useState(false);
  const [effortError, setEffortError] = useState<string | null>(null);
  // undefined = "show the provider's persisted value"; a string/null is a
  // local override after the user picks one (config isn't re-fetched).
  const [effortOverride, setEffortOverride] = useState<string | null | undefined>(undefined);
  const ref = useRef<HTMLDivElement>(null);
  const [effortDraft, setEffortDraft] = useState<string | null | undefined>(undefined);
  const toolbarHold = useComposerToolbarHold();

  const empty = loaded && models.length === 0;
  const [popupStyle, setPopupStyle] = useState<{position: 'fixed'; left: string; right: string; width: string; top: string; bottom: string; maxHeight: string} | undefined>();
  useLayoutEffect(() => {
    if (!open) return;
    const position = () => {
      if (!ref.current) return;
      const rect = (ref.current.querySelector('.model-selector-trigger') ?? ref.current).getBoundingClientRect();
      const viewport = window.visualViewport;
      const visibleTop = viewport?.offsetTop ?? 0;
      const visibleBottom = visibleTop + (viewport?.height ?? window.innerHeight);
      const visibleLeft = viewport?.offsetLeft ?? 0;
      const visibleWidth = viewport?.width ?? window.innerWidth;
      const width = Math.max(0, Math.min(empty ? 300 : 380, visibleWidth - 24));
      const left = Math.max(visibleLeft + 12, Math.min(rect.right - width, visibleLeft + visibleWidth - width - 12));
      const above = Math.max(0, rect.top - visibleTop - 20);
      const below = Math.max(0, visibleBottom - rect.bottom - 20);
      const base = {position: 'fixed' as const, left: `${left}px`, right: 'auto', width: `${width}px`};
      // A phone on its side, or with its keyboard up, has room on neither side
      // of the button: the menu goes over it.
      const over = !empty && Math.max(above, below) < 300;
      setPopupStyle(over
        ? {...base, top: `${visibleTop + 8}px`, bottom: 'auto', maxHeight: `${Math.max(0, visibleBottom - visibleTop - 16)}px`}
        : above >= (empty ? 170 : 320) || above >= below
        ? {...base, top: 'auto', bottom: `${window.innerHeight - rect.top + 8}px`, maxHeight: `${Math.min(480, above)}px`}
        : {...base, top: `${rect.bottom + 8}px`, bottom: 'auto', maxHeight: `${Math.min(480, below)}px`});
    };
    position();
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(position);
    if (ref.current) observer?.observe(ref.current.querySelector('.model-selector-trigger') ?? ref.current);
    window.addEventListener('resize', position);
    window.addEventListener('scroll', position, true);
    window.visualViewport?.addEventListener('resize', position);
    window.visualViewport?.addEventListener('scroll', position);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', position);
      window.removeEventListener('scroll', position, true);
      window.visualViewport?.removeEventListener('resize', position);
      window.visualViewport?.removeEventListener('scroll', position);
    };
  }, [open, empty]);

  const modelsRef = useRef(models);
  modelsRef.current = models;
  const openRef = useRef(open);
  openRef.current = open;
  const onModelsRef = useRef(onModels);
  onModelsRef.current = onModels;

  useEffect(() => {
    let active = true;
    let pending = false;
    // Rows being chosen from do not change under the pointer; an open menu
    // with no rows yet is waiting for them.
    const choosing = () => openRef.current && modelsRef.current.length > 0;
    const refresh = () => {
      if (pending || (relayPage && document.hidden) || choosing()) return;
      pending = true;
      getModels().then((next) => {
        if (!active) return;
        setLoaded(true);
        setFailed(false);
        onModelsRef.current?.(next);
        if (choosing()) return;
        if (!areModelsEqual(modelsRef.current, next)) {
          setModels(next);
          const defaultModel = next.find((model) => model.is_default) ?? next[0];
          if (defaultModel) onDefaultChange?.(defaultModel.provider);
        }
      }).catch(() => { if (active) setFailed(true); }).finally(() => { pending = false; });
    };
    refresh();
    const timer = window.setInterval(refresh, relayPage ? 15_000 : 2_000);
    const onVisibility = () => {
      if (document.visibilityState === 'visible') refresh();
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      active = false;
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [onDefaultChange]);
  const close = () => {
    setOpen(false);
    ref.current?.querySelector<HTMLButtonElement>('.model-selector-trigger')?.focus();
  };
  useLayoutEffect(() => {
    if (!open) return;
    const h = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    // Inside the menu Esc is the menu's own; here it is pressed anywhere else.
    const escape = (e: KeyboardEvent) => { if (e.key === 'Escape') close(); };
    document.addEventListener('mousedown', h);
    document.addEventListener('keydown', escape);
    return () => { document.removeEventListener('mousedown', h); document.removeEventListener('keydown', escape); };
  }, [open]);
  useLayoutEffect(() => {
    if (!openRequest) return;
    setQuery(openRequest.query);
    setOpen(true);
    onOpened?.();
  }, [openRequest]);
  const current = displayedModel(models, value, runtime);
  const currentProvider = useRef(current?.provider);
  currentProvider.current = current?.provider;
  useEffect(() => { setEffortDraft(undefined); }, [open, current?.provider, liveEffort]);
  // Switching models resets the effort display back to the new model's
  // persisted value; capability declarations decide whether the selector appears.
  useEffect(() => { setEffortOverride(undefined); }, [current?.provider, current?.model]);
  useEffect(() => {
    if (liveEffort !== undefined) setEffortOverride(liveEffort);
  }, [liveEffort]);
  const effort = effortOverride !== undefined ? effortOverride : (current?.reasoning_effort ?? null);
  const effortLabel = (v: string | null): string => {
    const o = EFFORT_OPTIONS.find((x) => x.val === v) ?? EFFORT_OPTIONS[0];
    return o.val === v ? t(o.key) : (v ?? t('effort.default'));
  };
  const selectEffort = (v: string | null) => {
    if (effortBlocked || effortSaving || !current) return;
    const target = current.provider;
    const previous = effort;
    setEffortError(null);
    setEffortSaving(true);
    setEffortOverride(v);
    setEffortDraft(undefined);
    void postLiveReasoningEffort(v, target).then(() => {
      if (currentProvider.current === target) onEffortChange?.(target, v);
      // The write succeeded. A later list refresh failure must not undo that fact.
      void getModels().then(setModels).catch(() => {});
    }).catch((error) => {
      if (currentProvider.current === target) setEffortOverride(previous);
      const message = t(error instanceof ReasoningEffortError && error.activeTurn ? 'effort.busy' : 'effort.failed');
      if (onError) onError(message);
      else setEffortError(message);
    }).finally(() => setEffortSaving(false));
  };
  const hint = current ? accountHint(models, current) : '';
  const pick = (model: ModelInfo) => {
    const same = model.provider === current?.provider && model.model === current?.model;
    if (!same) onChange(model.provider);
    // A model that takes an effort level has one more thing to choose, and the
    // control for it is right below. Picking the one in use is being done.
    if (same || !model.effort_applicable) close();
  };
  const leave = (go?: () => void) => () => { setOpen(false); go?.(); };
  return (
    <div class={'model-controls' + (currentTurn ? ' has-pending-model' : '')}>
      {cardModel && <ModelCardDialog model={cardModel} onClose={() => setCardModel(null)} />}
      {effortError && <span role="alert">{effortError}</span>}
      {currentTurn && current && <span class="model-next-turn" role="status">{t('model.nextTurnStatus', {current:currentTurn.model??currentTurn.provider, next:current.model})}</span>}
      <div class={'model-selector unified-model-selector model-selector-up' + (hint ? ' names-account' : '')} ref={ref}>
        <button class="model-selector-trigger" title={current && (hint ? `${current.model} · ${hint}` : current.model)}
          aria-haspopup="dialog" aria-expanded={open}
          // Keeps the mobile composer expanded while the trigger is pressed — see lib/composerFocus.
          onPointerDown={toolbarHold.onPointerDown}
          onPointerUp={toolbarHold.onPointerUp}
          onPointerCancel={toolbarHold.onPointerCancel}
          onClick={() => { setQuery(''); setOpen((was) => !was); }} type="button">
          <span class="model-selector-label">{current ? modelName(current) : t(empty ? 'model.none' : 'model.label')}{currentTurn && <span class="model-next-turn-badge"> · {t('model.nextTurn')}</span>}</span>
          {hint && <span class="model-selector-provider">{hint}</span>}
          {current?.effort_applicable && effort !== null && <span class="model-effort-summary">{effortLabel(effort)}</span>}
          <span class="model-selector-chevron"><ChevronDown /></span>
        </button>
        {open && empty && (
          <NoModelMenu style={popupStyle} onClose={close}
            onAdd={onManage && leave(() => onManage(true))} onSignIn={onSignIn && leave(onSignIn)} />
        )}
        {open && !empty && (
          // A request with another name starts the menu over with that name.
          <ModelMenu key={query} models={models} current={current} initialQuery={query} style={popupStyle} onPick={pick} onClose={close}
            waiting={loaded ? undefined : t(failed ? 'model.loadFailed' : 'sidebar.loading')}
            onCard={(model) => { setCardModel(model); setOpen(false); }}
            onManage={onManage && leave(() => onManage(false))}>
            {current?.effort_applicable && (() => {
              // The server owns the order, including levels newer than this UI.
              const options = current.effort_levels?.length
                ? [{val: null}, ...Array.from(new Set(current.effort_levels)).map(val => ({val}))]
                : EFFORT_OPTIONS;
              const preview = effortDraft !== undefined ? effortDraft : effort;
              const index = Math.max(0, options.findIndex(o => o.val === preview));
              return <div class="model-effort-panel">
                <div class="model-effort-heading">
                  <span>{t('effort.label')}</span>
                  <strong aria-live="polite">{effortLabel(preview)}</strong>
                </div>
                <div class="model-effort-slider" style={{'--effort-count': options.length}}>
                  <input type="range" min="0" max={options.length - 1} step="1" value={index}
                    aria-label={t('effort.label')} aria-valuetext={effortLabel(preview)}
                    disabled={effortBlocked || options.length < 2} aria-disabled={effortBlocked || effortSaving} aria-busy={effortSaving}
                    onInput={e => {
                      if (effortSaving) { e.currentTarget.value = String(index); return; }
                      setEffortDraft(options[Number(e.currentTarget.value)].val);
                    }}
                    onChange={e => {
                      if (effortSaving) { e.currentTarget.value = String(index); return; }
                      selectEffort(options[Number(e.currentTarget.value)].val);
                    }} />
                  <div class="model-effort-stops" role="group" aria-label={t('effort.label')}>
                    {options.map((o, i) => <button key={o.val ?? 'default'} type="button"
                      class={i === index ? 'active' : ''} aria-pressed={i === index}
                      disabled={effortBlocked || effortSaving} onClick={() => selectEffort(o.val)}>{effortLabel(o.val)}</button>)}
                  </div>
                  {effortBlocked && <p class="model-effort-hint">{t('effort.busy')}</p>}
                </div>
              </div>;
            })()}
          </ModelMenu>
        )}
      </div>
    </div>
  );
}
