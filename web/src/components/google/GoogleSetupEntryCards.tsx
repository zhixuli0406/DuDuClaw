import { useIntl } from 'react-intl';
import {
  Sparkles,
  Monitor,
  Globe,
  CheckCircle2,
  ShieldCheck,
  Repeat,
  ArrowRight,
  KeyRound,
  FileCode2,
} from 'lucide-react';
import { Badge, Button, Card, CardContent } from '@/components/mds';
import type {
  GoogleConnectionStageInfo,
  GoogleExistingAppInfo,
  OnboardingEntryMode,
} from '@/lib/google-onboarding';

export interface GoogleSetupEntryCardsProps {
  isDesktop: boolean;
  desktopDriverAvailable: boolean;
  existingApp: GoogleExistingAppInfo;
  connection: GoogleConnectionStageInfo;
  onSelectEntry: (mode: OnboardingEntryMode) => void;
  onSelectNonOAuthPath: (path: 'delegation' | 'bridge') => void;
}

/**
 * Entry cards for the v1.90.0 (RM-247) Google onboarding flow:
 * - Plain-language privacy & 3 human-only checkpoints narrative
 * - Pre-flight Reuse Existing App banner when an OAuth app is already stored
 * - P0 primary entry: Automatic headed browser setup (WP3 driver seam)
 * - Self-hosted / headless fallback: External browser stepper + JSON dropzone
 * - Secondary non-OAuth enterprise paths: Service Account & Apps Script bridge
 */
