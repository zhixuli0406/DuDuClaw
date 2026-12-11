import { expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import en from '@/i18n/en.json';
import { NativeResumeSettings, type NativeResumeSettingsProps } from './NativeResumeSettings';

function mount(overrides: Partial<NativeResumeSettingsProps> = {}) {
  const onChange = vi.fn();
  render(<IntlProvider locale="en" messages={en}><NativeResumeSettings primary="codex" enabled={false}
    readOnly={false} status={{ enabled: false, supported: true }} onChange={onChange} {...overrides} /></IntlProvider>);
  return onChange;
}

it.each(['codex', 'grok'])('requires acknowledgement to enable %s and cancellation leaves it off', async primary => {
  const onChange = mount({ primary });
  const toggle = screen.getByRole('switch', { name: 'Resume native conversations' });
  await userEvent.click(toggle);
  expect(screen.getByRole('button', { name: 'Enable and save' })).toBeDisabled();
  await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  expect(toggle).not.toBeChecked();
  expect(onChange).not.toHaveBeenCalled();
  await userEvent.click(toggle);
  await userEvent.click(screen.getByRole('checkbox', { name: 'I understand' }));
  await userEvent.click(screen.getByRole('button', { name: 'Enable and save' }));
  expect(onChange).toHaveBeenCalledWith(true);
});

it('disables immediately without asking for acknowledgement', async () => {
  const onChange = mount({ enabled: true });
  await userEvent.click(screen.getByRole('switch', { name: 'Resume native conversations' }));
  expect(onChange).toHaveBeenCalledWith(false);
  expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
});

it('shows unsupported engines as text without a switch', () => {
  mount({ primary: 'claude' });
  expect(screen.queryByRole('switch')).not.toBeInTheDocument();
  expect(screen.getByText(/This engine starts fresh/)).toBeInTheDocument();
});

it('shows non-admins a read-only value', () => {
  mount({ readOnly: true, enabled: true });
  expect(screen.getByText('Enabled')).toBeInTheDocument();
  expect(screen.queryByRole('switch')).not.toBeInTheDocument();
});

it.each([
  { status: { enabled: false, supported: false, unsupported_reason: 'unguarded' }, reason: en['brain.resume.noSandbox'] },
  { status: undefined, reason: en['brain.resume.unavailable'] },
  { status: { enabled: false, supported: false, unsupported_reason: 'protected_mode' }, reason: en['brain.resume.protected'] },
])('disables unavailable or unsandboxed employees: %j', async ({ status, reason }) => {
  const onChange = mount({ status });
  const toggle = screen.getByRole('switch');
  expect(toggle).toBeDisabled();
  expect(screen.getByText(reason)).toBeInTheDocument();
  await userEvent.click(toggle);
  toggle.focus();
  await userEvent.keyboard(' {Enter}');
  expect(onChange).not.toHaveBeenCalled();
  expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
});

it('enables the toggle when inspect says the employee is sandboxed', () => {
  mount({ status: { enabled: false, supported: true } });
  expect(screen.getByRole('switch', { name: 'Resume native conversations' })).toBeEnabled();
});

it('shows the plaintext risk, seven-day rate and at most three readable reasons', () => {
  mount({ status: { enabled: true, supported: true, last_7d: { turns: 10, resumed: 6, top_reasons: [
    { reason: 'instructions_changed', count: 2 }, { reason: 'model_changed', count: 1 },
    { reason: 'history_diverged', count: 1 }, { reason: 'epoch_changed', count: 1 },
  ] } } });
  expect(screen.getByText(/temporarily readable as plain text/)).toBeInTheDocument();
  expect(screen.getByText('Last 7 days: 60% resumed (6 of 10 turns).')).toBeInTheDocument();
  expect(screen.getAllByRole('listitem')).toHaveLength(3);
  expect(screen.getByText('Instructions updated · 2')).toBeInTheDocument();
  expect(screen.queryByText(/instructions_changed/)).not.toBeInTheDocument();
});

it('shows missing statistics separately from an empty seven-day period', () => {
  mount();
  expect(screen.getByText('Conversation resume statistics are unavailable.')).toBeInTheDocument();
  expect(screen.queryByText('No conversations in the last 7 days.')).not.toBeInTheDocument();
});
