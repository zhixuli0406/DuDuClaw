import { useAuthStore } from '@/stores/auth-store';
import { rpcErrorCode, rpcErrorMessage } from '@/lib/rpc-error';

export interface AdminPermissionError {
  code: 'forbidden';
  message: string;
}

/** Reads the live auth store directly (never a stale closure) to verify Admin role. */
export function isCurrentUserAdmin(): boolean {
  const { user } = useAuthStore.getState();
  return user !== null && user.role === 'admin';
}

/** Creates a structured permission-denied error for transport-layer refusal. */
export function createAdminWriteError(method: string): AdminPermissionError {
  return {
    code: 'forbidden',
    message: `Admin privileges required for ${method}`,
  };
}

/**
 * Transport-layer beforeSend gate for Odoo access write RPCs.
 * Re-reads the latest auth store synchronously before dispatching the request.
 */
export function assertAdminBeforeSend(method: string): void {
  if (!isCurrentUserAdmin()) {
    throw createAdminWriteError(method);
  }
}

const PERMISSION_DENIED_CODES = new Set([
  'forbidden',
  'permission_denied',
  'unauthorized',
  'admin_required',
  'admin_only',
  'browser_admin_required',
  'session_revoked',
  'access_denied',
  'login_required',
  'not_authorized',
]);

// Backend localized permission-denied phrases encoded as ASCII Unicode escapes.
const ZH_ADMIN_PERMISSION_PHRASES: readonly string[] = [
  '\u7ba1\u7406\u54e1\u6b0a\u9650',
  '\u8acb\u4ee5\u7ba1\u7406\u54e1\u5e33\u865f\u767b\u5165\u700f\u89bd\u5668\u5f8c\u7ba1\u7406',
  '\u6c92\u6709\u6b0a\u9650',
];

/** Identifies permission-denied responses from either the transport guard or gateway RPCs. */
export function isPermissionDeniedError(err: unknown): boolean {
  const code = rpcErrorCode(err)?.toLowerCase();
  if (code && PERMISSION_DENIED_CODES.has(code)) return true;
  if (err && typeof err === 'object' && 'status' in err) {
    const status = (err as { status?: unknown }).status;
    if (status === 401 || status === 403) return true;
  }
  const rawMsg = rpcErrorMessage(err) ?? '';
  if (ZH_ADMIN_PERMISSION_PHRASES.some((phrase) => rawMsg.includes(phrase))) {
    return true;
  }
  const msg = rawMsg.toLowerCase();
  return msg.includes('forbidden')
    || msg.includes('permission denied')
    || msg.includes('admin privileges required')
    || msg.includes('admin only')
    || msg.includes('unauthorized');
}
