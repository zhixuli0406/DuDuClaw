import { describe, it, expect, vi, beforeEach } from 'vitest';
import { screen } from '@testing-library/react';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useConnectionStore } from '@/stores/connection-store';
import { useAgentsStore } from '@/stores/agents-store';
import { canvasSrcDoc } from '@/lib/canvas-doc';
import { CanvasPage } from './CanvasPage';

vi.mock('@/lib/data-scope', () => ({
  useDataScope: () => 'all',
  useSelectableAgents: () => useAgentsStore.getState().agents,
}));

beforeEach(() => {
  vi.clearAllMocks();
  useConnectionStore.setState({ state: 'disconnected' });
  useAgentsStore.setState({ agents: [] });
  mockWsClient.call.mockResolvedValue({ agents: [] });
  try { localStorage.clear(); } catch { /* jsdom */ }
});

describe('CanvasPage', () => {
  it('renders the canvas page header', () => {
    renderWithProviders(<CanvasPage />);
    expect(screen.getByRole('heading', { name: 'Canvas' })).toBeInTheDocument();
  });

  it('exposes the canvas actions menu', () => {
    renderWithProviders(<CanvasPage />);
    expect(screen.getByRole('button', { name: 'Canvas actions' })).toBeInTheDocument();
  });
});

describe('CanvasPage iframe', () => {
  it.each([true, false])('keeps an empty sandbox with server document=%s', async (hasDocument) => {
    const html = '<div class="ddc-canvas"><h1>週報</h1></div>';
    const document = '<!doctype html><html><head><meta name="server-document"></head><body>週報</body></html>';
    useAgentsStore.setState({ agents: [{ name: 'alpha', display_name: 'Alpha' } as never] });
    useConnectionStore.setState({ state: 'authenticated' });
    mockWsClient.call.mockResolvedValue({
      agent_id: 'alpha',
      canvas: {
        seq: 1, agent_id: 'alpha', title: 'Report', html,
        updated_at: '2026-12-02T00:00:00Z',
        ...(hasDocument ? { document } : {}),
      },
      history: [],
    });
    const { container } = renderWithProviders(<CanvasPage />);
    await screen.findByText('Report');
    const iframe = container.querySelector('iframe');
    expect(iframe).not.toBeNull();
    expect(iframe).toHaveAttribute('sandbox', '');
    expect(iframe).toHaveAttribute('srcdoc', hasDocument ? document : canvasSrcDoc(html));
  });
});
