import { ModalOverlay } from './ModalOverlay';
import { WorkingMark } from './Loading';
import { SettingRow, SettingsNav } from './SettingsShell';
import { CloseIcon } from './icons';
import { ModeModelsDialog } from './ModeModelsDialog';
import { invalidateSkills } from '../skills';
import { headerBody, headerProblem, type HeaderRow } from "../lib/providerHeaders";
// Model settings: providers as accounts, with the models that hang off each.
//
// The page is the configuration's own shape — an account holds the connection
// (endpoint, key), its models hold what is model-specific — so a change made
// here reads the way it lands in the file. Every write goes to the daemon's
// account endpoints, which share one writer with the terminal's `/provider`
// panel and patch the file in place, leaving a person's comments alone.

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import {
  getConfig,
  saveVisionPreprocessor,
  postConfigReload,
  ConfigInfo,
  ProviderInfo,
  ProviderAccountInfo,
  ProviderPresetInfo,
  DiscoveredModelInfo,
  discoverProviderModels,
  createAccount,
  editAccount,
  deleteAccount,
  addAccountModels,
  editModelProfile,
  deleteModelProfile,
  setDefaultModel,
  probeAccount,
  ProbeResult,
  ApiCallError,
} from '../api';
import { useSettings } from '../settings';
import type { MsgKey } from '../i18n';
import { ConfirmDialog } from './ConfirmDialog';
import { SearchList } from './SearchList';
import { Select } from './Select';
import {
  ModelDraft,
  ProviderDraft,
  Blocker,
  emptyModelDraft,
  firstBlocker,
  modelsBlocker,
  modelBody,
  adoptPicked,
  updateModelDraft,
  parseTokens,
  providerHost,
  formatTokens,
  apiKeyProblem,
  providerConnection,
  providerOrigin,
  validBaseUrl,
  switchConnectionUrl,
  ReasoningDraft,
  reasoningFrom,
  toggleLevel,
  reasoningEditBody,
} from '../lib/providerForm';
import { CUSTOM, matchesProvider, suggestAccountId, type ProviderChoice } from '../lib/providerChoices';

type T = (key: MsgKey, params?: Record<string, string | number>) => string;

const ERROR_CODES = new Set([
  'managed',
  'not_found',
  'id_taken',
  'needs_endpoint',
  'model_empty',
  'model_exists',
  'invalid_id',
  'id_required',
  'unknown_provider',
  'connection_changed',
  'write_failed',
  'invalid_effort',
  'legacy_display_name',
  'model_count',
  'invalid_model',
  'invalid_capacity',
  'invalid_selection_id',
  'invalid_reasoning_history',
]);

/** The levels a form offers: the daemon's list, or this build's own when an
 * older daemon does not send one. */
const FALLBACK_LEVELS = ['low', 'medium', 'high', 'xhigh', 'max'];
function levelsOf(config: ConfigInfo): string[] {
  return config.reasoning_effort_levels?.length ? config.reasoning_effort_levels : FALLBACK_LEVELS;
}

/** A refusal in the person's language: the daemon's code when it sent one. */
function errorText(error: unknown, t: T): string {
  const detail = error instanceof Error ? error.message : String(error);
  if (error instanceof ApiCallError && error.code && ERROR_CODES.has(error.code)) {
    return t(`providers.err.${error.code}` as MsgKey, { detail });
  }
  return t('providers.err.generic', { detail });
}

function blockerText(b: Blocker, t: T): string {
  switch (b.kind) {
    case 'api_key':
      return t(`providers.block.key_${b.problem}` as MsgKey);
    case 'model_name':
    case 'model_duplicate':
    case 'model_window':
    case 'model_max_tokens':
    case 'model_reasoning':
      return t(`providers.block.${b.kind}` as MsgKey, { row: b.row + 1 });
    default:
      return t(`providers.block.${b.kind}` as MsgKey);
  }
}

/** Which inline panel is open. One at a time, so the page never shows two
 * half-filled forms about the same account. */
type Panel =
  | { kind: 'add' }
  | { kind: 'account'; id: string }
  | { kind: 'models'; id: string }
  | { kind: 'model'; id: string };

type ProbeState = ProbeResult | 'checking';

function forget<V>(record: Record<string, V>, key: string): Record<string, V> {
  const next = { ...record };
  delete next[key];
  return next;
}

function samePanel(a: Panel | null, b: Panel): boolean {
  if (!a || a.kind !== b.kind) return false;
  return a.kind === 'add' || (a as { id: string }).id === (b as { id: string }).id;
}

/** The models of one account, in the order the catalog lists them. */
function modelsOf(config: ConfigInfo, account: ProviderAccountInfo): ProviderInfo[] {
  return config.providers.filter((p) =>
    p.account ? p.account === account.id : account.model_ids.includes(p.name),
  );
}

