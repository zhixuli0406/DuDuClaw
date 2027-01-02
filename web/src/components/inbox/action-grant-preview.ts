/**
 * Pure, XSS-safe plain-text projection and fail-closed external destination
 * extraction for single-use ActionGrant approval cards. Every string returned
 * here is meant to be rendered as a React text node (never HTML).
 */

export interface ActionGrantPreviewInput {
  tool: string;
  effect: string;
  fullArgs?: Record<string, unknown>;
  recipientGuard: boolean;
}

export interface MailDraftPreview {
  kind: 'mail';
  to: string[];
  cc: string[];
  bcc: string[];
  subject: string | null;
  body: string | null;
  attachments: string[];
  extraFields: Array<{ key: string; value: string }>;
  domains: string[];
}

export interface WebhookPreview {
  kind: 'webhook';
  url: string;
  host: string | null;
  method: string | null;
  fields: Array<{ key: string; value: string }>;
  domains: string[];
}

export interface GenericOutboundPreview {
  kind: 'generic';
  destinations: Array<{ key: string; value: string }>;
  fields: Array<{ key: string; value: string }>;
  domains: string[];
}

export type StructuredActionPreview =
  | MailDraftPreview
  | WebhookPreview
  | GenericOutboundPreview;

export interface ExternalTargetCheck {
  domains: string[];
  hasUnparsedTarget: boolean;
  requiresLock: boolean;
}

const DESTINATION_KEYS = new Set([
  'channel',
  'chat_id',
  'recipient',
  'recipients',
  'to',
  'cc',
  'bcc',
  'reply_to',
  'replyto',
  'email',
  'url',
  'uri',
  'href',
  'endpoint',
  'webhook_url',
  'webhookurl',
  'target_url',
  'targeturl',
  'callback_url',
  'callbackurl',
  'destination',
  'agent',
  'agent_id',
  'notify_channel',
  'notify_chat_id',
  'notify_thread_id',
  'attendees',
]);

const EMAIL_FIELD_KEYS = new Set([
  'to',
  'cc',
  'bcc',
  'recipient',
  'recipients',
  'email',
  'attendees',
  'reply_to',
  'replyto',
]);

const URL_FIELD_KEYS = new Set([
  'url',
  'uri',
  'href',
  'endpoint',
  'webhook_url',
  'webhookurl',
  'target_url',
  'targeturl',
  'callback_url',
  'callbackurl',
  'destination',
]);

const OBJECT_CONTACT_KEYS = [
  'email',
  'address',
  'url',
  'uri',
  'href',
  'endpoint',
  'webhook_url',
  'webhookUrl',
  'target_url',
  'targetUrl',
  'callback_url',
  'callbackUrl',
  'destination',
  'to',
  'name',
  'filename',
] as const;

const LOOPBACK_HOSTS = new Set(['localhost', '127.0.0.1', '::1', '[::1]']);

function normalizedKey(key: string): string {
  return key.trim().toLowerCase();
}

/** Collect all string tokens from a string, array, or single contact/destination object. */
function toStringList(value: unknown, depth = 0): string[] {
  if (depth > 4 || value == null) return [];
  if (typeof value === 'string') {
    const trimmed = value.trim();
    return trimmed ? [trimmed] : [];
  }
  if (Array.isArray(value)) {
    const out: string[] = [];
    for (const item of value) {
      out.push(...toStringList(item, depth + 1));
    }
    return out;
  }
  if (typeof value === 'object') {
    const record = value as Record<string, unknown>;
    const out: string[] = [];
    for (const key of OBJECT_CONTACT_KEYS) {
      if (key in record && record[key] != null) {
        out.push(...toStringList(record[key], depth + 1));
      }
    }
    // Fail-closed fallback: if an object carries unknown keys with string values,
    // collect them so nothing external can hide behind an unexpected property name.
    if (out.length === 0) {
      for (const v of Object.values(record)) {
        if (typeof v === 'string' && v.trim()) out.push(v.trim());
      }
    }
    return out;
  }
  return [];
}

function formatFieldValue(value: unknown): string {
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  if (value === null || value === undefined) return '';
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}

/**
 * Extract ALL valid email domains from a raw recipient string (supporting comma,
 * semicolon, newline, whitespace separation, multiple `<addr@domain>` brackets,
 * trailing comments like `(external)`, and mixed bare + bracketed addresses).
 */
