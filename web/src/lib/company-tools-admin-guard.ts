import { client } from './ws-client';
import { useAuthStore, type AuthUser } from '@/stores/auth-store';

/**
 * Real-time Admin RBAC beforeSend guard and revocation cache cleaner for
 * company_tools.* RPCs (RM-259 / Second-Time Rule).
 *
 * Never relies on component mount state: reads live auth store state right
 * before sending and again when responses arrive, and flushes all subscribed
 * admin caches / pending-approval lists on 403, admin_required, or role
 * downgrade.
 */

export const COMPANY_TOOLS_ADMIN_METHODS = new Set([
  'company_tools.list',
  'company_tools.scan_unmanaged',
  'company_tools.adopt_batch',
  'company_tools.enable',
  'company_tools.disable',
  'company_tools.assign',
  'company_tools.unassign',
  'company_tools.set_auth_mode',
  'company_tools.reconfirm',
  'company_tools.refresh_tools',
  'company_tools.remove',
  'company_tools.rebuild',
]);

export class AdminAccessRevokedError extends Error {
  readonly code = 'admin_required';
  readonly status = 403;

  constructor(method?: string) {
    super(
      method
        ? `Administrator access is required or has been revoked before ${method}.`
        : 'Administrator access is required or has been revoked.',
    );
    this.name = 'AdminAccessRevokedError';
  }
}

export function isActiveAdmin(user: AuthUser | null | undefined): boolean {
  if (!user || user.role !== 'admin') return false;
  if (user.status && user.status !== 'active') return false;
  return true;
}

export function isAdminRevokedError(err: unknown): boolean {
  if (err instanceof AdminAccessRevokedError) return true;
  if (err && typeof err === 'object') {
    const rec = err as Record<string, unknown>;
    if (rec.status === 403) return true;
    const code = typeof rec.code === 'string' ? rec.code.toLowerCase() : '';
    if (
      code === 'admin_required'
      || code === 'company_tools_admin_required'
      || code === 'forbidden'
      || code === 'unauthorized'
    ) {
      return true;
    }
    const msg = typeof rec.message === 'string' ? rec.message.toLowerCase() : '';
    if (
      msg.includes('admin_required')
      || msg.includes('403')
      || msg.includes('admin only')
      || msg.includes('administrator')
      || msg.includes('forbidden')
    ) {
      return true;
    }
  }
  if (typeof err === 'string') {
    const lower = err.toLowerCase();
    return (
      lower.includes('admin_required')
      || lower.includes('403')
      || lower.includes('admin only')
      || lower.includes('administrator')
      || lower.includes('forbidden')
    );
  }
  return false;
}

type RevocationListener = () => void;
const revocationListeners = new Set<RevocationListener>();

/** Subscribe a view or cache so it clears local admin state on revocation. */
export function subscribeAdminRevocation(listener: RevocationListener): () => void {
  revocationListeners.add(listener);
  return () => {
    revocationListeners.delete(listener);
  };
}

/** Immediately flush every registered admin cache and pending-approval list. */
export function clearCompanyToolsAdminCache(): void {
  for (const listener of revocationListeners) {
    try {
      listener();
    } catch {
      // Isolate individual subscribers during revocation cleanup.
    }
  }
}

// Watch live auth state transitions so role downgrade or logout flushes caches
// even when no RPC is currently in flight. Guard subscribe for unit tests that
// replace auth-store with a lightweight stub.
if (typeof useAuthStore?.subscribe === 'function') {
  useAuthStore.subscribe((state, prev) => {
    if (isActiveAdmin(prev.user) && !isActiveAdmin(state.user)) {
      clearCompanyToolsAdminCache();
    }
  });
}

function readCurrentUser(): AuthUser | null {
  return typeof useAuthStore?.getState === 'function' ? useAuthStore.getState().user : null;
}

/** Synchronous beforeSend check for admin-only company_tools.* RPCs. */
export function beforeSendAdminGuard(method: string): void {
  const user = readCurrentUser();
  if (!isActiveAdmin(user)) {
    clearCompanyToolsAdminCache();
    throw new AdminAccessRevokedError(method);
  }
}

/**
 * Execute an admin-only company_tools.* RPC with real-time beforeSend RBAC
 * enforcement and fail-closed revocation cleanup on 403 / admin_required /
 * mid-flight role downgrade.
 */
export async function callCompanyToolsAdminRpc<T>(
  method: string,
  params: Record<string, unknown> = {},
  timeoutMs = 30000,
): Promise<T> {
  beforeSendAdminGuard(method);
  try {
    const result = await client.call(method, params, false, timeoutMs);
    if (!isActiveAdmin(readCurrentUser())) {
      clearCompanyToolsAdminCache();
      throw new AdminAccessRevokedError(method);
    }
    return result as T;
  } catch (err) {
    if (isAdminRevokedError(err)) {
      clearCompanyToolsAdminCache();
    }
    throw err;
  }
}
