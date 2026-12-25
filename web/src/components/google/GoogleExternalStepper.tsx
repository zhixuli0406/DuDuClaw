import { useMemo, useState } from 'react';
import { useIntl } from 'react-intl';
import {
  ExternalLink,
  Copy,
  Lock,
  Unlock,
  CheckCircle2,
  AlertTriangle,
  Sparkles,
  Mail,
  Search,
  FileText,
  Calendar,
  Table2,
  ChevronDown,
} from 'lucide-react';
import { Badge, Button, Card, CardContent, Checkbox, Input } from '@/components/mds';
import { IntegrationConnectPanel } from '@/components/IntegrationConnectPanel';
import { openExternalUrl } from '@/lib/external-link';
import {
  buildGcpStepUrls,
  deriveAllRedirectUris,
  extractGcpProjectId,
  inferAccountKind,
  type AccountKind,
} from '@/lib/google-onboarding';
import {
  GoogleClientJsonDropzone,
  type ImportedGoogleClientResult,
} from './GoogleClientJsonDropzone';

const CAPABILITIES = [
  { icon: Search, id: 'google.cap.search' },
  { icon: Mail, id: 'google.cap.read' },
  { icon: FileText, id: 'google.cap.draft' },
  { icon: Calendar, id: 'google.cap.calendar' },
  { icon: Table2, id: 'google.cap.sheetsRead' },
] as const;

export interface GoogleExternalStepperProps {
  accountEmail: string;
  onAccountEmailChange: (email: string) => void;
  accountKind: AccountKind;
  onAccountKindChange: (kind: AccountKind) => void;
  lockedProjectId: string;
  onLockedProjectIdChange: (projectId: string) => void;
  testingMode: boolean;
  onTestingModeChange: (testing: boolean) => void;
  homeRedirectUri: string;
  requiredScopes: readonly string[];
  allowInstalledClient?: boolean;
  chatRead: boolean;
  onChatReadChange: (enabled: boolean) => void;
  onSaveChatRead: () => void;
  busy: boolean;
  onJsonImported: (result: ImportedGoogleClientResult) => void;
  onManualConnected: () => void;
  onSwitchToServiceAccount?: () => void;
}

/**
 * Track 3 — External Browser Step-by-Step Guided Cards.
 *
 * Works identically on self-hosted headless servers (Docker / remote Linux Web)
 * and as a zero-lock fallback on Desktop:
 * - Dynamic Project ID extractor & lock that live-updates every GCP deep link
 * - Batch `apis/enableflow` deep link (enables all 8 core APIs in one click)
 * - Parameterized `project` / `authuser` / `hl=en` console links
 * - One-click copy for all 3 DuDuClaw OAuth Redirect URIs
 * - Zero-Exposure `client_secret_*.json` dropzone + collapsible manual fallback
 */
