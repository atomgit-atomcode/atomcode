import { pairedDevice, relayPage } from '../lib/transport';
import { ForgetDevice } from './AuthRequired';
import { listRemoteDevices, revokeRemoteDevice, type RemoteDevice } from '../api';
import { SessionSettingsSection, useDshBrowserCatalog } from './DshCardCatalog';
import { WorkingMark } from './Loading';
import { ModalOverlay } from './ModalOverlay';
// Individual settings dialogs: theme, language, notifications, remote access.
// Model settings live in ./ModelProviders.
// Each is opened on its own from the sidebar settings menu.

import { ComponentChildren } from 'preact';
import DOMPurify from 'dompurify';
import { useEffect, useId, useState, useRef } from 'preact/hooks';
import { readDshIndex, type DshMarketTarget, listDshPackages, installDshRuntime, trustDshPackage, changeDshModelAccess, changeDshPackage, type DshPackage, getTunnelStatus, startTunnelRelay, TunnelStatus } from '../api';
import { useSettings, Theme, FontScale, type SettingsSection } from '../settings';
import { SettingsNav } from './SettingsShell';
import { CloseIcon } from './icons';
import { copyToClipboard } from '../lib/clipboard';
import { showToast } from '../lib/toast';
import { Lang } from '../i18n';
import {
  loadPrefs,
  savePrefs,
  requestNotificationPermission,
  notificationsSupported,
  type NotificationPrefs,
} from '../lib/notifications';

