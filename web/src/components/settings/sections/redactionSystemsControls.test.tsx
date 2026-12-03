import { describe, it, expect, vi, beforeEach } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { RedactionQueryRestore } from './RedactionQueryRestore';

beforeEach(() => {
  vi.clearAllMocks();
  mockWsClient.call.mockResolvedValue({ success: true, applied: true, warning: null });
});

describe('query restore controls', () => {
  it('disables the switch while user message protection is off', () => {
    renderWithProviders(<RedactionQueryRestore kind="db" protection={false} rules={{}} onReload={vi.fn()} />);
    expect(screen.getByRole('switch')).toHaveAttribute('aria-disabled', 'true');
    expect(screen.getByText(/Turn on user message protection first/)).toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });
  it('does not offer restoration on custom tools', () => {
    renderWithProviders(<RedactionQueryRestore kind="custom" protection rules={{}} onReload={vi.fn()} />);
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    expect(screen.getByText(/Not applicable/)).toBeInTheDocument();
  });
  it('saves both database query keys and reloads the applied configuration', async () => {
    const reload = vi.fn().mockResolvedValue({});
    renderWithProviders(<RedactionQueryRestore kind="db" protection rules={{}} onReload={reload} />);
    await userEvent.click(screen.getByRole('switch'));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.update', {
      tool_egress: {
        db_select: { restore_args: 'user_supplied', restore_form: 'original', audit_reveal: false },
        db_query: { restore_args: 'user_supplied', restore_form: 'original', audit_reveal: false },
      },
    }));
    expect(reload).toHaveBeenCalled();
  });
  it('does not claim success when the live reload is refused', async () => {
    mockWsClient.call.mockResolvedValue({ applied: false, warning: 'Not applied' });
    const reload = vi.fn();
    renderWithProviders(<RedactionQueryRestore kind="odoo" protection rules={{}} onReload={reload} />);
    await userEvent.click(screen.getByRole('switch'));
    expect(await screen.findByRole('alert')).toHaveTextContent('could not be confirmed');
    expect(reload).not.toHaveBeenCalled();
  });
});
