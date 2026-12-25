import { CheckIcon, ChevronDown, ShieldIcon } from './icons';
import { useState, useEffect, useRef } from 'preact/hooks';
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
        <div class="model-dropdown mode-dropdown">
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