/** Shared modal chrome for the settings dialogs. */
function SettingsModal({
  title,
  wide,
  movable,
  cardClass,
  section,
  onClose,
  children,
}: {
  title: string;
  section: SettingsSection;
  wide?: boolean;
  movable?: boolean;
  cardClass?: string;
  onClose: () => void;
  children: ComponentChildren;
}) {
  const { t } = useSettings();
  const card = useRef<HTMLDivElement>(null);
  const [offset, setOffset] = useState({ x: 0, y: 0 });
  const drag = useRef<{ pointer: number; x: number; y: number; bounds: DOMRect; offset: typeof offset }>();
  useEffect(() => {
    if (!movable) return;
    const reset = () => { drag.current = undefined; setOffset({ x: 0, y: 0 }); };
    const keepInView = new ResizeObserver(() => {
      const bounds = card.current?.getBoundingClientRect();
      if (!bounds) return;
      const dx = Math.max(0, -bounds.left) - Math.max(0, bounds.right - innerWidth);
      const dy = Math.max(0, -bounds.top) - Math.max(0, bounds.bottom - innerHeight);
      if (dx || dy) setOffset(previous => ({ x: previous.x + dx, y: previous.y + dy }));
    });
    if (card.current) keepInView.observe(card.current);
    window.addEventListener('resize', reset);
    return () => { keepInView.disconnect(); window.removeEventListener('resize', reset); };
  }, [movable]);
  const move = movable ? {
    onPointerDown(event: PointerEvent) {
      if (drag.current || event.button !== 0 || !event.isPrimary ||
          !matchMedia('(min-width: 769px) and (pointer: fine)').matches ||
          (event.target instanceof Element && event.target.closest('button'))) return;
      const bounds = card.current?.getBoundingClientRect();
      if (!bounds) return;
      (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
      drag.current = { pointer: event.pointerId, x: event.clientX, y: event.clientY, bounds, offset };
    },
    onPointerMove(event: PointerEvent) {
      const start = drag.current;
      if (start?.pointer !== event.pointerId) return;
      setOffset({
        x: start.offset.x + Math.max(-start.bounds.left, Math.min(innerWidth - start.bounds.right, event.clientX - start.x)),
        y: start.offset.y + Math.max(-start.bounds.top, Math.min(innerHeight - start.bounds.bottom, event.clientY - start.y)),
      });
    },
    onLostPointerCapture(event: PointerEvent) {
      if (drag.current?.pointer === event.pointerId) drag.current = undefined;
    },
  } : undefined;
  return (
    <ModalOverlay>
      <div ref={card} class={'modal-card settings-shell' + (wide ? '' : ' modal-card-sm') + (cardClass ? ` ${cardClass}` : '')}
        style={movable && (offset.x || offset.y) ? { transform: `translate(${offset.x}px, ${offset.y}px)` } : undefined}>
        <div class="modal-header" {...move}>
          <h3>{title}</h3>
          <button class="ghost-btn modal-close" onClick={onClose} aria-label={t('settings.close')}>
            <CloseIcon />
          </button>
        </div>
        <SettingsNav current={section} />
        <div class="modal-body">{children}</div>
      </div>
    </ModalOverlay>
  );
}

export function ThemeDialog({ onClose }: { onClose: () => void }) {
  const { theme, setTheme, fontScale, setFontScale, festive, setFestive, t } = useSettings();
  const options: { value: Theme; label: string }[] = [
    { value: 'light', label: t('settings.theme.light') },
    { value: 'dark', label: t('settings.theme.dark') },
    { value: 'system', label: t('settings.theme.system') },
  ];
  // Grouped with the theme rather than given a menu entry of its own: both
  // answer "how should this look", and one dialog keeps the sidebar short.
  const scales: { value: FontScale; label: string }[] = [
    { value: 'small', label: t('settings.fontScale.small') },
    { value: 'normal', label: t('settings.fontScale.normal') },
    { value: 'large', label: t('settings.fontScale.large') },
    { value: 'xlarge', label: t('settings.fontScale.xlarge') },
  ];
  return (
    <SettingsModal section="theme" title={t('settings.menuTheme')} onClose={onClose}>
      <div class="field-group">
        <span class="modal-label">{t('settings.theme')}</span>
        <div class="segmented">
          {options.map((o) => (
            <button
              key={o.value}
              class={'segmented-btn' + (theme === o.value ? ' active' : '')}
              onClick={() => setTheme(o.value)}
              type="button"
            >
              {o.label}
            </button>
          ))}
        </div>
      </div>
      <div class="field-group">
        <span class="modal-label">{t('settings.fontScale')}</span>
        <div class="segmented">
          {scales.map((o) => (
            <button
              key={o.value}
              class={'segmented-btn' + (fontScale === o.value ? ' active' : '')}
              onClick={() => setFontScale(o.value)}
              type="button"
            >
              {o.label}
            </button>
          ))}
        </div>
      </div>
      <div class="field-group">
        <span class="modal-label">{t('settings.festive')}</span>
        <div class="segmented">
          {[true, false].map((on) => (
            <button
              key={String(on)}
              class={'segmented-btn' + (festive === on ? ' active' : '')}
              onClick={() => setFestive(on)}
              type="button"
            >
              {t(on ? 'settings.festive.on' : 'settings.festive.off')}
            </button>
          ))}
        </div>
      </div>
    </SettingsModal>
  );
}

export function LanguageDialog({ onClose }: { onClose: () => void }) {
  const { lang, setLang, t } = useSettings();
  const options: { value: Lang; label: string }[] = [
    { value: 'zh', label: '中文' },
    { value: 'en', label: 'English' },
  ];
  return (
    <SettingsModal section="language" title={t('settings.menuLang')} onClose={onClose}>
      <div class="field-group">
        <span class="modal-label">{t('settings.language')}</span>
        <div class="segmented">
          {options.map((o) => (
            <button
              key={o.value}
              class={'segmented-btn' + (lang === o.value ? ' active' : '')}
              onClick={() => setLang(o.value)}
              type="button"
            >
              {o.label}
            </button>
          ))}
        </div>
      </div>
    </SettingsModal>
  );
}

export function NotificationsDialog({ onClose }: { onClose: () => void }) {
  const { t } = useSettings();
  const supported = notificationsSupported();
  const [prefs, setPrefsState] = useState<NotificationPrefs>(() => loadPrefs());
  const [permission, setPermission] = useState<NotificationPermission>(() =>
    typeof Notification !== 'undefined' ? Notification.permission : 'denied',
  );

  function setPrefs(next: NotificationPrefs) {
    setPrefsState(next);
    savePrefs(next);
  }

  async function grantPermission() {
    const granted = await requestNotificationPermission();
    const actual: NotificationPermission =
      typeof Notification !== 'undefined'
        ? Notification.permission
        : granted
          ? 'granted'
          : 'denied';
    setPermission(actual);
    return actual;
  }

  // 用户手势内请求权限：开启开关时若尚未授权，先请求再落库。
  async function toggleEnabled() {
    if (!prefs.enabled && permission !== 'granted') {
      const actual = await grantPermission();
      if (actual !== 'granted') return; // 未授予则不开启，避免“开了但不弹”的静默失效。
    }
    setPrefs({ ...prefs, enabled: !prefs.enabled });
  }

  function setMinDurationSecs(v: string) {
    const n = Number(v);
    if (!Number.isFinite(n) || n < 0) return;
    setPrefs({ ...prefs, minDurationSecs: Math.floor(n) });
  }

  return (
    <SettingsModal section="notifications" title={t('settings.notifications.title')} onClose={onClose}>
      <div class="field-group">
        {!supported && (
          <div class="field-hint">{t('settings.notifications.unsupported')}</div>
        )}
        <div class="field-row">
          <span class="modal-label">{t('settings.notifications.enabled')}</span>
          <input
            type="checkbox"
            checked={prefs.enabled}
            disabled={!supported}
            onChange={toggleEnabled}
          />
        </div>
        {prefs.enabled && supported && (
          <>
            <div class="field-row">
              <span class="modal-label">{t('settings.notifications.backgroundOnly')}</span>
              <input
                type="checkbox"
                checked={prefs.backgroundOnly}
                onChange={() => setPrefs({ ...prefs, backgroundOnly: !prefs.backgroundOnly })}
              />
            </div>
            <div class="field-row">
              <span class="modal-label">{t('settings.notifications.minDuration')}</span>
              <input
                type="number"
                min={0}
                step={1}
                value={prefs.minDurationSecs}
                disabled={!prefs.enabled}
                onInput={(e) => setMinDurationSecs((e.target as HTMLInputElement).value)}
              />
            </div>
          </>
        )}
        <div class="field-hint">
          {permission === 'granted' && t('settings.notifications.permissionGranted')}
          {permission === 'default' && t('settings.notifications.permissionDefault')}
          {permission === 'denied' && t('settings.notifications.permissionDenied')}
        </div>
        {supported && permission === 'default' && (
          <button class="btn" type="button" onClick={() => void grantPermission()}>
            {t('settings.notifications.grantPermission')}
          </button>
        )}
      </div>
    </SettingsModal>
  );
}

/** 远程访问：展示中继或局域网链接和二维码。 */
export function RemoteAccessDialog({ onClose }: { onClose: () => void }) {
  const { t, lang } = useSettings();
  const [status, setStatus] = useState<TunnelStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [copied, setCopied] = useState(false);
  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState('');
  const request = useRef<AbortController | null>(null);

  const [devices, setDevices] = useState<RemoteDevice[]>([]);
  const [deviceError, setDeviceError] = useState(false);
  const reload = () => {
    if (pairedDevice()) return;
    setLoading(true);
    if (!relayPage) {
      setDeviceError(false);
      listRemoteDevices().then(setDevices).catch(() => setDeviceError(true));
    }
    getTunnelStatus()
      .then(setStatus)
      .catch(() => setStatus(null))
      .finally(() => setLoading(false));
  };
  useEffect(() => { reload(); }, []);

  useEffect(() => () => { request.current?.abort(); }, []);

  if (pairedDevice()) return (
    <SettingsModal section="remote" title={t('remote.title')} onClose={onClose}>
      <p>{t('remote.paired')}</p>
      <ForgetDevice />
    </SettingsModal>
  );

  async function enableRelay() {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    setStarting(true);
    setStartError('');
    try {
      const next = await startTunnelRelay(controller.signal);
      if (!controller.signal.aborted) setStatus(next);
    } catch (error) {
      if (!controller.signal.aborted) setStartError(error instanceof Error ? error.message : String(error));
    } finally {
      if (!controller.signal.aborted) setStarting(false);
      if (request.current === controller) request.current = null;
    }
  }

  function copy() {
    const url = status?.remote_url;
    if (!url) return;
    void copyToClipboard(url).then(done => {
      if (!done) { showToast(t('code.copyFailed'), 'error'); return; }
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    });
  }

  return (
    <SettingsModal section="remote" title={t('remote.title')} onClose={onClose}>
      <div class="field-group remote-access">
        <p class="field-hint">{t('remote.intro')}</p>

        {loading && <div class="modal-loading" role="status"><WorkingMark />{t('remote.loading')}</div>}

        {!loading && status && (
          <>
            {status.mode === 'relay' && status.relay_error && <p>{status.relay_error}</p>}
            {!status.remote_url && (
              <div class="remote-state">
                <p>{t(status.relay_start_supported ? 'remote.enableHint' : 'remote.startRelay')}</p>
              </div>
            )}

            {/* 就绪：二维码 + URL */}
            {status.remote_url && (
              <div class="remote-state remote-ready">
                <p>{t(status.mode === 'relay' ? 'remote.relayReady' : 'remote.ready')}</p>
                {status.qr_svg && (
                  <div
                    class="remote-qr"
                    // The SVG is generated by the daemon today, but this is raw
                    // HTML into the page that holds the session's authority —
                    // treat it like model output (see Markdown.tsx) and sanitize
                    // rather than trust the field's provenance forever.
                    // eslint-disable-next-line react/no-danger
                    dangerouslySetInnerHTML={{
                      __html: DOMPurify.sanitize(status.qr_svg, {
                        USE_PROFILES: { svg: true, svgFilters: true },
                      }),
                    }}
                  />
                )}
                <code class="remote-url">{status.remote_url}</code>
                <div class="remote-actions">
                  <button class="btn" onClick={copy}>
                    {copied ? t('remote.copied') : t('remote.copy')}
                  </button>
                </div>
                <p class="field-hint remote-warn">⚠️ {t('remote.warnToken')}</p>
              </div>
            )}
          </>
        )}

        {devices.length > 0 && <>
          <strong>{t('remote.devices')}</strong>
          {devices.map(device => <div key={device.id} class="remote-actions">
            <span>{device.name === 'MicroMessenger' ? t('remote.wechat') : device.name} · {device.id.slice(-6)}
              <br />{t('remote.expires')} {new Date(device.expires * 1000).toLocaleString()}</span>
            <button class="btn" onClick={async () => {
              if (!window.confirm(t('remote.confirmRevoke'))) return;
              try {
                await revokeRemoteDevice(device.id);
                setDevices(current => current.filter(d => d.id !== device.id));
              } catch { setDeviceError(true); }
            }}>{t('remote.revoke')}</button>
          </div>)}
        </>}
        {deviceError && <p role="alert">{t('remote.deviceError')}</p>}
        {startError && <p class="field-hint" role="alert">{startError}</p>}
        <div class="remote-actions">
          {status?.relay_start_supported && (status.mode !== 'relay' || !status.remote_url) && (
            <button class="btn" onClick={enableRelay} disabled={loading || starting}>
              {t(starting ? 'remote.enabling' : 'remote.enable')}
            </button>
          )}
          <button class="btn" onClick={reload} disabled={loading || starting}>
            {t('remote.refresh')}
          </button>
          {/* 使用引导：跳官网对应语言的说明页，新标签打开。 */}
          <a
            class="btn"
            href={`https://atomcode.atomgit.com/docs/${lang}/webui-remote-access.html`}
            target="_blank"
            rel="noreferrer"
          >
            {t('remote.guide')}
          </a>
        </div>
      </div>
    </SettingsModal>
  );
}

export function DshPluginsDialog({ onClose }: { onClose: () => void }) {
  const { t } = useSettings();
  const packageInput = useId();
  const packageHint = useId();
  const indexInput = useId();
  const browser = useDshBrowserCatalog();
  const browserEntries = browser?.entries;
  const childSlots = new Set(browserEntries?.flatMap(entry => entry.sections.flatMap(section => section.children)));
  const [rows, setRows] = useState<DshPackage[] | null>(null);
  const [spec, setSpec] = useState('');
  const [indexUrl, setIndexUrl] = useState('');
  const [targets, setTargets] = useState<DshMarketTarget[]>([]);
  const [registry, setRegistry] = useState<string>();
  const [buildKey, setBuildKey] = useState('');
  // All profile writes share change.lock. Queue them in click order, but only
  // lock controls for the affected package (including while it waits).
  const tail = useRef(Promise.resolve());
  const pending = useRef(new Set<string>());
  const [jobs, setJobs] = useState<string[]>([]);
  const [error, setError] = useState('');
  const [installed, setInstalled] = useState(false);
  const [openSettings, setOpenSettings] = useState<string | null>(null);
  const mounted = useRef(true);
  const revision = useRef(0);
  const installing = jobs.includes('install');
  const installLabel = jobs[0] === 'install' ? 'plugins.installing' : 'plugins.queued';
  const [browsing, setBrowsing] = useState(false);

  async function readRows() {
    const id = ++revision.current;
    const result = await listDshPackages();
    if (mounted.current && id === revision.current) setRows(result);
  }

  function enqueue(key: string, action?: () => Promise<void>) {
    if (pending.current.has(key)) return;
    pending.current.add(key);
    setJobs([...pending.current]);
    setError('');
    tail.current = tail.current.then(async () => {
      try {
        if (!mounted.current) return;
        revision.current++;
        if (action) await action();
        if (mounted.current) await readRows();
        if (mounted.current && key === 'install') {
          setSpec('');
          setBuildKey('');
          setRegistry(undefined);
        }
      } catch (e) {
        // A preceding install may have replaced this version. Refresh the
        // affected inventory without hiding the reason the approval failed.
        if (mounted.current && key.startsWith('package:')) await readRows().catch(() => {});
        if (mounted.current) setError(previous => [previous, String(e)].filter(Boolean).join('\n'));
      } finally {
        pending.current.delete(key);
        if (mounted.current) setJobs([...pending.current]);
      }
    });
  }

  useEffect(() => {
    mounted.current = true;
    enqueue('refresh');
    return () => { mounted.current = false; };
  }, []);
  const generation = browserEntries?.[0]?.assets.generation;
  const idle = jobs.length === 0;
  useEffect(() => {
    if (!generation || !idle || pending.current.size) return;
    // Discovery can start the new sidecar after the mutation's inventory read.
    void readRows().catch(() => {});
  }, [generation, idle]);
  const setupError = error.includes('DSH requires Node >=24.9') || error.includes('fetch the pinned DSH runtime with Node 24.9')
    ? t('plugins.nodeRequired')
    : error.includes('Runtime download returned HTTP 404') ? t('plugins.runtimeUnavailable') : null;
  return <SettingsModal section="plugins" title={t('plugins.title')} wide movable cardClass="dsh-plugin-dialog" onClose={onClose}>
    <form class="field-group" onSubmit={e => {
      e.preventDefault();
      if (!spec.trim() || installing) return;
      setInstalled(false);
      enqueue('install', async () => {
        await changeDshPackage('install', spec.trim(), buildKey ? [buildKey.trim()] : [], registry);
        if (mounted.current) setInstalled(true);
      });
    }}>
      <label class="modal-label" htmlFor={packageInput}>{t('plugins.package')}</label>
      <div class="field-row">
        <input id={packageInput} class="menu-input" aria-describedby={packageHint} value={spec}
          disabled={installing} onInput={e => {setSpec(e.currentTarget.value); setRegistry(undefined); setBuildKey(''); setInstalled(false);}}
          placeholder={t('plugins.packagePlaceholder')} spellcheck={false} />
        <button class="btn btn-primary" disabled={installing || !spec.trim()}>{t(installing ? installLabel : 'plugins.install')}</button>
      </div>
      <p class="field-hint" id={packageHint}>{t('plugins.packageHint')}</p>
      <p class="field-hint">{t('plugins.installGuide')}</p>
      {registry && <p class="field-hint">{registry}</p>}
      {error.includes('Pending build approvals:') && <label class="field-group">{t('plugins.build')} <input class="menu-input" value={buildKey} onInput={e => setBuildKey(e.currentTarget.value)} /></label>}
    </form>
    <div class={installed ? 'field-hint' : 'sr-only'} role="status">
      {installing ? t(installLabel) : installed && t('plugins.installedNext')}
    </div>
    {error && <div class="field-group">
      <p class="modal-error" role="alert">{setupError ?? error}</p>
      {setupError && <details class="field-hint">
        <summary>{t('plugins.errorDetails')}</summary>
        <p>{error}</p>
      </details>}
    </div>}
    <details class="dsh-index-options">
      <summary>{t('plugins.indexOptions')}</summary>
      <form class="field-group" onSubmit={e => {
        e.preventDefault();
        if (browsing || !indexUrl.trim()) return;
        setBrowsing(true);
        void readDshIndex(indexUrl.trim()).then(found => {
          if (mounted.current) setTargets(found);
        }).catch(e => {
          if (mounted.current) setError(String(e));
        }).finally(() => { if (mounted.current) setBrowsing(false); });
      }}>
        <label class="modal-label" htmlFor={indexInput}>{t('plugins.index')}</label>
        <div class="field-row">
          <input id={indexInput} class="menu-input" type="url" required disabled={browsing} value={indexUrl}
            onInput={e => { setIndexUrl(e.currentTarget.value); setTargets([]); }} />
          <button class="btn" disabled={browsing || !indexUrl.trim()}>{t('plugins.browse')}</button>
        </div>
      </form>
      {targets.map(target => <button type="button" class="btn" disabled={installing || browsing} key={target.name+'@'+target.version}
        onClick={() => { setSpec(target.spec); setRegistry(target.registry ?? undefined); setBuildKey(''); setError(''); }}>
        {target.name}@{target.version} · {target.registry ?? (target.spec.startsWith('git+') ? target.spec : 'https://registry.npmjs.org/')}
      </button>)}
    </details>
    {rows?.some(row => row.missing_runtime) && <div>
      <p>{t('plugins.runtimeMissing')}</p>
      <button class="btn" disabled={jobs.includes('runtime')} onClick={() => enqueue('runtime', installDshRuntime)}>{t('plugins.installRuntime')}</button>
    </div>}
    {rows?.map(row => {
      const key = 'package:' + row.name;
      const busy = jobs.includes(key) || (installing &&
        (spec.trim() === row.name || spec.trim().startsWith(row.name + '@')));
      const entries = browserEntries?.filter(entry => entry.assets.name === row.name && entry.assets.digest === row.trusted_digest) ?? [];
      const waitingForModel = !row.model_allowed && row.runtime.some(state =>
        state.match(/: pending \(([^)]*)\)$/)?.[1].split(', ').includes('llm'));
      const settings = entries.flatMap(entry => entry.sections.map(section => ({assets:entry.assets, section})));
      const settingsKey = JSON.stringify([browser?.session, row.name, row.trusted_digest]);
      const settingsOpen = openSettings === settingsKey;
      const needsModel = row.trusted_digest && !row.model_allowed;
      return <section class="dsh-package-card field-group" key={row.name}>
        <header class="dsh-package-heading">
          <strong>{row.name}</strong>
          {jobs.includes(key) && <span class="field-hint" role="status">
            {t(jobs[0] === key ? 'plugins.processing' : 'plugins.queued')}
          </span>}
          <span class="field-hint">{t(row.trusted ? 'plugins.trusted' : 'plugins.untrusted')}</span>
          {row.model_allowed && <span class="field-hint">{t('plugins.modelGranted')}</span>}
        </header>
        {!row.trusted && !row.error && <>
          <p class="field-hint">{t('plugins.reviewTrust')}</p>
          <div class="dsh-package-actions"><button class="btn btn-primary" disabled={busy || row.missing_runtime}
            onClick={() => enqueue(key, async () => {
              await trustDshPackage(row);
              if (mounted.current) setInstalled(false);
            })}>{t('plugins.trust')}</button></div>
        </>}
        {needsModel && <div class="field-group">
          {waitingForModel && <p class="dsh-package-next">{t('plugins.modelRequired')}</p>}
          <p class="field-hint">{t('plugins.modelNotice')}</p>
          <div class="dsh-package-actions">
            <button class={waitingForModel ? 'btn btn-primary' : 'btn'} disabled={busy || row.missing_runtime}
              onClick={() => enqueue(key, () => changeDshModelAccess(row))}>{t('plugins.allowModel')}</button>
          </div>
        </div>}
        {!!settings.length && !waitingForModel && !row.missing_runtime && <>
          <div class="dsh-package-actions"><button class="btn" aria-expanded={settingsOpen}
            onClick={() => setOpenSettings(settingsOpen ? null : settingsKey)}>{t('plugins.settings')}</button></div>
          {settingsOpen && settings.map(({assets, section}) => <SessionSettingsSection key={section.id}
            assets={assets} section={section} onClose={() => setOpenSettings(null)} />)}
        </>}
        {row.error && <p class="modal-error">{row.error}</p>}
        {(row.runtime.length > 0 || row.has_web_client) && <details class="dsh-package-details field-hint">
          <summary>{t('plugins.capabilities')}</summary>
          {!row.missing_runtime && row.has_web_client && !entries.some(e => e.state !== 'active' || e.tools.length || e.sections.length || e.panels.length || e.inputOverlays.length || e.docks.length || e.tails.length || e.overlays.length || e.unsupported.length) &&
            <p>{t('plugins.browserNoCards')}</p>}
          {entries.map(entry =>
            <div key={entry.assets.name}>
              {entry.state === 'pending' && <p>{t('plugins.browserPending', {names:entry.missing.join(', ')})}</p>}
              {entry.state === 'failed' && <p>{t('plugins.browserFailed')}</p>}
              {entry.tools.length > 0 && <p>{t('plugins.browserTools', {names: entry.tools.join(', ')})}</p>}
              {entry.panels.length > 0 && <p>{t('plugins.browserPanels', {names: entry.panels.map(panel => panel.label).join(', ')})}</p>}
              {entry.overlays.length > 0 && <p>{t('plugins.browserOverlays', {names: entry.overlays.map(o => o.label).join(', ')})}</p>}
              {entry.tails.length > 0 && <p>{t('plugins.browserTails', {names: entry.tails.map(tail => tail.label).join(', ')})}</p>}
              {entry.inputOverlays.length > 0 && <p>{t('plugins.browserInputOverlays', {names: entry.inputOverlays.map(item => item.label).join(', ')})}</p>}
              {entry.docks.length > 0 && <p>{t('plugins.browserDocks', {names: entry.docks.map(dock => dock.label).join(', ')})}</p>}
              {entry.unsupported.some(key => !childSlots.has(key)) && <p>{t('plugins.unsupportedSlots', {names: entry.unsupported.filter(key => !childSlots.has(key)).join(', ')})}</p>}
            </div>)}
          {row.runtime.map(state => <p key={state}>{state}</p>)}
        </details>}
        <details class="dsh-package-details field-hint">
          <summary>{t('plugins.manage')}</summary>
          <div class="dsh-package-actions">
            {row.model_allowed && <button class="btn" disabled={busy} onClick={() => {
              if (settingsOpen) setOpenSettings(null);
              enqueue(key, () => changeDshModelAccess(row));
            }}>{t('plugins.denyModel')}</button>}
            {row.trusted && <button class="btn" disabled={busy || !!row.error} onClick={() => {
              if (settingsOpen) setOpenSettings(null);
              enqueue(key, () => changeDshPackage('untrust', row.name));
            }}>{t('plugins.untrust')}</button>}
            <button class="btn" disabled={busy} onClick={() => {
              if (settingsOpen) setOpenSettings(null);
              setInstalled(false);
              enqueue(key, () => changeDshPackage('uninstall', row.name));
            }}>{t('plugins.uninstall')}</button>
          </div>
        </details>
      </section>;
    })}
    <div class="field-row dsh-plugin-list-status">
      {rows?.length === 0 && <p class="field-hint">{t('plugins.empty')}</p>}
      <button class="btn" disabled={jobs.includes('refresh')} onClick={() => enqueue('refresh')}>{t('plugins.refresh')}</button>
    </div>
  </SettingsModal>;
}
