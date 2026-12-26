import { useEffect, useState } from 'preact/hooks';
import { changeSkillHub, getSkillHub, type HubChange, type SkillHubCatalog } from '../api';
import { ask } from '../lib/ask';
import { useSettings } from '../settings';
import { refreshSkills } from '../skills';

export function SkillHub({ query, create }: { query: string; create?: () => void }) {
  const { lang, t } = useSettings();
  const [catalog, setCatalog] = useState<SkillHubCatalog>();
  const [category, setCategory] = useState('');
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [limit, setLimit] = useState(30);
  const zh = lang !== 'en';

  async function load() {
    try {
      setCatalog(await getSkillHub());
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }
  useEffect(() => { void load(); }, []);
  useEffect(() => setLimit(30), [query, category]);

  async function change(op: HubChange) {
    const name = 'name' in op ? op.name : '';
    const [label, prompt] = op.action === 'sync' ? ['hub.sync', 'hub.confirmSync'] as const : op.action === 'install' ? ['market.install', 'hub.confirmInstall'] as const
      : op.action === 'uninstall' ? ['hub.remove', 'hub.confirmRemove'] as const : ['hub.update', 'hub.confirmUpdate'] as const;
    if (busy || !(await ask({ title: t(label), body: t(prompt, { name }), confirmLabel: t(label), cancelLabel: t('common.cancel') }))) return;
    setBusy(name || '@sync');
    setError('');
    setNotice('');
    try {
      const result = await changeSkillHub(op);
      if (!result.runtime_reloaded) setError(t('cap.reloadFailed'));
      else setNotice(t(op.action === 'sync' ? 'hub.synced' : op.action === 'uninstall' ? 'hub.removed'
        : op.action === 'install' ? 'hub.added' : 'hub.updated', { name }));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      await Promise.all([load(), refreshSkills(true)]);
      setBusy('');
    }
  }

  const categories = new Map(catalog?.categories.map(c => [c.k, zh ? c.zh : c.en]));
  const words = query.trim().toLowerCase().split(/\s+/);
  const rows = (catalog?.items ?? []).filter(item => {
    if (category === 'installed' ? !item.installed : category && item.category !== category) return false;
    const text = [item.name, item.author, item.zh, item.description, categories.get(item.category ?? '')].join(' ').toLowerCase();
    return words.every(word => text.includes(word));
  });
  const disabled = !!busy || !catalog?.writable;
  return <section class="skill-hub" aria-label="SkillHub">
    {catalog && <div class="hub-tools">
      <select class="menu-input" aria-label={t('hub.category')} value={category} onChange={e => setCategory(e.currentTarget.value)}>
        <option value="">{t('hub.all')}</option>
        <option value="installed">{t('pkg.installedTitle')}</option>
        {[...categories].map(([key, label]) => <option key={key} value={key}>{label}</option>)}
      </select>
      <span class="capability-desc">{t('hub.count', { n: rows.length })}</span>
      {catalog.writable && <button class="btn" disabled={disabled} onClick={() => void change({ action: 'sync' })}>{busy === '@sync' ? '…' : t('hub.sync')}</button>}
    </div>}
    {!catalog && !error && <p role="status" class="capability-empty">{t('sidebar.skillsLoading')}</p>}
    {catalog && !catalog.writable && <p class="capability-desc">{t('hub.readonly')}</p>}
    {error && <p role="alert" class="capability-error">{error} <button class="btn" disabled={!!busy} onClick={() => { setError(''); void load(); }}>{t('cards.retry')}</button></p>}
    {notice && <p role="status" class="capability-desc">{notice}</p>}
    {catalog && !rows.length && <p class="capability-empty">{t('skills.noMatch')} {create && <button class="btn" onClick={create}>{t('cap.addSkill')}</button>}</p>}
    {rows.slice(0, limit).map(item => {
      const { name } = item;
      const description = (zh ? item.zh : item.description) || item.description || item.zh;
      return <div class="hub-row" key={name}>
        <details class="hub-info">
          <summary><strong>{name}</strong> <span class="capability-desc">{categories.get(item.category ?? '')}</span>
            <span class="hub-description">{description}</span></summary>
          <div class="capability-desc">
            {[item.author, item.version, t(item.verified ? 'hub.official' : 'hub.community')].filter(Boolean).join(' · ')}
            {item.link?.startsWith('https://') && <> · <a href={item.link} target="_blank" rel="noopener noreferrer">{t('hub.source')}</a></>}
          </div>
        </details>
        <div class="cap-actions">
          {!catalog?.writable ? (item.installed && <span>{t('pkg.installedTitle')}</span>) : busy === name ? <span role="status">{t('hub.working')}</span> : item.installed ? <>
            <span class="capability-desc">{t('pkg.installedTitle')}</span>
            <button class="btn" disabled={disabled} onClick={() => void change({ action: 'update', name })}>{t('hub.update')}</button>
            <button class="cap-remove" disabled={disabled} onClick={() => void change({ action: 'uninstall', name })}>{t('hub.remove')}</button>
          </> : <button class="btn" disabled={disabled} onClick={() => void change({ action: 'install', name })}>{t('market.install')}</button>}
        </div>
      </div>;
    })}
    {rows.length > limit && <button class="btn" onClick={() => setLimit(limit + 30)}>{t('hub.more')}</button>}
  </section>;
}
