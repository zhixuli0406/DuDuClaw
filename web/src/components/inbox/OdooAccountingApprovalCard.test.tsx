import { describe, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { createIntl } from 'react-intl';
import { ApprovalDetailPanel } from './ApprovalDetailPanel';
import { computeLinesTotals, localizeOdooActionLabel, parseOdooAccountingDisplay } from './OdooAccountingApprovalCard';
import type { ApprovalItem } from '@/lib/api';
import en from '@/i18n/en.json';
import zhTW from '@/i18n/zh-TW.json';
import jaJP from '@/i18n/ja-JP.json';

function makeApproval(payload: Record<string, unknown>): ApprovalItem {
  return {
    id: 'apr-odoo-1',
    agent_id: 'acct-bot',
    kind: 'tool_call',
    summary: 'Post vendor bill BILL/2026/0012',
    payload,
    created_at: '2026-12-30T10:00:00Z',
    ttl_seconds: 300,
    status: 'pending',
  };
}

describe('OdooAccountingApprovalCard & ApprovalDetailPanel integration', () => {
  it('renders full accounting preview with debit/credit table, computed totals, and writeoff info', () => {
    const approval = makeApproval({
      odoo_display: {
        model: 'Invoice / Accounting Entry',
        action_label: 'Post',
        records: ['INV/2026/0012', 'INV/2026/0013'],
        partner: 'Acme Corp',
        currency: 'TWD',
        total_amount: '10,500.00',
        writeoff_account: '6120 Bank Charges',
        writeoff_amount: '30.00',
        lines_preview: [
          { account: '1121 Accounts Receivable', label: 'Customer Invoice', debit: '10,500.00', credit: '0.00' },
          { account: '4111 Sales Revenue', label: 'Consulting Fee', debit: '0.00', credit: '10,000.00' },
          { account: '2191 Output VAT', label: '5% Tax', debit: '0.00', credit: '500.00' },
        ],
        fields: [{ label: 'Reference', value: 'PO-991' }],
      },
    });

    renderWithProviders(
      <ApprovalDetailPanel approval={approval} onApprove={vi.fn()} onReject={vi.fn()} />,
    );

    expect(screen.getByTestId('odoo-accounting-approval-card')).toBeInTheDocument();
    expect(screen.getByTestId('odoo-accounting-action-label')).toHaveTextContent('Post');
    expect(screen.getByTestId('odoo-accounting-records')).toHaveTextContent('INV/2026/0012');
    expect(screen.getByTestId('odoo-accounting-records')).toHaveTextContent('INV/2026/0013');
    expect(screen.getByText('Acme Corp')).toBeInTheDocument();
    expect(screen.getByTestId('odoo-accounting-total')).toHaveTextContent('TWD 10,500.00');
    expect(screen.getByText('6120 Bank Charges')).toBeInTheDocument();
    expect(screen.getByText('TWD 30.00')).toBeInTheDocument();
    expect(screen.getByTestId('odoo-accounting-balance-badge')).toHaveTextContent('Balanced');
    expect(screen.getByTestId('odoo-accounting-debit-total')).toHaveTextContent('10,500.00');
    expect(screen.getByTestId('odoo-accounting-credit-total')).toHaveTextContent('10,500.00');
    expect(screen.getByTestId('odoo-accounting-legacy-fields')).toHaveTextContent('PO-991');
  });

  it('flags unbalanced debit/credit lines clearly', () => {
    const totals = computeLinesTotals([
      { account: '1121 AR', label: 'Line 1', debit: '100.00', credit: '0.00' },
      { account: '4111 Rev', label: 'Line 2', debit: '0.00', credit: '99.99' },
    ]);
    expect(totals.balanced).toBe(false);
    expect(totals.debitTotal).toBe(100);
    expect(totals.creditTotal).toBe(99.99);

    const approval = makeApproval({
      odoo_display: {
        model: 'Accounting Entry',
        action_label: 'Post',
        records: ['MISC/2026/0009'],
        lines_preview: [
          { account: '1121 AR', label: 'Line 1', debit: '100.00', credit: '0.00' },
          { account: '4111 Rev', label: 'Line 2', debit: '0.00', credit: '99.99' },
        ],
        fields: [],
      },
    });

    renderWithProviders(
      <ApprovalDetailPanel approval={approval} onApprove={vi.fn()} onReject={vi.fn()} />,
    );
    expect(screen.getByTestId('odoo-accounting-balance-badge')).toHaveTextContent('Unbalanced');
  });

  it('stays backwards compatible with legacy fields-only odoo_display payloads', () => {
    const approval = makeApproval({
      odoo_display: {
        model: 'CRM Lead',
        records: ['Lead #42'],
        fields: [
          { label: 'Stage', value: 'Won' },
          { label: 'Expected Revenue', value: '50000' },
        ],
      },
    });

    renderWithProviders(
      <ApprovalDetailPanel approval={approval} onApprove={vi.fn()} onReject={vi.fn()} />,
    );

    expect(screen.getByTestId('odoo-accounting-approval-card')).toBeInTheDocument();
    expect(screen.getByText('CRM Lead')).toBeInTheDocument();
    expect(screen.queryByTestId('odoo-accounting-lines-table')).not.toBeInTheDocument();
    expect(screen.getByTestId('odoo-accounting-legacy-fields')).toHaveTextContent('Won');
    expect(screen.getByTestId('odoo-accounting-legacy-fields')).toHaveTextContent('50000');
  });

  it('returns null for missing or empty odoo_display', () => {
    expect(parseOdooAccountingDisplay({})).toBeNull();
    expect(parseOdooAccountingDisplay({ odoo_display: {} })).toBeNull();
    expect(parseOdooAccountingDisplay('not-json')).toBeNull();
  });

  it('keeps all new Odoo accounting RBAC i18n keys and ICU placeholders identical across en, zh-TW, and ja-JP', () => {
    const prefixes = ['odooMatrix.', 'odooReadOnly.', 'odooHighRisk.', 'approval.odooAccounting.'];
    const extractPlaceholders = (msg: string) =>
      Array.from(msg.matchAll(/\{([a-zA-Z0-9_]+)\}/g)).map((m) => m[1]).sort();

    const enMap = en as Record<string, string>;
    const zhMap = zhTW as Record<string, string>;
    const jaMap = jaJP as Record<string, string>;

    const keys = Object.keys(enMap).filter((k) => prefixes.some((p) => k.startsWith(p)));
    expect(keys.length).toBeGreaterThanOrEqual(80);

    for (const key of keys) {
      expect(zhMap[key], `Missing zh-TW key: ${key}`).toBeTruthy();
      expect(jaMap[key], `Missing ja-JP key: ${key}`).toBeTruthy();
      const enPh = extractPlaceholders(enMap[key]);
      expect(extractPlaceholders(zhMap[key]), `ICU mismatch in zh-TW for ${key}`).toEqual(enPh);
      expect(extractPlaceholders(jaMap[key]), `ICU mismatch in ja-JP for ${key}`).toEqual(enPh);
    }
  });

  it('localizes standard backend action_label values across en, zh-TW, and ja-JP and preserves unknown labels (P2-4)', () => {
    const intlEn = createIntl({ locale: 'en', messages: en });
    const intlZh = createIntl({ locale: 'zh-TW', messages: zhTW });
    const intlJa = createIntl({ locale: 'ja-JP', messages: jaJP });

    const cases: Array<[string, string]> = [
      ['Post', 'approval.odooAccounting.action.post'],
      ['post', 'approval.odooAccounting.action.post'],
      ['Reset or cancel', 'approval.odooAccounting.action.unpost'],
      ['unpost', 'approval.odooAccounting.action.unpost'],
      ['Confirm', 'approval.odooAccounting.action.confirm'],
      ['confirm', 'approval.odooAccounting.action.confirm'],
      ['Register payment', 'approval.odooAccounting.action.register_payment'],
      ['Reconcile', 'approval.odooAccounting.action.reconcile'],
      ['Unreconcile', 'approval.odooAccounting.action.unreconcile'],
    ];

    for (const [raw, key] of cases) {
      expect(localizeOdooActionLabel(raw, intlEn)).toBe((en as Record<string, string>)[key]);
      expect(localizeOdooActionLabel(raw, intlZh)).toBe((zhTW as Record<string, string>)[key]);
      expect(localizeOdooActionLabel(raw, intlJa)).toBe((jaJP as Record<string, string>)[key]);
    }

    // Unknown custom strings fall back verbatim safely.
    expect(localizeOdooActionLabel('Custom ERP Step', intlZh)).toBe('Custom ERP Step');
  });
});