export function ModelConfigDialog({ onClose, adding = false }: { onClose: () => void; /** Open on the form that adds a provider. */ adding?: boolean }) {
  const [modeSettings, setModeSettings] = useState(false);
  // Typed into the open form since it was opened. The section list sits right
  // beside the form, so a stray click there must not throw the draft away.
  const edited = useRef(false);
  const [leave, setLeave] = useState<(() => void) | null>(null);
  const { t } = useSettings();
  const [config, setConfig] = useState<ConfigInfo | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [panel, setPanel] = useState<Panel | null>(adding ? { kind: 'add' } : null);
  const [probes, setProbes] = useState<Record<string, ProbeState>>({});
  // The provider just added: the list sorts it in among the others, so the
  // page goes to it and says which one it is.
  const [added, setAdded] = useState<string | null>(null);
  const list = useRef<HTMLDivElement>(null);
  const [confirm, setConfirm] = useState<
    { kind: 'account'; id: string; name: string; n: number } | { kind: 'model'; id: string; name: string } | null
  >(null);

  const reload = async (applyLive = false) => {
    setLoadError(null);
    if (applyLive) {
      try {
        const result = await postConfigReload();
        invalidateSkills();
        setConfig(result);
        setActionError(result.live_provider_sync?.message ?? null);
        return;
      } catch (e) {
        // Persistence already succeeded. Keep the new settings visible even
        // if applying them to the live runtime failed.
        setActionError(e instanceof Error ? e.message : String(e));
      }
    }
    try {
      setConfig(await getConfig());
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    }
  };
  useEffect(() => {
    void reload();
  }, []);

  /** Check an account's endpoint as saved; a model is named so its name is
   * checked too. Skipped where the daemon cannot probe. */
  // Only the newest probe of an account may land: two quick ones can finish
  // out of order, and the older answer must not overwrite the newer.
  const probeSeq = useRef<Record<string, number>>({});
  async function probe(account: string, selection?: string) {
    const mine = (probeSeq.current[account] ?? 0) + 1;
    probeSeq.current[account] = mine;
    setProbes((p) => ({ ...p, [account]: 'checking' }));
    const settle = (next: (p: Record<string, ProbeState>) => Record<string, ProbeState>) => {
      if (probeSeq.current[account] === mine) setProbes(next);
    };
    try {
      const result = await probeAccount(account, selection);
      settle((p) => ({ ...p, [account]: result }));
    } catch {
      settle((p) => forget(p, account));
    }
  }

  async function act(run: () => Promise<unknown>) {
    setActionError(null);
    try {
      await run();
      await reload(true);
    } catch (error) {
      setActionError(errorText(error, t));
    }
  }

  /** For a confirm dialog: a refusal is thrown back so the dialog stays open
   * and says it, rather than closing as if the delete had happened. */
  async function actOrThrow(run: () => Promise<unknown>) {
    try {
      await run();
    } catch (error) {
      throw new Error(errorText(error, t));
    }
    await reload(true);
  }

  // Before anything can be typed into the form just opened, not a frame later.
  useLayoutEffect(() => { edited.current = false; }, [panel]);
  /** An edited form is not dropped without asking. */
  const mayLeave = (proceed: () => void) => {
    if (!panel || !edited.current) return true;
    setLeave(() => proceed);
    return false;
  };

  const toggle = (next: Panel) => {
    const go = () => {
      setAdded(null);
      setPanel((cur) => (samePanel(cur, next) ? null : next));
    };
    if (mayLeave(go)) go();
  };

  const accounts = useMemo(() => {
    if (!config) return [];
    const list = [...(config.provider_accounts ?? [])];
    const holdsDefault = (a: ProviderAccountInfo) => modelsOf(config, a).some((m) => m.is_default);
    return list.sort((a, b) => {
      if (holdsDefault(a) !== holdsDefault(b)) return holdsDefault(a) ? -1 : 1;
      if (a.managed !== b.managed) return a.managed ? -1 : 1;
      return (a.label ?? a.id).localeCompare(b.label ?? b.id);
    });
  }, [config]);

  const here = accounts.some((account) => account.id === added);
  useLayoutEffect(() => {
    if (!here) return;
    const card = list.current?.querySelector<HTMLElement>('.account-card.just-added');
    card?.scrollIntoView({ block: 'nearest' });
    card?.focus({ preventScroll: true });
  }, [added, here]);

  return (
    <>
      <ModalOverlay class="settings-overlay">
        <div class="modal-card settings-shell model-config-modal">
          <div class="modal-header">
            <h3>{t('settings.menuModel')}</h3>
            <button class="ghost-btn modal-close" onClick={() => { if (mayLeave(onClose)) onClose(); }} aria-label={t('settings.close')}>
              <CloseIcon />
            </button>
          </div>
          <SettingsNav current="model" onClose={onClose} onLeave={mayLeave} />
          <div class="modal-body">
            <div class="model-config-page" onInput={() => { edited.current = true; }}
              // A change made with a button raises no input event.
              onClick={(e) => { if ((e.target as Element).closest('.custom-select-option, [data-edits]')) edited.current = true; }}>
              {modeSettings && <ModeModelsDialog onClose={() => setModeSettings(false)} />}
              <p class="model-config-intro">{t('providers.intro')}{accounts.some((a) => a.managed) && ' ' + t('providers.managedHint')}</p>
              {loadError && (
                <div class="modal-error">
                  {t('settings.loadFailed')}: {loadError}
                </div>
              )}
              {actionError && (
                <div class="modal-error" role="alert">
                  {actionError}
                </div>
              )}
              {!config && !loadError && <div class="modal-loading" role="status"><WorkingMark />{t('settings.loading')}</div>}
              {config && (
                <>
                  <div class="provider-list account-list" ref={list}>
                    {accounts.map((account) => (
                      <AccountCard
                        key={account.id}
                        config={config}
                        account={account}
                        panel={panel}
                        probe={probes[account.id]}
                        added={account.id === added}
                        onToggle={toggle}
                        onClosePanel={() => setPanel(null)}
                        onSaved={async (selection) => {
                          setPanel(null);
                          await reload(true);
                          if (account.probeable) void probe(account.id, selection);
                        }}
                        onProbe={() => void probe(account.id, modelsOf(config, account)[0]?.name)}
                        onApplyFix={(url) =>
                          void act(async () => {
                            await editAccount(account, { base_url: url });
                            void probe(account.id, modelsOf(config, account)[0]?.name);
                          })
                        }
                        onDefault={(id) => void act(() => setDefaultModel(id))}
                        onDeleteAccount={() =>
                          setConfirm({
                            kind: 'account',
                            id: account.id,
                            name: account.label ?? account.id,
                            n: modelsOf(config, account).length,
                          })
                        }
                        onDeleteModel={(m) =>
                          setConfirm({ kind: 'model', id: m.name, name: m.display_name || m.model })
                        }
                      />
                    ))}
                  </div>
                  {samePanel(panel, { kind: 'add' }) ? (
                    <AddProviderCard
                      config={config}
                      onCancel={() => setPanel(null)}
                      onCreated={async (account, models, probeable) => {
                        setPanel(null);
                        setAdded(account);
                        await reload(true);
                        if (probeable) void probe(account, models[0]);
                      }}
                    />
                  ) : (
                    <button class="model-provider-add" type="button" onClick={() => toggle({ kind: 'add' })}>
                      <span>＋</span>
                      <span>{t('providers.addProvider')}</span>
                    </button>
                  )}
                  <SettingRow title={t('modeBindings.title')} hint={t('modeBindings.hint')}>
                    <button class="btn" type="button" onClick={() => setModeSettings(true)}>{t('modeBindings.open')}</button>
                  </SettingRow>
                  {config.vision_preprocessor_status !== undefined && (
                    <VisionPreprocessor config={config} onSaved={(result) => setConfig((current) => current ? {
                      ...current,
                      vision_preprocessor_provider: result.vision_preprocessor_provider,
                      vision_preprocessor_status: result.vision_preprocessor_status,
                    } : result)} />
                  )}
                  <p class="model-config-path">{t('settings.configFile')} <code title={config.path}>{config.path}</code></p>
                </>
              )}
            </div>
          </div>
        </div>
      </ModalOverlay>
      {leave && <ConfirmDialog title={t('settings.leaveTitle')} body={t('settings.leaveBody')} danger={false}
        confirmLabel={t('settings.leaveConfirm')} cancelLabel={t('settings.leaveCancel')}
        onConfirm={leave} onClose={() => setLeave(null)} />}
      {confirm && (
        <ConfirmDialog
          title={confirm.kind === 'account' ? t('providers.deleteAccountTitle') : t('settings.deleteTitle')}
          body={
            confirm.kind === 'account'
              ? t('providers.deleteAccountConfirm', { name: confirm.name, n: confirm.n })
              : t('settings.deleteConfirm', { name: confirm.name })
          }
          confirmLabel={t('settings.delete')}
          cancelLabel={t('common.cancel')}
          onConfirm={() =>
            actOrThrow(async () => {
              if (confirm.kind === 'account') {
                await deleteAccount(confirm.id);
                probeSeq.current[confirm.id] = (probeSeq.current[confirm.id] ?? 0) + 1;
                setProbes((p) => forget(p, confirm.id));
              } else {
                await deleteModelProfile(confirm.id);
              }
            })
          }
          onClose={() => setConfirm(null)}
        />
      )}
    </>
  );
}

