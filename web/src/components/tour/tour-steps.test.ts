import { describe, expect, it } from 'vitest';
import { visibleTourSteps } from './tour-steps';

describe('guided tour task hiding', () => {
  it.each(['admin', 'manager', 'employee'] as const)('does not lead %s into hidden task entries', role => {
    const routes = visibleTourSteps(role).map(step => step.route);
    expect(routes).toContain('/chat');
    for (const route of ['/tasks', '/goals', '/assign']) expect(routes).not.toContain(route);
  });
});


it.each(['admin', 'manager', 'employee'] as const)('restores the task stop for %s only when enabled', role => {
  expect(visibleTourSteps(role, true).map(step => step.route)).toContain('/tasks');
  expect(visibleTourSteps(role, false).map(step => step.route)).not.toContain('/tasks');
});