export function GoogleSetupEntryCards({
  isDesktop,
  desktopDriverAvailable,
  existingApp,
  connection,
  onSelectEntry,
  onSelectNonOAuthPath,
}: GoogleSetupEntryCardsProps) {
  const intl = useIntl();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);

  return (
    <div className="space-y-4" data-testid="google-onboarding-entry">
      {/* Environment detection & plain-language 3-checkpoint promise */}
      <div className="rounded-xl border border-surface-border bg-muted/25 p-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2 text-sm font-medium text-foreground">
            <ShieldCheck className="size-4 text-brand" />
            <span>{t('google.onboarding.promise.title')}</span>
          </div>
          <Badge variant="secondary" className="gap-1.5 text-[11px]" data-testid="google-env-badge">
            {isDesktop ? <Monitor className="size-3" /> : <Globe className="size-3" />}
            {isDesktop
              ? t('google.onboarding.env.desktop')
              : t('google.onboarding.env.webServer')}
          </Badge>
        </div>
        <p className="mt-1.5 text-xs text-muted-foreground">
          {t('google.onboarding.promise.subtitle')}
        </p>
        <ol className="mt-3 grid gap-2 text-xs sm:grid-cols-3">
          {(['signin', 'policy', 'consent'] as const).map((checkpoint, index) => (
            <li
              key={checkpoint}
              className="flex items-start gap-2 rounded-lg border border-surface-border bg-background/80 p-2.5"
            >
              <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-brand/15 text-[11px] font-semibold text-brand">
                {index + 1}
              </span>
              <span className="text-foreground">
                {t(`google.onboarding.checkpoint.${checkpoint}`)}
              </span>
            </li>
          ))}
        </ol>
      </div>

      {/* Pre-flight Reuse Existing App Card (Owner Test Boundary #5 & #4) */}
      {existingApp.available && (
        <Card
          data-testid="google-reuse-existing-card"
          className="border-success/40 bg-success/5"
        >
          <CardContent className="flex flex-col gap-3 py-4 sm:flex-row sm:items-center sm:justify-between">
            <div className="space-y-1">
              <div className="flex flex-wrap items-center gap-2">
                <Repeat className="size-4 text-success" />
                <h3 className="text-sm font-semibold text-foreground">
                  {t('google.onboarding.reuse.title')}
                </h3>
                <Badge className="bg-success/15 text-success">
                  {connection.connected
                    ? t('google.onboarding.stages.accountAuthorized')
                    : t('google.onboarding.stages.credentialsStored')}
                </Badge>
              </div>
              <p className="text-xs text-muted-foreground">
                {connection.connected
                  ? t('google.onboarding.reuse.hintConnected')
                  : t('google.onboarding.reuse.hintPendingAuth')}
              </p>
              <p className="break-all font-mono text-[11px] text-muted-foreground">
                {existingApp.client_id}
              </p>
            </div>
            <Button
              type="button"
              variant="brand"
              className="shrink-0"
              onClick={() => onSelectEntry('reuse_existing')}
            >
              {connection.connected
                ? t('google.onboarding.reuse.ctaAddAccount')
                : t('google.onboarding.reuse.ctaConnectNow')}
              <ArrowRight className="size-4" />
            </Button>
          </CardContent>
        </Card>
      )}

      {/* P0 Primary Entry Card: Automatic Headed Browser Setup (WP3 Hook) */}
      <Card
        data-testid="google-desktop-auto-card"
        className={isDesktop ? 'border-brand/50 bg-brand/[0.03]' : 'border-surface-border'}
      >
        <CardContent className="space-y-3 py-4">
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div className="space-y-1">
              <div className="flex flex-wrap items-center gap-2">
                <Sparkles className="size-4 text-brand" />
                <h3 className="text-sm font-semibold text-foreground">
                  {t('google.onboarding.mode.desktopAuto.title')}
                </h3>
                {isDesktop && (
                  <Badge className="bg-brand/15 text-brand">
                    {t('google.onboarding.badge.recommended')}
                  </Badge>
                )}
                {!isDesktop && (
                  <Badge variant="secondary">
                    {t('google.onboarding.badge.desktopOnly')}
                  </Badge>
                )}
                {isDesktop && !desktopDriverAvailable && (
                  <Badge variant="secondary">
                    {t('google.onboarding.badge.driverPending')}
                  </Badge>
                )}
              </div>
              <p className="text-xs text-muted-foreground">
                {t('google.onboarding.mode.desktopAuto.desc')}
              </p>
            </div>
            <Button
              type="button"
              variant={isDesktop ? 'brand' : 'outline'}
              onClick={() => onSelectEntry('desktop_auto')}
            >
              {isDesktop && desktopDriverAvailable
                ? t('google.onboarding.mode.desktopAuto.start')
                : t('google.onboarding.mode.desktopAuto.preview')}
              <ArrowRight className="size-4" />
            </Button>
          </div>
        </CardContent>
      </Card>

      {/* Track 3 Card: External Browser Step-by-Step + One-Click JSON Import */}
      <Card
        data-testid="google-external-stepper-card"
        className={!isDesktop ? 'border-brand/50 bg-brand/[0.03]' : 'border-surface-border'}
      >
        <CardContent className="flex flex-col gap-3 py-4 sm:flex-row sm:items-center sm:justify-between">
          <div className="space-y-1">
            <div className="flex flex-wrap items-center gap-2">
              <Globe className="size-4 text-brand" />
              <h3 className="text-sm font-semibold text-foreground">
                {t('google.onboarding.mode.external.title')}
              </h3>
              {!isDesktop && (
                <Badge className="bg-brand/15 text-brand">
                  {t('google.onboarding.badge.recommendedForServer')}
                </Badge>
              )}
            </div>
            <p className="text-xs text-muted-foreground">
              {t('google.onboarding.mode.external.desc')}
            </p>
            <ul className="flex flex-wrap gap-x-3 gap-y-1 pt-0.5 text-[11px] text-muted-foreground">
              <li className="inline-flex items-center gap-1">
                <CheckCircle2 className="size-3 text-success" />
                {t('google.onboarding.mode.external.perkBatchApis')}
              </li>
              <li className="inline-flex items-center gap-1">
                <CheckCircle2 className="size-3 text-success" />
                {t('google.onboarding.mode.external.perkJsonDrop')}
              </li>
              <li className="inline-flex items-center gap-1">
                <CheckCircle2 className="size-3 text-success" />
                {t('google.onboarding.mode.external.perkThreeRedirects')}
              </li>
            </ul>
          </div>
          <Button
            type="button"
            variant={!isDesktop ? 'brand' : 'outline'}
            className="shrink-0"
            onClick={() => onSelectEntry('external_stepper')}
          >
            {t('google.onboarding.mode.external.start')}
            <ArrowRight className="size-4" />
          </Button>
        </CardContent>
      </Card>

      {/* Non-OAuth Enterprise / Alternative Paths */}
      <div className="space-y-2 pt-1">
        <p className="text-xs font-medium text-muted-foreground">
          {t('google.onboarding.otherPaths.heading')}
        </p>
        <div className="grid gap-2 sm:grid-cols-2">
          <Button
            type="button"
            variant="outline"
            className="h-auto justify-start gap-2.5 py-2.5 text-left"
            onClick={() => onSelectNonOAuthPath('delegation')}
          >
            <KeyRound className="size-4 shrink-0 text-muted-foreground" />
            <span className="text-xs">{t('google.wizard.path.delegation')}</span>
          </Button>
          <Button
            type="button"
            variant="outline"
            className="h-auto justify-start gap-2.5 py-2.5 text-left"
            onClick={() => onSelectNonOAuthPath('bridge')}
          >
            <FileCode2 className="size-4 shrink-0 text-muted-foreground" />
            <span className="text-xs">{t('google.wizard.path.bridge')}</span>
          </Button>
        </div>
      </div>
    </div>
  );
}
