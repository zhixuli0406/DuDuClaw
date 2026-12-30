/**
 * Headed Chromium/Chrome Google OAuth App Auto-Builder State Machine.
 *
 * State flow:
 *   preflight_reuse_check
 *     -> (reuse) await_oauth_authorization -> completed
 *     -> (new)   launch_headed_browser
 *             -> await_google_signin               [Human Node 1]
 *             -> select_or_create_project
 *             -> lock_dynamic_project_id           (final pre-Create re-read)
 *             -> enable_required_apis
 *             -> configure_oauth_consent           [Human Node 2]
 *             -> create_oauth_client_en            (hl=en + AI-powered agent + 3 Redirect URIs)
 *             -> zero_exposure_download_capture    (no screenshots, 0700 dir, wipe in finally)
 *             -> upload_to_gateway_masked
 *             -> await_oauth_authorization         [Human Node 3, decoupled verification]
 *             -> completed | degraded_to_step_cards | cancelled | failed
 */

import { assertPhysicallyIsolated } from './cdpDriver';
import type { GatewayTransport } from './gatewayTransport';
import { evaluatePreflightReuse } from './preflightReuse';
import {
  ISOLATION_DOMAIN,
  type BrowserDriver,
  type BuilderEvent,
  type BuilderResult,
  type BuilderState,
  type ConnectActionPayload,
  type GoogleAccountType,
  type IsolationContext,
  type MaskedClientMetadata,
  type OAuthVerificationStatus,
  type SetupIntent,
  type StepCardFallbackPlan,
  type ValidatedGoogleClientPayload,
} from './types';
import {
  buildBatchApiEnableUrl,
  buildOAuthClientCreateUrlEn,
  buildOAuthConsentUrl,
  buildProjectCreateUrl,
  buildRequiredApiList,
  buildRequiredRedirectUris,
  isValidGcpProjectId,
} from './urlBuilder';
import {
  captureAndWipeClientSecretFile,
  redactSecretPayload,
  redactSecretText,
  ZeroExposureError,
  type CaptureFileSystemPort,
} from './zeroExposureCapture';

export interface AutoBuilderConfig {
  readonly driver: BrowserDriver;
  readonly gateway: GatewayTransport;
  readonly fs: CaptureFileSystemPort;
  readonly isolatedDownloadDir: string;
  readonly isolationContext?: IsolationContext;
  readonly intent?: SetupIntent;
  readonly forceCreateNewApp?: boolean;
  readonly desiredProjectName?: string;
  readonly existingProjectId?: string;
  readonly oauthClientName?: string;
  readonly userLocale?: string;
  readonly includeChatApi?: boolean;
  readonly includeMeetApi?: boolean;
  readonly allowInstalledClient?: boolean;
  readonly enforceDirMode0700?: boolean;
  readonly pollIntervalMs?: number;
  readonly humanNodeTimeoutMs?: number;
  readonly dynamicIdMaxPolls?: number;
  readonly downloadTimeoutMs?: number;
  readonly maxConsecutiveAutomatedFailures?: number;
  readonly signal?: AbortSignal;
  readonly onEvent?: (event: BuilderEvent) => void;
  readonly onOpenConnectAction?: (action: ConnectActionPayload) => Promise<void> | void;
  readonly now?: () => number;
}

class BuilderCancelledError extends Error {
  constructor(message = 'Google auto-builder run was cancelled.') {
    super(message);
    this.name = 'BuilderCancelledError';
  }
}

class HumanNodeTimeoutError extends Error {
  readonly node: 'google_signin' | 'oauth_consent' | 'oauth_authorization';
  constructor(
    node: 'google_signin' | 'oauth_consent' | 'oauth_authorization',
    message: string,
  ) {
    super(message);
    this.name = 'HumanNodeTimeoutError';
    this.node = node;
  }
}

function waitMs(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(new BuilderCancelledError());
      return;
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      reject(new BuilderCancelledError());
    };
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

