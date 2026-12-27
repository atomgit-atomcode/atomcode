import { CheckIcon, ChevronDown, ShieldIcon } from './icons';
import { useState, useEffect, useLayoutEffect, useRef } from 'preact/hooks';
import { ApprovalMode } from '../api';
import { useT } from '../settings';
import { useComposerToolbarHold } from '../lib/composerFocus';
import { MsgKey } from '../i18n';
import { ModeModelsDialog } from './ModeModelsDialog';

// Approval modes shown in the pill dropdown. Order = display order.
// The Auto mode keeps the `bypass` wire value for protocol compatibility and
// remains safety-consequential, so it is styled with a warning accent.
const MODE_OPTIONS: { val: ApprovalMode; label: MsgKey; desc: MsgKey }[] = [
  { val: 'build', label: 'mode.build', desc: 'mode.build.desc' },
  { val: 'accept_edits', label: 'mode.accept_edits', desc: 'mode.accept_edits.desc' },
  { val: 'bypass', label: 'mode.auto', desc: 'mode.auto.desc' },
  { val: 'plan', label: 'mode.plan', desc: 'mode.plan.desc' },
];

export function ModeSelector({
  value,
  disabled = false,
  onChange,
}: {
  value: ApprovalMode;
  disabled?: boolean;
  onChange: (m: ApprovalMode) => void;
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [configuring, setConfiguring] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const toolbarHold = useComposerToolbarHold();
  const [popupStyle, setPopupStyle] = useState<{
    position: 'fixed'; left: string; right: string; width: string; top: string; bottom: string; maxHeight: string;
  } | undefined>();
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
      const width = Math.max(0, Math.min(292, visibleWidth - 24));
      const left = Math.max(visibleLeft + 12, Math.min(rect.right - width, visibleLeft + visibleWidth - width - 12));
      const above = Math.max(0, rect.top - visibleTop - 20);
      const below = Math.max(0, visibleBottom - rect.bottom - 20);
      const base = {position: 'fixed' as const, left: `${left}px`, right: 'auto', width: `${width}px`};
      setPopupStyle(above >= Math.min(280, below) || above >= below
        ? {...base, top: 'auto', bottom: `${window.innerHeight - rect.top + 8}px`, maxHeight: `${Math.min(420, above)}px`}
        : {...base, top: `${rect.bottom + 8}px`, bottom: 'auto', maxHeight: `${Math.min(420, below)}px`});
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
  }, [open]);
  useEffect(() => {
    if (!open) return;
    const h = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener('mousedown', h);
    return () => document.removeEventListener('mousedown', h);
  }, [open]);
  const current = MODE_OPTIONS.find((o) => o.val === value) ?? MODE_OPTIONS[0];
  const isAuto = value === 'bypass';
  return (
    <div class="model-selector model-selector-up mode-selector" ref={ref}>
      <button
        class={'model-selector-trigger mode-selector-trigger' + (isAuto ? ' mode-bypass' : '')}
        // Keeps the mobile composer expanded while the trigger is pressed — see lib/composerFocus.
        onPointerDown={toolbarHold.onPointerDown}
        onPointerUp={toolbarHold.onPointerUp}
        onPointerCancel={toolbarHold.onPointerCancel}
        onClick={() => {
          if (!disabled) setOpen((o) => !o);
        }}
        disabled={disabled}
        type="button"
        aria-expanded={open}
        title={t('mode.label')}
        aria-label={`${t('mode.label')}: ${t(current.label)}`}
      >
        <ShieldIcon size={14} />
        <span class="model-selector-label">{t(current.label)}</span>
        <span class="model-selector-chevron"><ChevronDown /></span>
      </button>
      {configuring && <ModeModelsDialog onClose={() => setConfiguring(false)} />}
      {open && (
        <div class="model-dropdown mode-dropdown" style={popupStyle}>
          {MODE_OPTIONS.map((o) => (
            <button
              key={o.val}
              class={
                'model-item mode-item' +
                (o.val === value ? ' active' : '')
              }
              type="button"
              aria-pressed={o.val === value}
              disabled={disabled}
              onClick={() => {
                if (disabled) return;
                onChange(o.val);
                setOpen(false);
              }}
            >
              <span class="menu-item-text">
                <span class="model-item-model">{t(o.label)}</span>
                <span class="mode-item-desc">{t(o.desc)}</span>
              </span>
              {o.val === value && <span class="menu-item-check"><CheckIcon size={16} /></span>}
            </button>
          ))}
          <button class="model-item mode-item-configure" type="button" onClick={() => { setOpen(false); setConfiguring(true); }}>{t('modeBindings.configure')}</button>
        </div>
      )}
    </div>
  );
}
