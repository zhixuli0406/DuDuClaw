import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { RedactionLeakTestCard } from './RedactionLeakTestCard';
import en from '@/i18n/en.json';
import zhTW from '@/i18n/zh-TW.json';
import jaJP from '@/i18n/ja-JP.json';

const stepUp = vi.hoisted(() => ({ ensure: vi.fn(), invalidate: vi.fn() }));
vi.mock('@/components/step-up/useAdminStepUp', () => ({ useAdminStepUp: () => ({ ...stepUp, dialog: null }) }));
const proof = Array(32).fill(7);
const summary = { schema_version: 1, passed: true, requests: 2, mappings: 3,
  checks: { canaries_absent: true, originals_absent: true, residuals_absent: true, reply_restored: true } };

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { role: 'admin' } as never });
  stepUp.ensure.mockResolvedValue(proof);
  mockWsClient.call.mockResolvedValue(summary);
});

async function fill() {
  await userEvent.type(screen.getByRole('textbox', { name: 'Employee ID' }), 'hr-a');
  await userEvent.type(screen.getByRole('textbox', { name: 'Arguments' }), 'source=crm\ntable=customers');
  await userEvent.type(screen.getByRole('textbox', { name: 'User text (optional)' }), 'PRIVATE-USER-TEXT');
}

describe('gateway leak test', () => {
  it.each(['employee', 'manager', undefined])('hides the control for %s', (role) => {
    useAuthStore.setState({ user: role ? { role } as never : null });
    renderWithProviders(<RedactionLeakTestCard />);
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('confirms the exact input and gets step-up before running', async () => {
    renderWithProviders(<RedactionLeakTestCard />);
    expect(screen.getByRole('button', { name: 'Run leak test' })).toBeDisabled();
    await fill();
    await userEvent.click(screen.getByRole('button', { name: 'Run leak test' }));
    expect(mockWsClient.call).not.toHaveBeenCalled();
    expect(screen.getByRole('dialog')).toHaveTextContent('PRIVATE-USER-TEXT');
    expect(screen.getByRole('dialog')).toHaveTextContent('source=crm');
    await userEvent.click(screen.getByRole('button', { name: 'Continue to verify identity' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.leak_test.run', {
      agent: 'hr-a', tool: 'db_select', args: ['source=crm', 'table=customers'],
      user_text: 'PRIVATE-USER-TEXT', keep: false, step_up_csrf: proof,
    }, false, 135000));
    expect(stepUp.ensure).toHaveBeenCalledTimes(1);
    expect(await screen.findByRole('status')).toHaveTextContent('All checks passed.');
    expect(screen.getByRole('status')).not.toHaveTextContent('PRIVATE-USER-TEXT');
  });

  it('does not run when identity verification is cancelled', async () => {
    stepUp.ensure.mockResolvedValue(null);
    renderWithProviders(<RedactionLeakTestCard />);
    await fill();
    await userEvent.click(screen.getByRole('button', { name: 'Run leak test' }));
    await userEvent.click(screen.getByRole('button', { name: 'Continue to verify identity' }));
    await waitFor(() => expect(stepUp.ensure).toHaveBeenCalled());
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('does not request step-up when the input confirmation is cancelled', async () => {
    renderWithProviders(<RedactionLeakTestCard />);
    await fill();
    await userEvent.click(screen.getByRole('button', { name: 'Run leak test' }));
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(stepUp.ensure).not.toHaveBeenCalled();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('rejects duplicate argument keys before confirmation', async () => {
    renderWithProviders(<RedactionLeakTestCard />);
    await fill();
    await userEvent.type(screen.getByRole('textbox', { name: 'Arguments' }), '\nsource=other');
    expect(screen.getByRole('button', { name: 'Run leak test' })).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('passes keep only as a boolean and renders failed checks without input text', async () => {
    mockWsClient.call.mockResolvedValue({ ...summary, passed: false,
      checks: { ...summary.checks, originals_absent: false } });
    renderWithProviders(<RedactionLeakTestCard />);
    await fill();
    await userEvent.click(screen.getByRole('switch'));
    await userEvent.click(screen.getByRole('button', { name: 'Run leak test' }));
    await userEvent.click(screen.getByRole('button', { name: 'Continue to verify identity' }));
    expect(await screen.findByRole('status')).toHaveTextContent('One or more checks did not pass.');
    expect(screen.getByRole('status')).not.toHaveTextContent('PRIVATE-USER-TEXT');
    expect(mockWsClient.call).toHaveBeenCalledWith('redaction.leak_test.run',
      expect.objectContaining({ keep: true }), false, 135000);
    expect(mockWsClient.call.mock.calls[0][1]).not.toHaveProperty('out');
  });

  it('disables repeat runs and hides server diagnostics', async () => {
    let reject!: (error: Error) => void;
    mockWsClient.call.mockImplementation(() => new Promise((_, fail) => { reject = fail; }));
    renderWithProviders(<RedactionLeakTestCard />);
    await fill();
    await userEvent.click(screen.getByRole('button', { name: 'Run leak test' }));
    await userEvent.click(screen.getByRole('button', { name: 'Continue to verify identity' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledTimes(1));
    expect(screen.getByRole('button', { name: 'Running…' })).toBeDisabled();
    expect(screen.getByRole('textbox', { name: 'Employee ID' })).toBeDisabled();
    reject(new Error('PRIVATE-SERVER-DIAGNOSTIC'));
    expect(await screen.findByRole('alert')).toHaveTextContent('Test could not complete.');
    expect(screen.queryByText('PRIVATE-SERVER-DIAGNOSTIC')).not.toBeInTheDocument();
    expect(stepUp.invalidate).toHaveBeenCalled();
  });

  it('has every leak-test message in all supported locales', () => {
    const keys = Object.keys(en).filter((key) => key.startsWith('redaction.leakTest.'));
    for (const messages of [zhTW, jaJP]) {
      for (const key of keys) expect((messages as Record<string, string>)[key]).toBeTruthy();
    }
  });
});
