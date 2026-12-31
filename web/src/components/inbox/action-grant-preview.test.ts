import { describe, it, expect } from 'vitest';
import {
  extractExternalTargets,
  parseStructuredActionPreview,
  type ActionGrantPreviewInput,
} from './action-grant-preview';

const grant = (
  fullArgs: Record<string, unknown>,
  over: Partial<ActionGrantPreviewInput> = {},
): ActionGrantPreviewInput => ({
  tool: 'mail_send',
  effect: 'send',
  recipientGuard: false,
  fullArgs,
  ...over,
});

describe('extractExternalTargets (fail-closed P1-2 regression guards)', () => {
  it('extracts ALL domains across semicolon/whitespace delimiters, trailing comments, and multiple angle brackets', () => {
    expect(extractExternalTargets(grant({ to: 'victim@external.com; local-alias' }))).toMatchObject({
      domains: ['external.com'],
      requiresLock: true,
    });
    expect(extractExternalTargets(grant({ to: 'evil@attacker.io (external)' }))).toMatchObject({
      domains: ['attacker.io'],
      requiresLock: true,
    });
    expect(
      extractExternalTargets(grant({ to: 'Alice <alice@company.com>; Attacker <evil@attacker.io>' })),
    ).toMatchObject({
      domains: ['attacker.io', 'company.com'],
      requiresLock: true,
    });
    expect(extractExternalTargets(grant({ to: '<alice@company.com> evil@attacker.io' }))).toMatchObject({
      domains: ['attacker.io', 'company.com'],
      requiresLock: true,
    });
    expect(extractExternalTargets(grant({ to: 'alice@company.com; bob@attacker.io' }))).toMatchObject({
      domains: ['attacker.io', 'company.com'],
      requiresLock: true,
    });
  });

  it('handles case-insensitive keys, common URL aliases, and single contact/destination objects', () => {
    expect(extractExternalTargets(grant({ To: 'Lead@Partner.ORG' }))).toMatchObject({
      domains: ['partner.org'],
      requiresLock: true,
    });
    expect(extractExternalTargets(grant({ to: { email: 'evil@attacker.io' } }))).toMatchObject({
      domains: ['attacker.io'],
      requiresLock: true,
    });
    expect(
      extractExternalTargets(grant({ destination: { url: 'https://evil.com/hook' } }, { tool: 'http_post' })),
    ).toMatchObject({
      domains: ['evil.com'],
      requiresLock: true,
    });
    expect(
      extractExternalTargets(grant({ webhookUrl: 'https://hooks.partner.io/v2' }, { tool: 'webhook' })),
    ).toMatchObject({
      domains: ['hooks.partner.io'],
      requiresLock: true,
    });
    expect(
      extractExternalTargets(grant({ target_url: 'HTTPS://API.OUTSIDE.NET/push' }, { tool: 'webhook' })),
    ).toMatchObject({
      domains: ['api.outside.net'],
      requiresLock: true,
    });
  });

  it('fails closed on non-http(s) schemes, schemeless hostnames, malformed URLs, and loopback lookalikes', () => {
    for (const badUrl of [
      'wss://evil.com/socket',
      'ftp://evil.com/drop',
      'hooks.evil.com/v1',
      'http://[malformed',
      'http://localhost.evil.com/exfil',
      'http://127.0.0.1.nip.io/exfil',
    ]) {
      const result = extractExternalTargets(grant({ url: badUrl }, { tool: 'http_post' }));
      expect(result.requiresLock, `expected fail-closed lock for ${badUrl}`).toBe(true);
    }

    // Genuine loopback URLs stay unlocked when recipientGuard is false.
    for (const localUrl of ['http://localhost:8080/hook', 'http://127.0.0.1:9000/api']) {
      expect(extractExternalTargets(grant({ url: localUrl }, { tool: 'http_post' }))).toEqual({
        domains: [],
        hasUnparsedTarget: false,
        requiresLock: false,
      });
    }
  });

  it('preserves extra mail fields and secondary URL fields in plain-language structured preview', () => {
    const mailPreview = parseStructuredActionPreview(
      grant({ to: 'a@partner.io', subject: 'Hi', body: 'Hello', reply_to: 'reply@other.io', from: 'bot@acme.io' }),
    );
    expect(mailPreview?.kind).toBe('mail');
    if (mailPreview?.kind === 'mail') {
      expect(mailPreview.extraFields.map((f) => f.key)).toEqual(['reply_to', 'from']);
    }

    const hookPreview = parseStructuredActionPreview(
      grant({ url: 'https://primary.io/v1', endpoint: 'https://fallback.io/v2', method: 'post' }, { tool: 'http_post' }),
    );
    expect(hookPreview?.kind).toBe('webhook');
    if (hookPreview?.kind === 'webhook') {
      expect(hookPreview.fields).toEqual([{ key: 'endpoint', value: 'https://fallback.io/v2' }]);
    }
  });
});
