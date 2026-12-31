import type { TaskInfo } from '@/lib/api';

/**
 * Pure helpers for parsing frozen plain-text acceptance criteria and computing
 * honest backend-backed quota/cost metrics (zero fabricated fields).
 */

/** Split plain-text `acceptance_criteria` into read-only display items. */
export function parseFrozenCriteriaLines(raw: string | null | undefined): string[] {
  if (typeof raw !== 'string') return [];
  const trimmed = raw.trim();
  if (!trimmed) return [];

  const newlineParts = trimmed
    .split(/\r?\n+/)
    .map((line) => line.replace(/^\s*(?:[-*•]+|\d+[.)、])\s*/, '').trim())
    .filter(Boolean);

  if (newlineParts.length > 1) return newlineParts;

  // Single-line semicolon-delimited criteria (common in compact `/goal` commands).
  const semiParts = newlineParts[0]
    .split(/[;；]+/)
    .map((part) => part.replace(/^\s*(?:[-*•]+|\d+[.)、])\s*/, '').trim())
    .filter(Boolean);

  return semiParts.length > 0 ? semiParts : newlineParts;
}

export interface GoalQuotaMetrics {
  capCents: number | null;
  spentCents: number | null;
  /** Exact rounded percentage when both spend and cap are available; null otherwise. */
  usagePercent: number | null;
  /** Clamped 0..100 value for visual progress meters. */
  clampedPercent: number;
  tone: 'normal' | 'warning' | 'exceeded';
  roundNumber: number;
  retryUsed: number | null;
  retryMax: number | null;
  agentSeconds: number | null;
}

/** Extract real cost, retry, round, and runtime metrics from a TaskInfo snapshot. */
export function computeGoalQuotaMetrics(task: TaskInfo): GoalQuotaMetrics {
  const rawCap = task.effective_cost_cap_cents ?? task.cost_cap_cents ?? null;
  const capCents = typeof rawCap === 'number' && Number.isFinite(rawCap) && rawCap > 0 ? rawCap : null;
  const spentCents =
    typeof task.measured_spent_cents === 'number' && Number.isFinite(task.measured_spent_cents)
      ? task.measured_spent_cents
      : null;

  const usagePercent =
    capCents !== null && spentCents !== null ? Math.round((spentCents / capCents) * 100) : null;
  const clampedPercent = usagePercent !== null ? Math.min(100, Math.max(0, usagePercent)) : 0;
  const tone: GoalQuotaMetrics['tone'] =
    usagePercent !== null && usagePercent >= 100
      ? 'exceeded'
      : usagePercent !== null && usagePercent >= 75
        ? 'warning'
        : 'normal';

  const retryMax =
    typeof task.max_retries === 'number' && Number.isFinite(task.max_retries) && task.max_retries > 0
      ? task.max_retries
      : null;
  const retryUsed =
    retryMax !== null && typeof task.retry_count === 'number' && Number.isFinite(task.retry_count)
      ? Math.max(0, task.retry_count)
      : retryMax !== null
        ? 0
        : null;

  const agentSeconds =
    typeof task.agent_seconds === 'number' && Number.isFinite(task.agent_seconds) && task.agent_seconds > 0
      ? task.agent_seconds
      : null;

  return {
    capCents,
    spentCents,
    usagePercent,
    clampedPercent,
    tone,
    roundNumber: (task.revision_round ?? 0) + 1,
    retryUsed,
    retryMax,
    agentSeconds,
  };
}
