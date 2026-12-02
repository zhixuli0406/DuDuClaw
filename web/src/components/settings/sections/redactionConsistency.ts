import type { RedactionConsistency } from '@/lib/api';

export const BUILTIN_CONSISTENCY_CATEGORIES = [
  'TW_MOBILE', 'TW_LANDLINE', 'EMAIL', 'TW_ID', 'TW_NHI', 'TW_BIZ_ID',
  'CREDIT_CARD', 'IBAN', 'SWIFT_BIC', 'IPV4', 'JWT', 'PEM_PRIVATE_KEY',
  'AWS_ACCESS_KEY', 'GITHUB_TOKEN', 'GITLAB_PAT', 'SLACK_TOKEN', 'ANTHROPIC_KEY', 'OPENAI_KEY',
] as const;

export function isBuiltinConsistencyCategory(category: string): boolean {
  return (BUILTIN_CONSISTENCY_CATEGORIES as readonly string[]).includes(category);
}

/** Unknown policy must never masquerade as an off setting. */
export function fieldRuleCategoryDefault(category: string, consistency: RedactionConsistency | null): boolean | null {
  return isBuiltinConsistencyCategory(category) ? consistency?.categories.includes(category) ?? null : true;
}
