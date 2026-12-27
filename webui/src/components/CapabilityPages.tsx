import type { ComponentChildren } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';
import { getInstalledCapabilities, type InstalledCapabilities, type SkillInfo } from '../api';
import type { McpState } from '../mcp';
import { refreshSkills, useSkills } from '../skills';
import { useT } from '../settings';
import { groupSkills, matchSkills } from '../lib/skillSearch';
import { ChevronDown, ChevronRight, CloseIcon } from './icons';
import { Notice } from './Notice';
import { ask } from '../lib/ask';
import { useCapabilityEditor, type LeaveGuard } from './CapabilityEditor';
import { SkillHub } from './SkillHub';
import './CapabilityPages.css';

/** A page in the main column. The conversation stays mounted behind it, so a
 *  running turn keeps streaming while this is open. */
export function CapabilityPage({ title, intro, actions, onClose, children }: {
  title: string; intro: string; actions?: ComponentChildren; onClose: () => void; children: ComponentChildren;
}) {
  const t = useT();
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { heading.current?.focus(); }, []);
  return <section class="capability-page" aria-labelledby="capability-title" onKeyDown={event => {
    if (event.key === 'Escape' && !event.isComposing && !event.defaultPrevented) { event.preventDefault(); onClose(); }
  }}>
    <button type="button" class="capability-close" onClick={onClose} title={t('page.backToChat')} aria-label={t('page.backToChat')}><CloseIcon size={16} /></button>
    <div class="capability-body">
      <header class="capability-header">
        <div><h2 id="capability-title" ref={heading} tabIndex={-1}>{title}</h2><p>{intro}</p></div>
        {actions}
      </header>
      {children}
    </div>
  </section>;
}

