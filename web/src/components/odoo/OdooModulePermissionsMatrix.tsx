import { useIntl } from 'react-intl';
import { AlertTriangle } from 'lucide-react';
import { Badge, Button, Checkbox } from '@/components/mds';
import {
  ODOO_CRUD_ACTIONS,
  ODOO_MODULE_KEYS,
  cloneDefaultModulePermissions,
  normalizeModulePermissions,
  type OdooCrudAction,
  type OdooModuleKey,
  type OdooModulePermissions,
} from '@/lib/odoo-access';

export interface OdooModulePermissionsMatrixProps {
  /** null means legacy compatibility mode (module matrix not yet enabled). */
  value: OdooModulePermissions | null;
  /** Optional read-only intersection matrix (company AND agent) shown in agent settings. */
  effectivePermissions?: OdooModulePermissions | null;
  /** Company always_refuse rules; used to warn when unlink=true conflicts with unlink:*. */
  alwaysRefuse?: readonly string[];
  disabled?: boolean;
  onEnableMatrix?: (initial: OdooModulePermissions) => void;
  onChange: (next: OdooModulePermissions) => void;
}

/**
 * Six-module CRUD matrix (purchasing, sales, accounting, hr, admin_settings, other).
 * Supports both company-level configuration and per-agent override with read-only
 * effective intersection badges so admins never mistake an agent toggle for overriding
 * a stricter company restriction.
 */