function AccountCard({
  config,
  account,
  panel,
  probe,
  added,
  onToggle,
  onClosePanel,
  onSaved,
  onProbe,
  onApplyFix,
  onDefault,
  onDeleteAccount,
  onDeleteModel,
}: {
  config: ConfigInfo;
  account: ProviderAccountInfo;
  panel: Panel | null;
  probe?: ProbeState;
  added: boolean;
  onToggle: (p: Panel) => void;
  onClosePanel: () => void;
  onSaved: (selection?: string) => Promise<void>;
  onProbe: () => void;
  onApplyFix: (url: string) => void;
  onDefault: (id: string) => void;
  onDeleteAccount: () => void;
  onDeleteModel: (m: ProviderInfo) => void;
}) {
  const { t } = useSettings();
  const models = modelsOf(config, account);
  const local = account.type === 'ollama';
  const ready = account.managed || account.has_api_key || (account.header_names?.length ?? 0) > 0 || local;
  // A custom endpoint may need no key at all; its missing one is not an error.
  const optionalKey = !ready && !!account.custom;
  const checked = probe && probe !== 'checking' && probe.probed ? probe : null;
  // Green is for an endpoint that answered (or an account the sign-in looks
  // after). A key that is only filled in says nothing about whether it works.
  const light = checked ? (checked.ok ? ' ready' : '')
    : account.managed ? ' ready'
      : ready || optionalKey ? ' neutral' : '';
  const health = checked
    ? (checked.ok ? t('providers.probeOk') : checked.message)
    : local
      ? t('providers.local')
      : account.managed
        ? t('providers.keyReady')
        : ready
          ? t('providers.keyUnchecked')
          : optionalKey
            ? t('providers.keyOptional')
            : t('providers.keyMissing');
  const label = account.label ?? account.id;
  const editable = !account.managed;
  return (
    <section class={'account-card' + (added ? ' just-added' : '')} aria-label={label} tabIndex={added ? -1 : undefined}>
      <div class="provider-card-head">
        <div class="provider-identity">
          <span class="provider-name">{label}</span>
          <span
            class={'provider-health' + light}
            role="img"
            aria-label={health}
            title={health}
          />
        </div>
        {account.preset_name && account.preset_name !== label && (
          <span class="provider-type">{account.preset_name}</span>
        )}
        {account.custom && <span class="account-tag">{t('providers.custom')}</span>}
        {added && <span class="account-tag account-added" role="status">{t('providers.pickAlready')}</span>}
        {account.managed && <span class="provider-managed-badge">{t('settings.officialCodingPlan')}</span>}
        {editable && (
          <div class="provider-card-actions">
            <button class="provider-action-btn" type="button" onClick={() => onToggle({ kind: 'models', id: account.id })}>
              {t('providers.addModels')}
            </button>
            <button class="provider-action-btn" type="button" onClick={() => onToggle({ kind: 'account', id: account.id })}>
              {t('providers.editAccount')}
            </button>
            <button class="provider-action-btn danger" type="button" onClick={onDeleteAccount}>
              {t('settings.delete')}
            </button>
          </div>
        )}
      </div>
      <div class="provider-card-body">
        {account.base_url && <code title={account.base_url}>{account.base_url}</code>}
        {account.legacy && !account.managed && <span>{t('providers.legacyHint')}</span>}
        <ProbeLine probe={probe} endpoint={account.base_url} onProbe={account.probeable && editable ? onProbe : undefined} onApplyFix={onApplyFix} />
      </div>
      {samePanel(panel, { kind: 'account', id: account.id }) && (
        <AccountEditor key={JSON.stringify([account.provider, account.base_url, account.has_api_key])}
          account={account} modelCount={models.length} onCancel={onClosePanel} onSaved={() => onSaved(models[0]?.name)} />
      )}
      {samePanel(panel, { kind: 'models', id: account.id }) && (
        <AddModelsPanel
          account={account}
          levels={levelsOf(config)}
          existing={models.map((m) => m.model)}
          onCancel={onClosePanel}
          onSaved={onSaved}
        />
      )}
      <div class="account-models">
        {models.length === 0 && <div class="field-hint">{t('providers.noModels')}</div>}
        {models.map((m) => (
          <div key={m.name} class="account-model">
            <div class="account-model-row">
              <button
                class="account-model-pick"
                type="button"
                aria-pressed={m.is_default}
                title={t(m.is_default ? 'settings.default' : 'settings.setAsDefault')}
                onClick={() => { if (!m.is_default) onDefault(m.name); }}
              >
                <span class="account-model-dot" aria-hidden="true" />
                <span class="account-model-name">{m.display_name || m.model}</span>
                {m.display_name && <code>{m.model}</code>}
                {m.is_default && <span class="account-model-default">{t('settings.default')}</span>}
              </button>
              {editable && !m.managed && (
                <div class="account-model-actions">
                  <button class="link-btn" type="button" onClick={() => onToggle({ kind: 'model', id: m.name })}>
                    {t('settings.edit')}
                  </button>
                  <button class="link-btn danger" type="button" onClick={() => onDeleteModel(m)}>
                    {t('settings.delete')}
                  </button>
                </div>
              )}
              <span class="account-model-facts">
                {m.supports_vision && <span>{t('providers.vision')}</span>}
                <ReasoningFact model={m} />
                {m.context_window ? <span class="account-model-window">{formatTokens(m.context_window)}</span> : null}
              </span>
            </div>
            {samePanel(panel, { kind: 'model', id: m.name }) && (
              <ModelEditor
                model={m}
                legacy={account.legacy}
                levels={levelsOf(config)}
                onCancel={onClosePanel}
                onSaved={() => onSaved(m.name)}
              />
            )}
          </div>
        ))}
      </div>
    </section>
  );
}

/** The level in use, or the range on offer; every level is in the tooltip. */
function ReasoningFact({ model }: { model: ProviderInfo }) {
  const { t } = useSettings();
  const levels = model.reasoning_effort_levels ?? [];
  const shown = model.reasoning_effort ?? (levels.length > 1 ? `${levels[0]}–${levels[levels.length - 1]}` : levels[0]);
  if (!shown) return null;
  return <span title={levels.join(' / ')}>{t('providers.reasoning')} {shown}</span>;
}

/** The last connectivity check, said once under the account. */
function ProbeLine({
  probe,
  endpoint,
  onProbe,
  onApplyFix,
}: {
  probe?: ProbeState;
  endpoint?: string;
  onProbe?: () => void;
  onApplyFix: (url: string) => void;
}) {
  const { t } = useSettings();
  if (probe === 'checking') return <span class="probe-line">{t('providers.checking')}</span>;
  if (!probe || !probe.probed) {
    return onProbe ? (
      <span class="probe-line">
        <button class="link-btn" type="button" onClick={onProbe}>
          {t('providers.probeNow')}
        </button>
      </span>
    ) : null;
  }
  return (
    <span class={'probe-line ' + (probe.ok ? 'ok' : 'nok')} role="status">
      {probe.ok ? `✓ ${t('providers.probeOk')}` : probe.message}
      {probe.fix && endpoint && validBaseUrl(endpoint) && providerOrigin(probe.fix) === providerOrigin(endpoint) && (
        <button class="link-btn" type="button" onClick={() => onApplyFix(probe.fix as string)}>
          {t('providers.probeApplyFix', { url: probe.fix })}
        </button>
      )}
      {onProbe && (
        <button class="link-btn" type="button" onClick={onProbe}>
          {t('providers.probeAgain')}
        </button>
      )}
    </span>
  );
}

/** A key field that never shows what is stored, and says what an empty one
 * means. */
function KeyInput({
  value,
  onInput,
  placeholder,
}: {
  value: string;
  onInput: (v: string) => void;
  placeholder: string;
}) {
  return (
    <input
      class="menu-input"
      type="password"
      aria-label="API Key"
      autocomplete="new-password"
      spellcheck={false}
      value={value}
      placeholder={placeholder}
      onInput={(e) => onInput((e.target as HTMLInputElement).value)}
    />
  );
}

function HeaderRows({ rows, onChange }: { rows: HeaderRow[]; onChange: (rows: HeaderRow[]) => void }) {
  const { t } = useSettings();
  return <div class="add-model-field">
    <label class="add-model-label">{t('providers.headers')}</label>
    <span class="field-hint">{t('providers.headersHint')}</span>
    {rows.map((row, i) => <div key={i} style={{ display: 'flex', flexWrap: 'wrap', gap: '8px' }}>
      <input class="menu-input" style={{ flex: '1 1 160px', minWidth: 0 }} value={row.name} readOnly={row.stored}
        aria-label={t('providers.headerName')} placeholder="Header-Name" spellcheck={false}
        onInput={(e) => onChange(rows.map((r, n) => n === i ? { ...r, name: e.currentTarget.value } : r))} />
      <input class="menu-input" style={{ flex: '1 1 160px', minWidth: 0 }} type="password" value={row.value}
        aria-label={t('providers.headerValue')} placeholder={row.stored ? t('providers.apiKeyKeep') : t('providers.headerValue')}
        autocomplete="new-password" spellcheck={false}
        onInput={(e) => onChange(rows.map((r, n) => n === i ? { ...r, value: e.currentTarget.value } : r))} />
      <button class="btn" type="button" data-edits aria-label={t('providers.removeHeader')} onClick={() => onChange(rows.filter((_, n) => n !== i))}>×</button>
    </div>)}
    <button class="link-btn" type="button" onClick={() => onChange([...rows, { name: '', value: '' }])}>+ {t('providers.addHeader')}</button>
    {headerProblem(rows) && <span class="form-blocker" role="alert">{t('providers.headersInvalid')}</span>}
  </div>;
}

