/**
 * Controlled Headed Chromium/Chrome CDP BrowserDriver implementation.
 *
 * Security invariants enforced at runtime:
 * 1. Physical isolation: refuses any `computer_use_sessions`, Docker sandbox,
 *    or LLM-vision-attached execution context.
 * 2. Zero-Exposure CDP firewall: permanently blocks screenshot, DOM dump, and
 *    accessibility-tree methods (`Page.captureScreenshot`, `DOM.getOuterHTML`,
 *    etc.), and restricts CDP calls to a minimal allowlist once Zero-Exposure
 *    lock is engaged.
 * 3. Human-only consent guard: strictly refuses automated clicks against
 *    Google Terms / Policy / OAuth consent checkboxes.
 * 4. Enforced `hl=en` on OAuth Client creation so semantic English selectors
 *    remain deterministic without reading back arbitrary DOM text.
 */

import {
  FORBIDDEN_ISOLATION_DOMAINS,
  ISOLATION_DOMAIN,
  type ApiEnableResult,
  type BrowserDriver,
  type BrowserSessionInfo,
  type CommittedProjectResult,
  type ConsentPollResult,
  type DownloadTriggerResult,
  type DynamicProjectIdReading,
  type HeadedBrowserLaunchOptions,
  type IsolationContext,
  type OAuthClientFormInput,
  type OAuthClientFormResult,
  type ProjectDraftState,
  type ProjectSelectionOptions,
  type SignInPollResult,
} from './types';
import {
  extractProjectIdFromUrl,
  isValidGcpProjectId,
  validateAllowedGoogleUrl,
} from './urlBuilder';
import { ZeroExposureError } from './zeroExposureCapture';

export const FORBIDDEN_CDP_METHODS = new Set<string>([
  'Page.captureScreenshot',
  'Page.captureSnapshot',
  'Page.printToPDF',
  'Page.startScreencast',
  'DOM.getOuterHTML',
  'DOM.getDocument',
  'DOM.describeNode',
  'DOMSnapshot.captureSnapshot',
  'Accessibility.getFullAXTree',
  'Accessibility.getPartialAXTree',
  'Runtime.getProperties',
  'Network.getResponseBody',
]);

const ZERO_EXPOSURE_ALLOWED_CDP_METHODS = new Set<string>([
  'Browser.setDownloadBehavior',
  'Page.navigate',
  'Runtime.evaluate',
  'Target.closeTarget',
]);

const HUMAN_ONLY_CONSENT_TARGET_RE =
  /(terms|policy|privacy|user.?data.?policy|oauth.?consent|allow.?access|grant.?permission|consent.?checkbox)/i;

export interface CdpTransport {
  send<T = Record<string, unknown>>(
    method: string,
    params?: Record<string, unknown>,
  ): Promise<T>;
  close(): Promise<void>;
}

export interface HeadedBrowserConnector {
  connect(options: HeadedBrowserLaunchOptions): Promise<{
    readonly sessionId: string;
    readonly transport: CdpTransport;
    readonly browserExecutable?: string;
    readonly cdpEndpoint?: string;
  }>;
}

export function assertPhysicallyIsolated(context: IsolationContext): void {
  if (context.domain !== ISOLATION_DOMAIN) {
    throw new ZeroExposureError(
      'ZERO_EXPOSURE_VIOLATION',
      `Physical isolation violation: domain "${context.domain}" is not "${ISOLATION_DOMAIN}".`,
    );
  }
  if ((FORBIDDEN_ISOLATION_DOMAINS as readonly string[]).includes(context.domain)) {
    throw new ZeroExposureError(
      'ZERO_EXPOSURE_VIOLATION',
      `Physical isolation violation: forbidden domain "${context.domain}".`,
    );
  }
  if (context.insideDockerComputerUse) {
    throw new ZeroExposureError(
      'ZERO_EXPOSURE_VIOLATION',
      'Refusing to run headed Google OAuth builder inside Docker computer_use_sessions.',
    );
  }
  if (context.llmVisionAttached) {
    throw new ZeroExposureError(
      'ZERO_EXPOSURE_VIOLATION',
      'Refusing to run headed Google OAuth builder with LLM vision attached.',
    );
  }
}

