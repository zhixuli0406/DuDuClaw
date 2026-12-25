/**
 * Real WP2 <-> WP3 Desktop Onboarding Driver adapter.
 *
 * Implements WP2's `GoogleDesktopOnboardingDriver` contract directly on top of
 * WP3's `GoogleAutoBuilderStateMachine`, bridging:
 * - Pre-flight existing-app reuse shortcut (zero browser launches)
 * - 3 mandatory human-only checkpoints (Google Sign-In/Passkey -> Policy &
 *   AI-powered agent -> Final OAuth authorization)
 * - Dynamic Project ID lock notifications (including GCP auto-rename)
 * - Zero-Exposure lock & masked credential upload (zero plaintext secret ever
 *   forwarded to React state, DOM, storage, or console)
 * - Decoupled two-stage Connect action handoff (`credentials_stored_awaiting_oauth`)
 * - Graceful cancellation & 2-strike automatic degradation to External Stepper
 */

import { openExternalUrl } from '@/lib/external-link';
import {
  GOOGLE_ACCOUNTS_ORIGIN,
  type OnboardingStepId,
} from '@/lib/google-onboarding';
import type {
  DesktopOnboardingEvent,
  DesktopOnboardingHandle,
  GoogleDesktopOnboardingDriver,
  HumanCheckpointReason,
  StartDesktopGuidedSetupParams,
} from '@/lib/google-onboarding-bridge';
import {
  GoogleAutoBuilderStateMachine,
  type BrowserDriver,
  type BuilderEvent,
  type BuilderState,
  type CaptureFileSystemPort,
  type ConnectActionPayload,
  type GatewayTransport,
  type HumanNodeKind,
  type IsolationContext,
} from '@/lib/google-auto-builder';
import { createDashboardGatewayTransport } from '@/lib/google-auto-builder-gateway';

export interface AutoBuilderRuntimeDependencies {
  readonly driver: BrowserDriver;
  readonly fs: CaptureFileSystemPort;
  readonly isolatedDownloadDir: string;
  readonly gateway?: GatewayTransport;
  readonly isolationContext?: IsolationContext;
  readonly onOpenConnectAction?: (action: ConnectActionPayload) => Promise<void> | void;
  readonly desiredProjectName?: string;
  readonly oauthClientName?: string;
  readonly allowInstalledClient?: boolean;
  readonly enforceDirMode0700?: boolean;
  readonly pollIntervalMs?: number;
  readonly humanNodeTimeoutMs?: number;
  readonly dynamicIdMaxPolls?: number;
  readonly downloadTimeoutMs?: number;
  readonly maxConsecutiveAutomatedFailures?: number;
  readonly now?: () => number;
}

export interface AutoBuilderDesktopDriverOptions {
  readonly runtime?: AutoBuilderRuntimeDependencies | null;
  readonly resolveRuntime?: () => Promise<AutoBuilderRuntimeDependencies | null>;
  readonly gateway?: GatewayTransport;
  readonly onOpenConnectAction?: (action: ConnectActionPayload) => Promise<void> | void;
}

export function mapHumanNodeToCheckpoint(node: HumanNodeKind): {
  step: OnboardingStepId;
  reason: HumanCheckpointReason;
} {
  switch (node) {
    case 'google_signin':
      return { step: 'account', reason: 'google_signin_passkey' };
    case 'oauth_consent':
      return { step: 'branding', reason: 'policy_checkbox' };
    case 'oauth_authorization':
      return { step: 'connect', reason: 'oauth_consent' };
  }
}

export function mapBuilderStateToStep(state: BuilderState): OnboardingStepId {
  switch (state) {
    case 'preflight_reuse_check':
    case 'launch_headed_browser':
    case 'await_google_signin':
      return 'account';
    case 'select_or_create_project':
    case 'lock_dynamic_project_id':
      return 'project';
    case 'enable_required_apis':
      return 'apis';
    case 'configure_oauth_consent':
      return 'branding';
    case 'create_oauth_client_en':
    case 'zero_exposure_download_capture':
    case 'upload_to_gateway_masked':
      return 'client';
    case 'await_oauth_authorization':
    case 'completed':
    case 'degraded_to_step_cards':
    case 'cancelled':
    case 'failed':
      return 'connect';
  }
}