/** How a protocol is written for a person. */
function protocolName(type: string | undefined): string {
  return ({
    openai: 'OpenAI',
    anthropic: 'Anthropic',
    responses: 'OpenAI Responses',
    ollama: 'Ollama',
    'deepseek-messages': 'DeepSeek Messages',
  } as Record<string, string>)[type ?? ''] ?? type ?? '';
}

/** Adding a provider: choose it, give its key, tick models. The rest has an
 * answer already and stays in one line that opens. */
function AddProviderCard({
  config,
  onCancel,
  onCreated,
}: {
  config: ConfigInfo;
  onCancel: () => void;
  onCreated: (account: string, models: string[], probeable: boolean) => Promise<void>;
}) {
  const { t } = useSettings();
  const presets = config.provider_presets ?? [];
  const protocols = config.provider_protocols ?? [];
  const hasDefault = config.providers.some((p) => p.is_default);
  // Both drafts are kept: looking at another way in must not throw a typed form away.
  const [mode, setMode] = useState<'preset' | 'custom'>(presets.length > 0 ? 'preset' : 'custom');
  const [choosing, setChoosing] = useState(presets.length > 0);
  const [preset, setPreset] = useState<ProviderDraft>(() => blankDraft('preset', ''));
  const [custom, setCustom] = useState<ProviderDraft>(() => blankDraft('custom', protocols[0]?.id ?? ''));
  const [presetProtocol, setPresetProtocol] = useState('');
  const [setDefault, setSetDefault] = useState(!hasDefault);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // What the connection holds is whole: pasted, or left with Tab or Enter. A
  // key half typed is not sent anywhere.
  const [entered, setEntered] = useState(false);
  const card = useRef<HTMLDivElement>(null);
  const fields = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    // The form opens under every provider there is, often below the fold.
    card.current?.scrollIntoView({ block: 'nearest' });
    // On to what is asked for next: the address, else the key.
    if (!choosing) fields.current?.querySelector<HTMLInputElement>('input.menu-input')?.focus();
  }, [choosing]);

  const typed = mode === 'preset' ? preset : custom;
  const setDraft = mode === 'preset' ? setPreset : setCustom;
  const choices = mode === 'preset' ? presets : protocols;
  const chosen: ProviderPresetInfo | undefined = choices.find((p) => p.id === typed.provider);
  const connections = mode === 'preset' ? chosen?.connections ?? [] : [];
  const connection = connections.find((option) => option.type === presetProtocol) ?? connections[0];
  const selectedType = connection?.type ?? chosen?.type;
  const defaultEndpoint = connection?.base_urls[0] ?? chosen?.default_base_url;
  const endpoint = typed.baseUrl.trim() || defaultEndpoint || '';
  const { draft, request } = providerConnection(typed, endpoint, selectedType ?? 'openai');
  const takenIds = (config.provider_accounts ?? []).map((a) => a.id);
  const suggestedId = suggestAccountId(endpoint, takenIds);
  const accountId = draft.id.trim() || suggestedId;
  const local = selectedType === 'ollama';
  const requiresKey = mode === 'preset' && !!chosen?.requires_api_key && !local && Object.keys(request.headers).length === 0;
  const blocker = firstBlocker({ ...draft, id: accountId }, { takenIds, hasDefaultEndpoint: !!defaultEndpoint, requiresKey });
  // Editing model rows must not restart an automatic discovery.
  const discoveryRequest = useMemo(() => request, [selectedType, endpoint, draft.apiKey, draft.headers]);
  const hasCredential = !!request.api_key || Object.keys(request.headers).length > 0;

  const providers: ProviderChoice[] = [
    ...presets.map((p) => ({
      id: p.id,
      name: p.display_name,
      host: providerHost(p.default_base_url),
      added: (config.provider_accounts ?? []).some((a) => a.provider === p.id),
    })),
    ...(protocols.length > 0 ? [{ id: CUSTOM, name: t('providers.modeCustom'), host: t('providers.modeCustomHint'), added: false }] : []),
  ];

  function choose({ id }: ProviderChoice) {
    setMode(id === CUSTOM ? 'custom' : 'preset');
    if (id !== CUSTOM && id !== preset.provider) {
      // Another vendor: its own address, and no key or model of the last one.
      setPreset({ ...preset, provider: id, baseUrl: '', models: [] });
      setPresetProtocol('');
      setEntered(false);
    }
    setError(null);
    setChoosing(false);
  }

  async function submit() {
    if (blocker || saving || headerProblem(draft.headers ?? [])) return;
    setSaving(true);
    setError(null);
    try {
      const res = await createAccount({
        id: mode === 'custom' ? accountId : undefined,
        provider: draft.provider,
        protocol: connection?.type,
        display_name: draft.displayName.trim() || undefined,
        base_url: request.base_url,
        api_key: request.api_key,
        headers: request.headers,
        models: draft.models.map(modelBody),
        set_default: setDefault,
      });
      await onCreated(res.account, res.models, selectedType === 'openai');
    } catch (e) {
      setError(errorText(e, t));
    } finally {
      setSaving(false);
    }
  }

  if (choosing) {
    return (
      <div class="provider-card add-provider-card" ref={card}>
        <SearchList
          label={t('providers.vendor')}
          placeholder={t('providers.searchVendor')}
          items={providers}
          keyOf={(choice) => choice.id}
          matches={matchesProvider}
          picked={(choice) => choice.id === typed.provider && mode === 'preset'}
          onPick={choose}
          focus
          empty={t('providers.pickEmpty')}
          row={(choice) => (
            <>
              <span class="search-list-name">{choice.name}</span>
              {choice.added && <small>{t('providers.pickAlready')}</small>}
              <small class="search-list-note">{choice.host}</small>
            </>
          )}
        />
        <div class="add-model-actions">
          <button class="btn" type="button" onClick={onCancel}>{t('common.cancel')}</button>
        </div>
      </div>
    );
  }

  const protocolField = mode === 'custom' ? (
    <div class="add-model-field">
      <label class="add-model-label">{t('providers.protocol')}</label>
      <Select
        label={t('providers.protocol')}
        value={draft.provider}
        options={protocols.map((p) => {
          const host = providerHost(p.default_base_url);
          return { value: p.id, label: host ? `${p.display_name} · ${host}` : p.display_name };
        })}
        onChange={(provider) => setDraft({ ...draft, provider, models: [] })}
      />
    </div>
  ) : connections.length > 1 ? (
    <div class="add-model-field">
      <label class="add-model-label">{t('providers.protocol')}</label>
      <Select
        label={t('providers.protocol')}
        value={selectedType ?? ''}
        options={connections.map((option) => ({ value: option.type, label: protocolName(option.type) }))}
        onChange={(type) => {
          if (type === selectedType) return;
          const next = connections.find((option) => option.type === type);
          if (!next || !connection) return;
          setPresetProtocol(type);
          setDraft({ ...draft, baseUrl: switchConnectionUrl(endpoint, connection.base_urls, next.base_urls), models: [] });
        }}
      />
      <span class="field-hint">{t('providers.protocolEndpointHint')}</span>
    </div>
  ) : null;
  const addressField = (
    <div class="add-model-field">
      <label class="add-model-label">{t('providers.baseUrl')}</label>
      <input
        class="menu-input"
        type="url"
        spellcheck={false}
        placeholder={defaultEndpoint ?? (selectedType === 'anthropic' ? 'https://gateway.example' : 'https://gateway.example/v1')}
        aria-label={t('providers.baseUrl')}
        value={mode === 'preset' ? endpoint : draft.baseUrl}
        onInput={(e) => setDraft({ ...draft, baseUrl: (e.target as HTMLInputElement).value })}
      />
    </div>
  );

  return (
    <div class="provider-card add-provider-card" ref={card}>
      <div class="add-provider-chosen">
        <strong>{mode === 'preset' ? chosen?.display_name : t('providers.modeCustom')}</strong>
        {presets.length > 0 && (
          <button class="link-btn" type="button" disabled={saving} onClick={() => setChoosing(true)}>{t('providers.changeVendor')}</button>
        )}
      </div>

      <div class="add-provider-connection" ref={fields}
        onInput={(e) => setEntered((e as InputEvent).inputType === 'insertFromPaste')}
        onChange={() => setEntered(true)}>
        {mode === 'custom' && protocolField}
        {mode === 'custom' && addressField}
        {!local && (
          <div class="add-model-field">
            <label class="add-model-label">{t('providers.apiKey')}</label>
            <KeyInput
              value={draft.apiKey}
              onInput={(v) => setDraft({ ...draft, apiKey: v })}
              placeholder={requiresKey ? t('providers.apiKeyPaste') : t('providers.apiKeyOptional')}
            />
          </div>
        )}
        <details class="add-provider-advanced">
          <summary>
            {mode === 'preset' ? t('providers.connection') : t('providers.more')}
            <code>{mode === 'preset' ? `${protocolName(selectedType)} · ${endpoint}` : accountId && `ID ${accountId}`}</code>
          </summary>
          {mode === 'preset' && protocolField}
          {mode === 'preset' && addressField}
          {mode === 'custom' && (
            <div class="add-model-field">
              <label class="add-model-label">{t('providers.accountId')}</label>
              <input
                class="menu-input"
                type="text"
                spellcheck={false}
                placeholder={suggestedId || 'my-gateway'}
                value={draft.id}
                aria-label={t('providers.accountId')}
                onInput={(e) => setDraft({ ...draft, id: (e.target as HTMLInputElement).value })}
              />
              <span class="field-hint">{t('providers.accountIdHint')}</span>
            </div>
          )}
          <div class="add-model-field">
            <label class="add-model-label">
              {t('providers.displayName')} <small>{t('providers.optional')}</small>
            </label>
            <input
              class="menu-input"
              type="text"
              value={draft.displayName}
              placeholder={mode === 'preset' ? chosen?.display_name ?? '' : accountId}
              aria-label={t('providers.displayName')}
              onInput={(e) => setDraft({ ...draft, displayName: (e.target as HTMLInputElement).value })}
            />
          </div>
          <HeaderRows rows={draft.headers ?? []} onChange={(headers) => setDraft({ ...draft, headers })} />
        </details>
      </div>

      <ModelRowsEditor
        key={`${mode}:${draft.provider}:${selectedType}`}
        rows={draft.models}
        levels={levelsOf(config)}
        setRows={(models) => setDraft({ ...draft, models })}
        discoveryIdentity={discoveryRequest}
        autoDiscover={local || (entered && hasCredential)}
        waiting={mode === 'preset' ? t('providers.listAfterKey') : t('providers.listAfterAddress')}
        discover={
          chosen?.discoverable !== false && endpoint && validBaseUrl(endpoint) && !apiKeyProblem(draft.apiKey) && !headerProblem(draft.headers ?? [])
            ? () => discoverProviderModels(discoveryRequest)
            : null
        }
        discoverable={chosen?.discoverable !== false}
      />

      {!!draft.models[0]?.model.trim() && (
        <label class="field-row add-provider-default">
          <input type="checkbox" checked={setDefault} onChange={() => setSetDefault(!setDefault)} />
          <span>{t('providers.setNamedDefault', { model: draft.models[0].displayName.trim() || draft.models[0].model.trim() })}</span>
        </label>
      )}

      {error && (
        <div class="modal-error" role="alert">
          {error}
        </div>
      )}
      <div class="add-model-actions">
        {blocker && <span class="form-blocker">{blockerText(blocker, t)}</span>}
        <button class="btn" type="button" onClick={onCancel} disabled={saving}>
          {t('common.cancel')}
        </button>
        <button class="btn btn-primary" type="button" disabled={!!blocker || saving || headerProblem(draft.headers ?? [])} onClick={() => void submit()}>
          {saving ? t('providers.saving') : t('providers.create')}
        </button>
      </div>
    </div>
  );
}