export class GoogleAutoBuilderStateMachine {
  private readonly config: AutoBuilderConfig;
  private readonly now: () => number;
  private readonly abortController = new AbortController();
  private readonly stateHistory: BuilderState[] = [];
  private readonly observedSecrets: string[] = [];

  private currentState: BuilderState | null = null;
  private browserLaunched = false;
  private reusedExistingApp = false;
  private lockedProjectId?: string;
  private accountEmail?: string;
  private accountType?: GoogleAccountType;
  private clientMetadata?: MaskedClientMetadata;
  private connectedAccounts: readonly string[] = [];
  private oauthStatus: OAuthVerificationStatus = 'unconfigured';
  private pendingConnectAction?: ConnectActionPayload;
  private requiredRedirectUris: readonly string[] = [];

  constructor(config: AutoBuilderConfig) {
    this.config = config;
    this.now = config.now ?? (() => Date.now());
    if (config.signal) {
      if (config.signal.aborted) {
        this.abortController.abort();
      } else {
        config.signal.addEventListener('abort', () => this.abortController.abort(), { once: true });
      }
    }
  }

  get state(): BuilderState | null {
    return this.currentState;
  }

  cancel(): void {
    this.abortController.abort();
  }

  private get signal(): AbortSignal {
    return this.abortController.signal;
  }

  private assertNotCancelled(): void {
    if (this.signal.aborted) {
      throw new BuilderCancelledError();
    }
  }

  private registerSecret(secret: string): void {
    if (secret && !this.observedSecrets.includes(secret)) {
      this.observedSecrets.push(secret);
    }
  }

  private emit(event: BuilderEvent): void {
    if (!this.config.onEvent) return;
    const sanitized = redactSecretPayload(event, this.observedSecrets) as BuilderEvent;
    this.config.onEvent(sanitized);
  }

  private async transition(next: BuilderState): Promise<void> {
    const prev = this.currentState;
    this.currentState = next;
    this.stateHistory.push(next);
    this.emit({
      type: 'state_changed',
      from: prev,
      to: next,
      timestampMs: this.now(),
    });
    if (this.config.gateway.persistOnboardingProgress) {
      try {
        await this.config.gateway.persistOnboardingProgress({
          state: next,
          lockedProjectId: this.lockedProjectId,
          accountEmail: this.accountEmail,
          accountType: this.accountType,
          oauthStatus: this.oauthStatus,
          reusedExistingApp: this.reusedExistingApp,
        });
      } catch {
        // Non-fatal progress persistence errors never leak secrets or abort the state machine.
      }
    }
  }

  private buildStepCardsFallback(
    reason: string,
    failedState: BuilderState,
  ): StepCardFallbackPlan {
    const projectId = this.lockedProjectId;
    const cards = [
      {
        id: 'project',
        title: 'Select or create Google Cloud project',
        url: buildProjectCreateUrl(this.accountEmail),
        notes: projectId
          ? `Locked Project ID: ${projectId}`
          : 'Create or pick a project and copy the final Project ID.',
      },
      ...(projectId
        ? [
            {
              id: 'apis',
              title: 'Enable required Google Workspace APIs',
              url: buildBatchApiEnableUrl({
                projectId,
                authUser: this.accountEmail,
                includeChat: this.config.includeChatApi,
                includeMeet: this.config.includeMeetApi,
              }),
              notes: 'Batch-enable all required APIs in one click.',
            },
            {
              id: 'consent',
              title: 'Configure OAuth Consent Screen',
              url: buildOAuthConsentUrl({ projectId, authUser: this.accountEmail }),
              notes: 'Manually accept Google policy terms and configure audience.',
            },
            {
              id: 'client',
              title: 'Create OAuth Web Client (English UI) and download JSON',
              url: buildOAuthClientCreateUrlEn({
                projectId,
                authUser: this.accountEmail,
                userLocale: this.config.userLocale,
              }),
              notes: 'Add all 3 Redirect URIs, select AI-powered agent, and upload client_secret_*.json.',
            },
          ]
        : []),
    ];

    return {
      reason: redactSecretText(reason, this.observedSecrets),
      failedState,
      lockedProjectId: projectId,
      requiredRedirectUris: [...this.requiredRedirectUris],
      cards,
    };
  }

