/**
 * Core types and compile-time security contracts for the RM-247 WP3
 * Headed Chromium/Chrome Google OAuth App Auto-Builder.
 *
 * Isolation invariant: This subsystem runs in the user's headed desktop
 * browser session (`user-headed-oauth-builder`) and is physically isolated
 * from AI employee `computer_use_sessions` (Docker + LLM screenshot loops).
 */

export const ISOLATION_DOMAIN = 'user-headed-oauth-builder' as const;

export const FORBIDDEN_ISOLATION_DOMAINS = [
  'computer_use_sessions',
  'docker_agent_sandbox',
  'llm_vision_loop',
] as const;

export const REQUIRED_REDIRECT_PATHS = [
  '/api/mcp/oauth/callback',
  '/api/me/google/callback',
  '/api/login/google/callback',
] as const;

export type RequiredRedirectPath = (typeof REQUIRED_REDIRECT_PATHS)[number];

export const CORE_GOOGLE_WORKSPACE_APIS = [
  'gmail.googleapis.com',
  'calendar-json.googleapis.com',
  'sheets.googleapis.com',
  'drive.googleapis.com',
  'docs.googleapis.com',
  'slides.googleapis.com',
  'forms.googleapis.com',
  'tasks.googleapis.com',
] as const;

export const OPTIONAL_GOOGLE_CHAT_API = 'chat.googleapis.com' as const;
export const OPTIONAL_GOOGLE_MEET_API = 'meet.googleapis.com' as const;

export const ALLOWED_GCP_HOSTS = [
  'console.cloud.google.com',
  'accounts.google.com',
  'myaccount.google.com',
] as const;

export type BuilderState =
  | 'preflight_reuse_check'
  | 'launch_headed_browser'
  | 'await_google_signin'
  | 'select_or_create_project'
  | 'lock_dynamic_project_id'
  | 'enable_required_apis'
  | 'configure_oauth_consent'
  | 'create_oauth_client_en'
  | 'zero_exposure_download_capture'
  | 'upload_to_gateway_masked'
  | 'await_oauth_authorization'
  | 'completed'
  | 'degraded_to_step_cards'
  | 'cancelled'
  | 'failed';

export type HumanNodeKind =
  | 'google_signin'
  | 'oauth_consent'
  | 'oauth_authorization';

export type OAuthVerificationStatus =
  | 'unconfigured'
  | 'credentials_stored_awaiting_oauth'
  | 'connected';

export type GatewayDeploymentMode = 'local' | 'remote_enterprise';

export type GoogleAccountType = 'personal_gmail' | 'google_workspace' | 'unknown';

export type SetupIntent = 'initial_setup' | 'add_additional_account' | 'replace_app';

export interface IsolationContext {
  readonly domain: string;
  readonly insideDockerComputerUse?: boolean;
  readonly llmVisionAttached?: boolean;
}

export interface HeadedBrowserLaunchOptions {
  readonly isolatedDownloadDir: string;
  readonly initialUrl: string;
  readonly headless: false;
  readonly isolationContext: IsolationContext;
}

export interface BrowserSessionInfo {
  readonly sessionId: string;
  readonly browserExecutable?: string;
  readonly cdpEndpoint?: string;
  readonly isolatedDownloadDir: string;
}

export interface SignInPollResult {
  readonly signedIn: boolean;
  readonly accountEmail?: string;
  readonly accountType?: GoogleAccountType;
  readonly currentHost?: string;
}

export interface ProjectSelectionOptions {
  readonly desiredProjectName: string;
  readonly existingProjectId?: string;
  readonly authUser?: string;
}

export interface ProjectDraftState {
  readonly mode: 'create_new' | 'select_existing';
  readonly initialProjectId: string;
  readonly quotaExceeded?: boolean;
}

export interface DynamicProjectIdReading {
  readonly projectId: string;
  readonly stable: boolean;
  readonly validationPending: boolean;
  readonly hasValidationError: boolean;
}