function blankDraft(mode: 'preset' | 'custom', provider: string): ProviderDraft {
  return { mode, provider, id: '', displayName: '', baseUrl: '', apiKey: '', models: [] };
}

/** The models a form is about to add: ticked in what the endpoint lists, or
 * typed by hand. Each one's own settings stay folded until asked for. */
function ModelRowsEditor({
  rows,
  setRows,
  levels,
  discover,
  discoverable,
  discoveryIdentity,
  autoDiscover = false,
  waiting,
  existing = [],
}: {
  rows: ModelDraft[];
  setRows: (rows: ModelDraft[]) => void;
  levels: string[];
  /** `null` while the form has not got what a listing needs yet. */
  discover: (() => Promise<DiscoveredModelInfo[]>) | null;
  discoverable: boolean;
  /** Connection identity, independent of the freshly rendered callback. */
  discoveryIdentity: unknown;
  /** List the models without being asked, once `discover` is there. */
  autoDiscover?: boolean;
  /** What a listing still waits for. */
  waiting?: string;
  existing?: string[];
}) {
  const { t } = useSettings();
  const [fetching, setFetching] = useState(false);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [listed, setListed] = useState<DiscoveredModelInfo[] | null>(null);
  const [open, setOpen] = useState(false);
  const typing = useRef(false);
  const drafts = useRef<HTMLDivElement>(null);
  const section = useRef<HTMLDivElement>(null);
  // One row's reasoning settings open at a time, under that row.
  const [reasoningRow, setReasoningRow] = useState<number | null>(null);

  // Invalidate synchronously on connection edits, before an old promise can
  // settle and before effects run. The callback itself need not be memoized.
  const active = useRef({ identity: discoveryIdentity, request: 0, mounted: true });
  if (active.current.identity !== discoveryIdentity) {
    active.current = { identity: discoveryIdentity, request: active.current.request + 1, mounted: true };
  }
  const discoverRef = useRef(discover);
  discoverRef.current = discover;

  async function fetchModels() {
    const discover = discoverRef.current;
    if (!discover) return;
    const state = active.current;
    const request = ++state.request;
    const current = () => active.current === state && state.mounted && state.request === request;
    setFetching(true);
    setFetchError(null);
    setListed(null);
    try {
      const models = await discover();
      if (current()) setListed(models);
    } catch (e) {
      if (current()) setFetchError(e instanceof Error ? e.message : String(e));
    } finally {
      if (current()) setFetching(false);
    }
  }

  useLayoutEffect(() => {
    const state = active.current;
    state.mounted = true;
    setFetchError(null);
    setListed(null);
    setFetching(false);
    // Debounce address edits; a manual retry cancels this scheduled probe too.
    const request = state.request;
    const timer = autoDiscover && discoverRef.current ? setTimeout(() => {
      if (active.current === state && state.request === request) void fetchModels();
    }, 300) : undefined;
    return () => {
      clearTimeout(timer);
      state.mounted = false;
      state.request++;
    };
  }, [discoveryIdentity, autoDiscover]);

  // The list makes the form taller: keep its last button within reach.
  useLayoutEffect(() => {
    if (listed) section.current?.closest('.add-provider-card, .inline-editor')?.scrollIntoView({ block: 'nearest' });
  }, [listed]);

  // With nothing to tick, the row to type into is there from the start.
  const shown = rows.length || discoverable ? rows : [emptyModelDraft()];
  const update = (i: number, patch: Partial<ModelDraft>) =>
    setRows(shown.map((r, j) => (j === i ? updateModelDraft(r, patch) : r)));

  useLayoutEffect(() => {
    if (!typing.current) return;
    typing.current = false;
    const ids = drafts.current?.querySelectorAll<HTMLInputElement>('.model-draft-id');
    ids?.[ids.length - 1]?.focus();
  }, [rows.length]);

  return (
    <div class="add-model-field" ref={section}>
      <div class="add-model-label-row">
        <label class="add-model-label">{t('providers.models')}</label>
        {discoverable ? (
          <button class="provider-action-btn" type="button" disabled={!discover || fetching} onClick={() => void fetchModels()}>
            {fetching ? t('providers.fetching') : fetchError ? t('providers.retryModels') : t('providers.fetchModels')}
          </button>
        ) : (
          <span class="field-hint">{t('providers.fetchUnsupported')}</span>
        )}
      </div>
      {fetchError && <div class="modal-error" role="alert">{fetchError}</div>}
      {listed ? (
        <ModelChecklist
          models={listed}
          ticked={rows.map((r) => r.model.trim())}
          existing={existing}
          onTick={(models) => setRows(adoptPicked(rows, models, existing))}
          onUntick={(ids) => {
            setRows(rows.filter((r) => !ids.includes(r.model.trim())));
            setReasoningRow(null);
          }}
        />
      ) : waiting && !fetching && !fetchError && discoverable && (
        <p class="field-hint">{waiting}</p>
      )}
      {shown.length > 0 && (
        <details class="add-provider-advanced model-drafts" open={open || !discoverable}
          onToggle={(e) => setOpen(e.currentTarget.open)}>
          <summary>{t('providers.chosenModels', { n: rows.length })}</summary>
          <div class="model-draft-list" ref={drafts}>
            <ModelColumns removable />
            <p class="field-hint">{t('providers.contextBudgetHint')}</p>
            {shown.map((row, i) => (
              <div key={i}>
                <div class="model-draft-row">
                  <input
                    class="menu-input model-draft-id"
                    type="text"
                    spellcheck={false}
                    placeholder={t('providers.modelId')}
                    aria-label={t('providers.modelId')}
                    value={row.model}
                    onInput={(e) => update(i, { model: (e.target as HTMLInputElement).value })}
                  />
                  <input
                    class="menu-input"
                    type="text"
                    placeholder={t('providers.displayName')}
                    aria-label={t('providers.displayName')}
                    value={row.displayName}
                    onInput={(e) => update(i, { displayName: (e.target as HTMLInputElement).value })}
                  />
                  <input
                    class={'menu-input model-draft-num' + (parseTokens(row.window) === null ? ' invalid' : '')}
                    type="text"
                    placeholder={t('providers.contextWindowPlaceholder')}
                    aria-label={t('providers.contextWindow')}
                    title={t('providers.contextBudgetHint')}
                    value={row.window}
                    onInput={(e) => update(i, { window: (e.target as HTMLInputElement).value })}
                  />
                  <input
                    class={'menu-input model-draft-num' + (parseTokens(row.maxTokens) === null ? ' invalid' : '')}
                    type="text"
                    placeholder={t('providers.maxTokensPlaceholder')}
                    aria-label={t('providers.maxTokens')}
                    title={t('providers.maxTokens')}
                    value={row.maxTokens}
                    onInput={(e) => update(i, { maxTokens: (e.target as HTMLInputElement).value })}
                  />
                  <Select
                    label={t('providers.vision')}
                    value={row.vision === null ? 'auto' : row.vision ? 'on' : 'off'}
                    options={[
                      { value: 'auto', label: t('providers.visionAuto') },
                      { value: 'on', label: t('providers.visionOn') },
                      { value: 'off', label: t('providers.visionOff') },
                    ]}
                    onChange={(v) => update(i, { vision: v === 'auto' ? null : v === 'on' })}
                  />
                  <button
                    class={'provider-action-btn reasoning-toggle' + (reasoningRow === i ? ' active' : '')}
                    type="button"
                    aria-expanded={reasoningRow === i}
                    onClick={() => setReasoningRow(reasoningRow === i ? null : i)}
                  >
                    {reasoningSummary(row.reasoning, t)}
                  </button>
                  <button
                    class="provider-action-btn danger"
                    type="button"
                    data-edits
                    disabled={rows.length === 0}
                    onClick={() => {
                      setRows(rows.filter((_, j) => j !== i));
                      setReasoningRow(null);
                    }}
                  >
                    {t('providers.removeRow')}
                  </button>
                </div>
                {reasoningRow === i && (
                  <ReasoningFields value={row.reasoning} levels={levels} onChange={(reasoning) => update(i, { reasoning })} />
                )}
              </div>
            ))}
          </div>
        </details>
      )}
      <div>
        <button class="link-btn" type="button"
          onClick={() => {
            typing.current = true;
            setOpen(true);
            setRows([...shown, emptyModelDraft()]);
          }}>
          ＋ {t('providers.addModelRow')}
        </button>
      </div>
    </div>
  );
}

