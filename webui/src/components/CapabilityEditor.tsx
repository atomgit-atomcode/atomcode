import { useState } from 'preact/hooks';
import { changeCapability, type CapabilityChange } from '../api';
import { useT } from '../settings';

export function useCapabilityEditor(skill: boolean, refresh: (change: CapabilityChange) => void) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<'stdio' | 'http' | 'json'>('stdio');
  const [editing, setEditing] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const label = t(skill ? 'cap.addSkill' : 'cap.addMcp');
  const submit = editing ? t('manage.save') : mode === 'json' ? t('manage.import') : label;

  async function save(change: CapabilityChange) {
    if (busy) return;
    setBusy(true);
    setNotice('');
    setError('');
    try {
      const result = await changeCapability(change);
      setOpen(false);
      refresh(change);
      if (!result.runtime_reloaded) setError(t('cap.reloadFailed'));
      else if (change.action === 'import_mcp' || change.action === 'edit_mcp') setNotice(t('manage.savedOff'));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  const [initialName, setInitialName] = useState('');
  function start(name = '', json = false) {
    setMode(json ? 'json' : 'stdio');
    setEditing(json ? name : '');
    setNotice('');
    setError('');
    setInitialName(name);
    setOpen(true);
  }
  const add = <button class="btn btn-primary" disabled={busy || open} onClick={() => start()}>{label}</button>;
  const remove = (name: string) => <button class="cap-remove" disabled={busy || open}
    aria-label={t('sidebar.delete') + ' ' + name} onClick={() => {
      if (window.confirm(t(skill ? 'cap.removeSkill' : 'cap.removeMcp', { name }))) {
        void save({ action: skill ? 'remove_skill' : 'remove_mcp', name });
      }
    }}>{t('sidebar.delete')}</button>;

  const editor = <>
    {notice && <p role="status" class="capability-desc">{notice}</p>}
    {open && <form class="cap-editor" onKeyDown={e => {
      if (e.key === 'Escape' && !e.isComposing) { e.preventDefault(); if (!busy) setOpen(false); }
    }} onSubmit={e => {
      e.preventDefault();
      const data = new FormData(e.currentTarget);
      const field = (key: string) => String(data.get(key) ?? '').trim();
      const name = field('name');
      if (mode === 'json') {
        let value: unknown;
        try { value = JSON.parse(field('config')); }
        catch { setError(t('manage.invalid')); return; }
        if (editing && !window.confirm(t('manage.replace', { name: editing }))) return;
        void save(editing ? { action: 'edit_mcp', name: editing, entry: value } : { action: 'import_mcp', config: value });
      } else if (skill) void save({ action: 'add_skill', name, description: field('description'), body: field('body') });
      else if (mode === 'http') void save({ action: 'add_http', name, url: field('url') });
      else void save({ action: 'add_stdio', name, command: field('command'), args: field('args').split(/\r?\n/).filter(Boolean) });
    }}>
      <fieldset disabled={busy}>
        {mode === 'json' ? <>
          <strong>{editing ? t('manage.editName', { name: editing }) : t('manage.import')}</strong>
          <span class="capability-desc">{t(editing ? 'manage.editHint' : 'manage.importHint')}</span>
          <label>JSON<textarea class="menu-input" name="config" rows={7} autoFocus required spellcheck={false}
            placeholder={editing ? '{"command":"npx","args":["-y","example"]}' : '{"mcpServers":{"docs":{"url":"https://example.org/mcp"}}}'} /></label>
        </> : <>
        <span class="capability-desc">{t(skill ? 'cap.skillHint' : 'cap.mcpHint')}</span>
        <label>{t('cap.name')}<input class="menu-input" name="name" defaultValue={initialName} required maxLength={skill ? 64 : 128} autoFocus /></label>
        {skill ? <>
          <label>{t('cap.description')}<input class="menu-input" name="description" required /></label>
          <label>{t('cap.body')}<textarea class="menu-input" name="body" rows={6} required /></label>
        </> : <>
          <label>{t('cap.transport')}<select class="menu-input" value={mode} onChange={e => setMode(e.currentTarget.value === 'http' ? 'http' : 'stdio')}>
            <option value="stdio">stdio</option><option value="http">HTTP</option>
          </select></label>
          {mode === 'http' ? <label key="url">URL<input class="menu-input" type="url" name="url" placeholder="https://example.org/mcp" required /></label> : <>
            <label>{t('cap.command')}<input class="menu-input" name="command" placeholder="npx" required /></label>
            <label>{t('cap.args')}<textarea class="menu-input" name="args" rows={3} /></label>
          </>}
        </>}
        </>}
        <div class="cap-actions"><button class="btn" type="button" onClick={() => { setOpen(false); setError(''); }}>{t('pkg.cancel')}</button>
          <button class="btn btn-primary" type="submit">{busy ? '…' : submit}</button></div>
      </fieldset>
    </form>}
    {error && <p role="alert" class="capability-error">{error}</p>}
  </>;
  return { add, remove, editor, start, open, busy, save };
}
