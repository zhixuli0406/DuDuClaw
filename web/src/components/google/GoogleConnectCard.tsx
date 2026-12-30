import { useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import {
  CheckCircle2,
  Plug,
  AlertTriangle,
  ExternalLink,
  Copy,
  Loader2,
  ShieldAlert,
  KeyRound,
  RefreshCw,
} from 'lucide-react';
import { Badge, Button, Card, CardContent, CardHeader, CardTitle } from '@/components/mds';
import { GoogleDataDisclosure } from '@/components/GoogleDataDisclosure';
import { api } from '@/lib/api';
import { openExternalUrl } from '@/lib/external-link';
import { formatError } from '@/lib/toast';
import {
  deriveRecoveryCards,
  GOOGLE_ACCOUNTS_ORIGIN,
  type GcpStepUrls,
  type GoogleConnectionStageInfo,
  type GoogleExistingAppInfo,
} from '@/lib/google-onboarding';

export interface GoogleConnectCardProps {
  existingApp: GoogleExistingAppInfo;
  connection: GoogleConnectionStageInfo;
  revocationLocked?: boolean;
  testingMode?: boolean;
  stepUrls: GcpStepUrls;
  /**
   * Optional transient credentials from a pre-WP1 `client_secret_*.json` drop.
   * Stored only in a ref by the parent and cleared immediately on handoff.
   */
  consumeEphemeralCredentials?: () => { clientId: string; clientSecret: string } | null;
  onAuthorized: () => void;
  onConfigureApp?: () => void;
}

/**
 * Decoupled two-stage visual status and Stage-2 Account OAuth Authorization card.
 *
 * Stage 1 (App credentials stored) and Stage 2 (Google account OAuth authorized)
 * are always rendered independently so importing a `client_secret_*.json` file
 * never falsely reports that an account is already authorized.
 */
export function GoogleConnectCard({
  existingApp,
  connection,
  revocationLocked = false,
  testingMode,
  stepUrls,
  consumeEphemeralCredentials,
  onAuthorized,
  onConfigureApp,
}: GoogleConnectCardProps) {
  const intl = useIntl();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const [googleDataConfirmed, setGoogleDataConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [waiting, setWaiting] = useState(false);
  const [error, setError] = useState('');
  const [manualAuthUrl, setManualAuthUrl] = useState<string | null>(null);
  const [popupBlocked, setPopupBlocked] = useState(false);
  const [copiedUrl, setCopiedUrl] = useState(false);
  const pollRef = useRef<ReturnType<typeof setInterval> | null>(null);

  useEffect(() => {
    return () => {
      if (pollRef.current) clearInterval(pollRef.current);
    };
  }, []);

  const startPolling = useCallback((connectedBaseline: string | null) => {
    if (pollRef.current) clearInterval(pollRef.current);
    let attempts = 0;
    pollRef.current = setInterval(() => {
      attempts += 1;
      if (attempts > 100) {
        if (pollRef.current) clearInterval(pollRef.current);
        setWaiting(false);
        setError(intl.formatMessage({ id: 'integration.oauth.timeout' }));
        return;
      }
      void api.mcp.oauthStatus('google').then((status) => {
        if (status.error_code) {
          if (pollRef.current) clearInterval(pollRef.current);
          setWaiting(false);
          setError(intl.formatMessage({ id: `google.oauth.${status.error_code}` }));
          return;
        }
        const fresh = status.authenticated && !!status.connected_at && status.connected_at !== connectedBaseline;
        if (fresh) {
          if (pollRef.current) clearInterval(pollRef.current);
          setWaiting(false);
          setManualAuthUrl(null);
          setPopupBlocked(false);
          onAuthorized();
        }
      }).catch(() => {
        /* Keep polling until timeout on transient network blips. */
      });
    }, 3000);
  }, [intl, onAuthorized]);

  const handleConnect = async () => {
    if (!googleDataConfirmed || busy || revocationLocked || !existingApp.available) return;
    setBusy(true);
    setError('');
    setPopupBlocked(false);
    setCopiedUrl(false);
    try {
      const current = await api.googleCredentials.get();
      const replacing = ['service_account', 'apps_script'].includes(current.effective);
      if (replacing && !confirm(intl.formatMessage({ id: 'google.cred.oauthReplaceConfirm' }))) {
        return;
      }
      await api.googleCredentials.set({
        mode: 'oauth',
        ...(testingMode === undefined ? {} : { testing: testingMode }),
        ...(replacing ? { replace_confirmed: true } : {}),
      });

      const statusBefore = await api.mcp.oauthStatus('google');
      const ephemeral = consumeEphemeralCredentials?.() ?? null;
      const { auth_url } = await api.mcp.oauthStart(
        'google',
        ephemeral?.clientId,
        ephemeral?.clientSecret,
        true,
      );
      setGoogleDataConfirmed(false);

      const opened = await openExternalUrl(auth_url, {
        allowedOrigins: [GOOGLE_ACCOUNTS_ORIGIN],
      });
      if (!opened.opened && !opened.blocked) {
        setError(t('google.onboarding.connect.invalidAuthUrl'));
        return;
      }
      setManualAuthUrl(opened.url);
      setPopupBlocked(opened.blocked);
      setWaiting(true);
      startPolling(statusBefore.connected_at ?? null);
    } catch (err) {
      setError(formatError(err));
    } finally {
      setBusy(false);
    }
  };

  const copyManualUrl = () => {
    if (!manualAuthUrl) return;
    void navigator.clipboard
      .writeText(manualAuthUrl)
      .then(() => setCopiedUrl(true))
      .catch(() => setError(t('google.wizard.copyFailed')));
  };

  const recoveryCards = deriveRecoveryCards({
    revocationLocked,
    appAvailable: existingApp.available,
    accountConnected: connection.connected,
    needsReconnect: connection.status === 'needs_reconnect',
    testingWarning: connection.testing_warning,
    errorCode: connection.error_code,
    missingRedirectUris: existingApp.missing_redirect_uris,
    stepUrls,
  });

  return (
    <div className="space-y-4" data-testid="google-connect-card">
      {/* Two-Stage Decoupled Visual Status Indicator */}
      <div
        className="grid gap-3 sm:grid-cols-2"
        aria-label={t('google.onboarding.stages.ariaLabel')}
      >
        <div
          data-testid="google-stage-credentials"
          className={`rounded-xl border p-3.5 ${
            existingApp.available
              ? 'border-success/40 bg-success/5'
              : 'border-surface-border bg-muted/20'
          }`}
        >
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-muted-foreground">
              {t('google.onboarding.stages.stage1Label')}
            </span>
            <Badge className={existingApp.available ? 'bg-success/15 text-success' : '' } variant={existingApp.available ? 'default' : 'secondary'}>
              {existingApp.available
                ? t('google.onboarding.stages.credentialsStored')
                : t('google.onboarding.stages.credentialsMissing')}
            </Badge>
          </div>
          <p className="mt-1.5 text-sm font-medium text-foreground">
            {existingApp.available
              ? t('google.onboarding.stages.stage1ReadyTitle')
              : t('google.onboarding.stages.stage1PendingTitle')}
          </p>
          {existingApp.available && (
            <p className="mt-1 break-all font-mono text-[11px] text-muted-foreground">
              {existingApp.client_id}
              {existingApp.has_secret && ` · ${existingApp.secret_masked || '••••'}`}
            </p>
          )}
        </div>

        <div
          data-testid="google-stage-authorization"
          className={`rounded-xl border p-3.5 ${
            revocationLocked
              ? 'border-destructive/40 bg-destructive/5'
              : connection.connected
                ? 'border-success/40 bg-success/5'
                : 'border-warning/40 bg-warning/5'
          }`}
        >
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-muted-foreground">
              {t('google.onboarding.stages.stage2Label')}
            </span>
            <Badge
              className={
                revocationLocked
                  ? 'bg-destructive/15 text-destructive'
                  : connection.connected
                    ? 'bg-success/15 text-success'
                    : 'bg-warning/15 text-warning'
              }
            >
              {revocationLocked
                ? t('google.onboarding.stages.revocationLocked')
                : connection.connected
                  ? t('google.onboarding.stages.accountAuthorized')
                  : connection.status === 'needs_reconnect'
                    ? t('google.onboarding.stages.needsReconnect')
                    : t('google.onboarding.stages.notAuthorizedYet')}
            </Badge>
          </div>
          <p className="mt-1.5 text-sm font-medium text-foreground">
            {revocationLocked
              ? t('google.onboarding.stages.stage2LockedTitle')
              : connection.connected
                ? t('google.onboarding.stages.stage2DoneTitle')
                : t('google.onboarding.stages.stage2PendingTitle')}
          </p>
          {connection.account_email && (
            <p className="mt-1 break-all text-xs text-muted-foreground">
              {connection.account_email}
            </p>
          )}
        </div>
      </div>

      {/* Blame-free recovery cards */}
      {recoveryCards.map((card) => (
        <div
          key={card.kind}
          data-testid={`google-recovery-${card.kind}`}
          role={card.severity === 'error' ? 'alert' : 'status'}
          className={`space-y-2 rounded-xl border p-3.5 text-xs ${
            card.severity === 'error'
              ? 'border-destructive/30 bg-destructive/10 text-destructive'
              : card.severity === 'warning'
                ? 'border-warning/40 bg-warning/10 text-foreground'
                : 'border-brand/30 bg-brand/5 text-foreground'
          }`}
        >
          <div className="flex items-start gap-2">
            {card.severity === 'error' ? (
              <ShieldAlert className="mt-0.5 size-4 shrink-0" />
            ) : (
              <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warning" />
            )}
            <div className="space-y-1">
              <p className="font-medium">{t(`google.onboarding.recovery.${card.kind}.title`)}</p>
              <p className="text-muted-foreground">{t(`google.onboarding.recovery.${card.kind}.body`)}</p>
            </div>
          </div>
          {card.deepLinkUrl && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => void openExternalUrl(card.deepLinkUrl!)}
            >
              <ExternalLink className="size-3.5" />
              {t(`google.onboarding.recovery.${card.kind}.action`)}
            </Button>
          )}
        </div>
      ))}

      {/* Prominent Stage-2 Connect Account Action Card */}
      {!revocationLocked && existingApp.available && (
        <Card data-testid="google-connect-action-card" className="border-brand/30">
          <CardHeader className="pb-2">
            <CardTitle className="flex items-center gap-2 text-base">
              {connection.connected ? (
                <CheckCircle2 className="size-4 text-success" />
              ) : (
                <Plug className="size-4 text-brand" />
              )}
              {connection.connected
                ? t('google.onboarding.connect.connectedCardTitle')
                : t('google.onboarding.connect.actionCardTitle')}
            </CardTitle>
          </CardHeader>
          <CardContent className="space-y-4">
            <p className="text-sm text-muted-foreground">
              {connection.connected
                ? t('google.onboarding.connect.connectedCardHint')
                : t('google.onboarding.connect.actionCardHint')}
            </p>

            <GoogleDataDisclosure
              confirmed={googleDataConfirmed}
              onConfirmedChange={setGoogleDataConfirmed}
            />

            {error && (
              <p role="alert" className="rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive">
                {error}
              </p>
            )}

            <div className="flex flex-wrap items-center gap-2">
              <Button
                type="button"
                variant="brand"
                disabled={busy || !googleDataConfirmed}
                onClick={() => void handleConnect()}
              >
                {busy ? (
                  <Loader2 className="size-4 animate-spin" />
                ) : connection.connected ? (
                  <RefreshCw className="size-4" />
                ) : (
                  <Plug className="size-4" />
                )}
                {connection.connected
                  ? t('google.onboarding.connect.reconnectButton')
                  : t('google.onboarding.connect.connectNowButton')}
              </Button>
              {onConfigureApp && (
                <Button type="button" variant="outline" disabled={busy} onClick={onConfigureApp}>
                  <KeyRound className="size-4" />
                  {t('google.onboarding.connect.replaceAppButton')}
                </Button>
              )}
            </div>

            {waiting && (
              <div role="status" className="flex items-center gap-2 text-xs text-brand">
                <Loader2 className="size-3.5 animate-spin" />
                <span>{t('google.waiting')}</span>
              </div>
            )}

            {manualAuthUrl && (
              <div
                data-testid="google-connect-manual-fallback"
                role="status"
                className={`space-y-2 rounded-lg border p-3 text-xs ${
                  popupBlocked
                    ? 'border-warning/40 bg-warning/10'
                    : 'border-surface-border bg-muted/30'
                }`}
              >
                <p className="font-medium text-foreground">
                  {popupBlocked
                    ? t('google.onboarding.popupBlocked.title')
                    : t('mcp.oauth.manualUrlHint')}
                </p>
                {popupBlocked && (
                  <p className="text-muted-foreground">
                    {t('google.onboarding.popupBlocked.hint')}
                  </p>
                )}
                <p className="select-all break-all font-mono text-[11px] text-foreground">
                  {manualAuthUrl}
                </p>
                <div className="flex flex-wrap gap-2">
                  <a
                    href={manualAuthUrl}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="inline-flex items-center gap-1.5 rounded-md border border-surface-border bg-background px-2.5 py-1.5 text-xs font-medium text-brand hover:underline"
                  >
                    <ExternalLink className="size-3.5" />
                    {t('google.onboarding.popupBlocked.openLink')}
                  </a>
                  <Button type="button" size="sm" variant="outline" onClick={copyManualUrl}>
                    <Copy className="size-3.5" />
                    {copiedUrl ? t('google.onboarding.copied') : t('common.copy')}
                  </Button>
                </div>
              </div>
            )}
          </CardContent>
        </Card>
      )}
    </div>
  );
}