/** The column names over model rows: the placeholders alone said too little
 * once a value was typed over them. */
function ModelColumns({ removable }: { removable?: boolean }) {
  const { t } = useSettings();
  return (
    <div class={'model-draft-row model-draft-head' + (removable ? '' : ' no-remove')} aria-hidden="true">
      <span>{t('providers.modelId')}</span>
      <span>{t('providers.displayName')}</span>
      <span>{t('providers.contextWindow')}</span>
      <span>{t('providers.maxTokens')}</span>
      <span>{t('providers.vision')}</span>
      {removable && <span>{t('providers.reasoning')}</span>}
      {removable && <span />}
    </div>
  );
}

/** A row's reasoning settings, in a word or two. */
function reasoningSummary(r: ReasoningDraft, t: T): string {
  if (!r.enabled) return `${t('providers.reasoning')}: ${t('providers.reasoningOff')}`;
  const n = t('providers.reasoningSummary', { n: r.levels.length });
  return r.effort ? `${n} · ${t('providers.reasoningSummaryDefault', { level: r.effort })}` : n;
}

/** Whether a model offers a reasoning level picker, which levels, and the one
 * requests carry by default. */
function ReasoningFields({
  value,
  levels,
  onChange,
}: {
  value: ReasoningDraft;
  levels: string[];
  onChange: (r: ReasoningDraft) => void;
}) {
  const { t } = useSettings();
  return (
    <div class="reasoning-fields">
      <label class="add-provider-default">
        <input
          type="checkbox"
          checked={value.enabled}
          onChange={() =>
            onChange(
              value.enabled
                ? { ...value, enabled: false }
                : { enabled: true, levels: value.levels.length ? value.levels : levels, effort: value.effort },
            )
          }
        />
        <span>{t('providers.reasoningEnable')}</span>
      </label>
      {value.enabled && (
        <>
          <div class="reasoning-row">
            <span class="add-model-label">{t('providers.reasoningLevels')}</span>
            <div class="reasoning-levels">
              {levels.map((level) => (
                <label key={level} class={'reasoning-level' + (value.levels.includes(level) ? ' on' : '')}>
                  <input
                    type="checkbox"
                    checked={value.levels.includes(level)}
                    onChange={() => onChange(toggleLevel(value, level, levels))}
                  />
                  <span>{level}</span>
                </label>
              ))}
            </div>
          </div>
          <div class="reasoning-row">
            <span class="add-model-label">{t('providers.reasoningDefault')}</span>
            <Select
              label={t('providers.reasoningDefault')}
              value={value.effort ?? ''}
              options={[
                { value: '', label: t('providers.reasoningDefaultAuto') },
                ...value.levels.map((level) => ({ value: level, label: level })),
                // A value the file holds that no level names (`auto`, or one a
                // hand-written list leaves out) is still shown as it is.
                ...(value.effort && !value.levels.includes(value.effort)
                  ? [{ value: value.effort, label: value.effort }]
                  : []),
              ]}
              onChange={(v) => onChange({ ...value, effort: v || null })}
            />
          </div>
        </>
      )}
      <span class="field-hint">{t('providers.reasoningHint')}</span>
    </div>
  );
}

/** What an endpoint lists, to tick several from. Models already on the
 * account are shown and cannot be picked twice. */
