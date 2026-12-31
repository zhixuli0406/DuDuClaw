import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { api } from './api';
import {
  AdminAccessRevokedError,
  isAdminRevokedError,
  subscribeAdminRevocation,
} from './company-tools-admin-guard';

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({
    user: {
      id: 'admin-1',
      email: 'admin@example.test',
      display_name: 'Admin',
      role: 'admin',
      status: 'active',
    },
  });
});

describe('company-tools real-time Admin RBAC beforeSend guard', () => {
  it.each(['employee', 'manager'] as const)(
    'blocks %s from calling admin RPCs before ws send and flushes caches',
    async (role) => {
      const flushed = vi.fn();
      const unsub = subscribeAdminRevocation(flushed);
      useAuthStore.setState({
        user: {
          id: 'user-1',
          email: 'u@example.test',
          display_name: 'User',
          role,
          status: 'active',
        },
      });
      flushed.mockClear();

      await expect(api.companyTools.scanUnmanaged()).rejects.toBeInstanceOf(AdminAccessRevokedError);
      await expect(
        api.companyTools.adoptBatch({
          server: 'erp_py',
          confirmed: true,
          mode: 'adopt_exact',
          targets: [{ agent_id: 'sales-01', raw_entry_sha256: 'a'.repeat(64) }],
        }),
      ).rejects.toBeInstanceOf(AdminAccessRevokedError);

      expect(mockWsClient.call).not.toHaveBeenCalled();
      expect(flushed).toHaveBeenCalledTimes(2);
      unsub();
    },
  );

  it('blocks a disabled admin account before sending', async () => {
    useAuthStore.setState({
      user: {
        id: 'admin-disabled',
        email: 'admin@example.test',
        display_name: 'Admin',
        role: 'admin',
        status: 'disabled',
      },
    });
    await expect(api.companyTools.enable({ server: 'erp_py', kind: 'stdio' })).rejects.toBeInstanceOf(
      AdminAccessRevokedError,
    );
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('flushes caches immediately when auth store role downgrades from admin', () => {
    const flushed = vi.fn();
    const unsub = subscribeAdminRevocation(flushed);

    useAuthStore.setState({
      user: {
        id: 'admin-1',
        email: 'admin@example.test',
        display_name: 'Admin',
        role: 'manager',
        status: 'active',
      },
    });

    expect(flushed).toHaveBeenCalledTimes(1);
    unsub();
  });

  it.each([
    { status: 403, message: 'Forbidden' },
    { code: 'admin_required', message: 'Admin only' },
    new Error('RPC failed: admin_required'),
  ])('flushes caches when gateway rejects with revocation error %o', async (err) => {
    const flushed = vi.fn();
    const unsub = subscribeAdminRevocation(flushed);
    mockWsClient.call.mockRejectedValueOnce(err);

    await expect(api.companyTools.scanUnmanaged()).rejects.toBe(err);
    expect(isAdminRevokedError(err)).toBe(true);
    expect(flushed).toHaveBeenCalledTimes(1);
    unsub();
  });

  it('rejects and flushes if role is downgraded while an admin RPC is in flight', async () => {
    const flushed = vi.fn();
    const unsub = subscribeAdminRevocation(flushed);
    let resolveRpc!: (value: unknown) => void;
    mockWsClient.call.mockReturnValueOnce(
      new Promise((resolve) => {
        resolveRpc = resolve;
      }),
    );

    const pending = api.companyTools.scanUnmanaged();
    useAuthStore.setState({
      user: {
        id: 'admin-1',
        email: 'admin@example.test',
        display_name: 'Admin',
        role: 'employee',
        status: 'active',
      },
    });
    resolveRpc({ registry_state: 'ok', summary: { blocked_instances: 1, affected_agents: 1, distinct_servers: 1 }, groups: [], unreadable_files: [] });

    await expect(pending).rejects.toBeInstanceOf(AdminAccessRevokedError);
    expect(flushed).toHaveBeenCalled();
    unsub();
  });
});