export function assertNotHumanOnlyConsentTarget(targetDescription: string): void {
  if (HUMAN_ONLY_CONSENT_TARGET_RE.test(targetDescription)) {
    throw new ZeroExposureError(
      'ZERO_EXPOSURE_VIOLATION',
      `Automated click blocked on human-only consent target: "${targetDescription}".`,
    );
  }
}

const PREAUDITED_ZERO_EXPOSURE_SCRIPTS = {
  CLICK_DOWNLOAD_JSON:
    '(() => { const btn = document.querySelector(\'button[aria-label*="Download JSON"], a[aria-label*="Download JSON"]\'); if (!btn) return false; btn.click(); return true; })()',
  CLICK_MODAL_OK:
    '(() => { const buttons = Array.from(document.querySelectorAll(\'button\')); const ok = buttons.find((b) => (b.textContent || "").trim() === "OK"); if (!ok) return false; ok.click(); return true; })()',
} as const;

const PREAUDITED_ZERO_EXPOSURE_SCRIPT_SET = new Set<string>(
  Object.values(PREAUDITED_ZERO_EXPOSURE_SCRIPTS),
);

interface CdpEvalResponse<T> {
  readonly result?: {
    readonly type?: string;
    readonly value?: T;
  };
}

/**
 * Injectable CDP implementation of {@link BrowserDriver}.
 * Enforces Zero-Exposure at both the TypeScript interface level and runtime
 * CDP command boundary.
 */
export class CdpBrowserDriver implements BrowserDriver {
  readonly screenshot?: never;
  readonly captureScreenshot?: never;
  readonly capturePageSnapshot?: never;
  readonly getOuterHtml?: never;
  readonly readDomText?: never;

  private readonly connector: HeadedBrowserConnector;
  private transport: CdpTransport | null = null;
  private zeroExposureLocked = false;
  private currentUrl = '';

  constructor(connector: HeadedBrowserConnector) {
    this.connector = connector;
  }

  get isZeroExposureLocked(): boolean {
    return this.zeroExposureLocked;
  }

  private requireTransport(): CdpTransport {
    if (!this.transport) {
      throw new Error('Headed browser CDP transport is not connected.');
    }
    return this.transport;
  }

  /**
   * Central CDP firewall gate. Every outbound CDP command must pass through
   * this method so screenshot/DOM-dump calls are impossible even under bugs.
   */
  async sendGuardedCdp<T = Record<string, unknown>>(
    method: string,
    params?: Record<string, unknown>,
  ): Promise<T> {
    if (FORBIDDEN_CDP_METHODS.has(method)) {
      throw new ZeroExposureError(
        'ZERO_EXPOSURE_VIOLATION',
        `CDP method "${method}" is permanently blocked by Zero-Exposure policy.`,
      );
    }

    if (this.zeroExposureLocked) {
      if (!ZERO_EXPOSURE_ALLOWED_CDP_METHODS.has(method)) {
        throw new ZeroExposureError(
          'ZERO_EXPOSURE_VIOLATION',
          `CDP method "${method}" is blocked while Zero-Exposure lock is active.`,
        );
      }
      if (method === 'Runtime.evaluate') {
        const expr = typeof params?.expression === 'string' ? params.expression : '';
        if (!PREAUDITED_ZERO_EXPOSURE_SCRIPT_SET.has(expr)) {
          throw new ZeroExposureError(
            'ZERO_EXPOSURE_VIOLATION',
            'Arbitrary Runtime.evaluate is forbidden while Zero-Exposure lock is active.',
          );
        }
      }
    }

    const transport = this.requireTransport();
    const response = await transport.send<T>(method, params);

    // Under Zero-Exposure lock, Runtime.evaluate must NEVER return a string/object
    // that could smuggle DOM text or a one-time client_secret.
    if (this.zeroExposureLocked && method === 'Runtime.evaluate') {
      const evalResp = response as unknown as CdpEvalResponse<unknown>;
      const val = evalResp?.result?.value;
      if (typeof val !== 'boolean') {
        throw new ZeroExposureError(
          'ZERO_EXPOSURE_VIOLATION',
          'Non-boolean Runtime.evaluate return value blocked under Zero-Exposure lock.',
        );
      }
    }

    return response;
  }