function ModelChecklist({
  models,
  ticked,
  existing,
  onTick,
  onUntick,
}: {
  models: DiscoveredModelInfo[];
  ticked: string[];
  existing: string[];
  onTick: (models: DiscoveredModelInfo[]) => void;
  onUntick: (ids: string[]) => void;
}) {
  const { t } = useSettings();
  const has = new Set(existing);
  const on = new Set(ticked);
  return (
    <>
      {models.some((model) => model.catalog_only) && (
        <p class="field-hint">{t('providers.catalogCandidates')}</p>
      )}
      <SearchList
        label={t('providers.models')}
        placeholder={t('providers.pickSearch')}
        items={models}
        keyOf={(model) => model.id}
        matches={(model, query) => {
          const q = query.trim().toLowerCase();
          return model.id.toLowerCase().includes(q) || (model.name ?? '').toLowerCase().includes(q);
        }}
        multiple
        picked={(model) => on.has(model.id)}
        blocked={(model) => has.has(model.id)}
        onPick={(model) => (on.has(model.id) ? onUntick([model.id]) : onTick([model]))}
        empty={t('providers.pickEmpty')}
        tools={(visible) => {
          const open = visible.filter((model) => !has.has(model.id));
          return open.length > 1 && (
            <div class="model-picker-bulk">
              <button class="link-btn" type="button" data-edits onClick={() => onTick(open)}>{t('providers.pickAll')}</button>
              <button class="link-btn" type="button" data-edits disabled={!open.some((model) => on.has(model.id))}
                onClick={() => onUntick(open.map((model) => model.id))}>{t('providers.pickNone')}</button>
            </div>
          );
        }}
        row={(model) => (
          <>
            <span class={'search-list-box' + (on.has(model.id) ? ' on' : '')} aria-hidden="true">{on.has(model.id) ? '✓' : ''}</span>
            <code class="search-list-name">{model.id}</code>
            {has.has(model.id) && <small>{t('providers.pickAlready')}</small>}
            {model.supports_vision === true && <small>{t('providers.vision')}</small>}
            {!!model.reasoning_effort_levels?.length && <small>{model.reasoning_effort_levels.join(' / ')}</small>}
            {model.catalog_default_effort && <small>{t('providers.reasoningDefault')} {model.catalog_default_effort}</small>}
            {model.context_window ? <small class="search-list-note">{formatTokens(model.context_window)}</small> : null}
          </>
        )}
      />
    </>
  );
}

/** The connection, which every model on the account shares — said so. */
function AccountEditor({
  account,
  modelCount,
  onCancel,
  onSaved,
}: {
  account: ProviderAccountInfo;
  modelCount: number;
  onCancel: () => void;
  onSaved: () => Promise<void>;
}) {
  const { t } = useSettings();
  const [displayName, setDisplayName] = useState(account.display_name ?? '');
  const [baseUrl, setBaseUrl] = useState(account.base_url ?? '');
  const [apiKey, setApiKey] = useState('');
  const [headers, setHeaders] = useState<HeaderRow[]>(() => (account.header_names ?? []).map((name) => ({ name, value: '', stored: true })));
  const [reuseSaved, setReuseSaved] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const local = account.type === 'ollama';
  const keyProblem = apiKeyProblem(apiKey);
  const urlBad = baseUrl.trim() !== '' && !validBaseUrl(baseUrl);
  // PATCH keeps an omitted key and null header values. A save can immediately
  // trigger a probe, so reusing these values at a new origin needs consent.
  const origin = providerOrigin(baseUrl);
  const moved = baseUrl.trim() !== (account.base_url ?? '').trim()
    && (!origin || origin !== providerOrigin(account.base_url ?? ''));
  const needsConsent = moved && ((account.has_api_key && !apiKey.trim())
    || headers.some((row) => row.stored && !row.value));
  const blocker = keyProblem
    ? t(`providers.block.key_${keyProblem}` as MsgKey)
    : urlBad
      ? t('providers.block.base_url')
      : null;

  const disabled = !!blocker || saving || headerProblem(headers) || (needsConsent && !reuseSaved);

  async function save() {
    if (disabled) return;
    setSaving(true);
    setError(null);
    try {
      await editAccount(account, {
        ...(account.legacy ? {} : { display_name: displayName.trim() }),
        base_url: baseUrl.trim(),
        ...(apiKey.trim() ? { api_key: apiKey.trim() } : {}),
        headers: headerBody(headers),
      });
      await onSaved();
    } catch (e) {
      setError(errorText(e, t));
    } finally {
      setSaving(false);
    }
  }

  return (
    <div class="inline-editor">
      <span class="field-hint">{t('providers.editAccountHint', { n: modelCount })}</span>
      {!account.legacy && (
        <div class="add-model-field">
          <label class="add-model-label">{t('providers.displayName')}</label>
          <input
            class="menu-input"
            type="text"
            value={displayName}
            placeholder={account.preset_name ?? account.id}
            aria-label={t('providers.displayName')}
            onInput={(e) => setDisplayName((e.target as HTMLInputElement).value)}
          />
        </div>
      )}
      <div class="add-model-field">
        <label class="add-model-label">{t('providers.baseUrl')}</label>
        <input
          class="menu-input"
          type="url"
          spellcheck={false}
          aria-label={t('providers.baseUrl')}
          value={baseUrl}
          onInput={(e) => {
            const next = e.currentTarget.value;
            if (!origin || providerOrigin(next) !== origin) {
              setApiKey('');
              setHeaders(headers.filter((row) => row.stored).map((row) => ({ ...row, value: '' })));
              setReuseSaved(false);
            }
            setBaseUrl(next);
          }}
        />
      </div>
      {!local && (
        <div class="add-model-field">
          <label class="add-model-label">{t('providers.apiKey')}</label>
          <KeyInput
            value={apiKey}
            onInput={setApiKey}
            placeholder={account.has_api_key ? t('providers.apiKeyKeep') : 'sk-…'}
          />
        </div>
      )}
      <HeaderRows rows={headers} onChange={setHeaders} />
      {needsConsent && !urlBad && (
        <label class="field-row">
          <input type="checkbox" checked={reuseSaved} onChange={(e) => setReuseSaved(e.currentTarget.checked)} />
          <span>{t('providers.reuseSaved', { target: origin ?? t('providers.defaultEndpoint') })}</span>
        </label>
      )}
      {error && (
        <div class="modal-error" role="alert">
          {error}
        </div>
      )}
      <div class="add-model-actions">
        {blocker && <span class="form-blocker">{blocker}</span>}
        <button class="btn" type="button" onClick={onCancel} disabled={saving}>
          {t('common.cancel')}
        </button>
        <button class="btn btn-primary" type="button" disabled={disabled} onClick={() => void save()}>
          {saving ? t('providers.saving') : t('providers.save')}
        </button>
      </div>
    </div>
  );
}

/** More models under an account that already exists; its saved key is used to
 * list them and never comes back to the browser. */
function AddModelsPanel({
  account,
  levels,
  existing,
  onCancel,
  onSaved,
}: {
  account: ProviderAccountInfo;
  levels: string[];
  existing: string[];
  onCancel: () => void;
  onSaved: (selection?: string) => Promise<void>;
}) {
  const { t } = useSettings();
  const [rows, setRows] = useState<ModelDraft[]>([]);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const blocker = modelsBlocker(rows, existing);

  async function save() {
    if (blocker || saving) return;
    setSaving(true);
    setError(null);
    try {
      const res = await addAccountModels(account.id, rows.map(modelBody));
      await onSaved(res.created[0]);
    } catch (e) {
      setError(errorText(e, t));
    } finally {
      setSaving(false);
    }
  }

  const discoverable = account.discoverable !== false;
  return (
    <div class="inline-editor">
      <ModelRowsEditor
        rows={rows}
        setRows={setRows}
        levels={levels}
        existing={existing}
        discoverable={discoverable}
        discoveryIdentity={`${account.id}:${account.type}:${account.base_url}`}
        autoDiscover
        discover={
          discoverable && account.base_url
            ? () =>
                discoverProviderModels({
                  type: account.type,
                  base_url: account.base_url as string,
                  provider_name: account.id,
                })
            : null
        }
      />
      {error && (
        <div class="modal-error" role="alert">
          {error}
        </div>
      )}
      <div class="add-model-actions">
        {blocker && <span class="form-blocker">{blockerText(blocker, t)}</span>}
        <button class="btn" type="button" onClick={onCancel} disabled={saving}>
          {t('common.cancel')}
        </button>
        <button class="btn btn-primary" type="button" disabled={!!blocker || saving} onClick={() => void save()}>
          {saving ? t('providers.saving') : t('providers.create')}
        </button>
      </div>
    </div>
  );
}

