import { OdooAccessCards, OdooAccessNotice, useOdooAccess } from '@/components/odoo/OdooAccessCards';
import { SensitiveModelPicker } from '@/components/odoo/SensitiveModelPicker';
import { OdooPermissionSummary } from '@/components/odoo/OdooPermissionSummary';
import { useEffect, useState, useCallback, useRef } from 'react';
import { useIntl } from 'react-intl';
import { useAuthStore } from '@/stores/auth-store';
import { useNavigate } from 'react-router';
import { cn } from '@/lib/utils';
import {
  api,
  type OdooStatus,
  type OdooAgentConfig,
  type OdooDiscoverSchemaResult,
  type OdooSchemaScanStatus,
  type OdooSchemaDiff,
} from '@/lib/api';
import { toast, formatError } from '@/lib/toast';
import {
  CheckCircle,
  XCircle,
  Loader2,
  RefreshCw,
  Save,
  AlertTriangle,
  Database,
  Search,
} from 'lucide-react';
import {
  Button,
  Badge,
  Input,
  Checkbox,
  Spinner,
  SettingsSection,
  SettingsCard,
  CrossLink,
} from '@/components/mds';
import { RowText, RowSecret, RowNumber, RowSwitch, RowSelect } from '@/pages/agent-form/form-rows';
import { DangerZone, type SelectOption } from '@/components/settings/controls';
import { OdooLivechatSection } from '@/pages/odoo-livechat/OdooLivechatSection';

const FEATURE_MODULES = ['crm', 'sale', 'inventory', 'accounting', 'project', 'hr'] as const;
type FeatureKey = (typeof FEATURE_MODULES)[number];

/**
 * OdooPage — Odoo ERP tab of `/manage/tools` (MDS Settings surface).
 * A slim header (description + connection status + Save) over Settings-式 cards:
 * connection credentials, feature modules, sync (polling/webhook) and a
 * per-AI-employee credential override. The test-before-save flow and the
 * write-only credential semantics are preserved verbatim — same `odoo.*` RPCs.
 */