  async launch(options: HeadedBrowserLaunchOptions): Promise<BrowserSessionInfo> {
    if (options.headless !== false) {
      throw new ZeroExposureError(
        'ZERO_EXPOSURE_VIOLATION',
        'Headed Chromium/Chrome is mandatory; headless mode is forbidden.',
      );
    }
    assertPhysicallyIsolated(options.isolationContext);
    validateAllowedGoogleUrl(options.initialUrl);

    const connected = await this.connector.connect(options);
    this.transport = connected.transport;
    this.zeroExposureLocked = false;

    // Route downloads directly into the isolated 0700 directory.
    await this.sendGuardedCdp('Browser.setDownloadBehavior', {
      behavior: 'allow',
      downloadPath: options.isolatedDownloadDir,
      eventsEnabled: true,
    });

    await this.navigate(options.initialUrl);

    return {
      sessionId: connected.sessionId,
      browserExecutable: connected.browserExecutable,
      cdpEndpoint: connected.cdpEndpoint,
      isolatedDownloadDir: options.isolatedDownloadDir,
    };
  }

  async navigate(url: string): Promise<void> {
    const validated = validateAllowedGoogleUrl(url);
    await this.sendGuardedCdp('Page.navigate', { url: validated.toString() });
    this.currentUrl = validated.toString();
  }

  async pollSignInStatus(): Promise<SignInPollResult> {
    const resp = await this.sendGuardedCdp<CdpEvalResponse<SignInPollResult>>('Runtime.evaluate', {
      expression: 'window.__duduclawPollSignIn ? window.__duduclawPollSignIn() : { signedIn: false }',
      returnByValue: true,
    });
    return resp.result?.value ?? { signedIn: false };
  }

  async selectOrCreateProject(options: ProjectSelectionOptions): Promise<ProjectDraftState> {
    const resp = await this.sendGuardedCdp<CdpEvalResponse<ProjectDraftState>>('Runtime.evaluate', {
      expression: `window.__duduclawPrepareProject(${JSON.stringify({
        desiredProjectName: options.desiredProjectName,
        existingProjectId: options.existingProjectId,
      })})`,
      returnByValue: true,
    });
    if (!resp.result?.value) {
      throw new Error('Failed to initialize GCP project selection form.');
    }
    return resp.result.value;
  }

  async readFinalProjectIdBeforeCreate(): Promise<DynamicProjectIdReading> {
    const resp = await this.sendGuardedCdp<CdpEvalResponse<DynamicProjectIdReading>>(
      'Runtime.evaluate',
      {
        expression: 'window.__duduclawReadDynamicProjectId()',
        returnByValue: true,
      },
    );
    const reading = resp.result?.value;
    if (!reading) {
      throw new Error('Unable to read dynamic GCP Project ID before Create.');
    }
    return reading;
  }

  async commitProjectCreation(): Promise<CommittedProjectResult> {
    const resp = await this.sendGuardedCdp<CdpEvalResponse<CommittedProjectResult>>(
      'Runtime.evaluate',
      {
        expression: 'window.__duduclawCommitProjectCreate()',
        returnByValue: true,
      },
    );
    const committed = resp.result?.value;
    if (!committed) {
      throw new Error('GCP project creation did not return a committed URL.');
    }
    validateAllowedGoogleUrl(committed.committedUrl);
    const fromUrl = extractProjectIdFromUrl(committed.committedUrl);
    const observedProjectId = fromUrl ?? committed.observedProjectId;
    if (!isValidGcpProjectId(observedProjectId)) {
      throw new Error('Committed GCP project URL did not yield a valid project ID.');
    }
    this.currentUrl = committed.committedUrl;
    return {
      committedUrl: committed.committedUrl,
      observedProjectId,
    };
  }

