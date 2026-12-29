/**
 * Zero-Exposure download capture, fail-closed Google OAuth Client JSON
 * validation, deep secret redaction, and guaranteed temporary file wiping.
 *
 * Security invariants:
 * - Strict filename whitelist (`client_secret_*.json`).
 * - Hard 64 KiB file size ceiling checked before reading.
 * - `lstat`-based symlink rejection: symlinks are never followed, read, or overwritten.
 * - `client_secret` is never included in errors, logs, or emitted events.
 * - Temporary credential files are overwritten and unlinked in `finally` on
 *   both success and failure paths.
 */

import type { ValidatedGoogleClientPayload } from './types';

export const MAX_CLIENT_SECRET_FILE_BYTES = 64 * 1024;
export const CLIENT_SECRET_FILENAME_RE = /^client_secret_[A-Za-z0-9._-]{1,180}\.json$/;

export const ALLOWED_GOOGLE_AUTH_URIS = [
  'https://accounts.google.com/o/oauth2/auth',
  'https://accounts.google.com/o/oauth2/v2/auth',
] as const;

export const ALLOWED_GOOGLE_TOKEN_URI = 'https://oauth2.googleapis.com/token' as const;

const GOCSPX_TOKEN_RE = /GOCSPX-[A-Za-z0-9_-]+/g;
const JSON_CLIENT_SECRET_RE = /("client_secret"\s*:\s*")([^"]*)(")/gi;
const QUERY_CLIENT_SECRET_RE = /(client_secret=)([^\s&"']+)/gi;

export type ZeroExposureErrorCode =
  | 'INVALID_FILENAME'
  | 'SYMLINK_REJECTED'
  | 'NOT_REGULAR_FILE'
  | 'INSECURE_DIRECTORY'
  | 'FILE_TOO_LARGE'
  | 'CONTROL_CHARS_REJECTED'
  | 'INVALID_JSON'
  | 'SERVICE_ACCOUNT_NOT_SUPPORTED'
  | 'UNSUPPORTED_CLIENT_TYPE'
  | 'INVALID_CLIENT_ID'
  | 'INVALID_CLIENT_SECRET'
  | 'INVALID_OAUTH_ENDPOINT'
  | 'MISSING_REDIRECT_URIS'
  | 'DOWNLOAD_TIMEOUT'
  | 'ZERO_EXPOSURE_VIOLATION';

export class ZeroExposureError extends Error {
  readonly code: ZeroExposureErrorCode;
  readonly details?: Readonly<Record<string, unknown>>;

  constructor(
    code: ZeroExposureErrorCode,
    message: string,
    details?: Readonly<Record<string, unknown>>,
    knownSecrets?: readonly string[],
  ) {
    super(redactSecretText(message, knownSecrets));
    this.name = 'ZeroExposureError';
    this.code = code;
    this.details = details
      ? (redactSecretPayload(details, knownSecrets) as Readonly<Record<string, unknown>>)
      : undefined;
  }
}

export function isWhitelistedClientSecretFilename(filename: string): boolean {
  if (!filename || filename.includes('/') || filename.includes('\\') || filename.includes('..') || filename.includes('\0')) {
    return false;
  }
  return CLIENT_SECRET_FILENAME_RE.test(filename);
}

export function maskSecretLast4(secret: string): string {
  const trimmed = secret.trim();
  if (trimmed.length <= 4) {
    return '****';
  }
  return `****${trimmed.slice(-4)}`;
}

export function redactSecretText(
  input: string,
  knownSecrets?: readonly string[],
): string {
  let out = input;
  if (knownSecrets) {
    for (const secret of knownSecrets) {
      if (secret && secret.length >= 4) {
        out = out.split(secret).join('[REDACTED_CLIENT_SECRET]');
      }
    }
  }
  out = out.replace(GOCSPX_TOKEN_RE, '[REDACTED_CLIENT_SECRET]');
  out = out.replace(JSON_CLIENT_SECRET_RE, '$1[REDACTED_CLIENT_SECRET]$3');
  out = out.replace(QUERY_CLIENT_SECRET_RE, '$1[REDACTED_CLIENT_SECRET]');
  return out;
}

const SENSITIVE_KEY_RE = /^(client_?secret|secret|raw_?json|credentials_?json|private_?key)$/i;

export function redactSecretPayload<T = unknown>(
  value: T,
  knownSecrets?: readonly string[],
  seen: WeakSet<object> = new WeakSet(),
): unknown {
  if (typeof value === 'string') {
    return redactSecretText(value, knownSecrets);
  }
  if (value === null || value === undefined || typeof value !== 'object') {
    return value;
  }
  if (value instanceof Uint8Array) {
    return `[REDACTED_BYTES:${value.byteLength}]`;
  }
  if (value instanceof Error) {
    const out: Record<string, unknown> = {
      name: value.name,
      message: redactSecretText(value.message, knownSecrets),
    };
    if ('code' in value && typeof (value as { code?: unknown }).code === 'string') {
      out.code = (value as { code: string }).code;
    }
    if (value.stack) {
      out.stack = redactSecretText(value.stack, knownSecrets);
    }
    return out;
  }
  if (seen.has(value)) {
    return '[Circular]';
  }
  seen.add(value);

  if (Array.isArray(value)) {
    return value.map((item) => redactSecretPayload(item, knownSecrets, seen));
  }

  const record = value as Record<string, unknown>;
  const sanitized: Record<string, unknown> = {};
  for (const [key, entry] of Object.entries(record)) {
    if (SENSITIVE_KEY_RE.test(key)) {
      sanitized[key] = '[REDACTED_CLIENT_SECRET]';
    } else {
      sanitized[key] = redactSecretPayload(entry, knownSecrets, seen);
    }
  }
  return sanitized;
}

function hasForbiddenControlChars(text: string): boolean {
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    // Allow standard whitespace (\t, \n, \r) in formatted JSON.
    if (code === 0x09 || code === 0x0a || code === 0x0d) continue;
    if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

function hasAnyControlOrWhitespace(text: string): boolean {
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code <= 0x20 || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

export interface ValidateClientJsonOptions {
  readonly allowInstalledClient?: boolean;
}

export function validateGoogleClientJson(
  rawBytes: Uint8Array,
  expectedRedirectUris: readonly string[],
  options?: ValidateClientJsonOptions,
): ValidatedGoogleClientPayload {
  if (rawBytes.byteLength === 0 || rawBytes.byteLength > MAX_CLIENT_SECRET_FILE_BYTES) {
    throw new ZeroExposureError(
      'FILE_TOO_LARGE',
      `OAuth client JSON size must be between 1 and ${MAX_CLIENT_SECRET_FILE_BYTES} bytes.`,
      { byteLength: rawBytes.byteLength },
    );
  }

  let decoded: string;
  try {
    decoded = new TextDecoder('utf-8', { fatal: true }).decode(rawBytes);
  } catch {
    throw new ZeroExposureError('INVALID_JSON', 'OAuth client JSON is not valid UTF-8.');
  }

  if (hasForbiddenControlChars(decoded)) {
    throw new ZeroExposureError(
      'CONTROL_CHARS_REJECTED',
      'OAuth client JSON contains forbidden control characters.',
    );
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(decoded);
  } catch {
    throw new ZeroExposureError('INVALID_JSON', 'OAuth client file is not valid JSON.');
  }

  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new ZeroExposureError('INVALID_JSON', 'OAuth client JSON root must be an object.');
  }

  const root = parsed as Record<string, unknown>;
  if (root.type === 'service_account') {
    throw new ZeroExposureError(
      'SERVICE_ACCOUNT_NOT_SUPPORTED',
      'Service account keys are not accepted in OAuth Client JSON import.',
    );
  }

  const keys = Object.keys(root);
  if (keys.length !== 1 || (keys[0] !== 'web' && keys[0] !== 'installed')) {
    throw new ZeroExposureError(
      'UNSUPPORTED_CLIENT_TYPE',
      'OAuth client JSON must contain a single top-level "web" or "installed" object.',
    );
  }

  const clientType = keys[0];
  if (clientType === 'installed' && !options?.allowInstalledClient) {
    throw new ZeroExposureError(
      'UNSUPPORTED_CLIENT_TYPE',
      'Expected a "web" OAuth client JSON; "installed" client type is not allowed for this flow.',
    );
  }

  const inner = root[clientType];
  if (!inner || typeof inner !== 'object' || Array.isArray(inner)) {
    throw new ZeroExposureError('INVALID_JSON', `OAuth client "${clientType}" section must be an object.`);
  }
  const obj = inner as Record<string, unknown>;

  const rawSecret = typeof obj.client_secret === 'string' ? obj.client_secret : '';
  const knownSecrets = rawSecret ? [rawSecret] : undefined;

  const clientId = typeof obj.client_id === 'string' ? obj.client_id : '';
  if (
    !clientId ||
    hasAnyControlOrWhitespace(clientId) ||
    !clientId.endsWith('.apps.googleusercontent.com')
  ) {
    throw new ZeroExposureError(
      'INVALID_CLIENT_ID',
      'OAuth client_id must be a valid *.apps.googleusercontent.com identifier.',
      undefined,
      knownSecrets,
    );
  }

  if (!rawSecret || hasAnyControlOrWhitespace(rawSecret)) {
    throw new ZeroExposureError(
      'INVALID_CLIENT_SECRET',
      'OAuth client_secret must be non-empty and free of whitespace or control characters.',
      undefined,
      knownSecrets,
    );
  }

  const authUri = typeof obj.auth_uri === 'string' ? obj.auth_uri : '';
  if (!(ALLOWED_GOOGLE_AUTH_URIS as readonly string[]).includes(authUri)) {
    throw new ZeroExposureError(
      'INVALID_OAUTH_ENDPOINT',
      'OAuth auth_uri is not an allowed Google authorization endpoint.',
      { authUri },
      knownSecrets,
    );
  }

  const tokenUri = typeof obj.token_uri === 'string' ? obj.token_uri : '';
  if (tokenUri !== ALLOWED_GOOGLE_TOKEN_URI) {
    throw new ZeroExposureError(
      'INVALID_OAUTH_ENDPOINT',
      'OAuth token_uri is not the official Google token endpoint.',
      { tokenUri },
      knownSecrets,
    );
  }

  const redirectUrisRaw = obj.redirect_uris;
  if (!Array.isArray(redirectUrisRaw) || !redirectUrisRaw.every((v) => typeof v === 'string')) {
    throw new ZeroExposureError(
      'MISSING_REDIRECT_URIS',
      'OAuth client JSON must provide a string array for redirect_uris.',
      undefined,
      knownSecrets,
    );
  }

  const redirectUris = redirectUrisRaw as string[];
  const missingRedirectUris = expectedRedirectUris.filter((uri) => !redirectUris.includes(uri));
  if (missingRedirectUris.length > 0) {
    throw new ZeroExposureError(
      'MISSING_REDIRECT_URIS',
      `OAuth client JSON is missing ${missingRedirectUris.length} required redirect URI(s).`,
      { missingRedirectUris },
      knownSecrets,
    );
  }

  const projectId = typeof obj.project_id === 'string' ? obj.project_id : undefined;

  return {
    clientType,
    clientId,
    clientSecret: rawSecret,
    projectId,
    authUri,
    tokenUri,
    redirectUris: [...redirectUris],
  };
}

export interface FileStatResult {
  readonly isFile: boolean;
  readonly isDirectory: boolean;
  readonly isSymbolicLink: boolean;
  readonly size: number;
  readonly mode?: number;
}

export interface CaptureFileSystemPort {
  joinPath(dir: string, filename: string): string;
  readdir(dir: string): Promise<readonly string[]>;
  lstat(targetPath: string): Promise<FileStatResult>;
  readFile(filePath: string): Promise<Uint8Array>;
  secureOverwriteAndUnlink(filePath: string): Promise<void>;
}

export interface CaptureAndWipeOptions<TResult> {
  readonly fs: CaptureFileSystemPort;
  readonly isolatedDownloadDir: string;
  readonly expectedRedirectUris: readonly string[];
  readonly allowInstalledClient?: boolean;
  readonly pollIntervalMs?: number;
  readonly timeoutMs?: number;
  readonly signal?: AbortSignal;
  readonly enforceDirMode0700?: boolean;
  readonly onValidated: (
    payload: ValidatedGoogleClientPayload,
    registerSecretForRedaction: (secret: string) => void,
  ) => Promise<TResult>;
  readonly onSecretObserved?: (secret: string) => void;
}

export interface CaptureAndWipeOutcome<TResult> {
  readonly filename: string;
  readonly wiped: boolean;
  readonly result: TResult;
}

function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(new Error('Capture cancelled by AbortSignal.'));
      return;
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      reject(new Error('Capture cancelled by AbortSignal.'));
    };
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

/**
 * Intercepts a downloaded `client_secret_*.json` from an isolated `0700`
 * download directory, validates it fail-closed without exposing its secret,
 * hands it to `onValidated` (e.g. encrypted Gateway upload), and ALWAYS wipes
 * and unlinks the temporary file in `finally`.
 */
export async function captureAndWipeClientSecretFile<TResult>(
  options: CaptureAndWipeOptions<TResult>,
): Promise<CaptureAndWipeOutcome<TResult>> {
  const {
    fs,
    isolatedDownloadDir,
    expectedRedirectUris,
    allowInstalledClient = false,
    pollIntervalMs = 25,
    timeoutMs = 15_000,
    signal,
    enforceDirMode0700 = true,
    onValidated,
    onSecretObserved,
  } = options;

  // Verify the download directory itself is not a symlink and enforces 0700 permissions.
  const dirStat = await fs.lstat(isolatedDownloadDir);
  if (dirStat.isSymbolicLink || !dirStat.isDirectory) {
    throw new ZeroExposureError(
      'INSECURE_DIRECTORY',
      'Isolated download directory must be a non-symlink directory.',
    );
  }
  if (enforceDirMode0700 && typeof dirStat.mode === 'number') {
    const perms = dirStat.mode & 0o777;
    if (perms !== 0o700) {
      throw new ZeroExposureError(
        'INSECURE_DIRECTORY',
        `Isolated download directory must have 0700 permissions (got 0${perms.toString(8)}).`,
      );
    }
  }

  const deadline = Date.now() + timeoutMs;
  let matchedFilename: string | null = null;
  let candidatePath: string | null = null;

  while (Date.now() <= deadline) {
    if (signal?.aborted) {
      throw new Error('Download capture cancelled.');
    }
    const entries = await fs.readdir(isolatedDownloadDir);
    const whitelisted = entries.filter((name) => isWhitelistedClientSecretFilename(name)).sort();
    if (whitelisted.length > 0) {
      matchedFilename = whitelisted[0];
      candidatePath = fs.joinPath(isolatedDownloadDir, matchedFilename);
      break;
    }
    if (Date.now() >= deadline) {
      break;
    }
    await sleep(pollIntervalMs, signal);
  }

  if (!matchedFilename || !candidatePath) {
    throw new ZeroExposureError(
      'DOWNLOAD_TIMEOUT',
      'Timed out waiting for downloaded client_secret_*.json in isolated directory.',
    );
  }

  // Inspect with lstat BEFORE reading or wiping so symlinks are never followed or overwritten.
  const fileStat = await fs.lstat(candidatePath);
  if (fileStat.isSymbolicLink) {
    throw new ZeroExposureError(
      'SYMLINK_REJECTED',
      'Refusing to read symbolic link in isolated download directory.',
      { filename: matchedFilename },
    );
  }
  if (!fileStat.isFile) {
    throw new ZeroExposureError(
      'NOT_REGULAR_FILE',
      'Refusing to read non-regular file in isolated download directory.',
      { filename: matchedFilename },
    );
  }

  let rawBytes: Uint8Array | null = null;
  const observedSecrets: string[] = [];
  const registerSecret = (secret: string) => {
    if (secret && !observedSecrets.includes(secret)) {
      observedSecrets.push(secret);
      onSecretObserved?.(secret);
    }
  };

  try {
    if (fileStat.size === 0 || fileStat.size > MAX_CLIENT_SECRET_FILE_BYTES) {
      throw new ZeroExposureError(
        'FILE_TOO_LARGE',
        `Downloaded file exceeds ${MAX_CLIENT_SECRET_FILE_BYTES} bytes or is empty.`,
        { size: fileStat.size },
      );
    }

    rawBytes = await fs.readFile(candidatePath);
    const validated = validateGoogleClientJson(rawBytes, expectedRedirectUris, {
      allowInstalledClient,
    });
    registerSecret(validated.clientSecret);

    try {
      const result = await onValidated(validated, registerSecret);
      return {
        filename: matchedFilename,
        wiped: true,
        result,
      };
    } catch (err) {
      if (err instanceof ZeroExposureError) {
        throw new ZeroExposureError(err.code, err.message, err.details, observedSecrets);
      }
      const message = err instanceof Error ? err.message : String(err);
      throw new Error(redactSecretText(message, observedSecrets));
    }
  } finally {
    if (rawBytes) {
      rawBytes.fill(0);
    }
    // Always overwrite and delete the regular temporary file (success or failure).
    await fs.secureOverwriteAndUnlink(candidatePath);
  }
}
