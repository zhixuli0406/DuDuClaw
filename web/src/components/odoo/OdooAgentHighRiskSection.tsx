import { useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { ShieldAlert } from 'lucide-react';
import { api, type OdooAgentAccessSetV2, type OdooAgentConfig } from '@/lib/api';
import {
  ODOO_HIGH_RISK_ACTION_KEYS,
  ODOO_HIGH_RISK_POLICIES,
  cloneDefaultModulePermissions,
  isAccountingWriteWidening,
  isHighRiskActionWidening,
  isModulePermissionsWidening,
  normalizeHighRiskActions,
  type OdooHighRiskActionKey,
  type OdooHighRiskActionPolicy,
  type OdooHighRiskActions,
  type OdooModulePermissions,
  validateAutoApproveMaxAmount,
} from '@/lib/odoo-access';
import { isCurrentUserAdmin, isPermissionDeniedError } from '@/lib/odoo-admin-guard';
import { settingsRefusal } from '@/lib/settings-refusal';
import { useAuthStore } from '@/stores/auth-store';
import { Badge, Button, Input, SettingsCard, useErrorMessage } from '@/components/mds';
import { RiskConfirmDialog } from '@/components/settings/controls';
import { OdooModulePermissionsMatrix } from './OdooModulePermissionsMatrix';
import { OdooReadOnlyModelsPicker } from './OdooReadOnlyModelsPicker';

interface PendingRiskPatch {
  title: string;
  body: string;
  ack: string;
  audit: string;
  patch: Omit<OdooAgentAccessSetV2, 'agent_id' | 'acknowledge_risk'>;
}

export interface OdooAgentHighRiskSectionProps {
  agentId: string;
  config: OdooAgentConfig;
  disabled?: boolean;
  onUpdated: (updater: (current: OdooAgentConfig) => OdooAgentConfig) => void;
  onPermissionRevoked: () => void;
}

/**
 * Per-agent Odoo 6-module CRUD override (with effective company intersection preview),
 * single-table read-only overrides (with effective union preview), and high-risk
 * accounting action switches (post / unpost / confirm + auto_approve_max_amount).
 */
export function OdooAgentHighRiskSection({
  agentId,
  config,
  disabled = false,
  onUpdated,
  onPermissionRevoked,
}: OdooAgentHighRiskSectionProps) {
  const intl = useIntl();
  const errorText = useErrorMessage();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);

  const highRisk = normalizeHighRiskActions(config.high_risk_actions);
  const [capInput, setCapInput] = useState<string>(
    highRisk.auto_approve_max_amount != null && highRisk.auto_approve_max_amount > 0
      ? String(highRisk.auto_approve_max_amount)
      : '',
  );
  const [capError, setCapError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pendingRisk, setPendingRisk] = useState<PendingRiskPatch | null>(null);

  const savingRef = useRef(false);
  const generationRef = useRef(0);
  const agentRef = useRef(agentId);
  agentRef.current = agentId;

  const userId = useAuthStore((s) => s.user?.id ?? null);
  const userRole = useAuthStore((s) => s.user?.role ?? null);
  const authAttempt = useAuthStore((s) => s.authAttempt);

  // Sync cap input when server config changes.
  useEffect(() => {
    const cap = highRisk.auto_approve_max_amount;
    setCapInput(cap != null && cap > 0 ? String(cap) : '');
    setCapError(null);
  }, [agentId, highRisk.auto_approve_max_amount]);

  // Cancel pending dialogs and clear transient state on agent change, logout, account switch, or role change.
  useEffect(() => {
    generationRef.current += 1;
    savingRef.current = false;
    setBusy(false);
    setPendingRisk(null);
    setError(null);
    if (userRole !== 'admin') {
      onPermissionRevoked();
    }
  }, [agentId, userId, userRole, authAttempt, onPermissionRevoked]);

  const commitPatch = useCallback(
    async (
      patch: Omit<OdooAgentAccessSetV2, 'agent_id' | 'acknowledge_risk'>,
      acknowledgeRisk: boolean,
    ) => {
      if (!isCurrentUserAdmin()) {
        generationRef.current += 1;
        setPendingRisk(null);
        setError(errorText({ code: 'forbidden' }));
        onPermissionRevoked();
        return false;
      }
      if (savingRef.current) return false;
      const gen = generationRef.current;
      const targetAgent = agentId;
      savingRef.current = true;
      setBusy(true);
      setError(null);
      try {
        const result = await api.odoo.agentAccessSet({
          agent_id: targetAgent,
          ...patch,
          acknowledge_risk: acknowledgeRisk,
        });
        if (generationRef.current !== gen || agentRef.current !== targetAgent || !isCurrentUserAdmin()) {
          if (!isCurrentUserAdmin()) onPermissionRevoked();
          return false;
        }
        onUpdated((current) => ({
          ...current,
          permission_override: result.permission_override ?? current.permission_override,
          act_as_requester: result.act_as_requester ?? current.act_as_requester,
          module_permissions:
            result.module_permissions !== undefined
              ? result.module_permissions
              : (patch.module_permissions as OdooModulePermissions | undefined) ?? current.module_permissions,
          effective_module_permissions:
            result.effective_module_permissions ?? current.effective_module_permissions,
          read_only_models:
            result.read_only_models ?? patch.read_only_models ?? current.read_only_models,
          effective_read_only_models:
            result.effective_read_only_models ?? current.effective_read_only_models,
          high_risk_actions:
            result.high_risk_actions ??
            (patch.high_risk_actions
              ? normalizeHighRiskActions({ ...highRisk, ...patch.high_risk_actions })
              : current.high_risk_actions),
        }));
        setPendingRisk(null);
        return true;
      } catch (err) {
        // Permission denial must always clear cache and close risk dialog even within the same session.
        if (isPermissionDeniedError(err)) {
          generationRef.current += 1;
          setPendingRisk(null);
          setError(settingsRefusal(err, errorText(err)));
          onPermissionRevoked();
          return false;
        }
        if (generationRef.current === gen && agentRef.current === targetAgent) {
          setError(settingsRefusal(err, errorText(err)));
        }
        return false;
      } finally {
        if (generationRef.current === gen) {
          savingRef.current = false;
          setBusy(false);
        }
      }
    },
    [agentId, errorText, highRisk, onPermissionRevoked, onUpdated],
  );

  const isDisabled = disabled || busy || userRole !== 'admin';

  const handleModuleMatrixChange = (next: OdooModulePermissions) => {
    const prev = config.module_permissions ?? null;
    if (isModulePermissionsWidening(prev, next)) {
      const accountingWiden = isAccountingWriteWidening(prev, next);
      setError(null);
      setPendingRisk({
        title: t(accountingWiden ? 'odooMatrix.widenAccountingTitle' : 'odooMatrix.widenTitle'),
        body: t(accountingWiden ? 'odooMatrix.widenAccountingBody' : 'odooMatrix.widenBody'),
        ack: t('odooMatrix.widenAck'),
        audit: t('agents.odoo.access.loosenAudit'),
        patch: { module_permissions: next },
      });
    } else {
      void commitPatch({ module_permissions: next }, false);
    }
  };

  const handleHighRiskPolicyChange = (
    actionKey: OdooHighRiskActionKey,
    nextPolicy: OdooHighRiskActionPolicy,
  ) => {
    if (nextPolicy === highRisk[actionKey]) return;
    const nextActions: OdooHighRiskActions = {
      ...highRisk,
      [actionKey]: nextPolicy,
    };
    setError(null);
    if (isHighRiskActionWidening(highRisk, nextActions)) {
      const isAuto = nextPolicy === 'allow_auto';
      setPendingRisk({
        title: t(isAuto ? 'odooHighRisk.autoConfirmTitle' : 'odooHighRisk.loosenConfirmTitle'),
        body: t(isAuto ? 'odooHighRisk.autoConfirmBody' : 'odooHighRisk.loosenConfirmBody', {
          action: t(`odooHighRisk.action.${actionKey}`),
        }),
        ack: t(isAuto ? 'odooHighRisk.autoConfirmAck' : 'odooHighRisk.loosenConfirmAck'),
        audit: t('odooHighRisk.auditNote'),
        patch: { high_risk_actions: nextActions },
      });
    } else {
      void commitPatch({ high_risk_actions: nextActions }, false);
    }
  };

  const handleSaveMaxAmount = () => {
    const validation = validateAutoApproveMaxAmount(capInput);
    if (!validation.valid) {
      setCapError(t('odooHighRisk.maxAmountInvalid'));
      return;
    }
    setCapError(null);
    const nextActions: OdooHighRiskActions = {
      ...highRisk,
      auto_approve_max_amount: validation.value,
    };
    if (isHighRiskActionWidening(highRisk, nextActions)) {
      setError(null);
      setPendingRisk({
        title: t('odooHighRisk.capWidenTitle'),
        body: t('odooHighRisk.capWidenBody'),
        ack: t('odooHighRisk.autoConfirmAck'),
        audit: t('odooHighRisk.auditNote'),
        patch: { high_risk_actions: nextActions },
      });
    } else {
      void commitPatch({ high_risk_actions: nextActions }, false);
    }
  };

  const selectClass = 'h-9 max-w-full rounded-md border border-input bg-background px-3 text-sm';

  return (
    <div className="space-y-4" data-testid="odoo-agent-accounting-section">
      {/* Per-agent 6-module CRUD permissions with effective company intersection */}
      <SettingsCard>
        <div className="space-y-3 p-4">
          <div className="space-y-1">
            <h4 className="text-sm font-medium">{t('odooMatrix.agentTitle')}</h4>
            <p className="text-xs text-muted-foreground">{t('odooMatrix.agentDescription')}</p>
          </div>
          <OdooModulePermissionsMatrix
            value={config.module_permissions ?? null}
            effectivePermissions={config.effective_module_permissions ?? null}
            disabled={isDisabled}
            onEnableMatrix={(initial) =>
              void commitPatch(
                { module_permissions: config.effective_module_permissions ?? initial ?? cloneDefaultModulePermissions() },
                false,
              )
            }
            onChange={handleModuleMatrixChange}
          />
        </div>
      </SettingsCard>

      {/* Per-agent single-table read-only models with effective union */}
      <SettingsCard>
        <div className="space-y-3 p-4">
          <div className="space-y-1">
            <h4 className="text-sm font-medium">{t('odooReadOnly.agentTitle')}</h4>
            <p className="text-xs text-muted-foreground">{t('odooReadOnly.agentDescription')}</p>
          </div>
          <OdooReadOnlyModelsPicker
            value={config.read_only_models ?? []}
            effectiveModels={config.effective_read_only_models ?? config.read_only_models ?? []}
            disabled={isDisabled}
            onAdd={(_model, nextList) => void commitPatch({ read_only_models: nextList }, false)}
            onRemove={(model, nextList) => {
              setError(null);
              setPendingRisk({
                title: t('odooReadOnly.removeTitle', { model }),
                body: t('odooReadOnly.removeBody', { model }),
                ack: t('odooReadOnly.removeAck'),
                audit: t('agents.odoo.access.loosenAudit'),
                patch: { read_only_models: nextList },
              });
            }}
          />
        </div>
      </SettingsCard>

      {/* Per-agent high-risk accounting actions (post / unpost / confirm) */}
      <SettingsCard>
        <div className="space-y-4 p-4" data-testid="odoo-high-risk-actions">
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div className="space-y-1">
              <div className="flex items-center gap-2">
                <ShieldAlert className="size-4 text-warning" aria-hidden="true" />
                <h4 className="text-sm font-medium">{t('odooHighRisk.title')}</h4>
                <Badge variant="secondary">{t('odooHighRisk.defaultBadge')}</Badge>
              </div>
              <p className="text-xs text-muted-foreground">{t('odooHighRisk.description')}</p>
            </div>
          </div>

          <div className="divide-y divide-border rounded-lg border border-border">
            {ODOO_HIGH_RISK_ACTION_KEYS.map((actionKey) => (
              <div
                key={actionKey}
                className="flex flex-wrap items-center justify-between gap-3 p-3 text-sm"
              >
                <div className="min-w-0 flex-1 space-y-0.5">
                  <label
                    htmlFor={`odoo-high-risk-${actionKey}`}
                    className="block font-medium"
                  >
                    {t(`odooHighRisk.action.${actionKey}`)}
                  </label>
                  <p className="text-xs text-muted-foreground">
                    {t(`odooHighRisk.action.${actionKey}.desc`)}
                  </p>
                </div>
                <select
                  id={`odoo-high-risk-${actionKey}`}
                  aria-label={t(`odooHighRisk.action.${actionKey}`)}
                  className={selectClass}
                  disabled={isDisabled}
                  value={highRisk[actionKey]}
                  onChange={(event) =>
                    handleHighRiskPolicyChange(
                      actionKey,
                      event.target.value as OdooHighRiskActionPolicy,
                    )
                  }
                >
                  {ODOO_HIGH_RISK_POLICIES.map((policy) => (
                    <option key={policy} value={policy}>
                      {t(`odooHighRisk.policy.${policy}`)}
                    </option>
                  ))}
                </select>
              </div>
            ))}
          </div>

          {/* Base currency auto-approve cap */}
          <form
            className="flex flex-wrap items-end gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              handleSaveMaxAmount();
            }}
          >
            <label className="min-w-0 flex-1 space-y-1 text-xs">
              <span className="block font-medium text-muted-foreground">
                {t('odooHighRisk.maxAmountLabel')}
              </span>
              <Input
                type="text"
                inputMode="decimal"
                disabled={isDisabled}
                value={capInput}
                placeholder={t('odooHighRisk.maxAmountPlaceholder')}
                aria-invalid={capError !== null}
                aria-describedby="odoo-high-risk-cap-help"
                onChange={(event) => {
                  setCapInput(event.target.value);
                  if (capError) setCapError(null);
                }}
              />
            </label>
            <Button type="submit" size="sm" variant="outline" disabled={isDisabled}>
              {t('common.save')}
            </Button>
          </form>
          <p
            id="odoo-high-risk-cap-help"
            role={capError ? 'alert' : undefined}
            className={capError ? 'text-xs text-destructive' : 'text-xs text-muted-foreground'}
          >
            {capError ?? t('odooHighRisk.maxAmountHelp')}
          </p>

          {error && !pendingRisk && (
            <p role="alert" className="text-sm text-destructive">
              {error}
            </p>
          )}
        </div>
      </SettingsCard>

      <RiskConfirmDialog
        open={pendingRisk !== null}
        onClose={() => {
          if (!busy) {
            setPendingRisk(null);
            setError(null);
          }
        }}
        title={pendingRisk?.title ?? ''}
        body={pendingRisk?.body ?? ''}
        acknowledgeLabel={pendingRisk?.ack}
        auditNote={pendingRisk?.audit}
        confirmLabel={t('common.save')}
        busy={busy}
        error={error}
        onConfirm={() => {
          if (pendingRisk) void commitPatch(pendingRisk.patch, true);
        }}
      />
    </div>
  );
}
