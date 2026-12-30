import { useState } from 'react';
import { useIntl } from 'react-intl';
import { Lock, Plus, X } from 'lucide-react';
import { Badge, Button, Input } from '@/components/mds';
import {
  COMMON_READ_ONLY_MODELS,
  normalizeReadOnlyModels,
  validOdooModelName,
} from '@/lib/odoo-access';

export interface OdooReadOnlyModelsPickerProps {
  /** Editable list of read-only models at this scope (company or agent). */
  value: readonly string[];
  /** Optional read-only effective union (company U agent) displayed in agent settings. */
  effectiveModels?: readonly string[];
  disabled?: boolean;
  onAdd: (model: string, nextList: string[]) => void;
  onRemove: (model: string, nextList: string[]) => void;
}

/**
 * Single-table read-only model selector with common accounting presets and strict
 * custom Odoo model validation. Explicitly communicates that single-table read-only
 * always takes precedence over module write permissions.
 */
export function OdooReadOnlyModelsPicker({
  value,
  effectiveModels,
  disabled = false,
  onAdd,
  onRemove,
}: OdooReadOnlyModelsPickerProps) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) =>
    intl.formatMessage({ id: `odooReadOnly.${key}` }, values);

  const [customModel, setCustomModel] = useState('');
  const [validationError, setValidationError] = useState<string | null>(null);

  const current = normalizeReadOnlyModels(value);
  const currentSet = new Set(current);
  const effective = effectiveModels ? normalizeReadOnlyModels(effectiveModels) : null;
  const companyEnforcedOnly = effective
    ? effective.filter((model) => !currentSet.has(model))
    : [];

  const handleAddModel = (raw: string) => {
    const trimmed = raw.trim();
    if (!validOdooModelName(trimmed)) {
      setValidationError(t('invalidModel'));
      return;
    }
    if (currentSet.has(trimmed)) {
      setValidationError(t('duplicateModel', { model: trimmed }));
      return;
    }
    setValidationError(null);
    const nextList = [...current, trimmed];
    onAdd(trimmed, nextList);
    setCustomModel('');
  };

  const handleRemoveModel = (model: string) => {
    setValidationError(null);
    onRemove(model, current.filter((item) => item !== model));
  };

  return (
    <div className="space-y-3" data-testid="odoo-read-only-picker">
      <div className="flex items-start gap-2 rounded-lg border border-border bg-muted/40 px-3 py-2 text-xs text-muted-foreground">
        <Lock className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
        <span>{t('precedenceNote')}</span>
      </div>

      {/* Selected read-only models */}
      <div className="space-y-1.5">
        <p className="text-xs font-medium text-muted-foreground">{t('selectedTitle')}</p>
        {current.length === 0 ? (
          <p className="text-xs text-muted-foreground">{t('empty')}</p>
        ) : (
          <ul className="flex flex-wrap gap-2" data-testid="odoo-read-only-list">
            {current.map((model) => (
              <li
                key={model}
                className="inline-flex items-center gap-1.5 rounded-full border border-border bg-background py-1 pl-3 pr-1.5 text-xs"
              >
                <span className="font-mono">{model}</span>
                <button
                  type="button"
                  disabled={disabled}
                  aria-label={t('removeAria', { model })}
                  onClick={() => handleRemoveModel(model)}
                  className="inline-flex size-5 items-center justify-center rounded-full text-muted-foreground hover:bg-muted hover:text-foreground disabled:opacity-50"
                >
                  <X className="size-3" aria-hidden="true" />
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>

      {/* Quick-pick common accounting and master models */}
      <div className="space-y-1.5">
        <p className="text-xs font-medium text-muted-foreground">{t('presetsTitle')}</p>
        <div className="flex flex-wrap gap-1.5">
          {COMMON_READ_ONLY_MODELS.map((model) => {
            const selected = currentSet.has(model);
            return (
              <Button
                key={model}
                type="button"
                size="sm"
                variant={selected ? 'secondary' : 'outline'}
                disabled={disabled || selected}
                onClick={() => handleAddModel(model)}
                className="h-7 gap-1 px-2.5 font-mono text-xs"
              >
                <Plus className="size-3" aria-hidden="true" />
                {model}
              </Button>
            );
          })}
        </div>
      </div>

      {/* Custom model entry */}
      <form
        className="flex flex-wrap items-end gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          handleAddModel(customModel);
        }}
      >
        <label className="min-w-0 flex-1 space-y-1 text-xs">
          <span className="block font-medium text-muted-foreground">{t('customLabel')}</span>
          <Input
            value={customModel}
            disabled={disabled}
            placeholder="account.move"
            aria-invalid={validationError !== null}
            aria-describedby="odoo-readonly-model-help"
            onChange={(event) => {
              setCustomModel(event.target.value);
              if (validationError) setValidationError(null);
            }}
          />
        </label>
        <Button type="submit" size="sm" variant="outline" disabled={disabled || !customModel.trim()}>
          {t('add')}
        </Button>
      </form>
      <p
        id="odoo-readonly-model-help"
        role={validationError ? 'alert' : undefined}
        className={validationError ? 'text-xs text-destructive' : 'text-xs text-muted-foreground'}
      >
        {validationError ?? t('customHelp')}
      </p>

      {/* Effective read-only union (for agent settings) */}
      {effective !== null && (
        <div
          className="space-y-1.5 border-t border-border pt-3"
          data-testid="odoo-effective-read-only"
        >
          <p className="text-xs font-medium text-muted-foreground">{t('effectiveTitle')}</p>
          {effective.length === 0 ? (
            <p className="text-xs text-muted-foreground">{t('effectiveEmpty')}</p>
          ) : (
            <div className="flex flex-wrap gap-1.5">
              {effective.map((model) => (
                <Badge key={model} variant="secondary" className="font-mono text-xs">
                  {model}
                  {companyEnforcedOnly.includes(model) && (
                    <span className="ml-1 font-sans text-[10px] text-muted-foreground">
                      ({t('fromCompany')})
                    </span>
                  )}
                </Badge>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
