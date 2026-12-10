import { useIntl } from 'react-intl';
import type { AccountInfo, VendorBudgetSummary } from '@/lib/api';
import { providerDisplayName } from '@/lib/provider-catalog';

export const money = (cents: number) => `US$ ${(cents / 100).toFixed(2)}`;
export const hasAccountBudget = (account: AccountInfo) => Number.isSafeInteger(account.monthly_budget_cents) && account.monthly_budget_cents >= 0;
export const isMetered = (account: AccountInfo) => account.billing ? account.billing === 'metered' : account.auth_method === 'apikey';
const VENDOR_ORDER = ['anthropic', 'openai', 'xai', 'gemini', 'deepseek', 'minimax', 'moonshot', 'qwen'];
export function vendorForRuntime(runtime: string): string {
  return ({ claude: 'anthropic', codex: 'openai', grok: 'xai', kimi: 'moonshot', vibe: 'mistral' } as Record<string, string>)[runtime] ?? runtime;
}
export function vendorName(vendor: string, intl: ReturnType<typeof useIntl>) {
  if (vendor === 'compat') return intl.formatMessage({ id: 'accounts.group.selfHosted' });
  return ({ anthropic: 'Anthropic', openai: 'OpenAI', xai: 'xAI', gemini: 'Google' } as Record<string, string>)[vendor] ?? providerDisplayName(vendor);
}
export function groupAccounts(accounts: AccountInfo[], summaries: VendorBudgetSummary[]) {
  const groups = new Map<string, AccountInfo[]>();
  for (const account of accounts) {
    const raw = account.vendor ?? account.provider ?? (account.id.startsWith('cli:') ? vendorForRuntime(account.id.slice(4)) : 'anthropic');
    const vendor = raw === 'google' ? 'gemini' : raw;
    const group = groups.get(vendor) ?? [];
    group.push(account); groups.set(vendor, group);
  }
  const rank = (vendor: string) => vendor === 'compat' ? 1000 : VENDOR_ORDER.includes(vendor) ? VENDOR_ORDER.indexOf(vendor) : 100;
  return [...groups].sort(([a], [b]) => rank(a) - rank(b) || a.localeCompare(b)).map(([vendor, rows]) => ({
    vendor, accounts: [...rows].sort((a, b) => Number(!!a.read_only || a.id.startsWith('cli:') || a.id.startsWith('env:')) - Number(!!b.read_only || b.id.startsWith('cli:') || b.id.startsWith('env:')) || (a.priority ?? 1) - (b.priority ?? 1) || a.id.localeCompare(b.id)),
    summary: summaries.find(s => s.vendor === vendor),
  }));
}

