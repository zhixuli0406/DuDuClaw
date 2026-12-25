/**
 * Pure, XSS-safe plain-text projection and external destination extraction for
 * single-use ActionGrant approval cards. Every string returned here is meant
 * to be rendered as a React text node (never HTML).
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
  'email',
  'url',
  'endpoint',
  'webhook_url',
  'destination',
  'agent',
  'agent_id',
  'notify_channel',
  'notify_chat_id',
  'notify_thread_id',
  'attendees',
]);

const EMAIL_FIELD_KEYS = ['to', 'cc', 'bcc', 'recipient', 'recipients', 'email', 'attendees'] as const;
const URL_FIELD_KEYS = ['url', 'endpoint', 'webhook_url', 'destination'] as const;
const LOOPBACK_HOSTS = new Set(['localhost', '127.0.0.1', '::1', '[::1]']);

function toStringList(value: unknown): string[] {
  if (typeof value === 'string') {
    const trimmed = value.trim();
    return trimmed ? [trimmed] : [];
  }
  if (Array.isArray(value)) {
    const out: string[] = [];
    for (const item of value) {
      if (typeof item === 'string' && item.trim()) {
        out.push(item.trim());
      } else if (item && typeof item === 'object') {
        const record = item as Record<string, unknown>;
        const candidate = record.email ?? record.address ?? record.name ?? record.filename;
        if (typeof candidate === 'string' && candidate.trim()) {
          out.push(candidate.trim());
        }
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

/** Extract normalized domain from an email token (supports "Name <a@b.c>" or "a@b.c"). */
function extractEmailDomain(raw: string): string | null {
  const angleMatch = /<([^<>@\s]+@[^<>@\s]+)>/.exec(raw);
  const address = (angleMatch ? angleMatch[1] : raw).trim();
  const atIndex = address.lastIndexOf('@');
  if (atIndex <= 0 || atIndex === address.length - 1) return null;
  const domain = address.slice(atIndex + 1).trim().toLowerCase().replace(/[>,;]+$/, '');
  if (!domain || !domain.includes('.') || /\s/.test(domain)) return null;
  return domain;
}

/** Extract normalized external hostname from an http/https URL (loopback excluded). */
function extractUrlHost(raw: string): { host: string; isLoopback: boolean } | null {
  const trimmed = raw.trim();
  if (!/^https?:\/\//i.test(trimmed)) return null;
  try {
    const parsed = new URL(trimmed);
    const host = parsed.hostname.toLowerCase();
    if (!host) return null;
    return { host, isLoopback: LOOPBACK_HOSTS.has(host) };
  } catch {
    return null;
  }
}

/**
 * Extract all unique external target domains/hosts from an ActionGrant's full
 * arguments, and determine whether the fail-closed verification lock must gate
 * approval.
 */
export function extractExternalTargets(grant: ActionGrantPreviewInput | null): ExternalTargetCheck {
  if (!grant) return { domains: [], requiresLock: false };
  const domains = new Set<string>();
  const args = grant.fullArgs;

  if (args) {
    for (const key of EMAIL_FIELD_KEYS) {
      for (const entry of toStringList(args[key])) {
        for (const piece of entry.split(',')) {
          const domain = extractEmailDomain(piece);
          if (domain) domains.add(domain);
        }
      }
    }
    for (const key of URL_FIELD_KEYS) {
      for (const entry of toStringList(args[key])) {
        const parsed = extractUrlHost(entry);
        if (parsed && !parsed.isLoopback) {
          domains.add(parsed.host);
        }
      }
    }
  }

  const sorted = [...domains].sort();
  return {
    domains: sorted,
    requiresLock: sorted.length > 0 || grant.recipientGuard,
  };
}

function isMailGrant(tool: string, args: Record<string, unknown>): boolean {
  const lowered = tool.toLowerCase();
  if (lowered.includes('mail') || lowered.includes('email')) return true;
  const hasRecipient = typeof args.to === 'string' || Array.isArray(args.to);
  const hasSubjectOrBody = typeof args.subject === 'string' || typeof args.body === 'string';
  return hasRecipient && hasSubjectOrBody;
}

function firstUrl(args: Record<string, unknown>): string | null {
  for (const key of URL_FIELD_KEYS) {
    const value = args[key];
    if (typeof value === 'string' && /^https?:\/\//i.test(value.trim())) {
      return value.trim();
    }
  }
  return null;
}

/** Project full ActionGrant arguments into a plain-language structured view. */
export function parseStructuredActionPreview(grant: ActionGrantPreviewInput): StructuredActionPreview | null {
  const args = grant.fullArgs;
  if (!args) return null;
  const { domains } = extractExternalTargets(grant);

  if (isMailGrant(grant.tool, args)) {
    const to = toStringList(args.to);
    const cc = toStringList(args.cc);
    const bcc = toStringList(args.bcc);
    const subject = typeof args.subject === 'string' ? args.subject : null;
    const body = typeof args.body === 'string'
      ? args.body
      : typeof args.text === 'string'
        ? args.text
        : typeof args.content === 'string'
          ? args.content
          : null;
    const attachments = toStringList(args.attachments);
    return { kind: 'mail', to, cc, bcc, subject, body, attachments, domains };
  }

  const url = firstUrl(args);
  if (url) {
    const parsedHost = extractUrlHost(url);
    const method = typeof args.method === 'string' ? args.method.toUpperCase() : null;
    const fields = Object.entries(args)
      .filter(([k]) => !URL_FIELD_KEYS.includes(k as (typeof URL_FIELD_KEYS)[number]) && k !== 'method')
      .map(([key, value]) => ({ key, value: formatFieldValue(value) }))
      .filter((entry) => entry.value !== '');
    return {
      kind: 'webhook',
      url,
      host: parsedHost?.host ?? null,
      method,
      fields,
      domains,
    };
  }

  const destinations: Array<{ key: string; value: string }> = [];
  const fields: Array<{ key: string; value: string }> = [];
  for (const [key, value] of Object.entries(args)) {
    const formatted = formatFieldValue(value);
    if (DESTINATION_KEYS.has(key)) {
      destinations.push({ key, value: formatted });
    } else if (formatted !== '') {
      fields.push({ key, value: formatted });
    }
  }
  return { kind: 'generic', destinations, fields, domains };
}
