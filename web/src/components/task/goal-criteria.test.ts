import { describe, it, expect } from 'vitest';
import type { TaskInfo } from '@/lib/api';
import { computeGoalQuotaMetrics, parseFrozenCriteriaLines } from './goal-criteria';

const baseTask = (over: Partial<TaskInfo> = {}): TaskInfo => ({
  id: 'g1',
  title: 'Goal',
  description: '',
  status: 'in_progress',
  priority: 'medium',
  assigned_to: 'agnes',
  created_by: 'goal:dashboard',
  created_at: '2026-08-14T00:00:00Z',
  updated_at: '2026-08-14T01:00:00Z',
  tags: [],
  goal_mode: true,
  ...over,
});

describe('parseFrozenCriteriaLines', () => {
  it('returns empty array for absent or blank criteria', () => {
    expect(parseFrozenCriteriaLines(undefined)).toEqual([]);
    expect(parseFrozenCriteriaLines(null)).toEqual([]);
    expect(parseFrozenCriteriaLines('   \n  ')).toEqual([]);
  });

  it('splits multiline numbered or bulleted criteria cleanly', () => {
    const raw = '1. Include Q4 revenue chart\n- Verify VAT numbers\n• Attach PDF summary';
    expect(parseFrozenCriteriaLines(raw)).toEqual([
      'Include Q4 revenue chart',
      'Verify VAT numbers',
      'Attach PDF summary',
    ]);
  });

  it('splits single-line semicolon-delimited criteria', () => {
    expect(parseFrozenCriteriaLines('One page max; every action has an owner')).toEqual([
      'One page max',
      'every action has an owner',
    ]);
  });
});

describe('computeGoalQuotaMetrics', () => {
  it('computes honest percentage and tone when both spend and cap exist', () => {
    const normal = computeGoalQuotaMetrics(baseTask({ cost_cap_cents: 500, measured_spent_cents: 100 }));
    expect(normal.usagePercent).toBe(20);
    expect(normal.clampedPercent).toBe(20);
    expect(normal.tone).toBe('normal');

    const warning = computeGoalQuotaMetrics(baseTask({ effective_cost_cap_cents: 400, measured_spent_cents: 320 }));
    expect(warning.usagePercent).toBe(80);
    expect(warning.tone).toBe('warning');

    const exceeded = computeGoalQuotaMetrics(baseTask({ effective_cost_cap_cents: 200, measured_spent_cents: 250 }));
    expect(exceeded.usagePercent).toBe(125);
    expect(exceeded.clampedPercent).toBe(100);
    expect(exceeded.tone).toBe('exceeded');
  });

  it('returns null percentage when spend is unavailable instead of fabricating zero', () => {
    const unavailable = computeGoalQuotaMetrics(baseTask({ effective_cost_cap_cents: 200, measured_spent_cents: null }));
    expect(unavailable.capCents).toBe(200);
    expect(unavailable.spentCents).toBeNull();
    expect(unavailable.usagePercent).toBeNull();
    expect(unavailable.clampedPercent).toBe(0);
  });

  it('omits optional retry and runtime fields when absent on the backend payload', () => {
    const bare = computeGoalQuotaMetrics(baseTask());
    expect(bare.capCents).toBeNull();
    expect(bare.retryMax).toBeNull();
    expect(bare.retryUsed).toBeNull();
    expect(bare.agentSeconds).toBeNull();
    expect(bare.roundNumber).toBe(1);

    const rich = computeGoalQuotaMetrics(baseTask({ revision_round: 3, retry_count: 1, max_retries: 4, agent_seconds: 125 }));
    expect(rich.roundNumber).toBe(4);
    expect(rich.retryUsed).toBe(1);
    expect(rich.retryMax).toBe(4);
    expect(rich.agentSeconds).toBe(125);
  });
});
