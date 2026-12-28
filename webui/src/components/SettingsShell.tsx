import { createContext, type ComponentChildren, type JSX } from 'preact';
import { useContext, useEffect, useRef } from 'preact/hooks';
import { useT, type SettingsSection } from '../settings';
import type { MsgKey } from '../i18n';
import { ArrowLeft, BellIcon, ChipIcon, GearIcon, PackageIcon, PhoneIcon, PuzzleIcon } from './icons';

export interface SettingsNavigation {
  /** Moves the open settings panel to another section. */
  go: (section: SettingsSection) => void;
  /** Leaves settings for the runtime packages panel, where the host has one. */
  openPackages?: () => void;
}
/** Absent outside the app shell. */
export const SettingsNavContext = createContext<SettingsNavigation | null>(null);

/** Every settings page, in order. The account menu lists the same ones. */
export const SETTINGS_SECTIONS: { id: SettingsSection; label: MsgKey; icon: (props: { size?: number }) => JSX.Element }[] = [
  { id: 'general', label: 'settings.menuGeneral', icon: GearIcon },
  { id: 'model', label: 'settings.menuModel', icon: ChipIcon },
  { id: 'notifications', label: 'settings.menuNotifications', icon: BellIcon },
  { id: 'remote', label: 'settings.menuRemote', icon: PhoneIcon },
  { id: 'plugins', label: 'plugins.title', icon: PuzzleIcon },
];

/** The section list beside every settings view, so they read as one page. */
export function SettingsNav({ current, onClose, onLeave }: {
  current: SettingsSection;
  onClose: () => void;
  /** Asked before moving on; `false` keeps the view open (it will call `proceed` itself). */
  onLeave?: (proceed: () => void) => boolean;
}) {
  const t = useT();
  const nav = useContext(SettingsNavContext);
  const active = useRef<HTMLButtonElement>(null);
  // On a phone the list is one scrolling row: bring the current section into it.
  useEffect(() => { active.current?.scrollIntoView({ block: 'nearest', inline: 'nearest' }); }, [current]);
  if (!nav) return null;
  const leave = (proceed: () => void) => { if (onLeave?.(proceed) !== false) proceed(); };
  return <nav class="settings-nav" aria-label={t('sidebar.settings')}>
    <button type="button" class="settings-nav-item settings-nav-back" onClick={() => leave(onClose)}><ArrowLeft /><span>{t('settings.back')}</span></button>
    <div class="settings-nav-title">{t('sidebar.settings')}</div>
    {SETTINGS_SECTIONS.map(({ id, label, icon: Icon }) => <button key={id} type="button" class="settings-nav-item" ref={id === current ? active : undefined}
      aria-current={id === current ? 'page' : undefined} onClick={() => { if (id !== current) leave(() => nav.go(id)); }}><Icon /><span>{t(label)}</span></button>)}
    {nav.openPackages && <button type="button" class="settings-nav-item" onClick={() => leave(nav.openPackages!)}><PackageIcon /><span>{t('pkg.title')}</span></button>}
  </nav>;
}

/** One setting: what it is on the left, its control on the right. */
export function SettingRow({ title, hint, children }: { title: string; hint?: string; children: ComponentChildren }) {
  return <div class="setting-row">
    <div class="setting-row-text">{title}{hint && <small>{hint}</small>}</div>
    {children}
  </div>;
}

/** A small set of choices shown side by side. */
export function Segmented<V extends string | number | boolean>({ label, value, options, onChange }: {
  label: string;
  value: V;
  options: readonly { value: V; label: string }[];
  onChange: (value: V) => void;
}) {
  return <div class="segmented" role="group" aria-label={label}>
    {options.map(option => <button key={String(option.value)} type="button" class={'segmented-btn' + (option.value === value ? ' active' : '')}
      aria-pressed={option.value === value} onClick={() => onChange(option.value)}>{option.label}</button>)}
  </div>;
}

/** An on/off setting. Clicking the row's label is not wired: the switch names itself. */
export function Switch({ label, checked, disabled, onChange }: {
  label: string; checked: boolean; disabled?: boolean; onChange: () => void;
}) {
  return <button type="button" class="setting-switch" role="switch" aria-label={label} aria-checked={checked}
    disabled={disabled} onClick={onChange} />;
}
