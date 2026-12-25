import { useIntl } from 'react-intl';
import {
  Sparkles,
  ShieldCheck,
  Hand,
  Play,
  ArrowRightLeft,
  Loader2,
  AlertTriangle,
  CheckCircle2,
  Circle,
  Lock,
  XCircle,
} from 'lucide-react';
import { Badge, Button, Card, CardContent } from '@/components/mds';
import type { BuilderState } from '@/lib/google-auto-builder';
import type {
  DesktopOnboardingHandle,
  HumanCheckpointReason,
} from '@/lib/google-onboarding-bridge';

const CHECKPOINTS: ReadonlyArray<{
  reason: HumanCheckpointReason;
  testId: string;
  labelKey: string;
}> = [
  {
    reason: 'google_signin_passkey',
    testId: 'google-checkpoint-signin',
    labelKey: 'google.onboarding.checkpoint.signin',
  },
  {
    reason: 'policy_checkbox',
    testId: 'google-checkpoint-policy',
    labelKey: 'google.onboarding.checkpoint.policy',
  },
  {
    reason: 'oauth_consent',
    testId: 'google-checkpoint-consent',
    labelKey: 'google.onboarding.checkpoint.consent',
  },
];

const STATE_LABEL_KEYS: Partial<Record<BuilderState, string>> = {
  preflight_reuse_check: 'google.onboarding.desktop.state.preflight_reuse_check',
  launch_headed_browser: 'google.onboarding.desktop.state.launch_headed_browser',
  await_google_signin: 'google.onboarding.desktop.state.await_google_signin',
  select_or_create_project: 'google.onboarding.desktop.state.select_or_create_project',
  lock_dynamic_project_id: 'google.onboarding.desktop.state.lock_dynamic_project_id',
  enable_required_apis: 'google.onboarding.desktop.state.enable_required_apis',
  configure_oauth_consent: 'google.onboarding.desktop.state.configure_oauth_consent',
  create_oauth_client_en: 'google.onboarding.desktop.state.create_oauth_client_en',
  zero_exposure_download_capture: 'google.onboarding.desktop.state.zero_exposure_download_capture',
  upload_to_gateway_masked: 'google.onboarding.desktop.state.upload_to_gateway_masked',
  await_oauth_authorization: 'google.onboarding.desktop.state.await_oauth_authorization',
  completed: 'google.onboarding.desktop.state.completed',
};

export interface GoogleDesktopAutoPanelProps {
  isDesktop: boolean;
  desktopDriverAvailable: boolean;
  desktopHandle: DesktopOnboardingHandle | null;
  desktopBusy: boolean;
  builderState: BuilderState | null;
  humanCheckpoint: HumanCheckpointReason | null;
  completedCheckpoints: ReadonlySet<HumanCheckpointReason>;
  zeroExposureActive: boolean;
  lockedProjectId: string;
  projectIdRenamedFrom: string | null;
  desktopError: string;
  existingAppAvailable: boolean;
  onStartDesktopAuto: (mode: 'assist' | 'side_by_side') => void;
  onHandoffToExternal: () => void;
  onCancelDesktopAuto: () => void;
  onSwitchToExternal: () => void;
  onReuseExisting: () => void;
}

/**
 * Step 1A — P0 Desktop Headed Browser Auto-Builder Panel (WP2 + WP3).
 *
 * Surfaces the 3 mandatory human-only checkpoints, live dynamic Project ID
 * locking, Zero-Exposure lock status, and seamless cancel/handoff degradation
 * to the External Browser Stepper.
 */