export function OdooPage() {
  const intl = useIntl();
  const isAdmin = useAuthStore((s) => s.user?.role === 'admin');
  const odooAccess = useOdooAccess(isAdmin);
  const t = (id: string) => intl.formatMessage({ id });

  // Connection config
  const [url, setUrl] = useState('');
  const [db, setDb] = useState('');
  const [protocol, setProtocol] = useState('jsonrpc');
  const [authMethod, setAuthMethod] = useState('api_key');
  const [username, setUsername] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [password, setPassword] = useState('');
  /**
   * Which write-only credentials are already on file. The values never come
   * back from the gateway, so without these flags a stored api key and an empty
   * one render identically (`••••••••`) — the user cannot tell whether anything
   * was ever saved, and a blank field looks like it would erase the credential
   * (it does not: omitting it keeps what is stored).
   */
  const [savedCreds, setSavedCreds] = useState({
    apiKey: false,
    password: false,
    webhookSecret: false,
  });

  // Polling / Webhook — defaults match OdooConfig::default() in config.rs.
  // G4 (2026-09 feature audit): polling now really runs a background task
  // against the customer's ERP, so an unconfigured install must render the
  // switch OFF. It used to default ON while nothing consumed the setting.
  const [pollEnabled, setPollEnabled] = useState(false);
  const [pollInterval, setPollInterval] = useState('60');
  const [pollModels, setPollModels] = useState('crm.lead,sale.order');
  const [webhookEnabled, setWebhookEnabled] = useState(false);
  const [webhookSecret, setWebhookSecret] = useState('');
  const [globalUnblockModels, setGlobalUnblockModels] = useState<string[]>([]);
  const [blockedModels, setBlockedModels] = useState<string[]>([]);
  const [readOnlyModels, setReadOnlyModels] = useState<string[]>([]);
  const [allowPrivateNetwork, setAllowPrivateNetwork] = useState(false);
  // Feature toggles
  const [features, setFeatures] = useState<Record<FeatureKey, boolean>>({
    crm: true,
    sale: true,
    inventory: true,
    accounting: true,
    project: false,
    hr: false,
  });

  // UI state
  const [status, setStatus] = useState<OdooStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const savedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<{ ok: boolean; message: string } | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [scanning, setScanning] = useState(false);
  const [scanStatus, setScanStatus] = useState<OdooSchemaScanStatus | null>(null);
  const [scanDiff, setScanDiff] = useState<OdooSchemaDiff | null>(null);
  const [scanError, setScanError] = useState<string | null>(null);
  const [scanResults, setScanResults] = useState<{ employee: string; status: 'ok' | 'failed'; message?: string }[]>([]);

  // Schema discovery ("解析資料庫")
  const [discovering, setDiscovering] = useState(false);
  const [schema, setSchema] = useState<OdooDiscoverSchemaResult | null>(null);
  const [schemaError, setSchemaError] = useState<string | null>(null);
  const [schemaFilter, setSchemaFilter] = useState('');
  const [pickedModels, setPickedModels] = useState<Set<string>>(new Set());

  // The stored settings load on their own; the live connection status (which
  // really dials Odoo and can take a minute when the server is unreachable)
  // loads in parallel into its own state and never gates the form.
  const [configLoaded, setConfigLoaded] = useState(false);

  const loadConfig = useCallback(async () => {
    setLoading(true);
    void api.odoo
      .status()
      .then((res) => { setStatus(res); setScanStatus(res.schema ?? null); setScanDiff(res.schema?.diff ?? null); })
      .catch((e) => console.warn('[api]', e));
    try {
      const configRes = await api.odoo.config();
      if (configRes) {
        setUrl(configRes.url ?? '');
        setDb(configRes.db ?? '');
        const useJson2 = configRes.protocol?.toLowerCase() === 'json2';
        setProtocol(useJson2 ? 'json2' : 'jsonrpc');
        setAuthMethod(useJson2 ? 'api_key' : configRes.auth_method ?? 'api_key');
        setUsername(configRes.username ?? '');
        setPollEnabled(configRes.poll_enabled ?? false);
        setPollInterval(String(configRes.poll_interval_seconds ?? 60));
        setPollModels((configRes.poll_models ?? []).join(','));
        setWebhookEnabled(configRes.webhook_enabled ?? false);
        setAllowPrivateNetwork(configRes.allow_private_network ?? false);
        setSavedCreds({
          apiKey: configRes.has_api_key ?? false,
          password: configRes.has_password ?? false,
          webhookSecret: configRes.has_webhook_secret ?? false,
        });
        setGlobalUnblockModels(configRes.unblock_models ?? []);
        setBlockedModels(configRes.blocked_models ?? []);
        setReadOnlyModels(configRes.read_only_models ?? []);
        setFeatures({
          crm: configRes.features_crm ?? true,
          sale: configRes.features_sale ?? true,
          inventory: configRes.features_inventory ?? true,
          accounting: configRes.features_accounting ?? true,
          project: configRes.features_project ?? false,
          hr: configRes.features_hr ?? false,
        });
      }
      if (!configRes?.blocked_models) {
        // An unconfigured connection still needs the server-owned policy list.
        void api.odoo.permissionOptions().then((options) => {
          setBlockedModels(options.blocked_models ?? []);
          setReadOnlyModels(options.read_only_models ?? []);
        }).catch(() => setError(t('odoo.permissions.policyUnavailable')));
      }
      // Not configured yet (null) is a valid, loaded state: the form starts blank.
      setConfigLoaded(true);
    } catch (e) {
      // Silently handle feature-gate errors (not licensed); show other errors.
      // Saving stays blocked: a form showing defaults must never overwrite the
      // stored settings.
      const msg = e instanceof Error ? e.message : '';
      if (!msg.includes('Feature requires upgrade')) {
        setError(t('odoo.loadFailed'));
      }
    } finally {
      setLoading(false);
    }
  }, [intl]);

  useEffect(() => {
    loadConfig();
    return () => {
      if (savedTimerRef.current) clearTimeout(savedTimerRef.current);
    };
  }, [loadConfig]);

  const requestSave = () => { if (configLoaded) void handleSave(); };

  const handleSave = async () => {
    setSaving(true);
    setSaved(false);
    setError(null);
    try {
      await api.odoo.configure({
        url: url.trim(),
        db: db.trim(),
        protocol,
        auth_method: authMethod,
        username: username.trim(),
        api_key: authMethod === 'api_key' ? apiKey : undefined,
        password: authMethod === 'password' ? password : undefined,
        poll_enabled: pollEnabled,
        poll_interval_seconds: Math.max(60, Math.min(86400, Number(pollInterval) || 300)),
        poll_models: pollModels.split(',').map((s) => s.trim()).filter(Boolean),
        webhook_enabled: webhookEnabled,
        webhook_secret: webhookSecret || undefined,
        unblock_models: globalUnblockModels,
        allow_private_network: allowPrivateNetwork,
        features_crm: features.crm,
        features_sale: features.sale,
        features_inventory: features.inventory,
        features_accounting: features.accounting,
        features_project: features.project,
        features_hr: features.hr,
      });
      setSaved(true);
      if (savedTimerRef.current) clearTimeout(savedTimerRef.current);
      savedTimerRef.current = setTimeout(() => setSaved(false), 3000);
      // Clear credential fields after successful save (backend stores encrypted)
      setApiKey('');
      setPassword('');
      setWebhookSecret('');
      await loadConfig();
    } catch (e) {
      const detail = typeof e === 'string' ? e : e instanceof Error ? e.message : '';
      setError(detail ? `${t('odoo.saveFailed')}: ${detail}` : t('odoo.saveFailed'));
    } finally {
      setSaving(false);
    }
  };

  const handleTest = async () => {
    setTesting(true);
    setTestResult(null);
    try {
      // Test with the **current form values** — backend treats this as a
      // transient test (nothing written to disk). If the credential field is
      // empty (e.g. after a save where the masked input was cleared), the
      // backend falls back to the stored credential.
      const res = await api.odoo.test({
        url: url.trim(),
        db: db.trim(),
        protocol,
        auth_method: authMethod,
        username: username.trim(),
        api_key: authMethod === 'api_key' && apiKey ? apiKey : undefined,
        password: authMethod === 'password' && password ? password : undefined,
        allow_private_network: allowPrivateNetwork,
      });
      setTestResult({ ok: res.success, message: res.message });
    } catch (e) {
      const detail = typeof e === 'string' ? e : e instanceof Error ? e.message : '';
      setTestResult({
        ok: false,
        message: detail ? `${t('odoo.testFailed')}: ${detail}` : t('odoo.testFailed'),
      });
    } finally {
      setTesting(false);
    }
  };

  const handleScan = async () => {
    if (!isAdmin) return;
    setScanning(true);
    setScanError(null);
    setScanResults([]);
    try {
      const res = await api.odoo.scanSchema();
      setScanResults(res.results ?? []);
      setScanStatus(res.schema ?? null);
      setScanDiff(res.diff ?? null);
      if (!res.success) {
        setScanError(res.message || t('odoo.schema.failed'));
        return;
      }
      setScanStatus(res.schema ?? null);
      setScanDiff(res.diff ?? null);
    } catch (e) {
      setScanError(formatError(e));
    } finally {
      setScanning(false);
    }
  };

  const handleDiscover = async () => {
    setDiscovering(true);
    setSchemaError(null);
    try {
      const res = await api.odoo.discoverSchema();
      if (!res.success) {
        setSchema(null);
        setSchemaError(res.message || t('odoo.schema.failed'));
        return;
      }
      setSchema(res);
      setPickedModels(new Set());
      setSchemaFilter('');
    } catch (e) {
      const detail = typeof e === 'string' ? e : e instanceof Error ? e.message : '';
      setSchema(null);
      setSchemaError(detail ? `${t('odoo.schema.failed')}: ${detail}` : t('odoo.schema.failed'));
    } finally {
      setDiscovering(false);
    }
  };

  const toggleModel = (model: string) => {
    setPickedModels((prev) => {
      const next = new Set(prev);
      if (next.has(model)) next.delete(model);
      else next.add(model);
      return next;
    });
  };

  const filteredModels = (schema?.models ?? []).filter((m) => {
    const q = schemaFilter.trim().toLowerCase();
    if (!q) return true;
    return m.model.toLowerCase().includes(q) || m.name.toLowerCase().includes(q);
  });

  const protocolOptions: SelectOption[] = [
    { value: 'jsonrpc', label: t('odoo.protocolLegacy') },
    { value: 'json2', label: t('odoo.protocolJson2') },
  ];
  const authOptions: SelectOption[] = [
    { value: 'api_key', label: t('odoo.authApiKey') },
    { value: 'password', label: t('odoo.authPassword') },
  ];

  if (loading) {
    return (
      <div className="flex items-center justify-center py-20" role="status" aria-live="polite">
        <Spinner className="size-6 text-muted-foreground" />
      </div>
    );
  }

  return (
    <div className="space-y-6">
      {isAdmin && <OdooAccessNotice access={odooAccess} />}
      {/* Slim tab header — description + status left, Save right. */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-3">
          <p className="text-sm text-muted-foreground">{t('odoo.subtitle')}</p>
          {status && (
            <Badge
              className={cn(
                status.connected
                  ? 'border-success/30 bg-success/10 text-success'
                  : 'border-border text-muted-foreground'
              )}
            >
              {status.connected ? <CheckCircle /> : <XCircle />}
              {status.connected ? t('odoo.connected') : t('odoo.disconnected')}
              {status.edition && <span className="opacity-70">({status.edition})</span>}
            </Badge>
          )}
        </div>
        <div className="flex items-center gap-3">
          {error && <span className="text-sm text-destructive">{error}</span>}
          {saved && (
            <span className="inline-flex items-center gap-1.5 text-sm font-medium text-success">
              <CheckCircle className="size-4" />
              {t('common.saved')}
            </span>
          )}
          <Button variant="brand" size="sm" onClick={requestSave} disabled={saving || !url.trim() || !configLoaded}>
            {saving ? <Loader2 className="animate-spin" /> : <Save />}
            {saving ? t('common.saving') : t('common.save')}
          </Button>
        </div>
      </div>

      {status && !status.connected && status.error && (
        <p className="text-xs text-destructive">{status.error}</p>
      )}

      {/* Connection settings */}
      <SettingsSection title={t('odoo.connection')}>
        <SettingsCard>
          <RowText label={t('odoo.url')} value={url} onChange={setUrl} placeholder="https://mycompany.odoo.com" tier="text" />
          <RowText label={t('odoo.db')} value={db} onChange={setDb} placeholder="mycompany" tier="text" />
          <RowSelect label={t('odoo.protocol')} value={protocol} options={protocolOptions} onChange={value => {
            setProtocol(value);
            setApiKey('');
            setPassword('');
            if (value === 'json2') setAuthMethod('api_key');
          }} />
          {protocol === 'jsonrpc' && <RowSelect label={t('odoo.authMethod')} value={authMethod} onChange={setAuthMethod} options={authOptions} />}
          <RowText label={t('odoo.username')} value={username} onChange={setUsername} placeholder="accounting@mycompany.com" tier="text" />
          <RowSwitch
            label={t('odoo.allowPrivateNetwork')}
            description={t('odoo.allowPrivateNetworkHint')}
            checked={allowPrivateNetwork}
            onChange={(v) => {
              setAllowPrivateNetwork(v);
              // An earlier refusal was about the old setting.
              setTestResult(null);
              setError(null);
            }}
          />
          {authMethod === 'api_key' ? (
            <RowSecret
              label={t('odoo.apiKey')}
              description={t('odoo.apiKeyHint')}
              value={apiKey}
              onChange={setApiKey}
              placeholder={savedCreds.apiKey ? t('integrations.secretKeep') : '••••••••'}
            />
          ) : (
            <RowSecret
              label={t('odoo.password')}
              value={password}
              onChange={setPassword}
              placeholder={savedCreds.password ? t('integrations.secretKeep') : '••••••••'}
            />
          )}
        </SettingsCard>

        {/* Test-before-save — tests the current form values (transient). */}
        <div className="flex flex-wrap items-center gap-3">
          <Button
            variant="outline"
            size="sm"
            onClick={handleTest}
            disabled={testing || !url.trim() || !db.trim() || saving}
            title={!status?.connected ? t('odoo.testHint') : undefined}
          >
            {testing ? <Loader2 className="animate-spin" /> : <RefreshCw />}
            {t('odoo.testConnection')}
          </Button>
          {isAdmin && (
            <Button variant="outline" size="sm" onClick={handleScan}
              disabled={scanning || !configLoaded || !url.trim() || !db.trim() || saving}
              title={t('odoo.scan.hint')}>
              {scanning ? <Loader2 className="animate-spin" /> : <Database />}
              {t('odoo.scan.action')}
            </Button>
          )}
          {/* Schema discovery — introspect models/fields + write to the wiki. */}
          <Button
            variant="outline"
            size="sm"
            onClick={handleDiscover}
            disabled={discovering || !url.trim() || !db.trim() || saving}
            title={t('odoo.schema.hint')}
          >
            {discovering ? <Loader2 className="animate-spin" /> : <Database />}
            {t('odoo.schema.discover')}
          </Button>
          {testResult && (
            <span
              className={cn(
                'inline-flex items-center gap-1.5 text-sm font-medium',
                testResult.ok ? 'text-success' : 'text-destructive'
              )}
            >
              {testResult.ok ? <CheckCircle className="size-4" /> : <AlertTriangle className="size-4" />}
              {testResult.message}
            </span>
          )}
          {schemaError && (
            <span className="inline-flex items-center gap-1.5 text-sm font-medium text-destructive">
              <AlertTriangle className="size-4" />
              {schemaError}
            </span>
          )}
        </div>

        {isAdmin && (
          <div className="space-y-2 rounded-lg border border-surface-border p-4 text-sm" aria-live="polite">
            {scanStatus?.snapshot ? (
              <>
                <p>{intl.formatMessage({ id: 'odoo.scan.snapshot' }, {
                  time: intl.formatDate(scanStatus.snapshot.scanned_at, { dateStyle: 'medium', timeStyle: 'short' }),
                  version: scanStatus.snapshot.server_version,
                  models: scanStatus.snapshot.model_count,
                  fields: scanStatus.snapshot.field_count,
                })}</p>
                {scanStatus.snapshot.truncated && <p className="text-warning">{t('odoo.scan.truncated')}</p>}
                {status?.version && status.version !== scanStatus.snapshot.server_version && (
                  <p className="text-warning">{t('odoo.scan.versionMismatch')}</p>
                )}
              </>
            ) : <p className="text-muted-foreground">{t('odoo.scan.none')}</p>}
            {scanResults.length > 0 && (
              <div>
                <p>{t('odoo.scan.employeeResults')}</p>
                <ul className="space-y-1">
                  {scanResults.map((result) => (
                    <li key={result.employee} className={result.status === 'failed' ? 'text-destructive' : undefined}>
                      {result.employee === 'default' ? t('odoo.scan.globalConnection') : result.employee}
                      {'：'}{t(result.status === 'ok' ? 'odoo.scan.employeeOk' : 'odoo.scan.employeeFailed')}
                      {result.message && <span> — {result.message}</span>}
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {scanDiff && <p>{intl.formatMessage({ id: 'odoo.scan.diff' }, {
              addedModels: scanDiff.added_models.length, removedModels: scanDiff.removed_models.length,
              addedFields: scanDiff.added_fields.length, removedFields: scanDiff.removed_fields.length,
            })}</p>}
            {scanDiff?.partial_comparison && <p className="text-muted-foreground">{t('odoo.scan.partialDiff')}</p>}
            {(scanError || scanStatus?.last_error) && <p className="text-destructive">{t('odoo.scan.error')} {scanError || scanStatus?.last_error}</p>}
          </div>
        )}

        {/* Schema discovery results — searchable, checkable model list. */}
        {schema && (
          <div className="space-y-3 rounded-lg border border-surface-border p-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <p className="text-sm font-medium">
                {t('odoo.schema.found')
                  .replace('{count}', String(schema.total_models ?? 0))
                  .replace('{shown}', String(schema.models?.length ?? 0))}
                {schema.truncated ? ` ${t('odoo.schema.truncated')}` : ''}
              </p>
              {schema.wiki_written ? (
                <span className="inline-flex items-center gap-1.5 text-xs text-success">
                  <CheckCircle className="size-3.5" />
                  {t('odoo.schema.wikiWritten')}
                </span>
              ) : (
                schema.wiki_note && (
                  <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
                    <AlertTriangle className="size-3.5" />
                    {t('odoo.schema.wikiSkipped')}
                  </span>
                )
              )}
            </div>

            <div className="relative">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground" />
              <Input
                className="pl-8"
                placeholder={t('odoo.schema.filter')}
                value={schemaFilter}
                onChange={(e) => setSchemaFilter(e.target.value)}
              />
            </div>

            <div className="max-h-72 overflow-y-auto rounded-md border border-surface-border">
              {filteredModels.length === 0 ? (
                <p className="p-3 text-center text-sm text-muted-foreground">{t('common.noData')}</p>
              ) : (
                <ul className="divide-y divide-surface-border">
                  {filteredModels.map((m) => (
                    <li key={m.model}>
                      <label className="flex cursor-pointer items-center gap-3 px-3 py-2 text-sm hover:bg-surface-hover">
                        <Checkbox
                          checked={pickedModels.has(m.model)}
                          onCheckedChange={() => toggleModel(m.model)}
                          aria-label={m.model}
                        />
                        <span className="font-mono text-xs">{m.model}</span>
                        {m.custom && (
                          <Badge className="border-brand/30 bg-brand/10 text-brand">
                            {t('odoo.schema.custom')}
                          </Badge>
                        )}
                        <span className="truncate text-muted-foreground">{m.name}</span>
                        <span className="ml-auto shrink-0 text-xs text-muted-foreground">
                          {t('odoo.schema.fieldCount').replace('{n}', String(m.field_count))}
                        </span>
                      </label>
                    </li>
                  ))}
                </ul>
              )}
            </div>
            <p className="text-xs text-muted-foreground">{t('odoo.schema.pickHint')}</p>
          </div>
        )}
      </SettingsSection>

      {/* Feature modules */}
      <SettingsSection title={t('odoo.features')} description={`${t('odoo.featuresDesc')} ${t('odoo.featuresBlockNote')}`}>
        <SettingsCard>
          {FEATURE_MODULES.map((key) => (
            <RowSwitch
              key={key}
              label={t(`odoo.feature.${key}`)}
              description={t(`odoo.feature.${key}.desc`)}
              checked={features[key]}
              onChange={(v) => setFeatures((prev) => ({ ...prev, [key]: v }))}
            />
          ))}
        </SettingsCard>
      </SettingsSection>

      {/* Polling & Webhook */}
      <SettingsSection title={t('odoo.sync')}>
        <SettingsCard>
          <RowSwitch label={t('odoo.pollEnabled')} checked={pollEnabled} onChange={setPollEnabled} />
          {pollEnabled && (
            <>
              <RowNumber
                label={t('odoo.pollInterval')}
                description={t('odoo.pollIntervalHint')}
                value={Number(pollInterval) || 60}
                min={60}
                max={86400}
                onChange={(v) => setPollInterval(String(v))}
              />
              <RowText
                label={t('odoo.pollModels')}
                description={t('odoo.pollModelsHint')}
                value={pollModels}
                onChange={setPollModels}
                placeholder="crm.lead,sale.order"
                tier="text"
              />
            </>
          )}
          <RowSwitch label={t('odoo.webhookEnabled')} checked={webhookEnabled} onChange={setWebhookEnabled} />
          {webhookEnabled && (
            <RowSecret
              label={t('odoo.webhookSecret')}
              description={t('odoo.webhookSecretHint')}
              value={webhookSecret}
              onChange={setWebhookSecret}
              placeholder={savedCreds.webhookSecret ? t('integrations.secretKeep') : '••••••••'}
            />
          )}
        </SettingsCard>
      </SettingsSection>

      {/* Each global sensitive table is confirmed before selection. */}
      <SettingsSection title={t('odoo.access')}>
        <DangerZone
          title={t('odoo.access.dangerTitle')}
          description={t('odoo.access.dangerDesc')}
        >
          <SettingsCard>
            <SensitiveModelPicker models={blockedModels} readOnlyModels={readOnlyModels}
              value={globalUnblockModels} onChange={setGlobalUnblockModels} disabled={!configLoaded || saving || !isAdmin} />
          </SettingsCard>
        </DangerZone>
      </SettingsSection>

      {/* Per-agent credential override */}
      {isAdmin && <OdooAccessCards access={odooAccess} />}
      <AgentOdooOverride pickedModels={Array.from(pickedModels)} />

      {/* Website Live Chat: AI employees answer as an Odoo operator */}
      <OdooLivechatSection />


    </div>
  );
}

/**
 * Per-AI-staff Odoo override — READ-ONLY summary (WP-D §2-9, R-SINGLE-WRITER).
 *
 * This used to be a second full edit form for the same fields
 * `EditAgentPage`'s "整合" tab already writes (`AgentOdooOverride` payload,
 * `EditAgentPage.tsx` odoo section) — both had their own Save button, neither
 * knew about the other, so the two could silently drift out of sync. Pick a
 * staffer, see whether they have an override (or inherit the global config),
 * and jump to the one real edit surface. A non-destructive "test connection"
 * stays here (it writes nothing, so it does not reintroduce a second writer).
 *
 * `unblock_models` and the "clear stored secret" action — the two fields this
 * read-only summary used to flag as having no edit path — are now covered by
 * `EditAgentPage.tsx`'s odoo section too, so every field below is reachable
 * from the cross-link at the bottom.
 */
function AgentOdooOverride({ pickedModels }: { pickedModels?: string[] }) {
  const intl = useIntl();
  const t = (id: string) => intl.formatMessage({ id });
  const navigate = useNavigate();
  // pickedModels (schema-discovery picks) had no read-only equivalent — the
  // "add picked models" action always wrote into the (now removed) allowed
  // models field. Accepted but intentionally unused; kept in the signature so
  // callers don't need to change.
  void pickedModels;

  const [agents, setAgents] = useState<ReadonlyArray<{ name: string; display_name: string }>>([]);
  const [selected, setSelected] = useState('');
  const [cfg, setCfg] = useState<OdooAgentConfig | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<{ ok: boolean; message: string } | null>(null);

  // Load agent roster once
  useEffect(() => {
    api.agents
      .list()
      .then((res) => {
        const list = res?.agents ?? [];
        setAgents(list);
        if (list.length > 0) setSelected((prev) => prev || list[0].name);
      })
      .catch((e) => {
        console.warn('[api]', e);
        toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: formatError(e) }));
      });
  }, [intl]);

  // Load override config when the selected staffer changes
  useEffect(() => {
    if (!selected) return;
    setLoading(true);
    setError(null);
    setTestResult(null);
    api.odoo
      .agentConfigGet(selected)
      .then(setCfg)
      .catch((e) => {
        console.warn('[api]', e);
        setCfg(null);
        setError(t('common.error'));
      })
      .finally(() => setLoading(false));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected]);

  const handleTest = async () => {
    if (!selected) return;
    setTesting(true);
    setTestResult(null);
    try {
      const res = await api.odoo.agentTest(selected);
      setTestResult({ ok: res.success, message: res.message });
    } catch (e) {
      const detail = typeof e === 'string' ? e : e instanceof Error ? e.message : '';
      setTestResult({ ok: false, message: detail ? `${t('odoo.testFailed')}: ${detail}` : t('odoo.testFailed') });
    } finally {
      setTesting(false);
    }
  };

  const agentOptions: SelectOption[] = agents.map((a) => ({
    value: a.name,
    label: a.display_name || a.name,
  }));

  const listOrDash = (values: readonly string[] | undefined) =>
    values && values.length > 0 ? values.join(', ') : '—';

  return (
    <SettingsSection title={t('odoo.agent.title')} description={t('odoo.agent.desc')}>
      {agents.length === 0 ? (
        <p className="py-6 text-center text-sm text-muted-foreground">{t('common.noData')}</p>
      ) : (
        <>
          <SettingsCard>
            <RowSelect
              label={t('odoo.agent.select')}
              value={selected}
              onChange={setSelected}
              options={agentOptions}
            />
          </SettingsCard>

          {!loading && cfg && (
            <Badge variant={cfg.configured ? 'default' : 'secondary'}>
              {cfg.configured ? t('odoo.agent.overridden') : t('odoo.agent.inherited')}
            </Badge>
          )}

          {loading ? (
            <div className="flex items-center justify-center py-10">
              <Spinner className="size-5 text-muted-foreground" />
            </div>
          ) : (
            <div className="space-y-4">
              <SettingsCard>
                <ReadOnlyRow label={t('agents.odoo.profile')} value={cfg?.profile || '—'} />
                <ReadOnlyRow label={t('odoo.url')} value={cfg?.url || '—'} />
                <ReadOnlyRow label={t('odoo.db')} value={cfg?.db || '—'} />
                <ReadOnlyRow label={t('odoo.username')} value={cfg?.username || '—'} />
                <ReadOnlyRow
                  label={t('odoo.apiKey')}
                  value={cfg?.api_key_set ? t('odoo.agent.secretSetReadOnly') : t('odoo.agent.secretNotSetReadOnly')}
                />
                <ReadOnlyRow
                  label={t('odoo.password')}
                  value={cfg?.password_set ? t('odoo.agent.secretSetReadOnly') : t('odoo.agent.secretNotSetReadOnly')}
                />
                <ReadOnlyRow label={t('agents.odoo.allowedModels')} value={cfg?.allowed_models?.length ? listOrDash(cfg.allowed_models) : t('odoo.permissions.modelsUnrestricted')} />
                <ReadOnlyRow
                  label={t('agents.odoo.unblockModels')}
                  value={listOrDash(cfg?.unblock_models ?? undefined)}
                />
                <div className="space-y-1 px-4 py-3 text-sm"><p className="text-muted-foreground">{t('agents.odoo.allowedActions')}</p><OdooPermissionSummary actions={cfg?.allowed_actions ?? []} /></div>
                <ReadOnlyRow
                  label={t('agents.odoo.companyIds')}
                  value={listOrDash((cfg?.company_ids ?? []).map(String))}
                />
              </SettingsCard>

              <div className="flex flex-wrap items-center justify-between gap-3 border-t border-surface-border pt-4">
                <div className="flex items-center gap-3">
                  <Button variant="outline" size="sm" onClick={handleTest} disabled={testing}>
                    {testing ? <Loader2 className="animate-spin" /> : <RefreshCw />}
                    {t('odoo.agent.test')}
                  </Button>
                  {testResult && (
                    <span
                      className={cn(
                        'inline-flex items-center gap-1.5 text-sm font-medium',
                        testResult.ok ? 'text-success' : 'text-destructive'
                      )}
                    >
                      {testResult.ok ? <CheckCircle className="size-4" /> : <AlertTriangle className="size-4" />}
                      {testResult.message}
                    </span>
                  )}
                  {error && <span className="text-sm text-destructive">{error}</span>}
                </div>
                <CrossLink
                  label={t('odoo.agent.editLink')}
                  onClick={() => navigate(`/agents/${encodeURIComponent(selected)}/edit?tab=integration`)}
                />
              </div>
            </div>
          )}
        </>
      )}
    </SettingsSection>
  );
}

/** A single read-only label/value row, laid out like the editable `RowText`
 *  rows above it so the summary reads as one continuous list. `note` renders
 *  a small caption under the value for a field-specific caveat, when one
 *  applies, instead of silently hiding it — no row currently uses it. */
function ReadOnlyRow({ label, value, note }: { label: string; value: string; note?: string }) {
  return (
    <div className="flex min-h-9 flex-wrap items-baseline justify-between gap-x-4 gap-y-1 py-1.5">
      <span className="text-sm text-muted-foreground">{label}</span>
      <div className="min-w-0 max-w-[60%] text-right">
        <span className="break-words font-mono text-xs text-foreground">{value}</span>
        {note && <p className="mt-0.5 text-[11px] text-muted-foreground">{note}</p>}
      </div>
    </div>
  );
}
