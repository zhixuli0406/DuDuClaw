import { describe, expect, it } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';
import en from '@/i18n/en.json';
import zh from '@/i18n/zh-TW.json';
import ja from '@/i18n/ja-JP.json';
import { ImportReportDialog } from '@/components/experts/ImportReportDialog';
import { TeamCreationResult } from './TeamCreationResult';
import type { TeamCreationResult as Result } from '@/lib/team-creation';

function show(result: Result, locale = 'en', messages = en) {
  render(<IntlProvider locale={locale} messages={messages}><MemoryRouter><TeamCreationResult result={result} /></MemoryRouter></IntlProvider>);
}

describe('TemplatesLibrary per-step results', () => {
  it('shows successful employees as links in creation order', () => {
    show({ success: true, steps: [{ agent: 'lead', status: 'created' }, { agent: 'worker', status: 'created' }] });
    expect(screen.getByRole('status')).toHaveTextContent(en['teamCreation.success']);
    expect(screen.getAllByRole('listitem').map((item) => item.textContent)).toEqual(['leadCreated', 'workerCreated']);
    expect(screen.getByRole('link', { name: 'worker' })).toHaveAttribute('href', '/agents/worker');
  });

  it('explains rollback, failure and unstarted steps without linking removed employees', () => {
    show({ success: false, steps: [
      { agent: 'lead', status: 'rolled_back' },
      { agent: 'worker', status: 'failed', error_code: 'binding_failed' },
      { agent: 'later', status: 'skipped' },
    ] });
    expect(screen.getByRole('status')).toHaveTextContent(en['teamCreation.removed']);
    expect(screen.getByText(en['teamCreation.status.rolled_back'])).toBeInTheDocument();
    expect(screen.getByText(en['teamCreation.reason.binding_failed'])).toBeInTheDocument();
    expect(screen.getByText(en['teamCreation.status.skipped'])).toBeInTheDocument();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
  });

  it.each([['en', en], ['zh-TW', zh], ['ja-JP', ja]])('offers cleanup guidance in %s without claiming seats restored', (locale, messages) => {
    show({ success: false, steps: [{ agent: 'remaining', status: 'cleanup_pending', error_code: 'cleanup_failed' }] }, locale, messages);
    expect(screen.getByRole('status')).toHaveTextContent(messages['teamCreation.pending']);
    expect(screen.queryByText(messages['teamCreation.removed'])).not.toBeInTheDocument();
    expect(screen.getByRole('link', { name: messages['teamCreation.openAgents'] })).toHaveAttribute('href', '/agents');
    expect(within(screen.getByRole('listitem')).getByText(messages['teamCreation.reason.cleanup_failed'])).toBeInTheDocument();
  });

  it('gives a readable fallback for unknown failure codes', () => {
    show({ success: false, steps: [{ agent: 'worker', status: 'failed', error_code: 'internal_disk_path' }] });
    expect(screen.getByText(en['teamCreation.reason.unknown'])).toBeInTheDocument();
    expect(screen.queryByText('internal_disk_path')).not.toBeInTheDocument();
  });
  it('uses final rollback steps in pack reports instead of earlier imported items', () => {
    render(<IntlProvider locale="en" messages={en}><MemoryRouter><ImportReportDialog
      open phase="done" busy={false} onClose={() => {}} onConfirm={() => {}}
      failure={{ code: 'import.unknown' }}
      report={{ dry_run: false, meta: {}, counts: { imported: 1, skipped: 0, warning: 0, conflict: 0, ignored: 0 },
        details: { steps: [{ agent: 'removed-worker', status: 'rolled_back' }] },
        items: [{ kind: 'agent', name: 'old-import-line', detail: '', status: 'imported' }],
      }}
    /></MemoryRouter></IntlProvider>);
    expect(screen.getByText('removed-worker')).toBeInTheDocument();
    expect(screen.getByText(en['teamCreation.status.rolled_back'])).toBeInTheDocument();
    expect(screen.queryByText('old-import-line')).not.toBeInTheDocument();
  });

});