function extractAllEmailDomains(raw: string): string[] {
  const found = new Set<string>();
  const trimmed = raw.trim();
  if (!trimmed) return [];

  // 1. Extract every angle-bracketed address `<local@domain>` globally.
  const angleRe = /<([^<>@\s]+@[^<>@\s]+)>/g;
  let match: RegExpExecArray | null;
  while ((match = angleRe.exec(trimmed)) !== null) {
    const domain = normalizeEmailDomain(match[1]);
    if (domain) found.add(domain);
  }

  // 2. Also scan the remaining text (with angle brackets stripped to spaces)
  //    for every bare `local@domain` token across comma/semicolon/whitespace.
  const withoutAngles = trimmed.replace(/<[^<>]*>/g, ' ');
  const bareRe = /[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+)/g;
  while ((match = bareRe.exec(withoutAngles)) !== null) {
    const domain = match[1].toLowerCase().replace(/\.+$/, '');
    if (domain && domain.includes('.')) found.add(domain);
  }

  return [...found];
}

function normalizeEmailDomain(address: string): string | null {
  const atIndex = address.lastIndexOf('@');
  if (atIndex <= 0 || atIndex === address.length - 1) return null;
  const domain = address.slice(atIndex + 1).trim().toLowerCase().replace(/[>,;.)]+$/, '');
  if (!domain || !domain.includes('.') || /\s/.test(domain)) return null;
  return domain;
}

interface ParsedUrlTarget {
  host: string | null;
  isSafeLoopback: boolean;
  isUnparsedOrNonHttp: boolean;
}

/**
 * Parse a URL/destination string fail-closed:
 * - Valid `http:`/`https:` pointing to exact loopback (`localhost`, `127.0.0.1`, `::1`) -> safe.
 * - Valid `http:`/`https:` pointing anywhere else -> external host (lock required).
 * - Any non-`http(s)` scheme (e.g. `wss://`, `ftp://`), schemeless hostname, or malformed
 *   non-empty URL -> fail-closed (lock required, host extracted if parseable).
 */
function parseUrlTarget(raw: string): ParsedUrlTarget {
  const trimmed = raw.trim();
  if (!trimmed) return { host: null, isSafeLoopback: true, isUnparsedOrNonHttp: false };

  const hasScheme = /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed);
  try {
    const parsed = new URL(hasScheme ? trimmed : `https://${trimmed}`);
    const host = parsed.hostname.toLowerCase();
    const isHttp = parsed.protocol === 'http:' || parsed.protocol === 'https:';
    if (hasScheme && isHttp && host && LOOPBACK_HOSTS.has(host)) {
      return { host, isSafeLoopback: true, isUnparsedOrNonHttp: false };
    }
    if (!hasScheme && host && LOOPBACK_HOSTS.has(host)) {
      return { host, isSafeLoopback: true, isUnparsedOrNonHttp: false };
    }
    return {
      host: host || null,
      isSafeLoopback: false,
      isUnparsedOrNonHttp: !hasScheme || !isHttp || !host,
    };
  } catch {
    return { host: null, isSafeLoopback: false, isUnparsedOrNonHttp: true };
  }
}

/**
 * Extract all unique external target domains/hosts from an ActionGrant's full
 * arguments (case-insensitive keys, single objects, arrays, multi-delimiter
 * recipients) and fail closed on any unparseable or non-http(s) external target.
 */
export function extractExternalTargets(grant: ActionGrantPreviewInput | null): ExternalTargetCheck {
  if (!grant) return { domains: [], hasUnparsedTarget: false, requiresLock: false };
  const domains = new Set<string>();
  let hasUnparsedTarget = false;
  const args = grant.fullArgs;

  if (args) {
    for (const [rawKey, rawValue] of Object.entries(args)) {
      if (rawValue == null) continue;
      const key = normalizedKey(rawKey);

      if (EMAIL_FIELD_KEYS.has(key)) {
        const entries = toStringList(rawValue);
        if (entries.length === 0 && typeof rawValue === 'object') {
          hasUnparsedTarget = true;
        }
        for (const entry of entries) {
          const parsedDomains = extractAllEmailDomains(entry);
          if (parsedDomains.length === 0) {
            // Non-empty recipient entry without a parseable email domain:
            // check if it looks like an external URL; otherwise fail closed.
            const urlCheck = parseUrlTarget(entry);
            if (!urlCheck.isSafeLoopback) {
              if (urlCheck.host) domains.add(urlCheck.host);
              hasUnparsedTarget = true;
            }
          } else {
            for (const d of parsedDomains) domains.add(d);
          }
        }
        continue;
      }

      if (URL_FIELD_KEYS.has(key)) {
        const entries = toStringList(rawValue);
        if (entries.length === 0 && typeof rawValue === 'object') {
          hasUnparsedTarget = true;
        }
        for (const entry of entries) {
          // A `destination` field may carry an email address instead of a URL.
          const emailDomains = extractAllEmailDomains(entry);
          if (emailDomains.length > 0) {
            for (const d of emailDomains) domains.add(d);
            continue;
          }
          const urlCheck = parseUrlTarget(entry);
          if (!urlCheck.isSafeLoopback) {
            if (urlCheck.host) domains.add(urlCheck.host);
            if (urlCheck.isUnparsedOrNonHttp || !urlCheck.host) {
              hasUnparsedTarget = true;
            }
          }
        }
      }
    }
  }

  const sorted = [...domains].sort();
  return {
    domains: sorted,
    hasUnparsedTarget,
    requiresLock: sorted.length > 0 || hasUnparsedTarget || grant.recipientGuard,
  };
}