export function SkillsPage({ onPick, onClose, leaveGuard }: { onPick: (name: string) => void; onClose: () => void; leaveGuard: LeaveGuard }) {
  const t = useT();
  const { items, loading, failed, error } = useSkills(true);
  const [tab, setTab] = useState<'installed' | 'market' | 'custom'>('installed');
  const [query, setQuery] = useState('');
  const [installed, setInstalled] = useState<InstalledCapabilities>();
  const [inventoryError, setInventoryError] = useState(false);
  useEffect(() => {
    let current = true;
    void getInstalledCapabilities().then(result => {
      if (current) { setInstalled(result); setInventoryError(false); }
    }).catch(() => { if (current) { setInstalled(undefined); setInventoryError(true); } });
    return () => { current = false; };
  }, [items]);
  const writable = installed?.writable === true;
  const [toggled, setToggled] = useState<Record<string, boolean>>({});
  const admin = useCapabilityEditor(true, change => {
    setQuery(change.action === 'add_skill' ? change.name : '');
    void refreshSkills(true);
  }, leaveGuard);
  const local = tab === 'custom' ? items?.filter(s => s.removable) : items;
  const entries: (SkillInfo & { command?: boolean })[] = [...(local ?? [])];
  if (tab === 'installed') {
    for (const cmd of installed?.commands ?? []) entries.push({ ...cmd, command: true });
  }
  const shown = matchSkills(entries, query);
  const create = () => {
    setTab('custom');
    admin.start(/^[\p{L}\p{N}_-]{1,64}$/u.test(query.trim()) ? query.trim() : '');
    setQuery('');
  };
  const searching = query.trim() !== '';
  const groups = groupSkills(shown);
  if (tab === 'installed') {
    const names = new Set(groups.map(group => group.plugin));
    for (const plugin of installed?.plugins ?? []) {
      if (!names.has(plugin) && plugin.includes(query.trim().toLowerCase())) groups.push({ plugin, skills: [] });
    }
  }
  // In a long list plugins start closed; a short one is simply shown.
  const long = tab !== 'custom' && (items?.length ?? 0) > 30;
  return <CapabilityPage title={t('sidebar.skills')} intro={t(tab === 'market' ? 'hub.intro' : 'skills.intro')} onClose={onClose}
    actions={writable && <button class="btn btn-primary" disabled={admin.busy || admin.open} onClick={create}>{t('cap.addSkill')}</button>}>
    <div class="hub-tabs">
      {(['installed', 'market', 'custom'] as const).map(key => <button key={key} type="button"
        aria-pressed={tab === key} disabled={admin.open} onClick={() => { setTab(key); setQuery(''); }}>
        {t(key === 'installed' ? 'pkg.installedTitle' : key === 'market' ? 'hub.title' : 'hub.custom')}
      </button>)}
    </div>
    {inventoryError && <Notice tone="warning">{t('manage.inventoryError')}</Notice>}
    {installed && !writable && <p class="capability-desc">{t('manage.readonly')}</p>}
    {admin.editor}
    {!admin.open && <input class="menu-input capability-search" type="search" value={query}
      placeholder={t(tab === 'market' ? 'hub.search' : 'skills.search')} aria-label={t('skills.search')} onInput={event => setQuery(event.currentTarget.value)} />}
    {tab === 'market' ? <SkillHub query={query} create={writable ? create : undefined} /> : <>
    {failed && <Notice tone="warning" actions={<button type="button" class="btn" onClick={() => void refreshSkills()}>{t('cards.retry')}</button>}>
      {t(items?.length ? 'skills.refreshFailedRetry' : 'skills.loadFailedRetry')}{error && ` ${error}`}
    </Notice>}
    {loading && !items && <p class="capability-empty" role="status">{t('sidebar.skillsLoading')}</p>}
    {!loading && !failed && !admin.open && !searching && !groups.length && <p class="capability-empty">{t('sidebar.skillsEmpty')}</p>}
    {!admin.open && searching && !loading && !groups.length && <p class="capability-empty">{t('skills.noMatch')} {writable && <button class="btn" onClick={create}>{t('cap.addSkill')}</button>}</p>}
    {groups.map(group => {
      const label = group.plugin || t('skills.standalone');
      const open = searching || groups.length === 1 || (toggled[group.plugin] ?? (!long || !group.plugin));
      return <section key={group.plugin} class="skill-group" aria-label={label}>
        <button type="button" class="skill-group-head" aria-expanded={open} disabled={searching || groups.length === 1}
          onClick={() => setToggled(old => ({ ...old, [group.plugin]: !open }))}>
          {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          <span class="skill-group-name">{label}</span>
          <span class="skill-group-count">{group.skills.length}</span>
        </button>
        {open && <ul class="skill-list">
          {!group.skills.length && <li class="capability-desc">{t('manage.noEntries')}</li>}
          {group.skills.map(({ skill, short }) => <li key={String(!!skill.command) + skill.name}>
            <button type="button" class="skill-row" title={`/${skill.name}\n${skill.description}`} onClick={() => onPick(skill.name)}>
              <span class="skill-name">{skill.command ? '/' : ''}{skill.display_name || short}
                {skill.command && <small class="capability-desc"> · {t('manage.command')}</small>}</span>
              <span class="skill-desc">{skill.description}</span>
            </button>
            {writable && skill.removable && admin.remove(skill.name)}
          </li>)}
        </ul>}
      </section>;
    })}
    </>}
  </CapabilityPage>;
}

const STATUS = { disabled: 'manage.disabled', connected: 'sidebar.mcpConnected', connecting: 'sidebar.mcpConnecting', error: 'sidebar.mcpError' } as const;

export function McpPage({ mcp, onClose, leaveGuard }: { mcp: McpState; onClose: () => void; leaveGuard: LeaveGuard }) {
  const t = useT();
  const servers = mcp.status?.servers ?? [];
  const admin = useCapabilityEditor(false, mcp.refresh, leaveGuard);
  const writable = mcp.status?.writable === true;
  const locked = admin.open || admin.busy || mcp.switching;
  const connected = servers.filter(s => s.status === 'connected').length;
  const failed = servers.filter(s => s.status === 'error').length;
  const blocked = mcp.status?.blocked ?? [];
  return <CapabilityPage title={t('sidebar.mcp')} intro={t('mcp.intro')} onClose={onClose}
    actions={<div class="cap-actions">{writable && <>{admin.add}
      <button class="btn" disabled={locked} onClick={() => admin.start('', true)}>{t('manage.import')}</button></>}<button type="button" class="btn" disabled={mcp.loading} onClick={mcp.refresh}>{t('mcp.refresh')}</button></div>}>
    {mcp.status && !writable && <p class="capability-desc">{t('manage.readonly')}</p>}
    {mcp.status?.working_dir && <p class="capability-desc">{t('mcp.project', { project: mcp.status.working_dir })}</p>}
    {admin.editor}
    {servers.length > 0 && <div class="cap-summary">
      <span>{t('cap.total', { n: servers.length })}</span>
      <span>{t('cap.connected', { n: connected })}</span>
      {failed > 0 && <span class="capability-error">{t('cap.failed', { n: failed })}</span>}
    </div>}
    {writable && mcp.session && <div class="mcp-session-control">
      <span>{t(mcp.session.paused ? 'mcp.sessionPaused' : 'mcp.sessionEnabled')}</span>
      <button type="button" class="btn" disabled={mcp.switching} onClick={() => void mcp.toggleSession()}>
        {mcp.switching ? '…' : t(mcp.session.paused ? 'mcp.resumeAll' : 'mcp.pauseAll')}
      </button>
    </div>}
    {mcp.switchError && <div role="alert" class="mcp-blocked-error">{mcp.switchError}</div>}
    {blocked.length > 0 && <div class="mcp-blocked-notice">
      <span>{t('mcp.blockedUntrusted', { n: blocked.length })}</span>
      <span class="capability-desc">{blocked.join(', ')}</span>
      {writable && !mcp.status?.working_dir && <span class="capability-desc">{t('mcp.projectUnknown')}</span>}
      {writable && mcp.status?.working_dir && <button type="button" class="btn btn-primary" disabled={mcp.trusting || mcp.loading || mcp.failed} onClick={() => void mcp.trust()}>
        {mcp.trusting ? '…' : t('mcp.trustProject')}
      </button>}
    </div>}
    {mcp.trustNotice && <Notice tone={mcp.trustNotice.tone} onDismiss={mcp.dismissTrustNotice}>{mcp.trustNotice.text}</Notice>}
    {mcp.failed && <Notice tone="warning">{t('mcp.loadFailed')}</Notice>}
    {!mcp.status && mcp.loading && <p class="capability-empty" role="status">{t('sidebar.mcpLoading')}</p>}
    {mcp.status && !servers.length && !blocked.length && <p class="capability-empty">{t('sidebar.mcpEmpty')}</p>}
    <ul class="capability-list">
      {servers.map(server => <li key={server.name} class="capability-row">
        <span class="capability-main">
          <span class="capability-name">{server.name}</span>
          {mcp.status?.user_servers && <span class="capability-desc">{t(mcp.status.user_servers.includes(server.name) ? 'cap.user' : 'cap.project')}{mcp.status.transports?.[server.name] && ' · ' + mcp.status.transports[server.name]}</span>}
        </span>
        <span class="capability-state">
          <span class={`mcp-status-dot ${server.status}`} />
          {t(STATUS[server.status as keyof typeof STATUS] ?? 'sidebar.mcpDisconnected')}
          {server.tool_count != null && <span class="capability-count">{t('sidebar.mcpTools', { n: server.tool_count })}</span>}
        </span>
        {writable && <div class="cap-actions mcp-row-actions">
          {mcp.session && !mcp.session.paused && mcp.status?.source === 'live' && server.status !== 'disabled' &&
            <button class="btn" disabled={locked} onClick={() => void admin.save({ action: 'reconnect_mcp', name: server.name, session: mcp.session!.session })}>{t('manage.reconnect')}</button>}
          {mcp.status?.user_servers?.includes(server.name) && <>
            <button class="btn" disabled={locked} onClick={async () => {
              if (server.status !== 'disabled' || await ask({ title: t('manage.enable'), body: t('manage.enableConfirm', { name: server.name }),
                confirmLabel: t('manage.enable'), cancelLabel: t('common.cancel') })) {
                void admin.save({ action: 'toggle_mcp', name: server.name, disabled: server.status !== 'disabled', session: mcp.session?.session });
              }
            }}>{t(server.status === 'disabled' ? 'manage.enable' : 'manage.disable')}</button>
            <button class="btn" disabled={locked} onClick={() => {
              admin.start(server.name, true);
              requestAnimationFrame(() => document.querySelector('.cap-editor')?.scrollIntoView({ block: 'nearest' }));
            }}>{t('manage.edit')}</button>
            {admin.remove(server.name)}
          </>}
        </div>}
        {server.error && <details class="cap-details">
          <summary>{t(server.error.includes('Cannot access directory') ? 'cap.directory'
            : server.error.includes('context not found') ? 'cap.docker' : 'cap.details')}</summary>
          <pre>{server.error}</pre>
        </details>}
      </li>)}
    </ul>
  </CapabilityPage>;
}
