import type { ComponentChildren } from 'preact';
import { useT } from '../settings';
import { CloseIcon, ErrorIcon, InfoIcon, SuccessIcon, WarningIcon } from './icons';

export type NoticeTone = 'info' | 'success' | 'warning' | 'error';
const TONE_ICON = { info: InfoIcon, success: SuccessIcon, warning: WarningIcon, error: ErrorIcon };

/**
 * One shape for everything the page has to tell someone in place: what kind of
 * message it is, what it says, what can be done about it, and a way to close it.
 *
 * Only an error interrupts a screen reader (`alert`); the rest wait their turn.
 */
export function Notice({ tone = 'info', class: extra, live, actions, dismissLabel, onDismiss, children }: {
  tone?: NoticeTone;
  class?: string;
  /** Overrides the role's own announcing, e.g. `off` while a countdown ticks. */
  live?: 'off' | 'polite';
  actions?: ComponentChildren;
  dismissLabel?: string;
  onDismiss?: () => void;
  children: ComponentChildren;
}) {
  const t = useT();
  const ToneIcon = TONE_ICON[tone];
  return <div class={`notice notice-${tone}${extra ? ` ${extra}` : ''}`} role={tone === 'error' ? 'alert' : 'status'} aria-live={live}>
    <span class="notice-icon"><ToneIcon /></span>
    <div class="notice-text">{children}</div>
    {actions && <div class="notice-actions">{actions}</div>}
    {onDismiss && <button type="button" class="notice-close" onClick={onDismiss} aria-label={dismissLabel ?? t('attach.dismissError')}><CloseIcon /></button>}
  </div>;
}
