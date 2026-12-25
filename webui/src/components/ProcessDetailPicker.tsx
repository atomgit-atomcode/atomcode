import { useEffect, useRef, useState } from 'preact/hooks';
import { PROCESS_DETAILS, useSettings } from '../settings';
import { CheckIcon, ChevronDown } from './icons';

/** How many steps the conversation shows, chosen where they are read. */
export function ProcessDetailPicker() {
  const { t, processDetail, setProcessDetail } = useSettings();
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open) return;
    root.current?.querySelector<HTMLElement>('[aria-checked="true"]')?.focus();
    const outside = (event: Event) => { if (!root.current?.contains(event.target as Node)) setOpen(false); };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('focusin', outside);
    return () => { document.removeEventListener('pointerdown', outside); document.removeEventListener('focusin', outside); };
  }, [open]);
  return <div class="process-detail" ref={root} onKeyDown={event => {
    if (!open) return;
    if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); setOpen(false); trigger.current?.focus(); }
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const items = [...root.current!.querySelectorAll<HTMLElement>('[role="menuitemradio"]')];
      const next = items.indexOf(document.activeElement as HTMLElement) + (event.key === 'ArrowDown' ? 1 : -1);
      items[(next + items.length) % items.length]?.focus();
    }
  }}>
    <button type="button" class="process-detail-toggle" ref={trigger} aria-haspopup="menu" aria-expanded={open}
      title={t('settings.detail')} onClick={() => setOpen(value => !value)}>
      <span class="process-detail-label">{t('chat.detailLabel')}</span>{t(`settings.detail.${processDetail}`)}<ChevronDown />
    </button>
    {open && <div class="process-detail-menu" role="menu" aria-label={t('settings.detail')}>
      {PROCESS_DETAILS.map(value => <button type="button" role="menuitemradio" key={value} aria-checked={value === processDetail}
        onClick={() => { setProcessDetail(value); setOpen(false); trigger.current?.focus(); }}>
        <span>{t(`settings.detail.${value}`)}<small>{t(`settings.detail.${value}Hint`)}</small></span>
        {value === processDetail && <CheckIcon />}
      </button>)}
    </div>}
  </div>;
}