  private async runWithTwoStrikeRetry<T>(
    stateForDegradation: BuilderState,
    action: () => Promise<T>,
  ): Promise<T> {
    const maxAttempts = this.config.maxConsecutiveAutomatedFailures ?? 2;
    let lastError: unknown;
    for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
      this.assertNotCancelled();
      try {
        return await action();
      } catch (err) {
        if (err instanceof BuilderCancelledError || err instanceof ZeroExposureError) {
          throw err;
        }
        lastError = err;
        if (attempt >= maxAttempts) {
          const safeMsg = redactSecretText(
            err instanceof Error ? err.message : String(err),
            this.observedSecrets,
          );
          const degraded = new Error(safeMsg) as Error & {
            degradeToStepCards?: boolean;
            failedState?: BuilderState;
          };
          degraded.degradeToStepCards = true;
          degraded.failedState = stateForDegradation;
          throw degraded;
        }
      }
    }
    throw lastError;
  }

  private async runHumanOAuthAuthorization(
    accountPurpose: 'primary' | 'additional',
  ): Promise<'completed' | 'awaiting_oauth_timeout'> {
    await this.transition('await_oauth_authorization');

    const initialStatus = await this.config.gateway.checkOAuthConnectionStatus(this.accountEmail);
    this.connectedAccounts = [...initialStatus.connectedAccounts];

    const alreadyAuthorized =
      accountPurpose === 'primary'
        ? initialStatus.connected && initialStatus.connectedAccounts.length > 0
        : Boolean(
            this.accountEmail && initialStatus.connectedAccounts.includes(this.accountEmail),
          );

    if (alreadyAuthorized) {
      this.oauthStatus = 'connected';
      this.pendingConnectAction = undefined;
      return 'completed';
    }

    // Decoupled verification: credentials are stored, but OAuth authorization is NOT finished yet.
    this.oauthStatus = 'credentials_stored_awaiting_oauth';
    const connectAction = await this.config.gateway.createConnectAction({
      loginHint: this.accountEmail,
      accountPurpose,
    });
    this.pendingConnectAction = connectAction;

    this.emit({
      type: 'connect_action_required',
      oauthStatus: 'credentials_stored_awaiting_oauth',
      connectAction,
      reusedExistingApp: this.reusedExistingApp,
      timestampMs: this.now(),
    });

    this.emit({
      type: 'human_action_required',
      node: 'oauth_authorization',
      state: 'await_oauth_authorization',
      message:
        'Credentials are stored securely, awaiting your final Google OAuth authorization in the browser.',
      timestampMs: this.now(),
    });

    if (this.config.onOpenConnectAction) {
      await this.config.onOpenConnectAction(connectAction);
    } else if (this.browserLaunched && this.config.driver.openOAuthAuthorization) {
      await this.config.driver.openOAuthAuthorization(connectAction.authorizationUrl);
    }

    const pollIntervalMs = this.config.pollIntervalMs ?? 25;
    const timeoutMs = this.config.humanNodeTimeoutMs ?? 30_000;
    const baselineCount = initialStatus.connectedAccounts.length;
    const deadline = this.now() + timeoutMs;

    while (this.now() <= deadline) {
      this.assertNotCancelled();
      const status = await this.config.gateway.checkOAuthConnectionStatus(this.accountEmail);
      this.connectedAccounts = [...status.connectedAccounts];

      const completed =
        accountPurpose === 'additional'
          ? status.connectedAccounts.length > baselineCount ||
            Boolean(this.accountEmail && status.connectedAccounts.includes(this.accountEmail))
          : status.connected && status.connectedAccounts.length > 0;

      if (completed) {
        this.oauthStatus = 'connected';
        this.pendingConnectAction = undefined;
        this.emit({
          type: 'human_action_completed',
          node: 'oauth_authorization',
          state: 'await_oauth_authorization',
          timestampMs: this.now(),
        });
        return 'completed';
      }

      if (this.now() >= deadline) {
        break;
      }
      await waitMs(pollIntervalMs, this.signal);
    }

    // Never falsely report completed when OAuth authorization did not finish.
    this.oauthStatus = 'credentials_stored_awaiting_oauth';
    return 'awaiting_oauth_timeout';
  }

  async run(): Promise<BuilderResult> {
    const isolationContext: IsolationContext = this.config.isolationContext ?? {
      domain: ISOLATION_DOMAIN,
      insideDockerComputerUse: false,
      llmVisionAttached: false,
    };

    try {
      // Physical isolation check before touching any browser or gateway resource.
      assertPhysicallyIsolated(isolationContext);
      this.assertNotCancelled();

      // Step 1: Pre-flight existing App reuse check
      await this.transition('preflight_reuse_check');
      const inspection = await this.config.gateway.inspectOnboardingState();
      this.requiredRedirectUris = buildRequiredRedirectUris(inspection.gatewayBaseUrl);
      this.connectedAccounts = [...inspection.existingApp.connectedAccounts];

      const reuseDecision = evaluatePreflightReuse(inspection, {
        intent: this.config.intent ?? 'initial_setup',
        forceCreateNewApp: this.config.forceCreateNewApp,
        expectedRedirectUris: this.requiredRedirectUris,
      });

      if (reuseDecision.action === 'blocked_uncertain_revoke_lock') {
        await this.transition('failed');
        this.emit({
          type: 'error',
          code: 'UNCERTAIN_REVOKE_LOCK',
          message: reuseDecision.reason,
          state: 'failed',
          timestampMs: this.now(),
        });
        return {
          terminalState: 'failed',
          oauthStatus: 'unconfigured',
          reusedExistingApp: false,
          connectedAccounts: this.connectedAccounts,
          errorCode: 'UNCERTAIN_REVOKE_LOCK',
          errorMessage: reuseDecision.reason,
          stateHistory: [...this.stateHistory],
        };
      }

      if (
        reuseDecision.action === 'reuse_existing_app_connect' ||
        reuseDecision.action === 'existing_app_awaiting_oauth'
      ) {
        this.reusedExistingApp = true;
        this.oauthStatus = 'credentials_stored_awaiting_oauth';
        if (inspection.existingApp.clientId) {
          this.clientMetadata = {
            clientId: inspection.existingApp.clientId,
            secretLast4: inspection.existingApp.secretLast4 ?? '****',
            hasSecret: inspection.existingApp.hasSecret,
            encryptedPrefix: 'enc:v1:',
            redirectUris: [...inspection.existingApp.redirectUris],
          };
        }
        this.emit({
          type: 'preflight_reused_existing_app',
          clientId: reuseDecision.clientId,
          existingConnectedCount: inspection.existingApp.connectedAccounts.length,
          timestampMs: this.now(),
        });

        const oauthOutcome = await this.runHumanOAuthAuthorization(reuseDecision.accountPurpose);
        if (oauthOutcome === 'completed') {
          await this.transition('completed');
          return {
            terminalState: 'completed',
            oauthStatus: 'connected',
            reusedExistingApp: true,
            clientMetadata: this.clientMetadata,
            connectedAccounts: this.connectedAccounts,
            stateHistory: [...this.stateHistory],
          };
        }

        const plan = this.buildStepCardsFallback(
          'OAuth authorization did not complete before timeout; use the Connect action to finish.',
          'await_oauth_authorization',
        );
        await this.transition('degraded_to_step_cards');
        this.emit({
          type: 'degraded_to_step_cards',
          plan,
          timestampMs: this.now(),
        });
        return {
          terminalState: 'degraded_to_step_cards',
          oauthStatus: 'credentials_stored_awaiting_oauth',
          reusedExistingApp: true,
          clientMetadata: this.clientMetadata,
          connectedAccounts: this.connectedAccounts,
          pendingConnectAction: this.pendingConnectAction,
          fallbackPlan: plan,
          stateHistory: [...this.stateHistory],
        };
      }

      // Step 2: Launch headed Chromium/Chrome (outside Docker computer_use_sessions)
      await this.transition('launch_headed_browser');
      const initialUrl = buildProjectCreateUrl();
      await this.config.driver.launch({
        isolatedDownloadDir: this.config.isolatedDownloadDir,
        initialUrl,
        headless: false,
        isolationContext,
      });
      this.browserLaunched = true;

      // Step 3: Human Node 1 - Google Sign-In & Passkey (background polling auto-resume)
      await this.transition('await_google_signin');
      this.emit({
        type: 'human_action_required',
        node: 'google_signin',
        state: 'await_google_signin',
        message: 'Sign in to your Google account (including Passkey/2FA) in the browser window.',
        timestampMs: this.now(),
      });

      const pollIntervalMs = this.config.pollIntervalMs ?? 25;
      const humanTimeoutMs = this.config.humanNodeTimeoutMs ?? 30_000;
      const signInDeadline = this.now() + humanTimeoutMs;
      let signedIn = false;

      while (this.now() <= signInDeadline) {
        this.assertNotCancelled();
        const status = await this.config.driver.pollSignInStatus();
        if (status.signedIn) {
          signedIn = true;
          this.accountEmail = status.accountEmail;
          this.accountType = status.accountType ?? 'unknown';
          this.emit({
            type: 'human_action_completed',
            node: 'google_signin',
            state: 'await_google_signin',
            timestampMs: this.now(),
          });
          break;
        }
        if (this.now() >= signInDeadline) {
          break;
        }
        await waitMs(pollIntervalMs, this.signal);
      }

      if (!signedIn) {
        throw new HumanNodeTimeoutError(
          'google_signin',
          'Timed out waiting for Google sign-in in the headed browser.',
        );
      }

      // Step 4: Select or create GCP project
      await this.transition('select_or_create_project');
      const draftProject = await this.runWithTwoStrikeRetry('select_or_create_project', () =>
        this.config.driver.selectOrCreateProject({
          desiredProjectName: this.config.desiredProjectName ?? 'duduclaw-google',
          existingProjectId: this.config.existingProjectId,
          authUser: this.accountEmail,
        }),
      );

      if (draftProject.quotaExceeded) {
        const plan = this.buildStepCardsFallback(
          'GCP project quota exceeded; select an existing project or reuse an existing app.',
          'select_or_create_project',
        );
        await this.transition('degraded_to_step_cards');
        this.emit({ type: 'degraded_to_step_cards', plan, timestampMs: this.now() });
        return {
          terminalState: 'degraded_to_step_cards',
          oauthStatus: this.oauthStatus,
          reusedExistingApp: false,
          accountEmail: this.accountEmail,
          accountType: this.accountType,
          connectedAccounts: this.connectedAccounts,
          fallbackPlan: plan,
          stateHistory: [...this.stateHistory],
        };
      }

      // Step 5: Last-moment dynamic Project ID re-read and lock before & after Create
      await this.transition('lock_dynamic_project_id');
      const maxIdPolls = this.config.dynamicIdMaxPolls ?? 20;
      let provisionalId = draftProject.initialProjectId;

      if (draftProject.mode === 'create_new') {
        let stableReadingFound = false;
        for (let i = 0; i < maxIdPolls; i += 1) {
          this.assertNotCancelled();
          const reading = await this.config.driver.readFinalProjectIdBeforeCreate();
          if (reading.hasValidationError) {
            throw new Error('GCP reported a project ID validation error before Create.');
          }
          if (reading.stable && !reading.validationPending && isValidGcpProjectId(reading.projectId)) {
            provisionalId = reading.projectId;
            stableReadingFound = true;
            break;
          }
          await waitMs(pollIntervalMs, this.signal);
        }
        if (!stableReadingFound) {
          throw new Error('Dynamic GCP Project ID did not stabilize before Create.');
        }

        const committed = await this.runWithTwoStrikeRetry('lock_dynamic_project_id', () =>
          this.config.driver.commitProjectCreation(),
        );
        const finalId = isValidGcpProjectId(committed.observedProjectId)
          ? committed.observedProjectId
          : provisionalId;
        this.lockedProjectId = finalId;
      } else {
        if (!isValidGcpProjectId(provisionalId)) {
          throw new Error('Selected existing GCP project ID is invalid.');
        }
        this.lockedProjectId = provisionalId;
      }

      this.emit({
        type: 'project_id_locked',
        initialProjectId: draftProject.initialProjectId,
        lockedProjectId: this.lockedProjectId,
        renamedByGcp: draftProject.initialProjectId !== this.lockedProjectId,
        timestampMs: this.now(),
      });

      // Step 6: Batch-enable required Workspace APIs using locked Project ID
      await this.transition('enable_required_apis');
      const apis = buildRequiredApiList({
        includeChat: this.config.includeChatApi,
        includeMeet: this.config.includeMeetApi,
      });
      const enableUrl = buildBatchApiEnableUrl({
        projectId: this.lockedProjectId,
        authUser: this.accountEmail,
        includeChat: this.config.includeChatApi,
        includeMeet: this.config.includeMeetApi,
      });
      const enableRes = await this.runWithTwoStrikeRetry('enable_required_apis', () =>
        this.config.driver.enableApisBatch(enableUrl, apis),
      );
      if (!enableRes.allEnabled) {
        throw new Error('Not all required Google Workspace APIs were enabled.');
      }

      // Step 7: Human Node 2 - OAuth Consent Screen (Policy Terms & AI-powered agent)
      await this.transition('configure_oauth_consent');
      const consentUrl = buildOAuthConsentUrl({
        projectId: this.lockedProjectId,
        authUser: this.accountEmail,
      });
      await this.config.driver.navigate(consentUrl);
      this.emit({
        type: 'human_action_required',
        node: 'oauth_consent',
        state: 'configure_oauth_consent',
        message:
          'Please accept Google API User Data Policy terms and confirm AI-powered agent consent in the browser.',
        timestampMs: this.now(),
      });

      const consentDeadline = this.now() + humanTimeoutMs;
      let consentDone = false;
      while (this.now() <= consentDeadline) {
        this.assertNotCancelled();
        const consent = await this.config.driver.pollConsentStatus();
        if (consent.policyAcceptedByHuman && consent.aiPoweredAgentChecked && consent.consentCompleted) {
          consentDone = true;
          this.emit({
            type: 'human_action_completed',
            node: 'oauth_consent',
            state: 'configure_oauth_consent',
            timestampMs: this.now(),
          });
          break;
        }
        if (this.now() >= consentDeadline) {
          break;
        }
        await waitMs(pollIntervalMs, this.signal);
      }

      if (!consentDone) {
        throw new HumanNodeTimeoutError(
          'oauth_consent',
          'Timed out waiting for human policy acceptance and OAuth consent confirmation.',
        );
      }

      // Step 8: Create OAuth Client in enforced English (`hl=en`) with all 3 Redirect URIs + AI-powered agent
      await this.transition('create_oauth_client_en');
      const clientCreateUrlEn = buildOAuthClientCreateUrlEn({
        projectId: this.lockedProjectId,
        authUser: this.accountEmail,
        userLocale: this.config.userLocale,
      });
      await this.config.driver.navigate(clientCreateUrlEn);

      const formResult = await this.runWithTwoStrikeRetry('create_oauth_client_en', () =>
        this.config.driver.fillOAuthClientForm({
          clientName: this.config.oauthClientName ?? 'DuDuClaw Workspace Client',
          redirectUris: this.requiredRedirectUris,
          selectAiPoweredAgent: true,
          enforcedLocale: 'en',
        }),
      );

      if (formResult.navigatedLocale !== 'en') {
        throw new ZeroExposureError(
          'ZERO_EXPOSURE_VIOLATION',
          'OAuth client creation did not execute under enforced hl=en locale.',
        );
      }
      if (!formResult.aiPoweredAgentSelected) {
        throw new ZeroExposureError(
          'ZERO_EXPOSURE_VIOLATION',
          'Required "AI-powered agent" option was not selected on OAuth client creation.',
        );
      }
      const missingWritten = this.requiredRedirectUris.filter(
        (uri) => !formResult.redirectUrisWritten.includes(uri),
      );
      if (missingWritten.length > 0 || !formResult.submitted) {
        throw new Error('Failed to write all 3 required Redirect URIs and submit OAuth Client.');
      }

      // Immediately engage Zero-Exposure lock BEFORE the secret dialog can be inspected.
      await this.config.driver.engageZeroExposureLock();
      this.emit({
        type: 'zero_exposure_lock_engaged',
        state: 'create_oauth_client_en',
        timestampMs: this.now(),
      });

      // Step 9 & Step 10: Zero-Exposure Download Capture -> Masked Gateway Upload -> Wipe in finally
      await this.transition('zero_exposure_download_capture');
      const triggerResult = await this.config.driver.triggerDownloadJsonAndDismiss();
      if (!triggerResult.downloadTriggered) {
        throw new Error('Failed to trigger Download JSON under Zero-Exposure lock.');
      }

      const captureOutcome = await captureAndWipeClientSecretFile({
        fs: this.config.fs,
        isolatedDownloadDir: this.config.isolatedDownloadDir,
        expectedRedirectUris: this.requiredRedirectUris,
        allowInstalledClient: this.config.allowInstalledClient,
        enforceDirMode0700: this.config.enforceDirMode0700,
        pollIntervalMs,
        timeoutMs: this.config.downloadTimeoutMs ?? 15_000,
        signal: this.signal,
        onSecretObserved: (secret) => this.registerSecret(secret),
        onValidated: async (payload: ValidatedGoogleClientPayload, registerSecret) => {
          registerSecret(payload.clientSecret);
          await this.transition('upload_to_gateway_masked');
          return this.config.gateway.importGoogleClientJson(payload);
        },
      });

      const importResult = captureOutcome.result;
      this.clientMetadata = importResult.metadata;
      this.connectedAccounts = [...importResult.connectedAccounts];
      this.oauthStatus = importResult.oauthStatus;

      this.emit({
        type: 'credentials_uploaded_masked',
        clientId: importResult.metadata.clientId,
        secretLast4: importResult.metadata.secretLast4,
        oauthStatus: importResult.oauthStatus,
        timestampMs: this.now(),
      });

      // Step 11: Human Node 3 - Decoupled OAuth Authorization Verification
      const oauthOutcome = await this.runHumanOAuthAuthorization('primary');
      if (oauthOutcome === 'completed') {
        await this.transition('completed');
        return {
          terminalState: 'completed',
          oauthStatus: 'connected',
          reusedExistingApp: false,
          lockedProjectId: this.lockedProjectId,
          accountEmail: this.accountEmail,
          accountType: this.accountType,
          clientMetadata: this.clientMetadata,
          connectedAccounts: this.connectedAccounts,
          stateHistory: [...this.stateHistory],
        };
      }

      const plan = this.buildStepCardsFallback(
        'Credentials are stored securely, but OAuth authorization is still pending. Use Connect to finish.',
        'await_oauth_authorization',
      );
      await this.transition('degraded_to_step_cards');
      this.emit({ type: 'degraded_to_step_cards', plan, timestampMs: this.now() });
      return {
        terminalState: 'degraded_to_step_cards',
        oauthStatus: 'credentials_stored_awaiting_oauth',
        reusedExistingApp: false,
        lockedProjectId: this.lockedProjectId,
        accountEmail: this.accountEmail,
        accountType: this.accountType,
        clientMetadata: this.clientMetadata,
        connectedAccounts: this.connectedAccounts,
        pendingConnectAction: this.pendingConnectAction,
        fallbackPlan: plan,
        stateHistory: [...this.stateHistory],
      };
    } catch (err) {
      if (err instanceof BuilderCancelledError || this.signal.aborted) {
        await this.transition('cancelled');
        return {
          terminalState: 'cancelled',
          oauthStatus: this.oauthStatus,
          reusedExistingApp: this.reusedExistingApp,
          lockedProjectId: this.lockedProjectId,
          accountEmail: this.accountEmail,
          accountType: this.accountType,
          clientMetadata: this.clientMetadata,
          connectedAccounts: this.connectedAccounts,
          pendingConnectAction: this.pendingConnectAction,
          stateHistory: [...this.stateHistory],
        };
      }

      if (err instanceof HumanNodeTimeoutError) {
        const failedState = this.currentState ?? 'await_google_signin';
        const plan = this.buildStepCardsFallback(err.message, failedState);
        await this.transition('degraded_to_step_cards');
        this.emit({ type: 'degraded_to_step_cards', plan, timestampMs: this.now() });
        return {
          terminalState: 'degraded_to_step_cards',
          oauthStatus: this.oauthStatus,
          reusedExistingApp: this.reusedExistingApp,
          lockedProjectId: this.lockedProjectId,
          accountEmail: this.accountEmail,
          accountType: this.accountType,
          clientMetadata: this.clientMetadata,
          connectedAccounts: this.connectedAccounts,
          pendingConnectAction: this.pendingConnectAction,
          fallbackPlan: plan,
          errorCode: 'HUMAN_NODE_TIMEOUT',
          errorMessage: redactSecretText(err.message, this.observedSecrets),
          stateHistory: [...this.stateHistory],
        };
      }

      const maybeDegraded = err as Error & {
        degradeToStepCards?: boolean;
        failedState?: BuilderState;
      };
      if (maybeDegraded?.degradeToStepCards) {
        const plan = this.buildStepCardsFallback(
          maybeDegraded.message,
          maybeDegraded.failedState ?? this.currentState ?? 'failed',
        );
        await this.transition('degraded_to_step_cards');
        this.emit({ type: 'degraded_to_step_cards', plan, timestampMs: this.now() });
        return {
          terminalState: 'degraded_to_step_cards',
          oauthStatus: this.oauthStatus,
          reusedExistingApp: this.reusedExistingApp,
          lockedProjectId: this.lockedProjectId,
          accountEmail: this.accountEmail,
          accountType: this.accountType,
          clientMetadata: this.clientMetadata,
          connectedAccounts: this.connectedAccounts,
          pendingConnectAction: this.pendingConnectAction,
          fallbackPlan: plan,
          errorCode: 'TWO_STRIKE_DEGRADED',
          errorMessage: redactSecretText(maybeDegraded.message, this.observedSecrets),
          stateHistory: [...this.stateHistory],
        };
      }

      const errorCode = err instanceof ZeroExposureError ? err.code : 'BUILDER_FAILED';
      const safeMessage = redactSecretText(
        err instanceof Error ? err.message : String(err),
        this.observedSecrets,
      );
      await this.transition('failed');
      this.emit({
        type: 'error',
        code: errorCode,
        message: safeMessage,
        state: 'failed',
        timestampMs: this.now(),
      });
      return {
        terminalState: 'failed',
        oauthStatus: this.oauthStatus,
        reusedExistingApp: this.reusedExistingApp,
        lockedProjectId: this.lockedProjectId,
        accountEmail: this.accountEmail,
        accountType: this.accountType,
        clientMetadata: this.clientMetadata,
        connectedAccounts: this.connectedAccounts,
        pendingConnectAction: this.pendingConnectAction,
        errorCode,
        errorMessage: safeMessage,
        stateHistory: [...this.stateHistory],
      };
    } finally {
      if (this.browserLaunched) {
        this.browserLaunched = false;
        try {
          await this.config.driver.close();
        } catch {
          // Ensure cleanup never masks the primary builder result.
        }
      }
    }
  }
}