export interface CommittedProjectResult {
  readonly committedUrl: string;
  readonly observedProjectId: string;
}

export interface ApiEnableResult {
  readonly enabledApis: readonly string[];
  readonly allEnabled: boolean;
}

export interface ConsentPollResult {
  readonly policyAcceptedByHuman: boolean;
  readonly aiPoweredAgentChecked: boolean;
  readonly consentCompleted: boolean;
  readonly audienceType?: 'internal' | 'external';
}

export interface OAuthClientFormInput {
  readonly clientName: string;
  readonly redirectUris: readonly string[];
  readonly selectAiPoweredAgent: true;
  readonly enforcedLocale: 'en';
}

export interface OAuthClientFormResult {
  readonly navigatedLocale: string;
  readonly redirectUrisWritten: readonly string[];
  readonly aiPoweredAgentSelected: boolean;
  readonly submitted: boolean;
}

export interface DownloadTriggerResult {
  readonly downloadTriggered: boolean;
  readonly dialogDismissed: boolean;
}

/**
 * BrowserDriver contract for headed Chromium/Chrome automation.
 *
 * Compile-time Zero-Exposure guarantee: screenshot, snapshot, and raw DOM
 * text-reading methods are explicitly typed as `never` so callers and
 * implementations cannot introduce visual or raw-text capture paths that
 * might expose a one-time Google `client_secret`.
 */
export interface BrowserDriver {
  readonly screenshot?: never;
  readonly captureScreenshot?: never;
  readonly capturePageSnapshot?: never;
  readonly getOuterHtml?: never;
  readonly readDomText?: never;

  launch(options: HeadedBrowserLaunchOptions): Promise<BrowserSessionInfo>;
  navigate(url: string): Promise<void>;
  pollSignInStatus(): Promise<SignInPollResult>;
  selectOrCreateProject(options: ProjectSelectionOptions): Promise<ProjectDraftState>;
  readFinalProjectIdBeforeCreate(): Promise<DynamicProjectIdReading>;
  commitProjectCreation(): Promise<CommittedProjectResult>;
  enableApisBatch(enableFlowUrl: string, apis: readonly string[]): Promise<ApiEnableResult>;
  pollConsentStatus(): Promise<ConsentPollResult>;
  fillOAuthClientForm(input: OAuthClientFormInput): Promise<OAuthClientFormResult>;
  engageZeroExposureLock(): Promise<void>;
  triggerDownloadJsonAndDismiss(): Promise<DownloadTriggerResult>;
  openOAuthAuthorization?(authorizationUrl: string): Promise<void>;
  close(): Promise<void>;
}

export interface ExistingGoogleAppInfo {
  readonly usable: boolean;
  readonly clientId?: string;
  readonly secretLast4?: string;
  readonly hasSecret: boolean;
  readonly redirectUris: readonly string[];
  readonly connectedAccounts: readonly string[];
}

export interface GatewayOnboardingInspection {
  readonly deploymentMode: GatewayDeploymentMode;
  readonly gatewayBaseUrl: string;
  readonly uncertainRevokeLockActive: boolean;
  readonly existingApp: ExistingGoogleAppInfo;
}

export interface ValidatedGoogleClientPayload {
  readonly clientType: 'web' | 'installed';
  readonly clientId: string;
  readonly clientSecret: string;
  readonly projectId?: string;
  readonly authUri: string;
  readonly tokenUri: string;
  readonly redirectUris: readonly string[];
}

export interface MaskedClientMetadata {
  readonly clientId: string;
  readonly secretLast4: string;
  readonly hasSecret: boolean;
  readonly encryptedPrefix: 'enc:v1:';
  readonly redirectUris: readonly string[];
}

export interface GatewayImportResult {
  readonly clientImported: boolean;
  readonly metadata: MaskedClientMetadata;
  readonly connectedAccounts: readonly string[];
  readonly oauthStatus: OAuthVerificationStatus;
}

