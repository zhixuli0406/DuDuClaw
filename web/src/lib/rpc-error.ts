/** RPC rejections preserve the server's error object (or legacy string). */
export function rpcErrorCode(error: unknown): string | undefined {
  if (!error || typeof error !== 'object') return undefined;
  const value = error as { code?: unknown; data?: { code?: unknown } };
  if (typeof value.data?.code === 'string') return value.data.code;
  return typeof value.code === 'string' ? value.code : undefined;
}
export function rpcErrorMessage(error: unknown): string | undefined {
  if (typeof error === 'string') return error;
  if (error && typeof error === 'object' && 'message' in error && typeof error.message === 'string') return error.message;
  return undefined;
}