/** One model's own settings. Its account is not touched. */
function ModelEditor({
  model,
  legacy,
  levels,
  onCancel,
  onSaved,
}: {
  model: ProviderInfo;
  /** A legacy entry: keyed by its name, with no display name of its own. */
  legacy: boolean;
  levels: string[];
  onCancel: () => void;
  onSaved: () => Promise<void>;
}) {
  const { t } = useSettings();
  const [displayName, setDisplayName] = useState(model.display_name ?? '');
  const [ctxWindow, setCtxWindow] = useState(model.context_window ? formatTokens(model.context_window) : '');
  const [maxTokens, setMaxTokens] = useState(model.max_tokens ? formatTokens(model.max_tokens) : '');
  const [vision, setVision] = useState<'auto' | 'on' | 'off'>(
    model.supports_vision_override === null || model.supports_vision_override === undefined
      ? 'auto'
      : model.supports_vision_override
        ? 'on'
        : 'off',
  );
  // What the form started from, so only what was changed is sent: a file
  // holding values the form cannot express is left as it is.
  const [startReasoning] = useState<ReasoningDraft>(() =>
    reasoningFrom(model.reasoning_effort_levels, model.reasoning_effort, levels),
  );
  const [reasoning, setReasoning] = useState<ReasoningDraft>(startReasoning);
  const startHistory = model.reasoning_history ?? '';
  const [history, setHistory] = useState<string>(startHistory);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const parsedWindow = parseTokens(ctxWindow);
  const parsedMax = parseTokens(maxTokens);
  const blocker =
    parsedWindow === null || parsedWindow === undefined
      ? t('providers.block.model_window', { row: 1 })
      : parsedMax === null
        ? t('providers.block.model_max_tokens', { row: 1 })
        : reasoning.enabled && reasoning.levels.length === 0
          ? t('providers.block.model_reasoning', { row: 1 })
          : null;

  async function save() {
    if (blocker || saving) return;
    setSaving(true);
    setError(null);
    try {
      const reasoningChanged = JSON.stringify(reasoning) !== JSON.stringify(startReasoning);
      await editModelProfile(model.name, {
        ...(legacy ? {} : { display_name: displayName.trim() }),
        ...(typeof parsedWindow === 'number' ? { context_window: parsedWindow } : {}),
        ...(typeof parsedMax === 'number'
          ? { max_tokens: parsedMax }
          : model.max_tokens
            ? { clear_max_tokens: true }
            : {}),
        ...(vision === 'auto' ? { clear_supports_vision: true } : { supports_vision: vision === 'on' }),
        ...(reasoningChanged ? reasoningEditBody(reasoning) : {}),
        ...(history === startHistory
          ? {}
          : history
            ? { reasoning_history: history }
            : { clear_reasoning_history: true }),
      });
      await onSaved();
    } catch (e) {
      setError(errorText(e, t));
    } finally {
      setSaving(false);
    }
  }

  return (
    <div class="inline-editor">
      <ModelColumns />
      <div class="model-draft-row no-remove">
        <input class="menu-input model-draft-id" type="text" value={model.model} disabled aria-label={t('providers.modelId')} />
        <input
          class="menu-input"
          type="text"
          placeholder={t('providers.displayName')}
          aria-label={t('providers.displayName')}
          value={displayName}
          disabled={legacy}
          title={legacy ? t('providers.legacyNoName') : undefined}
          onInput={(e) => setDisplayName((e.target as HTMLInputElement).value)}
        />
        <input
          class={'menu-input model-draft-num' + (parsedWindow === null || parsedWindow === undefined ? ' invalid' : '')}
          type="text"
          placeholder={t('providers.contextWindowPlaceholder')}
          aria-label={t('providers.contextWindow')}
          title={t('providers.contextBudgetHint')}
          value={ctxWindow}
          onInput={(e) => setCtxWindow((e.target as HTMLInputElement).value)}
        />
        <input
          class={'menu-input model-draft-num' + (parsedMax === null ? ' invalid' : '')}
          type="text"
          placeholder={t('providers.maxTokensPlaceholder')}
          aria-label={t('providers.maxTokens')}
          title={t('providers.maxTokens')}
          value={maxTokens}
          onInput={(e) => setMaxTokens((e.target as HTMLInputElement).value)}
        />
        <Select
          label={t('providers.vision')}
          value={vision}
          options={[
            { value: 'auto', label: t('providers.visionAuto') },
            { value: 'on', label: t('providers.visionOn') },
            { value: 'off', label: t('providers.visionOff') },
          ]}
          onChange={(v) => setVision(v)}
        />
      </div>
      <p class="field-hint">{t('providers.contextBudgetHint')}</p>
      <ReasoningFields value={reasoning} levels={levels} onChange={setReasoning} />
      <div class="reasoning-row">
        <span class="add-model-label">{t('providers.reasoningHistory')}</span>
        <Select
          label={t('providers.reasoningHistory')}
          value={history}
          options={[
            { value: '', label: t('providers.reasoningHistoryAuto') },
            { value: 'preserve', label: t('providers.reasoningHistoryPreserve') },
            { value: 'exclude', label: t('providers.reasoningHistoryExclude') },
            ...(history === 'include' ? [{ value: 'include', label: 'include' }] : []),
          ]}
          onChange={(v) => setHistory(v)}
        />
      </div>
      {error && (
        <div class="modal-error" role="alert">
          {error}
        </div>
      )}
      <div class="add-model-actions">
        {blocker && <span class="form-blocker">{blocker}</span>}
        <button class="btn" type="button" onClick={onCancel} disabled={saving}>
          {t('common.cancel')}
        </button>
        <button class="btn btn-primary" type="button" disabled={!!blocker || saving} onClick={() => void save()}>
          {saving ? t('providers.saving') : t('providers.save')}
        </button>
      </div>
    </div>
  );
}

function VisionPreprocessor({ config, onSaved }: { config: ConfigInfo; onSaved: (config: ConfigInfo) => void }) {
  const { t } = useSettings();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const pending = useRef(false);
  const current = config.vision_preprocessor_provider ?? '';
  const models = config.providers.filter((model) => model.supports_vision);
  const invalid = current !== '' && !models.some((model) => model.name === current);
  const status = config.vision_preprocessor_status ?? 'unconfigured';
  async function select(value: string) {
    if (pending.current) return;
    pending.current = true;
    setSaving(true);
    setError('');
    try { onSaved(await saveVisionPreprocessor(value)); }
    catch (error) { setError(error instanceof Error ? error.message : String(error)); }
    finally { pending.current = false; setSaving(false); }
  }
  return <section class="vision-preprocessor" aria-labelledby="vl-model-label" aria-busy={saving}>
    <label id="vl-model-label" htmlFor="vl-model-select">{t('visionPreprocessor.title')}</label>
    <p id="vl-model-hint">{t('visionPreprocessor.hint')}</p>
    <select id="vl-model-select" value={current} disabled={saving} aria-describedby="vl-model-hint vl-model-status"
      onChange={(event) => { void select(event.currentTarget.value); }}>
      <option value="">{t('visionPreprocessor.off')}</option>
      {invalid && <option value={current} disabled>{current}</option>}
      {models.map((model) => <option key={model.name} value={model.name}>{model.display_name || model.model} · {model.name}</option>)}
    </select>
    <p id="vl-model-status" role="status">{saving ? t('visionPreprocessor.saving') : t(`visionPreprocessor.${status}`)}</p>
    {models.length === 0 && <p>{t('visionPreprocessor.empty')}</p>}
    {error && <p class="modal-error" role="alert">{error}</p>}
  </section>;
}
