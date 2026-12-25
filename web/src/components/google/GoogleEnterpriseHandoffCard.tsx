import { useMemo, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import {
  Building2,
  CheckCircle2,
  AlertTriangle,
  Copy,
  ExternalLink,
  MessageSquare,
  Users,
  ShieldCheck,
  ShieldAlert,
  Lock,
  KeyRound,
  UserCheck,
} from 'lucide-react';
import { Badge, Button, Card, CardContent, CardHeader, CardTitle } from '@/components/mds';
import { openExternalUrl } from '@/lib/external-link';
import {
  buildGcpStepUrls,
  deriveAllRedirectUris,
  GCP_CONSOLE_ORIGIN,
  validateGcpProjectId,
  type CallbackKind,
  type GoogleConnectionStageInfo,
  type GoogleExistingAppInfo,
  type RedirectUriPlan,
} from '@/lib/google-onboarding';
import { useAuthStore } from '@/stores/auth-store';

export interface EnterpriseRedirectCheckItem {
  readonly kind: CallbackKind;
  readonly path: string;
  readonly uri: string;
  readonly verified: boolean;
}

/**
 * Build the safe internal route to hand off a locked GCP Project ID directly
 * into Google Chat channel setup so Enterprise administrators never create a
 * second Google Cloud project.
 */
export function buildGoogleChatHandoffPath(lockedProjectId?: string | null): string {
  const safeId =
    typeof lockedProjectId === 'string' && validateGcpProjectId(lockedProjectId)
      ? lockedProjectId.trim()
      : '';
  if (!safeId) {
    return '/manage/channels?channel=googlechat';
  }
  const params = new URLSearchParams({
    channel: 'googlechat',
    projectId: safeId,
  });
  return `/manage/channels?${params.toString()}`;
}

/**
 * Evaluate the 3 canonical Enterprise Google OAuth Redirect URIs:
 * - `home`: `/api/mcp/oauth/callback`
 * - `personal`: `/api/me/google/callback` (RM-046 / RM-147)
 * - `signin`: `/api/login/google/callback` (RM-214)
 *
 * Fail-closed: when the gateway callback URI is unavailable or the app's
 * registered URI set cannot be confirmed, entries report `verified: false`.
 */
export function evaluateEnterpriseRedirectChecklist(params: {
  readonly redirectUriPlan?: RedirectUriPlan | null;
  readonly homeRedirectUri?: string;
  readonly existingApp: GoogleExistingAppInfo;
  readonly importedRedirectUris?: readonly string[];
}): readonly EnterpriseRedirectCheckItem[] {
  const { redirectUriPlan, homeRedirectUri, existingApp, importedRedirectUris } = params;

  const missingSet = new Set(
    [
      ...(existingApp.missing_redirect_uris ?? []),
    ].map((u) => u.trim()),
  );
  const importedSet =
    importedRedirectUris && importedRedirectUris.length > 0
      ? new Set(importedRedirectUris.map((u) => u.trim()))
      : null;

  const isUriVerified = (uri: string): boolean => {
    if (!uri || !existingApp.available) return false;
    if (missingSet.has(uri)) return false;
    if (importedSet) return importedSet.has(uri);
    return existingApp.redirect_uris_complete === true;
  };

  if (redirectUriPlan && !redirectUriPlan.public_url_error && redirectUriPlan.all.length > 0) {
    const byKind = new Map(redirectUriPlan.all.map((entry) => [entry.kind, entry]));
    const kinds: readonly CallbackKind[] = ['home', 'personal', 'signin'];
    const entries: EnterpriseRedirectCheckItem[] = [];
    for (const kind of kinds) {
      const entry = byKind.get(kind);
      if (entry?.uri) {
        entries.push({
          kind,
          path: entry.path,
          uri: entry.uri,
          verified: isUriVerified(entry.uri),
        });
      }
    }
    if (entries.length === 3) {
      return entries;
    }
  }

  const derived = homeRedirectUri ? deriveAllRedirectUris(homeRedirectUri) : null;
  if (!derived) return [];

  return [
    {
      kind: 'home',
      path: '/api/mcp/oauth/callback',
      uri: derived.home,
      verified: isUriVerified(derived.home),
    },
    {
      kind: 'personal',
      path: '/api/me/google/callback',
      uri: derived.personal,
      verified: isUriVerified(derived.personal),
    },
    {
      kind: 'signin',
      path: '/api/login/google/callback',
      uri: derived.signin,
      verified: isUriVerified(derived.signin),
    },
  ];
}

export interface GoogleEnterpriseHandoffCardProps {
  /** Authoritative edition gate — only renders for Enterprise edition. */
  edition: 'personal' | 'enterprise';
  /**
   * Optional narrowing-only admin override (`false` forces read-only mode).
   * Cannot escalate a non-admin or unauthenticated auth-store user.
   */
  isAdmin?: boolean;
  /** Locked GCP Project ID confirmed during onboarding. */
  lockedProjectId?: string | null;
  /** Target admin email used for parameterized GCP Console links. */
  authUser?: string;
  /** Stage-1 company-wide shared Google OAuth Client App status (masked only). */
  existingApp: GoogleExistingAppInfo;
  /** Stage-2 account authorization status. */
  connection: GoogleConnectionStageInfo;
  /** Number of members who have individually authorized their personal Google accounts. */
  enterprisePersonalConnectionCount?: number;
  /** Authoritative WP1 redirect URI plan when available. */
  redirectUriPlan?: RedirectUriPlan | null;
  /** Gateway Home redirect URI fallback when `redirectUriPlan` is absent. */
  homeRedirectUri?: string;
  /** Registered Redirect URIs captured during `client_secret_*.json` import. */
  importedRedirectUris?: readonly string[];
  /** Fail-closed uncertain revocation lock flag. */
  revocationLocked?: boolean;
  /** Optional callback invoked when the admin chooses to jump to Google Chat channel setup. */
  onOpenGoogleChatSetup?: (handoffPath: string, lockedProjectId: string | null) => void;
  /** Optional callback invoked when the admin chooses to jump to RM-214 Google Sign-In settings. */
  onOpenGoogleSigninSettings?: () => void;
  /** Optional callback invoked when the admin chooses to open Member Self-Service connections. */
  onOpenMemberConnections?: () => void;
}

/**
 * Enterprise Shared GCP Project Handoff Card (WP4).
 *
 * Bridges the newly built/imported shared Google Client App with:
 * - Google Chat channel setup (`RM-148`) carrying the locked `Project ID` so
 *   administrators reuse the same GCP project instead of creating a second one.
 * - Member self-service Google authorization (`RM-046` / `RM-147`).
 * - Company Google Sign-In (`RM-214`) Step-Up configuration.
 *
 * Security & Role Boundaries:
 * - Non-admins fail closed: all admin management actions, GCP Console links,
 *   Google Chat setup handoff, and RM-214 admin configuration links are hidden.
 * - Company-wide shared credentials status and per-member individual OAuth
 *   authorization status are always presented separately.
 * - Never displays or accepts plaintext `client_secret`.
 */
export function GoogleEnterpriseHandoffCard({
  edition,
  isAdmin: isAdminProp,
  lockedProjectId,
  authUser,
  existingApp,
  connection,
  enterprisePersonalConnectionCount = 0,
  redirectUriPlan,
  homeRedirectUri,
  importedRedirectUris,
  revocationLocked = false,
  onOpenGoogleChatSetup,
  onOpenGoogleSigninSettings,
  onOpenMemberConnections,
}: GoogleEnterpriseHandoffCardProps) {
  const intl = useIntl();
  const t = (id: string, values?: Record<string, string | number>) =>
    intl.formatMessage({ id }, values);
  const user = useAuthStore((s) => s.user);
  // Fail-closed RBAC: props may only narrow permissions, never escalate past auth store.
  const isAdmin = user?.role === 'admin' && isAdminProp !== false;

  const [copiedKey, setCopiedKey] = useState<'project' | 'memberUrl' | null>(null);
  const [copyError, setCopyError] = useState('');

  const safeProjectId =
    typeof lockedProjectId === 'string' && validateGcpProjectId(lockedProjectId)
      ? lockedProjectId.trim()
      : null;

  const redirectChecklist = useMemo(
    () =>
      evaluateEnterpriseRedirectChecklist({
        redirectUriPlan,
        homeRedirectUri,
        existingApp,
        importedRedirectUris,
      }),
    [redirectUriPlan, homeRedirectUri, existingApp, importedRedirectUris],
  );

  const stepUrls = useMemo(
    () =>
      buildGcpStepUrls({
        lockedProjectId: safeProjectId ?? undefined,
        authUser,
        includeChatApi: true,
      }),
    [safeProjectId, authUser],
  );

  if (edition !== 'enterprise' || !user) {
    return null;
  }

  const chatHandoffPath = buildGoogleChatHandoffPath(safeProjectId);
  const memberConnectionsPath = '/me/connections';
  const memberConnectionsAbsoluteUrl =
    typeof window !== 'undefined' && window.location?.origin
      ? `${window.location.origin}${memberConnectionsPath}`
      : memberConnectionsPath;

  const verifiedCount = redirectChecklist.filter((item) => item.verified).length;
  const allThreeRedirectsVerified =
    redirectChecklist.length === 3 && verifiedCount === 3;
  const memberCount = Math.max(0, Math.floor(enterprisePersonalConnectionCount));

  // Fail-closed read-only view for non-administrators: hide all admin management actions.
  if (!isAdmin) {
    return (
      <Card
        data-testid="google-enterprise-handoff-member-readonly"
        className="border-surface-border bg-muted/20"
      >
        <CardHeader className="pb-2">
          <CardTitle className="flex items-center gap-2 text-base">
            <Building2 className="size-4 text-brand" />
            {t('google.onboarding.enterprise.memberReadonlyTitle')}
          </CardTitle>
        </CardHeader>
        <CardContent className="space-y-3 text-sm">
          <div className="grid gap-3 sm:grid-cols-2">
            <div
              data-testid="enterprise-status-company-credentials"
              className="rounded-lg border border-surface-border bg-background p-3"
            >
              <p className="text-xs font-medium text-muted-foreground">
                {t('google.onboarding.enterprise.companyCredsLabel')}
              </p>
              <p className="mt-1 font-medium text-foreground">
                {existingApp.available
                  ? t('google.onboarding.enterprise.companyCredsReady')
                  : t('google.onboarding.enterprise.companyCredsPending')}
              </p>
            </div>
            <div
              data-testid="enterprise-status-member-auth"
              className="rounded-lg border border-surface-border bg-background p-3"
            >
              <p className="text-xs font-medium text-muted-foreground">
                {t('google.onboarding.enterprise.memberAuthLabel')}
              </p>
              <p className="mt-1 font-medium text-foreground">
                {connection.connected
                  ? t('google.onboarding.enterprise.memberAuthPersonalConnected')
                  : t('google.onboarding.enterprise.memberAuthPersonalPending')}
              </p>
            </div>
          </div>

          <p className="text-xs text-muted-foreground">
            {existingApp.available
              ? t('google.onboarding.enterprise.memberReadonlyReadyHint')
              : t('google.onboarding.enterprise.memberReadonlyPendingHint')}
          </p>

          {existingApp.available && !revocationLocked && (
            <Link
              to={memberConnectionsPath}
              data-testid="enterprise-member-self-connect-link"
              className="inline-flex items-center gap-1.5 text-sm font-medium text-brand underline underline-offset-4"
            >
              <UserCheck className="size-4" />
              {t('google.onboarding.enterprise.memberGoConnect')}
            </Link>
          )}
        </CardContent>
      </Card>
    );
  }

  const copyValue = (key: 'project' | 'memberUrl', value: string) => {
    setCopyError('');
    void navigator.clipboard
      .writeText(value)
      .then(() => setCopiedKey(key))
      .catch(() => setCopyError(t('google.wizard.copyFailed')));
  };

  return (
    <Card
      data-testid="google-enterprise-handoff-card"
      className="border-brand/30 bg-brand/[0.03]"
    >
      <CardHeader className="pb-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <CardTitle className="flex items-center gap-2 text-base">
            <Building2 className="size-4 text-brand" />
            {t('google.onboarding.enterprise.handoffTitle')}
          </CardTitle>
          <Badge variant="outline" className="border-brand/40 text-brand">
            {t('google.onboarding.enterprise.editionBadge')}
          </Badge>
        </div>
        <p className="text-xs text-muted-foreground">
          {t('google.onboarding.enterprise.handoffSubtitle')}
        </p>
      </CardHeader>

      <CardContent className="space-y-4">
        {/* Fail-closed revocation lock banner */}
        {revocationLocked && (
          <div
            role="alert"
            data-testid="enterprise-handoff-revocation-locked"
            className="flex items-start gap-2 rounded-xl border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive"
          >
            <ShieldAlert className="mt-0.5 size-4 shrink-0" />
            <div className="space-y-1">
              <p className="font-medium">
                {t('google.onboarding.recovery.revocation_locked.title')}
              </p>
              <p>{t('google.onboarding.enterprise.revocationLockedHint')}</p>
            </div>
          </div>
        )}

        {/* Two-layer Enterprise separation: Company Shared App vs Individual Member Authorization */}
        <div className="grid gap-3 sm:grid-cols-2">
          <div
            data-testid="enterprise-status-company-credentials"
            className={`rounded-xl border p-3 ${
              existingApp.available
                ? 'border-success/40 bg-success/5'
                : 'border-surface-border bg-background'
            }`}
          >
            <div className="flex items-center justify-between gap-2">
              <span className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                <KeyRound className="size-3.5" />
                {t('google.onboarding.enterprise.companyCredsLabel')}
              </span>
              <Badge
                className={existingApp.available ? 'bg-success/15 text-success' : ''}
                variant={existingApp.available ? 'default' : 'secondary'}
              >
                {existingApp.available
                  ? t('google.onboarding.enterprise.companyCredsReady')
                  : t('google.onboarding.enterprise.companyCredsPending')}
              </Badge>
            </div>
            <p className="mt-1.5 text-xs text-muted-foreground">
              {t('google.onboarding.enterprise.companyCredsScopeHint')}
            </p>
            {existingApp.available && existingApp.client_id && (
              <p className="mt-1 break-all font-mono text-[11px] text-foreground">
                {existingApp.client_id}
                {existingApp.has_secret && ` · ${existingApp.secret_masked || '••••'}`}
              </p>
            )}
          </div>

          <div
            data-testid="enterprise-status-member-auth"
            className={`rounded-xl border p-3 ${
              memberCount > 0 || connection.connected
                ? 'border-success/40 bg-success/5'
                : 'border-warning/40 bg-warning/5'
            }`}
          >
            <div className="flex items-center justify-between gap-2">
              <span className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                <Users className="size-3.5" />
                {t('google.onboarding.enterprise.memberAuthLabel')}
              </span>
              <Badge
                className={
                  memberCount > 0
                    ? 'bg-success/15 text-success'
                    : 'bg-warning/15 text-warning'
                }
              >
                {t('google.onboarding.enterprise.memberConnectedCount', {
                  count: memberCount,
                })}
              </Badge>
            </div>
            <p className="mt-1.5 text-xs text-muted-foreground">
              {t('google.onboarding.enterprise.memberAuthSeparationHint')}
            </p>
          </div>
        </div>

        {/* Locked Shared GCP Project ID */}
        <div
          data-testid="enterprise-locked-project-section"
          className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-surface-border bg-background p-3"
        >
          <div className="space-y-0.5">
            <p className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
              <Lock className="size-3.5 text-brand" />
              {t('google.onboarding.enterprise.lockedProjectTitle')}
            </p>
            {safeProjectId ? (
              <p
                data-testid="enterprise-locked-project-id"
                className="font-mono text-sm font-semibold text-foreground"
              >
                {safeProjectId}
              </p>
            ) : (
              <p className="text-xs text-muted-foreground">
                {t('google.onboarding.enterprise.lockedProjectUnavailable')}
              </p>
            )}
            <p className="text-xs text-muted-foreground">
              {t('google.onboarding.enterprise.singleProjectNotice')}
            </p>
          </div>
          {safeProjectId && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => copyValue('project', safeProjectId)}
            >
              <Copy className="size-3.5" />
              {copiedKey === 'project'
                ? t('google.onboarding.copied')
                : t('google.onboarding.enterprise.copyProjectId')}
            </Button>
          )}
        </div>

        {/* All 3 OAuth Redirect URIs Once-for-All Verification Status */}
        <div
          data-testid="enterprise-redirect-uris-status"
          className="space-y-2 rounded-xl border border-surface-border bg-background p-3"
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-xs font-medium text-foreground">
              {t('google.onboarding.enterprise.redirectsTitle')}
            </p>
            <Badge
              className={
                allThreeRedirectsVerified
                  ? 'bg-success/15 text-success'
                  : 'bg-warning/15 text-warning'
              }
            >
              {allThreeRedirectsVerified
                ? t('google.onboarding.enterprise.redirectsAllVerified')
                : t('google.onboarding.enterprise.redirectsPartial', {
                    verified: verifiedCount,
                    total: 3,
                  })}
            </Badge>
          </div>

          {redirectChecklist.length === 0 ? (
            <p className="text-xs text-warning">
              {t('google.onboarding.enterprise.redirectsUnavailable')}
            </p>
          ) : (
            <ul className="space-y-1.5 text-xs">
              {redirectChecklist.map((item) => (
                <li
                  key={item.kind}
                  data-testid={`enterprise-redirect-item-${item.kind}`}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-surface-border/70 px-2.5 py-1.5"
                >
                  <div className="min-w-0 flex-1 space-y-0.5">
                    <span className="font-medium text-foreground">
                      {t(`google.onboarding.enterprise.redirectRole.${item.kind}`)}
                    </span>
                    <code className="block break-all font-mono text-[11px] text-muted-foreground">
                      {item.uri}
                    </code>
                  </div>
                  <span
                    className={`inline-flex shrink-0 items-center gap-1 font-medium ${
                      item.verified ? 'text-success' : 'text-warning'
                    }`}
                  >
                    {item.verified ? (
                      <CheckCircle2 className="size-3.5" />
                    ) : (
                      <AlertTriangle className="size-3.5" />
                    )}
                    {item.verified
                      ? t('google.onboarding.enterprise.redirectVerified')
                      : t('google.onboarding.enterprise.redirectMissing')}
                  </span>
                </li>
              ))}
            </ul>
          )}

          {!allThreeRedirectsVerified && !revocationLocked && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() =>
                void openExternalUrl(stepUrls.clientsList, {
                  allowedOrigins: [GCP_CONSOLE_ORIGIN],
                })
              }
            >
              <ExternalLink className="size-3.5" />
              {t('google.onboarding.recovery.missing_redirect_uris.action')}
            </Button>
          )}
        </div>

        {copyError && (
          <p role="alert" className="text-xs text-destructive">
            {copyError}
          </p>
        )}

        {/* Admin Handoff Actions (hidden when revocation lock is active) */}
        {!revocationLocked && (
          <div
            data-testid="enterprise-handoff-actions"
            className="grid gap-3 sm:grid-cols-3"
          >
            {/* 1. Google Chat Channel Setup — Reusing Locked Shared GCP Project */}
            <div className="flex flex-col justify-between gap-2 rounded-xl border border-surface-border bg-background p-3">
              <div className="space-y-1">
                <p className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
                  <MessageSquare className="size-3.5 text-brand" />
                  {t('google.onboarding.enterprise.chatHandoffTitle')}
                </p>
                <p className="text-xs text-muted-foreground">
                  {safeProjectId
                    ? t('google.onboarding.enterprise.chatHandoffBodyWithProject', {
                        projectId: safeProjectId,
                      })
                    : t('google.onboarding.enterprise.chatHandoffBody')}
                </p>
              </div>
              {onOpenGoogleChatSetup ? (
                <Button
                  type="button"
                  size="sm"
                  variant="brand"
                  data-testid="enterprise-handoff-googlechat-btn"
                  onClick={() => onOpenGoogleChatSetup(chatHandoffPath, safeProjectId)}
                >
                  {t('google.onboarding.enterprise.chatHandoffCta')}
                </Button>
              ) : (
                <Link
                  to={chatHandoffPath}
                  data-testid="enterprise-handoff-googlechat-link"
                  className="inline-flex items-center justify-center rounded-md bg-brand px-3 py-1.5 text-xs font-medium text-brand-foreground hover:opacity-90"
                >
                  {t('google.onboarding.enterprise.chatHandoffCta')}
                </Link>
              )}
            </div>

            {/* 2. Member Self-Service Connections (RM-046 / RM-147) */}
            <div className="flex flex-col justify-between gap-2 rounded-xl border border-surface-border bg-background p-3">
              <div className="space-y-1">
                <p className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
                  <Users className="size-3.5 text-brand" />
                  {t('google.onboarding.enterprise.memberGuideTitle')}
                </p>
                <p className="text-xs text-muted-foreground">
                  {t('google.onboarding.enterprise.memberGuideBody')}
                </p>
              </div>
              <div className="flex flex-wrap gap-1.5">
                {onOpenMemberConnections ? (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    data-testid="enterprise-handoff-member-btn"
                    onClick={onOpenMemberConnections}
                  >
                    {t('google.onboarding.enterprise.memberGuideCta')}
                  </Button>
                ) : (
                  <Link
                    to={memberConnectionsPath}
                    data-testid="enterprise-handoff-member-link"
                    className="inline-flex items-center justify-center rounded-md border border-surface-border px-2.5 py-1.5 text-xs font-medium text-foreground hover:bg-muted"
                  >
                    {t('google.onboarding.enterprise.memberGuideCta')}
                  </Link>
                )}
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  onClick={() => copyValue('memberUrl', memberConnectionsAbsoluteUrl)}
                >
                  <Copy className="size-3.5" />
                  {copiedKey === 'memberUrl'
                    ? t('google.onboarding.copied')
                    : t('google.onboarding.enterprise.copyMemberLink')}
                </Button>
              </div>
            </div>

            {/* 3. Company Google Sign-In (RM-214) */}
            <div className="flex flex-col justify-between gap-2 rounded-xl border border-surface-border bg-background p-3">
              <div className="space-y-1">
                <p className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
                  <ShieldCheck className="size-3.5 text-brand" />
                  {t('google.onboarding.enterprise.signinHandoffTitle')}
                </p>
                <p className="text-xs text-muted-foreground">
                  {t('google.onboarding.enterprise.signinHandoffBody')}
                </p>
              </div>
              {onOpenGoogleSigninSettings ? (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  data-testid="enterprise-handoff-signin-btn"
                  onClick={onOpenGoogleSigninSettings}
                >
                  {t('google.onboarding.enterprise.signinHandoffCta')}
                </Button>
              ) : (
                <a
                  href="#google-signin-admin"
                  data-testid="enterprise-handoff-signin-link"
                  className="inline-flex items-center justify-center rounded-md border border-surface-border px-2.5 py-1.5 text-xs font-medium text-foreground hover:bg-muted"
                >
                  {t('google.onboarding.enterprise.signinHandoffCta')}
                </a>
              )}
            </div>
          </div>
        )}
      </CardContent>
    </Card>
  );
}
