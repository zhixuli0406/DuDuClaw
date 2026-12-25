/**
 * Transport abstraction shared between Local Desktop Gateway (loopback sidecar)
 * and Remote Self-Hosted Enterprise Gateway (HTTPS with optional subpath).
 *
 * All responses returning client credential metadata are strictly masked
 * (`clientId`, `secretLast4`, `hasSecret`, `encryptedPrefix: 'enc:v1:'`).
 */

import type {
  ConnectActionPayload,
  GatewayConnectionStatus,
  GatewayDeploymentMode,
  GatewayImportResult,
  GatewayOnboardingInspection,
  SanitizedProgressUpdate,
  ValidatedGoogleClientPayload,
} from './types';
import { normalizeGatewayBaseUrl } from './urlBuilder';
import { redactSecretText } from './zeroExposureCapture';

export interface CreateConnectActionOptions {
  readonly loginHint?: string;
  readonly accountPurpose: 'primary' | 'additional';
}

export interface GatewayTransport {
  readonly deploymentMode: GatewayDeploymentMode;
  readonly gatewayBaseUrl: string;

  inspectOnboardingState(): Promise<GatewayOnboardingInspection>;
  importGoogleClientJson(
    payload: ValidatedGoogleClientPayload,
  ): Promise<GatewayImportResult>;
  checkOAuthConnectionStatus(expectedEmail?: string): Promise<GatewayConnectionStatus>;
  createConnectAction(options: CreateConnectActionOptions): Promise<ConnectActionPayload>;
  persistOnboardingProgress?(update: SanitizedProgressUpdate): Promise<void>;
}

export interface HttpRpcGatewayTransportOptions {
  readonly deploymentMode: GatewayDeploymentMode;
  readonly gatewayBaseUrl: string;
  readonly bearerToken?: string;
  readonly rpcPath?: string;
  readonly fetchImpl?: typeof fetch;
}

interface JsonRpcEnvelope<T> {
  readonly ok?: boolean;
  readonly result?: T;
  readonly error?: {
    readonly code?: string;
    readonly message?: string;
  };
}

/**
 * Standard HTTP/JSON RPC transport usable by both Tauri Desktop connected to a
 * local sidecar (`http://127.0.0.1:18889`) and Enterprise Desktop connected to
 * a remote self-hosted gateway (`https://corp.example.com/duduclaw`).
 */
export class HttpRpcGatewayTransport implements GatewayTransport {
  readonly deploymentMode: GatewayDeploymentMode;
  readonly gatewayBaseUrl: string;
  private readonly rpcUrl: string;
  private readonly bearerToken?: string;
  private readonly fetchImpl: typeof fetch;

  constructor(options: HttpRpcGatewayTransportOptions) {
    this.deploymentMode = options.deploymentMode;
    this.gatewayBaseUrl = normalizeGatewayBaseUrl(options.gatewayBaseUrl);
    const rpcPath = options.rpcPath ?? '/api/rpc';
    if (!rpcPath.startsWith('/') || rpcPath.startsWith('//')) {
      throw new Error('Gateway rpcPath must be a single-leading-slash relative path.');
    }
    this.rpcUrl = `${this.gatewayBaseUrl}${rpcPath}`;
    this.bearerToken = options.bearerToken;
    this.fetchImpl = options.fetchImpl ?? fetch;
  }

  private async callRpc<T>(
    method: string,
    params: Record<string, unknown>,
    knownSecrets?: readonly string[],
  ): Promise<T> {
    const headers: Record<string, string> = {
      'Content-Type': 'application/json',
    };
    if (this.bearerToken) {
      headers.Authorization = `Bearer ${this.bearerToken}`;
    }

    let response: Response;
    try {
      response = await this.fetchImpl(this.rpcUrl, {
        method: 'POST',
        headers,
        body: JSON.stringify({ method, params }),
        cache: 'no-store',
        referrerPolicy: 'no-referrer',
      });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      throw new Error(
        `Gateway RPC "${method}" network failure: ${redactSecretText(msg, knownSecrets)}`,
      );
    }

    if (!response.ok) {
      throw new Error(
        `Gateway RPC "${method}" rejected with HTTP ${response.status}.`,
      );
    }

    const envelope = (await response.json()) as JsonRpcEnvelope<T>;
    if (envelope.ok === false || envelope.error) {
      const safeMessage = redactSecretText(
        envelope.error?.message ?? `Gateway RPC "${method}" failed.`,
        knownSecrets,
      );
      throw new Error(safeMessage);
    }
    if (envelope.result === undefined) {
      throw new Error(`Gateway RPC "${method}" returned an empty result.`);
    }
    return envelope.result;
  }

  async inspectOnboardingState(): Promise<GatewayOnboardingInspection> {
    return this.callRpc<GatewayOnboardingInspection>('google.onboarding.inspect', {});
  }

  async importGoogleClientJson(
    payload: ValidatedGoogleClientPayload,
  ): Promise<GatewayImportResult> {
    const knownSecrets = [payload.clientSecret];
    return this.callRpc<GatewayImportResult>(
      'google.client.import_json',
      {
        client_type: payload.clientType,
        client_id: payload.clientId,
        client_secret: payload.clientSecret,
        project_id: payload.projectId,
        auth_uri: payload.authUri,
        token_uri: payload.tokenUri,
        redirect_uris: payload.redirectUris,
      },
      knownSecrets,
    );
  }

  async checkOAuthConnectionStatus(expectedEmail?: string): Promise<GatewayConnectionStatus> {
    return this.callRpc<GatewayConnectionStatus>('google.onboarding.connection_status', {
      expected_email: expectedEmail,
    });
  }

  async createConnectAction(
    options: CreateConnectActionOptions,
  ): Promise<ConnectActionPayload> {
    return this.callRpc<ConnectActionPayload>('google.oauth.connect_start', {
      login_hint: options.loginHint,
      account_purpose: options.accountPurpose,
    });
  }

  async persistOnboardingProgress(update: SanitizedProgressUpdate): Promise<void> {
    await this.callRpc<Record<string, unknown>>('google.onboarding.update', {
      state: update.state,
      locked_project_id: update.lockedProjectId,
      account_email: update.accountEmail,
      account_type: update.accountType,
      oauth_status: update.oauthStatus,
      reused_existing_app: update.reusedExistingApp,
    });
  }
}