export function GoogleExternalStepper({
  accountEmail,
  onAccountEmailChange,
  accountKind,
  onAccountKindChange,
  lockedProjectId,
  onLockedProjectIdChange,
  testingMode,
  onTestingModeChange,
  homeRedirectUri,
  requiredScopes,
  allowInstalledClient = false,
  chatRead,
  onChatReadChange,
  onSaveChatRead,
  busy,
  onJsonImported,
  onManualConnected,
  onSwitchToServiceAccount,
}: GoogleExternalStepperProps) {
  const intl = useIntl();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const [projectInput, setProjectInput] = useState(lockedProjectId);
  const [projectError, setProjectError] = useState('');
  const [includeMeetApi, setIncludeMeetApi] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [copyError, setCopyError] = useState('');
  const [manualFallbackOpen, setManualFallbackOpen] = useState(false);

  const redirectUris = useMemo(() => deriveAllRedirectUris(homeRedirectUri), [homeRedirectUri]);
  const stepUrls = useMemo(
    () =>
      buildGcpStepUrls({
        lockedProjectId,
        authUser: accountEmail,
        includeChatApi: chatRead,
        includeMeetApi,
      }),
    [lockedProjectId, accountEmail, chatRead, includeMeetApi],
  );

  const isInternalWorkspace = accountKind === 'workspace_internal';

  const handleLockProjectId = () => {
    setProjectError('');
    const extracted = extractGcpProjectId(projectInput);
    if (!extracted) {
      setProjectError(t('google.onboarding.project.invalid'));
      return;
    }
    setProjectInput(extracted);
    onLockedProjectIdChange(extracted);
  };

  const handleUnlockProjectId = () => {
    setProjectError('');
    onLockedProjectIdChange('');
  };

  const copyText = (key: string, text: string) => {
    setCopyError('');
    void navigator.clipboard
      .writeText(text)
      .then(() => setCopiedKey(key))
      .catch(() => setCopyError(t('google.wizard.copyFailed')));
  };

  const handleOpenConsole = (url: string) => {
    void openExternalUrl(url, { allowedOrigins: ['https://console.cloud.google.com'] });
  };

  const handleEmailChange = (nextEmail: string) => {
    onAccountEmailChange(nextEmail);
    if (nextEmail.includes('@')) {
      const inferred = inferAccountKind(nextEmail);
      onAccountKindChange(inferred);
      onTestingModeChange(inferred !== 'workspace_internal');
    }
  };

  return (
    <div className="space-y-4" data-testid="google-external-stepper">
      {copyError && (
        <p role="alert" className="text-xs text-destructive">{copyError}</p>
      )}

      {/* Step 1: Target Account & Audience Type */}
      <Card>
        <CardContent className="space-y-3 py-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-sm font-medium text-foreground">
              1. {t('google.onboarding.step.account.title')}
            </h3>
            {isInternalWorkspace && (
              <Badge className="bg-success/15 text-success">
                {t('google.onboarding.step.account.internalSkipsBadge')}
              </Badge>
            )}
          </div>
          <p className="text-xs text-muted-foreground">
            {t('google.onboarding.step.account.hint')}
          </p>
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <label htmlFor="google-onboarding-email" className="text-xs font-medium text-muted-foreground">
                {t('google.onboarding.step.account.emailLabel')}
              </label>
              <Input
                id="google-onboarding-email"
                type="email"
                value={accountEmail}
                placeholder="you@example.com"
                onChange={(event) => handleEmailChange(event.target.value)}
              />
            </div>
            <div className="space-y-1">
              <span className="block text-xs font-medium text-muted-foreground">
                {t('google.onboarding.step.account.kindLabel')}
              </span>
              <div className="flex flex-wrap gap-1.5" role="group" aria-label={t('google.onboarding.step.account.kindLabel')}>
                {(
                  [
                    ['personal_gmail', 'google.onboarding.kind.personal'],
                    ['workspace_internal', 'google.onboarding.kind.workspaceInternal'],
                    ['workspace_external', 'google.onboarding.kind.workspaceExternal'],
                  ] as const
                ).map(([kind, labelId]) => (
                  <Button
                    key={kind}
                    type="button"
                    size="sm"
                    variant={accountKind === kind ? 'default' : 'outline'}
                    onClick={() => {
                      onAccountKindChange(kind);
                      onTestingModeChange(kind !== 'workspace_internal');
                    }}
                  >
                    {t(labelId)}
                  </Button>
                ))}
              </div>
            </div>
          </div>
        </CardContent>
      </Card>

      {/* Step 2: Create / Select Project & Lock Dynamic Project ID */}
      <Card>
        <CardContent className="space-y-3 py-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-sm font-medium text-foreground">
              2. {t('google.onboarding.project.title')}
            </h3>
            {lockedProjectId ? (
              <Badge data-testid="locked-project-badge" className="gap-1 bg-success/15 text-success">
                <Lock className="size-3" />
                {t('google.onboarding.project.lockedBadge', { projectId: lockedProjectId })}
              </Badge>
            ) : (
              <Badge variant="secondary">{t('google.onboarding.project.unlockedBadge')}</Badge>
            )}
          </div>
          <p className="text-xs text-muted-foreground">
            {t('google.onboarding.project.hint')}
          </p>
          <div className="flex flex-wrap gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => handleOpenConsole(stepUrls.projectCreate)}
            >
              <ExternalLink className="size-3.5" />
              {t('google.onboarding.project.openCreate')}
            </Button>
          </div>
          <div className="flex flex-col gap-2 sm:flex-row">
            <Input
              aria-label={t('google.onboarding.project.inputLabel')}
              value={projectInput}
              disabled={Boolean(lockedProjectId)}
              placeholder={t('google.onboarding.project.placeholder')}
              onChange={(event) => {
                setProjectInput(event.target.value);
                setProjectError('');
              }}
            />
            {lockedProjectId ? (
              <Button type="button" variant="outline" onClick={handleUnlockProjectId}>
                <Unlock className="size-3.5" />
                {t('google.onboarding.project.unlock')}
              </Button>
            ) : (
              <Button
                type="button"
                variant="brand"
                disabled={!projectInput.trim()}
                onClick={handleLockProjectId}
              >
                <Lock className="size-3.5" />
                {t('google.onboarding.project.lock')}
              </Button>
            )}
          </div>
          {projectError && (
            <p role="alert" className="text-xs text-destructive">{projectError}</p>
          )}
        </CardContent>
      </Card>

      {/* Step 3: Batch Enable APIs (1-click apis/enableflow) */}
      <Card>
        <CardContent className="space-y-3 py-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-sm font-medium text-foreground">
              3. {t('google.onboarding.apis.title')}
            </h3>
            <Badge variant="secondary" className="gap-1">
              <Sparkles className="size-3" />
              {t('google.onboarding.apis.batchBadge')}
            </Badge>
          </div>
          <p className="text-xs text-muted-foreground">
            {t('google.onboarding.apis.hint')}
          </p>
          <div className="flex flex-wrap items-center gap-4 text-xs">
            <label className="flex items-center gap-2">
              <Checkbox checked={chatRead} onCheckedChange={(v) => onChatReadChange(v === true)} />
              <span>{t('google.chatRead.title')}</span>
            </label>
            <Button type="button" size="sm" variant="outline" disabled={busy} onClick={onSaveChatRead}>
              {t('google.wizard.saveChat')}
            </Button>
            <label className="flex items-center gap-2">
              <Checkbox checked={includeMeetApi} onCheckedChange={(v) => setIncludeMeetApi(v === true)} />
              <span>{t('google.onboarding.apis.includeMeet')}</span>
            </label>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <a
              data-testid="google-batch-enable-apis-link"
              href={stepUrls.enableApis}
              target="_blank"
              rel="noopener noreferrer"
              onClick={(event) => {
                event.preventDefault();
                handleOpenConsole(stepUrls.enableApis);
              }}
              className="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3 py-2 text-xs font-medium text-brand-foreground hover:opacity-90"
            >
              <ExternalLink className="size-3.5" />
              {t('google.onboarding.apis.openEnableFlow')}
            </a>
          </div>
        </CardContent>
      </Card>

      {/* Step 4: Branding, Audience & Data Access Scopes */}
      <Card>
        <CardContent className="space-y-3 py-4">
          <h3 className="text-sm font-medium text-foreground">
            4. {t('google.onboarding.consent.title')}
          </h3>
          <p className="text-xs text-muted-foreground">
            {isInternalWorkspace
              ? t('google.onboarding.consent.internalHint')
              : t('google.onboarding.consent.externalHint')}
          </p>
          <div className="flex flex-wrap gap-2">
            {(
              [
                ['branding', stepUrls.branding, 'google.wizard.branding'],
                ['audience', stepUrls.audience, 'google.wizard.audience'],
                ['scopes', stepUrls.scopes, 'google.wizard.scopes'],
              ] as const
            ).map(([key, url, labelId]) => (
              <a
                key={key}
                data-testid={`google-deeplink-${key}`}
                href={url}
                target="_blank"
                rel="noopener noreferrer"
                onClick={(event) => {
                  event.preventDefault();
                  handleOpenConsole(url);
                }}
                className="inline-flex items-center gap-1 rounded-md border border-surface-border px-2.5 py-1.5 text-xs font-medium text-brand hover:bg-muted/40"
              >
                <ExternalLink className="size-3" />
                {t(labelId)}
              </a>
            ))}
          </div>

          {!isInternalWorkspace && (
            <label className="flex items-start gap-2 text-xs text-foreground">
              <Checkbox
                checked={testingMode}
                onCheckedChange={(v) => onTestingModeChange(v === true)}
              />
              <span>{t('google.wizard.testing')}</span>
            </label>
          )}

          {requiredScopes.length > 0 && (
            <div className="space-y-2 rounded-lg border border-surface-border bg-muted/20 p-3">
              <p className="text-xs text-foreground">{t('google.wizard.scopeList')}</p>
              <p className="break-all font-mono text-[11px] text-muted-foreground">
                {requiredScopes.join(',')}
              </p>
              <Button
                type="button"
                size="sm"
                variant="outline"
                onClick={() => copyText('scopes', requiredScopes.join(','))}
              >
                <Copy className="size-3.5" />
                {copiedKey === 'scopes' ? t('google.onboarding.copied') : t('common.copy')}
              </Button>
            </div>
          )}
        </CardContent>
      </Card>

      {/* Step 5: All 3 OAuth Redirect URIs + Create Client (hl=en) */}
      <Card>
        <CardContent className="space-y-3 py-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-sm font-medium text-foreground">
              5. {t('google.onboarding.redirects.title')}
            </h3>
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={!redirectUris}
              onClick={() => redirectUris && copyText('all-redirects', redirectUris.all.join('\n'))}
            >
              <Copy className="size-3.5" />
              {copiedKey === 'all-redirects'
                ? t('google.onboarding.copied')
                : t('google.onboarding.redirects.copyAll')}
            </Button>
          </div>
          <p className="text-xs text-muted-foreground">
            {t('google.onboarding.redirects.hint')}
          </p>

          {redirectUris ? (
            <ul className="space-y-2" data-testid="google-all-redirect-uris">
              {(
                [
                  ['home', redirectUris.home, 'google.onboarding.redirects.homeLabel'],
                  ['personal', redirectUris.personal, 'google.onboarding.redirects.personalLabel'],
                  ['signin', redirectUris.signin, 'google.onboarding.redirects.signinLabel'],
                ] as const
              ).map(([key, uri, labelId]) => (
                <li
                  key={key}
                  className="flex flex-col gap-1.5 rounded-lg border border-surface-border bg-muted/20 p-2.5 sm:flex-row sm:items-center sm:justify-between"
                >
                  <div className="min-w-0 space-y-0.5">
                    <span className="block text-[11px] font-medium text-muted-foreground">
                      {t(labelId)}
                    </span>
                    <code className="block select-all break-all text-xs text-foreground">
                      {uri}
                    </code>
                  </div>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    onClick={() => copyText(key, uri)}
                  >
                    {copiedKey === key ? (
                      <CheckCircle2 className="size-3.5 text-success" />
                    ) : (
                      <Copy className="size-3.5" />
                    )}
                    {copiedKey === key ? t('google.onboarding.copied') : t('common.copy')}
                  </Button>
                </li>
              ))}
            </ul>
          ) : (
            <div role="alert" className="flex items-start gap-2 rounded-lg border border-warning/40 bg-warning/10 p-3 text-xs text-warning">
              <AlertTriangle className="mt-0.5 size-4 shrink-0" />
              <span>{t('google.wizard.redirectUnavailable')}</span>
            </div>
          )}

          <div className="flex flex-wrap items-center gap-2 pt-1">
            <a
              data-testid="google-deeplink-create-client"
              href={stepUrls.createClient}
              target="_blank"
              rel="noopener noreferrer"
              onClick={(event) => {
                event.preventDefault();
                handleOpenConsole(stepUrls.createClient);
              }}
              className="inline-flex items-center gap-1.5 rounded-lg bg-brand px-3 py-2 text-xs font-medium text-brand-foreground hover:opacity-90"
            >
              <ExternalLink className="size-3.5" />
              {t('google.onboarding.redirects.openCreateClient')}
            </a>
            <span className="text-[11px] text-muted-foreground">
              {t('google.onboarding.redirects.aiAgentNote')}
            </span>
          </div>
        </CardContent>
      </Card>

      {/* Step 6: Zero-Exposure `client_secret_*.json` Dropzone */}
      <GoogleClientJsonDropzone
        expectedRedirectUris={redirectUris ? redirectUris.all : []}
        clientsConsoleUrl={stepUrls.clientsList}
        allowInstalled={allowInstalledClient}
        onImported={(result) => {
          if (result.projectId && !lockedProjectId) {
            setProjectInput(result.projectId);
            onLockedProjectIdChange(result.projectId);
          }
          onJsonImported(result);
        }}
        onSwitchToServiceAccount={onSwitchToServiceAccount}
      />

      {/* Collapsible manual Client ID / Secret fallback */}
      <div className="rounded-xl border border-surface-border">
        <button
          type="button"
          aria-expanded={manualFallbackOpen}
          className="flex w-full items-center justify-between px-4 py-3 text-left text-xs font-medium text-muted-foreground hover:text-foreground"
          onClick={() => setManualFallbackOpen((open) => !open)}
        >
          <span>{t('google.onboarding.manualFallback.toggle')}</span>
          <ChevronDown className={`size-4 transition-transform ${manualFallbackOpen ? 'rotate-180' : ''}`} />
        </button>
        {manualFallbackOpen && (
          <div className="border-t border-surface-border p-4">
            <IntegrationConnectPanel
              providerId="google"
              prefix="google"
              headerIcon={Mail}
              consoleUrl={stepUrls.clientsList}
              consoleLabel="Google Cloud Console"
              clientIdPlaceholder="xxxxxxxx.apps.googleusercontent.com"
              clientSecretPlaceholder="GOCSPX-..."
              capabilities={CAPABILITIES}
              testing={testingMode}
              hideRedirect
              onConnected={onManualConnected}
            />
          </div>
        )}
      </div>
    </div>
  );
}