function getArgCaseInsensitive(args: Record<string, unknown>, targetKey: string): unknown {
  const lower = targetKey.toLowerCase();
  for (const [k, v] of Object.entries(args)) {
    if (normalizedKey(k) === lower) return v;
  }
  return undefined;
}

function isMailGrant(tool: string, args: Record<string, unknown>): boolean {
  const lowered = tool.toLowerCase();
  if (lowered.includes('mail') || lowered.includes('email')) return true;
  const toVal = getArgCaseInsensitive(args, 'to');
  const hasRecipient = typeof toVal === 'string' || Array.isArray(toVal) || (toVal != null && typeof toVal === 'object');
  const subjectVal = getArgCaseInsensitive(args, 'subject');
  const bodyVal = getArgCaseInsensitive(args, 'body');
  const hasSubjectOrBody = typeof subjectVal === 'string' || typeof bodyVal === 'string';
  return hasRecipient && hasSubjectOrBody;
}

function firstUrlEntry(args: Record<string, unknown>): { key: string; url: string } | null {
  for (const [rawKey, rawValue] of Object.entries(args)) {
    if (!URL_FIELD_KEYS.has(normalizedKey(rawKey))) continue;
    const entries = toStringList(rawValue);
    for (const entry of entries) {
      if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(entry)) {
        return { key: rawKey, url: entry };
      }
    }
  }
  return null;
}

const MAIL_CONSUMED_KEYS = new Set(['to', 'cc', 'bcc', 'subject', 'body', 'text', 'content', 'attachments']);

/** Project full ActionGrant arguments into a plain-language structured view. */
export function parseStructuredActionPreview(grant: ActionGrantPreviewInput): StructuredActionPreview | null {
  const args = grant.fullArgs;
  if (!args) return null;
  const { domains } = extractExternalTargets(grant);

  if (isMailGrant(grant.tool, args)) {
    const to = toStringList(getArgCaseInsensitive(args, 'to'));
    const cc = toStringList(getArgCaseInsensitive(args, 'cc'));
    const bcc = toStringList(getArgCaseInsensitive(args, 'bcc'));
    const rawSubject = getArgCaseInsensitive(args, 'subject');
    const subject = typeof rawSubject === 'string' ? rawSubject : null;
    const rawBody =
      getArgCaseInsensitive(args, 'body') ??
      getArgCaseInsensitive(args, 'text') ??
      getArgCaseInsensitive(args, 'content');
    const body = typeof rawBody === 'string' ? rawBody : null;
    const attachments = toStringList(getArgCaseInsensitive(args, 'attachments'));
    const extraFields = Object.entries(args)
      .filter(([k]) => !MAIL_CONSUMED_KEYS.has(normalizedKey(k)))
      .map(([key, value]) => ({ key, value: formatFieldValue(value) }))
      .filter((entry) => entry.value !== '');
    return { kind: 'mail', to, cc, bcc, subject, body, attachments, extraFields, domains };
  }

  const matchedUrl = firstUrlEntry(args);
  if (matchedUrl) {
    const parsedHost = parseUrlTarget(matchedUrl.url);
    const rawMethod = getArgCaseInsensitive(args, 'method');
    const method = typeof rawMethod === 'string' ? rawMethod.toUpperCase() : null;
    const fields = Object.entries(args)
      .filter(([k]) => k !== matchedUrl.key && normalizedKey(k) !== 'method')
      .map(([key, value]) => ({ key, value: formatFieldValue(value) }))
      .filter((entry) => entry.value !== '');
    return {
      kind: 'webhook',
      url: matchedUrl.url,
      host: parsedHost.host,
      method,
      fields,
      domains,
    };
  }

  const destinations: Array<{ key: string; value: string }> = [];
  const fields: Array<{ key: string; value: string }> = [];
  for (const [key, value] of Object.entries(args)) {
    const formatted = formatFieldValue(value);
    if (DESTINATION_KEYS.has(normalizedKey(key))) {
      destinations.push({ key, value: formatted });
    } else if (formatted !== '') {
      fields.push({ key, value: formatted });
    }
  }
  return { kind: 'generic', destinations, fields, domains };
}