export function OdooModulePermissionsMatrix({
  value,
  effectivePermissions,
  alwaysRefuse = [],
  disabled = false,
  onEnableMatrix,
  onChange,
}: OdooModulePermissionsMatrixProps) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) =>
    intl.formatMessage({ id: `odooMatrix.${key}` }, values);

  const unlinkRefusedGlobally = alwaysRefuse.includes('unlink:*');
  const hasUnlinkConflict =
    unlinkRefusedGlobally &&
    value !== null &&
    ODOO_MODULE_KEYS.some((mod) => value[mod]?.unlink === true);

  if (value === null) {
    return (
      <div className="space-y-3" data-testid="odoo-module-matrix-legacy">
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border bg-muted/40 p-3 text-sm">
          <div className="space-y-1">
            <div className="flex items-center gap-2">
              <Badge variant="secondary">{t('legacyBadge')}</Badge>
              <span className="font-medium">{t('legacyTitle')}</span>
            </div>
            <p className="text-xs text-muted-foreground">{t('legacyDesc')}</p>
          </div>
          {onEnableMatrix && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={disabled}
              onClick={() => onEnableMatrix(cloneDefaultModulePermissions())}
            >
              {t('enableMatrix')}
            </Button>
          )}
        </div>
        {effectivePermissions && (
          <EffectiveMatrixPreview permissions={effectivePermissions} />
        )}
      </div>
    );
  }

  const normalized = normalizeModulePermissions(value);

  const toggle = (mod: OdooModuleKey, action: OdooCrudAction, checked: boolean) => {
    const next: OdooModulePermissions = {
      ...normalized,
      [mod]: {
        ...normalized[mod],
        [action]: checked,
      },
    };
    onChange(next);
  };

  return (
    <div className="space-y-3" data-testid="odoo-module-matrix">
      {hasUnlinkConflict && (
        <div
          role="alert"
          className="flex items-start gap-2 rounded-lg border border-warning/40 bg-warning/10 p-3 text-xs text-foreground"
        >
          <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
          <span>{t('unlinkConflictWarning')}</span>
        </div>
      )}

      <div className="overflow-x-auto">
        <table className="w-full text-left text-sm">
          <thead>
            <tr className="border-b border-border text-xs text-muted-foreground">
              <th scope="col" className="py-2 pr-3 font-medium">
                {t('column.module')}
              </th>
              {ODOO_CRUD_ACTIONS.map((action) => (
                <th key={action} scope="col" className="px-2 py-2 text-center font-medium">
                  {t(`action.${action}`)}
                </th>
              ))}
              {effectivePermissions && (
                <th scope="col" className="py-2 pl-3 font-medium">
                  {t('column.effective')}
                </th>
              )}
            </tr>
          </thead>
          <tbody className="divide-y divide-border">
            {ODOO_MODULE_KEYS.map((mod) => {
              const modLabel = t(`module.${mod}`);
              const eff = effectivePermissions?.[mod];
              const restrictedByCompany = eff
                ? ODOO_CRUD_ACTIONS.some((act) => normalized[mod][act] && !eff[act])
                : false;
              return (
                <tr key={mod}>
                  <td className="py-2.5 pr-3">
                    <div className="font-medium">{modLabel}</div>
                    <div className="text-xs text-muted-foreground">{t(`module.${mod}.desc`)}</div>
                  </td>
                  {ODOO_CRUD_ACTIONS.map((action) => {
                    const checked = normalized[mod][action];
                    const actionLabel = t(`action.${action}`);
                    const blockedByCompany = Boolean(eff && checked && !eff[action]);
                    return (
                      <td key={action} className="px-2 py-2.5 text-center">
                        <div className="inline-flex flex-col items-center gap-1">
                          <Checkbox
                            checked={checked}
                            disabled={disabled}
                            aria-label={t('cellAria', { module: modLabel, action: actionLabel })}
                            onCheckedChange={(nextChecked) => toggle(mod, action, nextChecked === true)}
                          />
                          {blockedByCompany && (
                            <span
                              className="text-[10px] text-warning"
                              data-testid={`odoo-restricted-${mod}-${action}`}
                            >
                              {t('restrictedByCompany')}
                            </span>
                          )}
                        </div>
                      </td>
                    );
                  })}
                  {effectivePermissions && eff && (
                    <td className="py-2.5 pl-3" data-testid={`odoo-effective-${mod}`}>
                      <div className="flex flex-wrap gap-1">
                        {ODOO_CRUD_ACTIONS.filter((act) => eff[act]).length === 0 ? (
                          <Badge variant="outline" className="text-[11px] text-muted-foreground">
                            {t('effectiveNone')}
                          </Badge>
                        ) : (
                          ODOO_CRUD_ACTIONS.filter((act) => eff[act]).map((act) => (
                            <Badge key={act} variant="secondary" className="text-[11px]">
                              {t(`action.${act}`)}
                            </Badge>
                          ))
                        )}
                        {restrictedByCompany && (
                          <Badge variant="outline" className="border-warning/40 text-[11px] text-warning">
                            {t('cappedBadge')}
                          </Badge>
                        )}
                      </div>
                    </td>
                  )}
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}

function EffectiveMatrixPreview({ permissions }: { permissions: OdooModulePermissions }) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `odooMatrix.${key}` });
  const normalized = normalizeModulePermissions(permissions);

  return (
    <div className="space-y-2 rounded-lg border border-border p-3" data-testid="odoo-effective-matrix-preview">
      <p className="text-xs font-medium text-muted-foreground">{t('effectivePreviewTitle')}</p>
      <div className="grid gap-2 sm:grid-cols-2">
        {ODOO_MODULE_KEYS.map((mod) => {
          const enabledActions = ODOO_CRUD_ACTIONS.filter((act) => normalized[mod][act]);
          return (
            <div key={mod} className="flex items-center justify-between gap-2 text-xs">
              <span className="font-medium">{t(`module.${mod}`)}</span>
              <div className="flex flex-wrap justify-end gap-1">
                {enabledActions.length === 0 ? (
                  <Badge variant="outline" className="text-[11px] text-muted-foreground">
                    {t('effectiveNone')}
                  </Badge>
                ) : (
                  enabledActions.map((act) => (
                    <Badge key={act} variant="secondary" className="text-[11px]">
                      {t(`action.${act}`)}
                    </Badge>
                  ))
                )}
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}