export function GoogleDesktopAutoPanel({
  isDesktop,
  desktopDriverAvailable,
  desktopHandle,
  desktopBusy,
  builderState,
  humanCheckpoint,
  completedCheckpoints,
  zeroExposureActive,
  lockedProjectId,
  projectIdRenamedFrom,
  desktopError,
  existingAppAvailable,
  onStartDesktopAuto,
  onHandoffToExternal,
  onCancelDesktopAuto,
  onSwitchToExternal,
  onReuseExisting,
}: GoogleDesktopAutoPanelProps) {
  const intl = useIntl();
  const tm = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const stateLabelKey = builderState ? STATE_LABEL_KEYS[builderState] : undefined;

  return (
    <Card data-testid="google-desktop-auto-panel" className="border-brand/40">
      <CardContent className="space-y-4 py-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Sparkles className="size-4 text-brand" />
            <h3 className="text-sm font-semibold text-foreground">
              {tm('google.onboarding.mode.desktopAuto.title')}
            </h3>
          </div>
          {zeroExposureActive && (
            <Badge className="gap-1 bg-success/15 text-success" data-testid="zero-exposure-lock-badge">
              <ShieldCheck className="size-3" />
              {tm('google.onboarding.desktop.zeroExposureActive')}
            </Badge>
          )}
        </div>

        <p className="text-xs text-muted-foreground">
          {tm('google.onboarding.desktop.panelHint')}
        </p>

        {!isDesktop || !desktopDriverAvailable ? (
          <div
            role="status"
            data-testid="google-desktop-unavailable-notice"
            className="space-y-3 rounded-xl border border-warning/40 bg-warning/10 p-3.5 text-xs"
          >
            <div className="flex items-start gap-2">
              <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warning" />
              <div className="space-y-1">
                <p className="font-medium text-foreground">
                  {!isDesktop
                    ? tm('google.onboarding.desktop.headlessFallbackTitle')
                    : tm('google.onboarding.desktop.driverPendingTitle')}
                </p>
                <p className="text-muted-foreground">
                  {!isDesktop
                    ? tm('google.onboarding.desktop.headlessFallbackBody')
                    : tm('google.onboarding.desktop.driverPendingBody')}
                </p>
              </div>
            </div>
            <div className="flex flex-wrap gap-2">
              <Button
                type="button"
                size="sm"
                variant="brand"
                onClick={onSwitchToExternal}
              >
                <ArrowRightLeft className="size-3.5" />
                {tm('google.onboarding.desktop.switchToExternal')}
              </Button>
              {existingAppAvailable && (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={onReuseExisting}
                >
                  {tm('google.onboarding.reuse.ctaConnectNow')}
                </Button>
              )}
            </div>
          </div>
        ) : (
          <div className="space-y-3">
            {/* Live 3-human-checkpoint progress tracker */}
            <div
              data-testid="google-auto-checkpoints"
              className="space-y-2 rounded-xl border border-surface-border bg-muted/20 p-3"
            >
              <p className="text-[11px] font-medium text-muted-foreground">
                {tm('google.onboarding.desktop.checkpointsTitle')}
              </p>
              <ol className="grid gap-2 text-xs sm:grid-cols-3">
                {CHECKPOINTS.map((item, idx) => {
                  const isDone = completedCheckpoints.has(item.reason);
                  const isActive = humanCheckpoint === item.reason;
                  const status = isDone ? 'completed' : isActive ? 'active' : 'pending';
                  return (
                    <li
                      key={item.reason}
                      data-testid={item.testId}
                      data-checkpoint-status={status}
                      className={`flex flex-col gap-1.5 rounded-lg border p-2.5 ${
                        isDone
                          ? 'border-success/40 bg-success/5'
                          : isActive
                            ? 'border-brand/50 bg-brand/10'
                            : 'border-surface-border bg-background/80'
                      }`}
                    >
                      <div className="flex items-center justify-between gap-1">
                        <span className="inline-flex items-center gap-1 font-medium text-foreground">
                          {isDone ? (
                            <CheckCircle2 className="size-3.5 text-success" />
                          ) : isActive ? (
                            <Hand className="size-3.5 text-brand" />
                          ) : (
                            <Circle className="size-3.5 text-muted-foreground" />
                          )}
                          {idx + 1}.
                        </span>
                        <Badge
                          variant={isDone || isActive ? 'default' : 'secondary'}
                          className={
                            isDone
                              ? 'bg-success/15 text-[10px] text-success'
                              : isActive
                                ? 'bg-brand/15 text-[10px] text-brand'
                                : 'text-[10px]'
                          }
                        >
                          {isDone
                            ? tm('google.onboarding.desktop.checkpointDone')
                            : isActive
                              ? tm('google.onboarding.desktop.checkpointActive')
                              : tm('google.onboarding.desktop.checkpointPending')}
                        </Badge>
                      </div>
                      <span className="text-[11px] text-foreground">{tm(item.labelKey)}</span>
                    </li>
                  );
                })}
              </ol>
            </div>

            {stateLabelKey && (
              <div
                role="status"
                data-testid="google-auto-state-status"
                className="flex items-center gap-2 text-xs text-muted-foreground"
              >
                {desktopHandle && <Loader2 className="size-3.5 animate-spin text-brand" />}
                <span>{tm(stateLabelKey)}</span>
              </div>
            )}

            {lockedProjectId && (
              <div
                data-testid="google-auto-locked-project"
                className="flex flex-wrap items-center gap-2 rounded-lg border border-success/30 bg-success/5 px-3 py-2 text-xs"
              >
                <Lock className="size-3.5 text-success" />
                <span className="font-medium text-foreground">
                  {tm('google.onboarding.desktop.lockedProjectLabel')}:
                </span>
                <code className="font-mono text-foreground">{lockedProjectId}</code>
                {projectIdRenamedFrom && projectIdRenamedFrom !== lockedProjectId && (
                  <span className="text-muted-foreground">
                    ({tm('google.onboarding.desktop.projectRenamedHint', { initial: projectIdRenamedFrom })})
                  </span>
                )}
              </div>
            )}

            {humanCheckpoint && (
              <div
                role="status"
                data-testid="google-human-checkpoint-banner"
                className="flex items-start gap-2 rounded-xl border border-brand/40 bg-brand/10 p-3 text-xs text-foreground"
              >
                <Hand className="mt-0.5 size-4 shrink-0 text-brand" />
                <div>
                  <p className="font-medium">
                    {tm('google.onboarding.desktop.awaitingHumanTitle')}
                  </p>
                  <p className="text-muted-foreground">
                    {tm(`google.onboarding.checkpoint.${
                      humanCheckpoint === 'google_signin_passkey'
                        ? 'signin'
                        : humanCheckpoint === 'policy_checkbox'
                          ? 'policy'
                          : 'consent'
                    }`)}
                  </p>
                </div>
              </div>
            )}

            {desktopError && (
              <p role="alert" className="text-xs text-destructive">{desktopError}</p>
            )}

            <div className="flex flex-wrap gap-2">
              {!desktopHandle ? (
                <>
                  <Button
                    type="button"
                    variant="brand"
                    disabled={desktopBusy}
                    onClick={() => onStartDesktopAuto('assist')}
                  >
                    {desktopBusy ? <Loader2 className="size-4 animate-spin" /> : <Play className="size-4" />}
                    {tm('google.onboarding.desktop.launchAssist')}
                  </Button>
                  <Button
                    type="button"
                    variant="outline"
                    disabled={desktopBusy}
                    onClick={() => onStartDesktopAuto('side_by_side')}
                  >
                    {tm('google.onboarding.desktop.launchSideBySide')}
                  </Button>
                </>
              ) : (
                <>
                  <Button
                    type="button"
                    variant="outline"
                    onClick={onHandoffToExternal}
                  >
                    <ArrowRightLeft className="size-4" />
                    {tm('google.onboarding.desktop.handoffToUser')}
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    data-testid="google-desktop-cancel-button"
                    onClick={onCancelDesktopAuto}
                  >
                    <XCircle className="size-4" />
                    {tm('google.onboarding.desktop.cancelAndFallback')}
                  </Button>
                </>
              )}
              {!desktopHandle && (
                <Button
                  type="button"
                  variant="ghost"
                  onClick={onHandoffToExternal}
                >
                  {tm('google.onboarding.desktop.switchToExternal')}
                </Button>
              )}
            </div>
          </div>
        )}
      </CardContent>
    </Card>
  );
}
