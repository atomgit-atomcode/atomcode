import { createContext } from 'preact';
import { useContext, useEffect, useRef } from 'preact/hooks';
import { useT, type SettingsSection } from '../settings';
import type { MsgKey } from '../i18n';

/** Moves the open settings panel to another section. Absent outside the app shell. */
export const SettingsNavContext = createContext<((section: SettingsSection) => void) | null>(null);

const SECTIONS: { id: SettingsSection; label: MsgKey }[] = [
  { id: 'theme', label: 'settings.menuTheme' },
  { id: 'language', label: 'settings.menuLang' },
  { id: 'model', label: 'settings.menuModel' },
  { id: 'notifications', label: 'settings.menuNotifications' },
  { id: 'remote', label: 'settings.menuRemote' },
  { id: 'plugins', label: 'plugins.title' },
];

/** The section list beside every settings view, so they read as one panel. */
export function SettingsNav({ current, onLeave }: {
  current: SettingsSection;
  /** Asked before moving on; `false` keeps the view open (it will call `proceed` itself). */
  onLeave?: (proceed: () => void) => boolean;
}) {
  const t = useT();
  const go = useContext(SettingsNavContext);
  const active = useRef<HTMLButtonElement>(null);
  // On a phone the list is one scrolling row: bring the current section into it.
  useEffect(() => { active.current?.scrollIntoView({ block: 'nearest', inline: 'nearest' }); }, [current]);
  if (!go) return null;
  return <nav class="settings-nav" aria-label={t('sidebar.settings')}>
    <div class="settings-nav-title">{t('sidebar.settings')}</div>
    {SECTIONS.map(({ id, label }) => <button key={id} type="button" class="settings-nav-item" ref={id === current ? active : undefined}
      aria-current={id === current ? 'page' : undefined} onClick={() => { if (id !== current && onLeave?.(() => go(id)) !== false) go(id); }}>{t(label)}</button>)}
  </nav>;
}
