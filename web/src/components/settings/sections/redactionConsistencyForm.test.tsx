import { useState } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { FieldRuleFormPanel } from './RedactionFieldRuleForm';
import { emptyFieldRuleForm, fieldRuleToFormState, formStateToRuleInput } from './redactionFieldRules';
import type { RedactionFieldRule } from '@/lib/api';

function Form({ category = 'DB_FIELD', known = true, isNew = true }) {
  const [form, setForm] = useState({ ...emptyFieldRuleForm(), category });
  return <FieldRuleFormPanel form={form} onChange={setForm} isNew={isNew}
    consistency={known ? { categories: ['TW_MOBILE'], scope: 'employee' } : null}
    onCancel={vi.fn()} onSave={vi.fn()} saving={false} saveError={null} dataSources={[]}
    dbSourceNames={new Set()} dbSources={[]} />;
}
beforeEach(() => useAuthStore.setState({ user: { role: 'admin' } as never }));
describe('redactionConsistency field form', () => {
  it('uses saved category defaults on selection and keeps the switch editable', async () => {
    const user = userEvent.setup();
    renderWithProviders(<Form />);
    await user.click(screen.getByRole('combobox', { name: 'Data category' }));
    await user.click(await screen.findByRole('option', { name: 'Mobile number' }));
    expect(await screen.findByRole('switch', { name: 'Consistent across conversations' })).toBeChecked();
    expect(screen.getByText(/Uses normalized matching/)).toBeInTheDocument();
    await user.click(screen.getByRole('combobox', { name: 'Data category' }));
    await user.click(await screen.findByRole('option', { name: 'Email' }));
    expect(await screen.findByRole('switch', { name: 'Consistent across conversations' })).not.toBeChecked();
    await user.click(screen.getByRole('switch', { name: 'Consistent across conversations' }));
    expect(screen.getByRole('switch', { name: 'Consistent across conversations' })).toBeChecked();
  }, 15000);
  it('keeps custom category defaults on and disables unknown built-in defaults', () => {
    const view = renderWithProviders(<Form known={false} />);
    expect(screen.getByRole('switch', { name: 'Consistent across conversations' })).toBeChecked();
    view.unmount();
    renderWithProviders(<Form known={false} category="TW_MOBILE" />);
    expect(screen.getByRole('switch', { name: 'Consistent across conversations' })).toHaveAttribute('aria-disabled', 'true');
    expect(screen.getByRole('status')).toHaveTextContent('default is unknown');
  });
  it('does not expose the consistency control to non-admins', () => {
    useAuthStore.setState({ user: { role: 'employee' } as never });
    renderWithProviders(<Form />);
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
  });
  it('preserves existing explicit stability when editing and writes both switch states', () => {
    const rule: RedactionFieldRule = { id: 'phone', kind: 'db_field', category: 'TW_MOBILE', priority: 50, cross_session_stable: false, restore_scope: { kind: 'owner' }, connector: 'odoo', fields: ['res.partner.mobile'] };
    const form = fieldRuleToFormState(rule);
    expect(form.crossSessionStable).toBe(false);
    expect(formStateToRuleInput(form).cross_session_stable).toBe(false);
    expect(formStateToRuleInput({ ...form, crossSessionStable: true }).cross_session_stable).toBe(true);
  });
});
