import { useIntl, type IntlShape } from 'react-intl';
import { AlertTriangle, CheckCircle2, FileSpreadsheet } from 'lucide-react';
import { Badge } from '@/components/mds';
import type {
  OdooAccountingApprovalDisplay,
  OdooAccountingApprovalLinePreview,
} from '@/lib/odoo-access';

function nonEmptyString(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

/**
 * Parses `payload.odoo_display` (supporting both full accounting previews and
 * legacy `fields`-only cards). Returns null when no usable odoo_display exists.
 */
export function parseOdooAccountingDisplay(payload: unknown): OdooAccountingApprovalDisplay | null {
  let root: unknown = payload;
  if (typeof root === 'string') {
    try {
      root = JSON.parse(root);
    } catch {
      return null;
    }
  }
  if (!root || typeof root !== 'object' || Array.isArray(root)) return null;
  const raw = (root as Record<string, unknown>).odoo_display;
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;

  const model = nonEmptyString(obj.model) ?? '';
  const actionLabel = nonEmptyString(obj.action_label) ?? '';
  const records = Array.isArray(obj.records)
    ? obj.records.filter((r): r is string => typeof r === 'string' && r.trim().length > 0)
    : [];
  const fields = Array.isArray(obj.fields)
    ? obj.fields.reduce<Array<{ label: string; value: string }>>((acc, item) => {
        if (item && typeof item === 'object' && !Array.isArray(item)) {
          const rec = item as Record<string, unknown>;
          if (typeof rec.label === 'string' && typeof rec.value === 'string') {
            acc.push({ label: rec.label, value: rec.value });
          }
        }
        return acc;
      }, [])
    : [];

  const linesPreview = Array.isArray(obj.lines_preview)
    ? obj.lines_preview.reduce<OdooAccountingApprovalLinePreview[]>((acc, item) => {
        if (item && typeof item === 'object' && !Array.isArray(item)) {
          const rec = item as Record<string, unknown>;
          if (typeof rec.account === 'string' || typeof rec.label === 'string') {
            acc.push({
              account: typeof rec.account === 'string' ? rec.account : '',
              label: typeof rec.label === 'string' ? rec.label : '',
              debit: typeof rec.debit === 'string' ? rec.debit : '0.00',
              credit: typeof rec.credit === 'string' ? rec.credit : '0.00',
            });
          }
        }
        return acc;
      }, [])
    : undefined;

  const partner = nonEmptyString(obj.partner);
  const currency = nonEmptyString(obj.currency);
  const totalAmount = nonEmptyString(obj.total_amount);
  const writeoffAccount = nonEmptyString(obj.writeoff_account);
  const writeoffAmount = nonEmptyString(obj.writeoff_amount);

  const hasContent =
    model.length > 0 ||
    actionLabel.length > 0 ||
    records.length > 0 ||
    fields.length > 0 ||
    (linesPreview !== undefined && linesPreview.length > 0) ||
    partner !== undefined ||
    totalAmount !== undefined;

  if (!hasContent) return null;

  return {
    model,
    action_label: actionLabel,
    records,
    partner,
    currency,
    total_amount: totalAmount,
    writeoff_account: writeoffAccount,
    writeoff_amount: writeoffAmount,
    lines_preview: linesPreview && linesPreview.length > 0 ? linesPreview : undefined,
    fields,
  };
}

/** Parses formatted decimal strings (e.g. "1,250.50") to scaled integer cents for exact totals. */
function parseScaledAmount(raw: string): number | null {
  const cleaned = raw.replace(/,/g, '').replace(/\s+/g, '');
  if (cleaned === '' || cleaned === '-' || cleaned === '—') return 0;
  if (!/^-?\d+(?:\.\d+)?$/.test(cleaned)) return null;
  const num = Number(cleaned);
  if (!Number.isFinite(num)) return null;
  return Math.round(num * 100);
}

export interface LinesTotals {
  debitTotal: number;
  creditTotal: number;
  balanced: boolean;
  parseable: boolean;
}

/** Computes debit and credit totals from accounting line previews without float drift. */
export function computeLinesTotals(lines: readonly OdooAccountingApprovalLinePreview[]): LinesTotals {
  let debitCents = 0;
  let creditCents = 0;
  let parseable = true;
  for (const line of lines) {
    const d = parseScaledAmount(line.debit);
    const c = parseScaledAmount(line.credit);
    if (d === null || c === null) {
      parseable = false;
      break;
    }
    debitCents += d;
    creditCents += c;
  }
  return {
    debitTotal: debitCents / 100,
    creditTotal: creditCents / 100,
    balanced: parseable && debitCents === creditCents,
    parseable,
  };
}

const STANDARD_ACTION_LABEL_KEYS: Readonly<Record<string, string>> = {
  post: 'approval.odooAccounting.action.post',
  unpost: 'approval.odooAccounting.action.unpost',
  'reset or cancel': 'approval.odooAccounting.action.unpost',
  reset_or_cancel: 'approval.odooAccounting.action.unpost',
  cancel: 'approval.odooAccounting.action.cancel',
  confirm: 'approval.odooAccounting.action.confirm',
  'register payment': 'approval.odooAccounting.action.register_payment',
  register_payment: 'approval.odooAccounting.action.register_payment',
  reconcile: 'approval.odooAccounting.action.reconcile',
  unreconcile: 'approval.odooAccounting.action.unreconcile',
};

/** Maps standard backend action codes/labels to localized copy; unknown custom labels pass through unchanged. */
export function localizeOdooActionLabel(raw: string, intl: IntlShape): string {
  const normalized = raw.trim().toLowerCase();
  const key = STANDARD_ACTION_LABEL_KEYS[normalized];
  return key ? intl.formatMessage({ id: key }) : raw;
}

/**
 * Structured Odoo accounting preview card for Inbox approvals.
 * Displays document numbers, partner, currency & total amount, write-off details,
 * and a debit/credit breakdown table with computed totals, while staying fully
 * compatible with legacy `fields`-only Odoo approval cards.
 */
export function OdooAccountingApprovalCard({
  display,
}: {
  display: OdooAccountingApprovalDisplay;
}) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `approval.odooAccounting.${key}` });
  const totals = display.lines_preview ? computeLinesTotals(display.lines_preview) : null;

  const formatAmount = (val: number) =>
    intl.formatNumber(val, { minimumFractionDigits: 2, maximumFractionDigits: 2 });

  return (
    <section className="space-y-1" data-testid="odoo-accounting-approval-card">
      <h3 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">
        {t('title')}
      </h3>
      <div className="space-y-3 rounded-lg border border-border p-3 text-sm">
        {/* Header: model + action label */}
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 font-medium text-foreground">
            <FileSpreadsheet className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
            <span>{display.model || t('unknownModel')}</span>
          </div>
          {display.action_label && (
            <Badge variant="secondary" data-testid="odoo-accounting-action-label">
              {localizeOdooActionLabel(display.action_label, intl)}
            </Badge>
          )}
        </div>

        {/* Summary key/value rows */}
        <dl className="space-y-1 text-sm">
          {display.records.length > 0 && (
            <div className="flex items-start justify-between gap-3 py-0.5">
              <dt className="shrink-0 text-xs text-muted-foreground">{t('records')}</dt>
              <dd className="flex flex-wrap justify-end gap-1 font-mono text-xs" data-testid="odoo-accounting-records">
                {display.records.map((rec, idx) => (
                  <span key={`${rec}-${idx}`} className="rounded bg-muted px-1.5 py-0.5">
                    {rec}
                  </span>
                ))}
              </dd>
            </div>
          )}

          {display.partner && (
            <div className="flex items-start justify-between gap-3 py-0.5">
              <dt className="shrink-0 text-xs text-muted-foreground">{t('partner')}</dt>
              <dd className="text-right font-medium">{display.partner}</dd>
            </div>
          )}

          {display.total_amount && (
            <div className="flex items-start justify-between gap-3 py-0.5">
              <dt className="shrink-0 text-xs text-muted-foreground">{t('totalAmount')}</dt>
              <dd className="text-right font-mono font-semibold tabular-nums" data-testid="odoo-accounting-total">
                {display.currency ? `${display.currency} ${display.total_amount}` : display.total_amount}
              </dd>
            </div>
          )}

          {!display.total_amount && display.currency && (
            <div className="flex items-start justify-between gap-3 py-0.5">
              <dt className="shrink-0 text-xs text-muted-foreground">{t('currency')}</dt>
              <dd className="text-right font-mono text-xs">{display.currency}</dd>
            </div>
          )}

          {display.writeoff_account && (
            <div className="flex items-start justify-between gap-3 py-0.5">
              <dt className="shrink-0 text-xs text-muted-foreground">{t('writeoffAccount')}</dt>
              <dd className="text-right">{display.writeoff_account}</dd>
            </div>
          )}

          {display.writeoff_amount && (
            <div className="flex items-start justify-between gap-3 py-0.5">
              <dt className="shrink-0 text-xs text-muted-foreground">{t('writeoffAmount')}</dt>
              <dd className="text-right font-mono tabular-nums">
                {display.currency ? `${display.currency} ${display.writeoff_amount}` : display.writeoff_amount}
              </dd>
            </div>
          )}
        </dl>

        {/* Debit/Credit line items table */}
        {display.lines_preview && display.lines_preview.length > 0 && (
          <div className="space-y-2 border-t border-border pt-2.5">
            <div className="flex items-center justify-between gap-2">
              <p className="text-xs font-medium text-muted-foreground">{t('linesTitle')}</p>
              {totals?.parseable && (
                <Badge
                  variant={totals.balanced ? 'secondary' : 'destructive'}
                  className="gap-1 text-[11px]"
                  data-testid="odoo-accounting-balance-badge"
                >
                  {totals.balanced ? (
                    <CheckCircle2 className="size-3" aria-hidden="true" />
                  ) : (
                    <AlertTriangle className="size-3" aria-hidden="true" />
                  )}
                  {t(totals.balanced ? 'balanced' : 'unbalanced')}
                </Badge>
              )}
            </div>
            <div className="overflow-x-auto rounded-md border border-border">
              <table className="w-full text-left text-xs" data-testid="odoo-accounting-lines-table">
                <thead>
                  <tr className="border-b border-border bg-muted/50 text-muted-foreground">
                    <th scope="col" className="px-2 py-1.5 font-medium">{t('colAccount')}</th>
                    <th scope="col" className="px-2 py-1.5 font-medium">{t('colLabel')}</th>
                    <th scope="col" className="px-2 py-1.5 text-right font-medium">{t('colDebit')}</th>
                    <th scope="col" className="px-2 py-1.5 text-right font-medium">{t('colCredit')}</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border">
                  {display.lines_preview.map((line, idx) => (
                    <tr key={`${line.account}-${idx}`}>
                      <td className="px-2 py-1.5 font-medium">{line.account}</td>
                      <td className="px-2 py-1.5 text-muted-foreground">{line.label}</td>
                      <td className="px-2 py-1.5 text-right font-mono tabular-nums">{line.debit}</td>
                      <td className="px-2 py-1.5 text-right font-mono tabular-nums">{line.credit}</td>
                    </tr>
                  ))}
                </tbody>
                {totals?.parseable && (
                  <tfoot>
                    <tr className="border-t border-border bg-muted/30 font-semibold">
                      <td colSpan={2} className="px-2 py-1.5 text-right">
                        {t('totalsRow')}
                      </td>
                      <td className="px-2 py-1.5 text-right font-mono tabular-nums" data-testid="odoo-accounting-debit-total">
                        {formatAmount(totals.debitTotal)}
                      </td>
                      <td className="px-2 py-1.5 text-right font-mono tabular-nums" data-testid="odoo-accounting-credit-total">
                        {formatAmount(totals.creditTotal)}
                      </td>
                    </tr>
                  </tfoot>
                )}
              </table>
            </div>
          </div>
        )}

        {/* Legacy fields compatibility */}
        {display.fields.length > 0 && (
          <div className="space-y-1 border-t border-border pt-2" data-testid="odoo-accounting-legacy-fields">
            <dl className="space-y-1 text-xs">
              {display.fields.map((field, idx) => (
                <div key={`${field.label}-${idx}`} className="flex items-start justify-between gap-3 py-0.5">
                  <dt className="shrink-0 text-muted-foreground">{field.label}</dt>
                  <dd className="whitespace-pre-wrap break-words text-right text-foreground">{field.value}</dd>
                </div>
              ))}
            </dl>
          </div>
        )}
      </div>
    </section>
  );
}
