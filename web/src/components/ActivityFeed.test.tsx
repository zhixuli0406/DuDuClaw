import { describe, it, expect, beforeEach, vi } from 'vitest';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { ActivityFeed } from './ActivityFeed';
import { useTasksStore } from '@/stores/tasks-store';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import type { ActivityEvent } from '@/lib/api';

const now = Date.now();
const ev = (id: string, type: ActivityEvent['type'], agent: string, summary: string): ActivityEvent => ({
  id,
  type,
  agent_id: agent,
  summary,
  timestamp: new Date(now).toISOString(),
});

beforeEach(() => {
  vi.clearAllMocks();
  // Keep the fetch effect from wiping seeded data.
  useConnectionStore.setState({ state: 'disconnected' as never, error: null });
});

describe('ActivityFeed three-tier denoising', () => {
  it('hides Tier 3 routine chatter by default and reveals it on "show all"', async () => {
    useTasksStore.setState({
      activities: [
        ev('a', 'task_created', 'bot', 'headline task'),
        ev('b', 'agent_reply', 'bot', 'routine chatter'),
      ] as never,
    });

    renderWithProviders(<ActivityFeed />);

    expect(screen.getByText('headline task')).toBeInTheDocument();
    expect(screen.queryByText('routine chatter')).not.toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: /show all details/i }));
    expect(screen.getByText('routine chatter')).toBeInTheDocument();
  });

  it('folds ≥3 consecutive same-agent updates into one collapsed row', async () => {
    useTasksStore.setState({
      activities: [
        ev('1', 'task_created', 'bot', 'u1'),
        ev('2', 'task_completed', 'bot', 'u2'),
        ev('3', 'task_blocked', 'bot', 'u3'),
      ] as never,
    });

    renderWithProviders(<ActivityFeed />);
    // Individual summaries are folded away; a "consecutive updates" row shows.
    expect(screen.queryByText('u2')).not.toBeInTheDocument();
    expect(screen.getByText(/consecutive updates/i)).toBeInTheDocument();
  });
});

// ── L2 round 3: fanned-out activity feed — partial-load notice ──
describe('ActivityFeed partial-load notice (L2)', () => {
  const PARTIAL_NOTICE = "Some AI employees' data couldn't be loaded this time — showing what did load.";

  it('partial result: renders the events plus one status notice', () => {
    useTasksStore.setState({
      activities: [ev('p1', 'task_created', 'bot', 'arrived event')] as never,
      activitiesPartialError: new Error('one agent failed'),
    });
    renderWithProviders(<ActivityFeed />);
    expect(screen.getByText('arrived event')).toBeInTheDocument();
    expect(screen.getByText(PARTIAL_NOTICE).closest('[role="status"]')).not.toBeNull();
  });

  it('clean result: no notice', () => {
    useTasksStore.setState({
      activities: [ev('c1', 'task_created', 'bot', 'clean event')] as never,
      activitiesPartialError: null,
    });
    renderWithProviders(<ActivityFeed />);
    expect(screen.getByText('clean event')).toBeInTheDocument();
    expect(screen.queryByText(PARTIAL_NOTICE)).toBeNull();
  });
});

describe('ActivityFeed AI service outages', () => {
  it('shows all outage transitions as localized headlines without raw provider details or folding', () => {
    useTasksStore.setState({
      activities: [
        ev('q', 'quota_outage', 'bot', 'secret quota detail'),
        ev('qr', 'quota_outage_recovered', 'bot', 'secret recovered detail'),
        ev('a', 'auth_outage', 'bot', 'secret auth detail'),
        ev('ar', 'auth_outage_recovered', 'bot', 'secret auth recovered detail'),
      ],
      activitiesPartialError: null,
    });
    renderWithProviders(<ActivityFeed />);
    expect(screen.getByText('AI service usage limit reached')).toBeInTheDocument();
    expect(screen.getByText('AI service sign-in is no longer valid')).toBeInTheDocument();
    expect(screen.getAllByText('AI service has recovered')).toHaveLength(2);
    expect(screen.queryByText(/secret/)).not.toBeInTheDocument();
    expect(screen.queryByText(/consecutive updates/i)).not.toBeInTheDocument();
  });
});

describe('ActivityFeed company tool policy events (RM-259)', () => {
  it('renders company_tool_blocked with approval link for admins and company_tool_batch_adopted without folding', () => {
    useAuthStore.setState({
      user: { id: 'admin-1', email: 'admin@example.test', display_name: 'Admin', role: 'admin', status: 'active' },
    });
    useTasksStore.setState({
      activities: [
        ev('b1', 'company_tool_blocked', 'sales-01', 'Local MCP tool "erp_py" was blocked by company tool policy.'),
        ev('b2', 'company_tool_blocked', 'sales-01', 'Local MCP tool "crm_py" was blocked by company tool policy.'),
        ev('b3', 'company_tool_batch_adopted', 'sales-01', 'Batch-approved local MCP tool "erp_py" for 37 AI employees.'),
      ],
      activitiesPartialError: null,
    });
    renderWithProviders(<ActivityFeed />);
    expect(screen.getByText('Local MCP tool "erp_py" was blocked by company tool policy.')).toBeInTheDocument();
    expect(screen.getByText('Batch-approved local MCP tool "erp_py" for 37 AI employees.')).toBeInTheDocument();
    const links = screen.getAllByRole('link', { name: 'Review & approve in Company tools' });
    expect(links).toHaveLength(2);
    expect(links[0]).toHaveAttribute('href', '/manage/tools?tab=tools&review=unmanaged');
    expect(screen.queryByText(/consecutive updates/i)).not.toBeInTheDocument();
  });

  it('hides the admin approval link on company_tool_blocked for non-admin users (P3-2)', () => {
    useAuthStore.setState({
      user: { id: 'emp-1', email: 'emp@example.test', display_name: 'Employee', role: 'employee', status: 'active' },
    });
    useTasksStore.setState({
      activities: [
        ev('b1', 'company_tool_blocked', 'sales-01', 'Local MCP tool "erp_py" was blocked by company tool policy.'),
      ],
      activitiesPartialError: null,
    });
    renderWithProviders(<ActivityFeed />);
    expect(screen.getByText('Local MCP tool "erp_py" was blocked by company tool policy.')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Review & approve in Company tools' })).not.toBeInTheDocument();
  });
});
