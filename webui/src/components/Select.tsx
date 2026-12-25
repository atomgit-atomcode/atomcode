import { ComponentChildren } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';

export interface SelectOption<T extends string> {
  value: T;
  label: ComponentChildren;
}

export function Select<T extends string>({
  value,
  options,
  onChange,
  class: className,
  disabled,
  label,
}: {
  value: T;
  options: SelectOption<T>[];
  onChange: (v: T) => void;
  class?: string;
  disabled?: boolean;
  /** What is being chosen, for screen readers. */
  label: string;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const selected = options.find((o) => o.value === value);

  // Click outside to close
  useEffect(() => {
    if (!open) return;
    const handler = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    document.addEventListener('mousedown', handler);
    return () => document.removeEventListener('mousedown', handler);
  }, [open]);

  return (
    <div ref={ref} class={'custom-select' + (className ? ' ' + className : '')} onKeyDown={(e) => {
      if (!open || e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      setOpen(false);
      ref.current?.querySelector<HTMLButtonElement>('.custom-select-trigger')?.focus();
    }}>
      <button
        type="button"
        class={'custom-select-trigger' + (open ? ' open' : '')}
        disabled={disabled}
        aria-label={`${label}: ${selected && typeof selected.label === 'string' ? selected.label : value}`}
        aria-expanded={open}
        onClick={() => !disabled && setOpen(!open)}
      >
        <span class="custom-select-value">{selected?.label ?? value}</span>
        <svg class="custom-select-arrow" width="12" height="12" viewBox="0 0 24 24" fill="none"
          stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <polyline points="6 9 12 15 18 9" />
        </svg>
      </button>
      {open && (
        <div class="custom-select-dropdown">
          {options.map((o) => (
            <button
              type="button"
              aria-pressed={o.value === value}
              key={o.value}
              class={'custom-select-option' + (o.value === value ? ' selected' : '')}
              onClick={() => {
                onChange(o.value);
                setOpen(false);
              }}
            >
              {o.label}
              {o.value === value && (
                <svg class="custom-select-check" width="12" height="12" viewBox="0 0 24 24" fill="none"
                  stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round">
                  <polyline points="20 6 9 17 4 12" />
                </svg>
              )}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