export interface GatewayConnectionStatus {
  readonly clientImported: boolean;
  readonly connected: boolean;
  readonly connectedAccounts: readonly string[];
  readonly oauthStatus: OAuthVerificationStatus;
}

export interface ConnectActionPayload {
  readonly actionType: 'open_system_browser_oauth';
  readonly authorizationUrl: string;
  readonly loginHint?: string;
  readonly requiredRedirectUri: string;
  readonly accountPurpose: 'primary' | 'additional';
}

export interface SanitizedProgressUpdate {
  readonly state: BuilderState;
  readonly lockedProjectId?: string;
  readonly accountEmail?: string;
  readonly accountType?: GoogleAccountType;
  readonly oauthStatus: OAuthVerificationStatus;
  readonly reusedExistingApp: boolean;
}

export interface StepCardFallbackItem {
  readonly id: string;
  readonly title: string;
  readonly url: string;
  readonly notes: string;
}

export interface StepCardFallbackPlan {
  readonly reason: string;
  readonly failedState: BuilderState;
  readonly lockedProjectId?: string;
  readonly requiredRedirectUris: readonly string[];
  readonly cards: readonly StepCardFallbackItem[];
}

export type BuilderEvent =
  | {
      readonly type: 'state_changed';
      readonly from: BuilderState | null;
      readonly to: BuilderState;
      readonly timestampMs: number;
    }
  | {
      readonly type: 'human_action_required';
      readonly node: HumanNodeKind;
      readonly state: BuilderState;
      readonly message: string;
      readonly timestampMs: number;
    }
  | {
      readonly type: 'human_action_completed';
      readonly node: HumanNodeKind;
      readonly state: BuilderState;
      readonly timestampMs: number;
    }
  | {
      readonly type: 'project_id_locked';
      readonly initialProjectId: string;
      readonly lockedProjectId: string;
      readonly renamedByGcp: boolean;
      readonly timestampMs: number;
    }
  | {
      readonly type: 'zero_exposure_lock_engaged';
      readonly state: BuilderState;
      readonly timestampMs: number;
    }
  | {
      readonly type: 'credentials_uploaded_masked';
      readonly clientId: string;
      readonly secretLast4: string;
      readonly oauthStatus: OAuthVerificationStatus;
      readonly timestampMs: number;
    }
  | {
      readonly type: 'connect_action_required';
      readonly oauthStatus: 'credentials_stored_awaiting_oauth';
      readonly connectAction: ConnectActionPayload;
      readonly reusedExistingApp: boolean;
      readonly timestampMs: number;
    }
  | {
      readonly type: 'preflight_reused_existing_app';
      readonly clientId: string;
      readonly existingConnectedCount: number;
      readonly timestampMs: number;
    }
  | {
      readonly type: 'degraded_to_step_cards';
      readonly plan: StepCardFallbackPlan;
      readonly timestampMs: number;
    }
  | {
      readonly type: 'error';
      readonly code: string;
      readonly message: string;
      readonly state: BuilderState;
      readonly timestampMs: number;
    };

export interface BuilderResult {
  readonly terminalState:
    | 'completed'
    | 'degraded_to_step_cards'
    | 'cancelled'
    | 'failed';
  readonly oauthStatus: OAuthVerificationStatus;
  readonly reusedExistingApp: boolean;
  readonly lockedProjectId?: string;
  readonly accountEmail?: string;
  readonly accountType?: GoogleAccountType;
  readonly clientMetadata?: MaskedClientMetadata;
  readonly connectedAccounts: readonly string[];
  readonly pendingConnectAction?: ConnectActionPayload;
  readonly fallbackPlan?: StepCardFallbackPlan;
  readonly errorCode?: string;
  readonly errorMessage?: string;
  readonly stateHistory: readonly BuilderState[];
}
