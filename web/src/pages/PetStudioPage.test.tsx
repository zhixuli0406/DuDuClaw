import { describe, it, expect, afterEach, vi } from 'vitest';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { SidebarProvider } from '@/components/mds';
import { PetStudioPage } from './PetStudioPage';

const renderPage = () =>
  renderWithProviders(
    <SidebarProvider>
      <PetStudioPage />
    </SidebarProvider>
  );

describe('PetStudioPage', () => {
  afterEach(() => {
    // Clean up any injected Tauri global between tests.
    delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
    vi.restoreAllMocks();
  });

  function desktopModels(status: Record<string, boolean>, fail = false) {
    const invoke = vi.fn(async (cmd: string, args?: { variant?: string }) => {
      if (cmd === 'pet_list') return [];
      if (cmd === 'pet_model_status') return { ...status };
      if (cmd === 'pet_model_download') {
        if (fail) throw new Error('runtime verification failed');
        status.runtimeReady = true;
        status[args?.variant === 'silueta' ? 'siluetaPresent' : 'birefnetPresent'] = true;
      }
      return null;
    });
    (window as unknown as { __TAURI__?: unknown }).__TAURI__ = { core: { invoke } };
    renderPage();
    return invoke;
  }

  it('does not start downloads until a model is chosen on a clean desktop', async () => {
    const invoke = desktopModels({ runtimeSupported: true, runtimeReady: false });
    const button = await screen.findByRole('button', { name: 'Download BiRefNet' });
    expect(screen.getByText(/also downloads ONNX Runtime/)).toBeInTheDocument();
    expect(invoke.mock.calls.some(([cmd]) => cmd === 'pet_model_download')).toBe(false);
    fireEvent.click(button);
    await waitFor(() => expect(button).not.toBeInTheDocument());
    expect(invoke).toHaveBeenCalledWith('pet_model_download', { variant: 'birefnet' });
  });

  it.each(['birefnet', 'silueta'])('repairs a missing runtime using the existing %s model', async (variant) => {
    const invoke = desktopModels({ runtimeSupported: true, runtimeReady: false, [variant + 'Present']: true });
    const button = await screen.findByRole('button', { name: 'Repair background removal' });
    expect(screen.queryByText('Download BiRefNet')).not.toBeInTheDocument();
    fireEvent.click(button);
    fireEvent.click(button);
    await waitFor(() => expect(button).not.toBeInTheDocument());
    expect(invoke.mock.calls.filter(([cmd]) => cmd === 'pet_model_download')).toEqual([
      ['pet_model_download', { variant }],
    ]);
  });

  it('keeps the repair action after a failed installation', async () => {
    const invoke = desktopModels({ runtimeSupported: true, runtimeReady: false, siluetaPresent: true }, true);
    const button = await screen.findByRole('button', { name: 'Repair background removal' });
    fireEvent.click(button);
    await waitFor(() => expect(invoke.mock.calls.filter(([cmd]) => cmd === 'pet_model_status')).toHaveLength(2));
    expect(button).toBeEnabled();
  });

  it('explains the transparent PNG option on an unsupported platform without offering downloads', async () => {
    const invoke = desktopModels({ runtimeSupported: false, runtimeReady: false });
    expect(await screen.findByText(/Local background removal is unavailable/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Download |Repair background/ })).not.toBeInTheDocument();
    expect(invoke.mock.calls.some(([cmd]) => cmd === 'pet_model_download')).toBe(false);
  });

  it('shows the desktop-only empty state outside the Tauri shell', () => {
    renderPage();
    expect(screen.getByText('Desktop app only')).toBeInTheDocument();
    // The creation card must NOT render in a plain browser.
    expect(screen.queryByText('Create a pet')).not.toBeInTheDocument();
  });

  it('renders the studio when running inside Tauri', async () => {
    const invoke = vi.fn(async (cmd: string) => {
      if (cmd === 'pet_list') return [];
      if (cmd === 'pet_model_status')
        return {
          birefnetPresent: true,
          siluetaPresent: false,
          birefnetUrl: 'https://example/b',
          siluetaUrl: 'https://example/s',
        };
      return null;
    });
    (window as unknown as { __TAURI__?: unknown }).__TAURI__ = { core: { invoke } };

    renderPage();
    // The upload/generate card renders in the desktop shell.
    expect(await screen.findByText('Create a pet')).toBeInTheDocument();
    // pet_list + pet_model_status are queried on mount.
    expect(invoke).toHaveBeenCalledWith('pet_list', undefined);
    expect(invoke).toHaveBeenCalledWith('pet_model_status', undefined);
  });
});

it('distinguishes a hidden mascot from the visible built-in cat', async () => {
  let visible = false;
  const invoke = vi.fn(async (cmd: string, args?: { builtin?: boolean }) => {
    if (cmd === 'pet_list') return [];
    if (cmd === 'pet_is_visible') return visible;
    if (cmd === 'pet_activate') visible = args?.builtin === true;
    return null;
  });
  vi.stubGlobal('__TAURI__', { core: { invoke } });
  try {
    renderPage();
    const show = await screen.findByRole('button', { name: 'Put on desktop' });
    expect(screen.queryByText('On desktop')).toBeNull();
    fireEvent.click(show);
    await waitFor(() => expect(invoke).toHaveBeenCalledWith('pet_activate', { slug: null, builtin: true }));
    expect(await screen.findByText('On desktop')).toBeInTheDocument();
  } finally {
    vi.unstubAllGlobals();
  }
});