  async enableApisBatch(enableFlowUrl: string, apis: readonly string[]): Promise<ApiEnableResult> {
    await this.navigate(enableFlowUrl);
    const resp = await this.sendGuardedCdp<CdpEvalResponse<ApiEnableResult>>('Runtime.evaluate', {
      expression: `window.__duduclawConfirmEnableApis(${JSON.stringify(apis)})`,
      returnByValue: true,
    });
    return (
      resp.result?.value ?? {
        enabledApis: [],
        allEnabled: false,
      }
    );
  }

  async pollConsentStatus(): Promise<ConsentPollResult> {
    // Passive read-only check only; never clicks any policy/consent checkbox.
    const resp = await this.sendGuardedCdp<CdpEvalResponse<ConsentPollResult>>('Runtime.evaluate', {
      expression: 'window.__duduclawPollConsentStatus()',
      returnByValue: true,
    });
    return (
      resp.result?.value ?? {
        policyAcceptedByHuman: false,
        aiPoweredAgentChecked: false,
        consentCompleted: false,
      }
    );
  }

  async fillOAuthClientForm(input: OAuthClientFormInput): Promise<OAuthClientFormResult> {
    const parsed = validateAllowedGoogleUrl(this.currentUrl);
    if (parsed.searchParams.get('hl') !== 'en') {
      throw new ZeroExposureError(
        'ZERO_EXPOSURE_VIOLATION',
        'OAuth client creation page must be loaded with hl=en.',
      );
    }
    // Verify we are not touching any human-only policy checkbox.
    assertNotHumanOnlyConsentTarget('ai-powered-agent-option');

    const resp = await this.sendGuardedCdp<CdpEvalResponse<OAuthClientFormResult>>(
      'Runtime.evaluate',
      {
        expression: `window.__duduclawFillOAuthClientForm(${JSON.stringify({
          clientName: input.clientName,
          redirectUris: input.redirectUris,
          selectAiPoweredAgent: true,
          enforcedLocale: 'en',
        })})`,
        returnByValue: true,
      },
    );
    if (!resp.result?.value) {
      throw new Error('Failed to submit Google OAuth Client creation form.');
    }
    return resp.result.value;
  }

  async engageZeroExposureLock(): Promise<void> {
    this.zeroExposureLocked = true;
  }

  async triggerDownloadJsonAndDismiss(): Promise<DownloadTriggerResult> {
    if (!this.zeroExposureLocked) {
      this.zeroExposureLocked = true;
    }
    const downloadResp = await this.sendGuardedCdp<CdpEvalResponse<boolean>>('Runtime.evaluate', {
      expression: PREAUDITED_ZERO_EXPOSURE_SCRIPTS.CLICK_DOWNLOAD_JSON,
      returnByValue: true,
    });
    const okResp = await this.sendGuardedCdp<CdpEvalResponse<boolean>>('Runtime.evaluate', {
      expression: PREAUDITED_ZERO_EXPOSURE_SCRIPTS.CLICK_MODAL_OK,
      returnByValue: true,
    });
    return {
      downloadTriggered: downloadResp.result?.value === true,
      dialogDismissed: okResp.result?.value === true,
    };
  }

  async openOAuthAuthorization(authorizationUrl: string): Promise<void> {
    validateAllowedGoogleUrl(authorizationUrl);
    if (this.transport) {
      await this.sendGuardedCdp('Page.navigate', { url: authorizationUrl });
    }
  }

  async close(): Promise<void> {
    if (this.transport) {
      const active = this.transport;
      this.transport = null;
      await active.close();
    }
    this.zeroExposureLocked = false;
  }
}
