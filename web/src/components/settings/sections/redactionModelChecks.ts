import type { RedactionModelChecks } from '@/lib/api';

export function validCanaries(values: readonly string[]): boolean {
  return values.length <= 50 && values.every((value) => {
    const length = Array.from(value).length;
    return length >= 4 && length <= 128;
  });
}

export function modelCheckResult(event: RedactionModelChecks['recent'][number]): string {
  if (event.event === 'unredacted_tool_result') return 'unredacted_tool_results';
  if (event.event === 'canary_leak' || event.canary > 0) return (event.action === 'withhold' || event.action === 'stop') ? 'blocked' : 'canaryFound';
  if (event.residual > 0) return (event.action === 'withhold' || event.action === 'stop') ? 'residualBlocked' : 'residual';
  return 'passed';
}