function formatMaskedSecret(secretLast4: string | undefined): string {
  const tail = secretLast4?.trim() ?? '';
  if (!tail || tail === '****') return '••••';
  return `••••${tail.slice(-4)}`;
}

interface ActiveSession {
  readonly sessionId: string;
  readonly machine: GoogleAutoBuilderStateMachine;
  readonly runPromise: Promise<void>;
}

/**
 * Build a `GoogleDesktopOnboardingDriver` wired directly to WP3's
 * `GoogleAutoBuilderStateMachine`.
 */
export function createAutoBuilderDesktopDriver(
  options: AutoBuilderDesktopDriverOptions,
): GoogleDesktopOnboardingDriver {
  const listeners = new Set<(event: DesktopOnboardingEvent) => void>();
  const activeSessions = new Map<string, ActiveSession>();
  let sessionSeq = 0;

  const emit = (event: DesktopOnboardingEvent) => {
    for (const listener of listeners) {
      listener(event);
    }
  };

  const resolveDeps = async (): Promise<AutoBuilderRuntimeDependencies | null> => {
    if (options.resolveRuntime) {
      try {
        return await options.resolveRuntime();
      } catch {
        return null;
      }
    }
    return options.runtime ?? null;
  };

  const cancelSession = async (sessionId: string): Promise<void> => {
    const active = activeSessions.get(sessionId);
    if (!active) return;
    active.machine.cancel();
    await active.runPromise;
  };

  return {
    async isAvailable(): Promise<boolean> {
      const deps = await resolveDeps();
      return deps !== null;
    },

    async startGuidedSetup(
      params: StartDesktopGuidedSetupParams,
    ): Promise<DesktopOnboardingHandle> {
      const deps = await resolveDeps();
      if (!deps) {
        throw new Error('desktop_driver_unavailable');
      }

      // Ensure only one headed auto-builder session runs at a time.
      for (const existingId of [...activeSessions.keys()]) {
        await cancelSession(existingId);
      }

      sessionSeq += 1;
      const sessionId = `wp3-auto-${sessionSeq}`;
      const gateway = deps.gateway ?? options.gateway ?? createDashboardGatewayTransport();
      const openConnectAction =
        deps.onOpenConnectAction
        ?? options.onOpenConnectAction
        ?? (async (action: ConnectActionPayload) => {
          await openExternalUrl(action.authorizationUrl, {
            allowedOrigins: [GOOGLE_ACCOUNTS_ORIGIN],
          });
        });

      const handleBuilderEvent = (event: BuilderEvent) => {
        switch (event.type) {
          case 'state_changed':
            emit({
              type: 'builder_state_changed',
              sessionId,
              from: event.from,
              to: event.to,
            });
            if (
              event.to === 'select_or_create_project'
              || event.to === 'enable_required_apis'
              || event.to === 'create_oauth_client_en'
            ) {
              emit({
                type: 'step_advanced',
                sessionId,
                step: mapBuilderStateToStep(event.to),
              });
            }
            break;

          case 'preflight_reused_existing_app':
            emit({
              type: 'preflight_reused_existing_app',
              sessionId,
              clientId: event.clientId,
              existingConnectedCount: event.existingConnectedCount,
            });
            break;

          case 'human_action_required': {
            const mapped = mapHumanNodeToCheckpoint(event.node);
            emit({
              type: 'awaiting_human_action',
              sessionId,
              step: mapped.step,
              reason: mapped.reason,
              message: event.message,
            });
            break;
          }

          case 'human_action_completed': {
            const mapped = mapHumanNodeToCheckpoint(event.node);
            emit({
              type: 'human_action_completed',
              sessionId,
              step: mapped.step,
              reason: mapped.reason,
            });
            break;
          }

          case 'project_id_locked':
            emit({
              type: 'project_id_locked',
              sessionId,
              projectId: event.lockedProjectId,
              initialProjectId: event.initialProjectId,
              renamedByGcp: event.renamedByGcp,
            });
            break;

          case 'zero_exposure_lock_engaged':
            emit({
              type: 'zero_exposure_lock_changed',
              sessionId,
              locked: true,
            });
            break;

          case 'credentials_uploaded_masked':
            emit({
              type: 'zero_exposure_lock_changed',
              sessionId,
              locked: false,
            });
            emit({
              type: 'client_json_imported',
              sessionId,
              clientId: event.clientId,
              secretMasked: formatMaskedSecret(event.secretLast4),
              oauthStatus: event.oauthStatus,
            });
            break;

          case 'connect_action_required':
            emit({
              type: 'connect_action_required',
              sessionId,
              oauthStatus: event.oauthStatus,
              authorizationUrl: event.connectAction.authorizationUrl,
              loginHint: event.connectAction.loginHint,
              requiredRedirectUri: event.connectAction.requiredRedirectUri,
              accountPurpose: event.connectAction.accountPurpose,
              reusedExistingApp: event.reusedExistingApp,
            });
            break;

          case 'degraded_to_step_cards':
            emit({
              type: 'step_failed',
              sessionId,
              step: mapBuilderStateToStep(event.plan.failedState),
              consecutiveFailures: 2,
              autoDegraded: true,
              code: 'DEGRADED_TO_STEP_CARDS',
              reason: event.plan.reason,
              lockedProjectId: event.plan.lockedProjectId,
              fallbackPlan: event.plan,
            });
            break;

          case 'error':
            emit({
              type: 'step_failed',
              sessionId,
              step: mapBuilderStateToStep(event.state),
              consecutiveFailures: 1,
              autoDegraded: false,
              code: event.code,
              reason: event.message,
            });
            break;
        }
      };

      const machine = new GoogleAutoBuilderStateMachine({
        driver: deps.driver,
        gateway,
        fs: deps.fs,
        isolatedDownloadDir: deps.isolatedDownloadDir,
        isolationContext: deps.isolationContext,
        intent: params.intent ?? 'initial_setup',
        forceCreateNewApp: params.forceCreateNewApp,
        existingProjectId: params.lockedProjectId,
        desiredProjectName: deps.desiredProjectName,
        oauthClientName: deps.oauthClientName,
        userLocale: params.userLocale,
        includeChatApi: params.includeChatApi,
        includeMeetApi: params.includeMeetApi,
        allowInstalledClient: deps.allowInstalledClient,
        enforceDirMode0700: deps.enforceDirMode0700,
        pollIntervalMs: deps.pollIntervalMs,
        humanNodeTimeoutMs: deps.humanNodeTimeoutMs,
        dynamicIdMaxPolls: deps.dynamicIdMaxPolls,
        downloadTimeoutMs: deps.downloadTimeoutMs,
        maxConsecutiveAutomatedFailures: deps.maxConsecutiveAutomatedFailures,
        now: deps.now,
        onEvent: handleBuilderEvent,
        onOpenConnectAction: openConnectAction,
      });

      const runPromise = machine
        .run()
        .then((result) => {
          if (result.terminalState === 'completed') {
            emit({
              type: 'oauth_authorized',
              sessionId,
              accountEmail: result.accountEmail,
              connectedAccounts: result.connectedAccounts,
              reusedExistingApp: result.reusedExistingApp,
              clientId: result.clientMetadata?.clientId,
              secretMasked: result.clientMetadata
                ? formatMaskedSecret(result.clientMetadata.secretLast4)
                : undefined,
            });
          } else if (result.terminalState === 'cancelled') {
            emit({
              type: 'builder_cancelled',
              sessionId,
              lockedProjectId: result.lockedProjectId,
            });
          }
        })
        .catch(() => {
          emit({
            type: 'step_failed',
            sessionId,
            step: 'connect',
            consecutiveFailures: 1,
            autoDegraded: true,
            code: 'BUILDER_UNEXPECTED_FAILURE',
          });
        })
        .finally(() => {
          activeSessions.delete(sessionId);
          emit({ type: 'window_closed', sessionId });
        });

      activeSessions.set(sessionId, { sessionId, machine, runPromise });
      return { sessionId, mode: params.mode };
    },

    async handoffToUser(sessionId: string): Promise<void> {
      await cancelSession(sessionId);
    },

    async resumeAutomation(_sessionId: string): Promise<void> {
      // WP3 background polling auto-resumes automatically upon human checkpoint completion.
    },

    async closeWindow(sessionId: string): Promise<void> {
      await cancelSession(sessionId);
    },

    subscribeEvents(listener: (event: DesktopOnboardingEvent) => void): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}
