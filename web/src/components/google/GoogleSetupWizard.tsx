import { useEffect, useMemo, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate } from 'react-router';
import {
  Hand,
  AlertTriangle,
  ExternalLink,
  Repeat,
} from 'lucide-react';
import { api, type GoogleServiceProbe } from '@/lib/api';
import { isTauriDesktop, openExternalUrl } from '@/lib/external-link';
import {
  buildGcpStepUrls,
  deriveConnectionStageFromInspect,
  deriveExistingAppFromInspect,
  extractHomeRedirectUri,
  fromWp1AccountType,
  GOOGLE_ACCOUNTS_ORIGIN,
  googleOnboardingApi,
  isInstalledJsonAllowedForInspect,
  isRevocationLocked,
  normalizeHumanCheckpoint,
  type AccountKind,
  type GoogleConnectionStageInfo,
  type GoogleExistingAppInfo,
  type OnboardingEntryMode,
  type RedirectUriPlan,
} from '@/lib/google-onboarding';
import {
  tauriDesktopOnboardingDriver,
  type DesktopOnboardingEvent,
  type DesktopOnboardingHandle,
  type GoogleDesktopOnboardingDriver,
  type HumanCheckpointReason,
} from '@/lib/google-onboarding-bridge';
import {
  createAutoBuilderDesktopDriver,
  type AutoBuilderRuntimeDependencies,
} from '@/lib/google-auto-builder-driver';
import type { BuilderState, GatewayTransport } from '@/lib/google-auto-builder';
import { formatError } from '@/lib/toast';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import {
  Button,
  Checkbox,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from '@/components/mds';
import { GoogleCredentialPaths } from '@/components/GoogleCredentialPaths';
import { GoogleServiceResults } from './GoogleServiceResults';
import { GoogleSetupEntryCards } from './GoogleSetupEntryCards';
import { GoogleDesktopAutoPanel } from './GoogleDesktopAutoPanel';
import { GoogleExternalStepper } from './GoogleExternalStepper';
import { GoogleConnectCard } from './GoogleConnectCard';
import { GoogleEnterpriseHandoffCard } from './GoogleEnterpriseHandoffCard';
import type { ImportedGoogleClientResult } from './GoogleClientJsonDropzone';

export const GOOGLE_SETUP_STORAGE = 'duduclaw.google-setup.v1';

const PATHS = ['delegation', 'internal', 'bridge', 'external'] as const;
type Path = (typeof PATHS)[number];

const ENTRY_MODES = ['desktop_auto', 'external_stepper', 'reuse_existing'] as const;
const ACCOUNT_KINDS = ['personal_gmail', 'workspace_internal', 'workspace_external'] as const;

interface Progress {
  step: number;
  path: Path | null;
  testing: boolean;
  entryMode: OnboardingEntryMode | null;
  lockedProjectId: string;
  accountEmail: string;
  accountKind: AccountKind;
}

const EMPTY: Progress = {
  step: 0,
  path: null,
  testing: true,
  entryMode: null,
  lockedProjectId: '',
  accountEmail: '',
  accountKind: 'personal_gmail',
};

const EMPTY_APP: GoogleExistingAppInfo = {
  available: false,
  client_id: '',
  has_secret: false,
  secret_masked: '',
};

const EMPTY_CONNECTION: GoogleConnectionStageInfo = {
  connected: false,
  account_email: null,
  status: 'disconnected',
};

function resume(): Progress {
  try {
    const value = JSON.parse(sessionStorage.getItem(GOOGLE_SETUP_STORAGE) || 'null');
    if (
      !value
      || typeof value !== 'object'
      || !Number.isInteger(value.step)
      || value.step < 0
      || value.step > 5
    ) {
      return EMPTY;
    }
    const path = PATHS.includes(value.path) ? (value.path as Path) : null;
    const entryMode = ENTRY_MODES.includes(value.entryMode)
      ? (value.entryMode as OnboardingEntryMode)
      : path === 'internal' || path === 'external'
        ? 'external_stepper'
        : null;
    if (!path && !entryMode && value.step > 0) return EMPTY;
    const accountKind = ACCOUNT_KINDS.includes(value.accountKind)
      ? (value.accountKind as AccountKind)
      : path === 'internal'
        ? 'workspace_internal'
        : 'personal_gmail';
    // A resumed completion must run verification again; no cached success claim.
    return {
      path,
      step: Math.min(value.step, 4),
      testing: value.testing === true,
      entryMode,
      lockedProjectId: typeof value.lockedProjectId === 'string' ? value.lockedProjectId : '',
      accountEmail: typeof value.accountEmail === 'string' ? value.accountEmail : '',
      accountKind,
    };
  } catch {
    return EMPTY;
  }
}

function serializeProgress(progress: Progress): string {
  // Explicitly allowlist non-secret keys so credentials can never enter sessionStorage.
  return JSON.stringify({
    step: progress.step,
    path: progress.path,
    testing: progress.testing,
    entryMode: progress.entryMode,
    lockedProjectId: progress.lockedProjectId,
    accountEmail: progress.accountEmail,
    accountKind: progress.accountKind,
  });
}

export interface GoogleSetupWizardProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Optional injection point for WP3 native headed browser driver tests. */
  desktopDriver?: GoogleDesktopOnboardingDriver;
  /**
   * Optional WP3 headed auto-builder runtime dependencies. When supplied (and
   * `desktopDriver` is not explicitly provided), the wizard binds directly to
   * `GoogleAutoBuilderStateMachine`.
   */
  autoBuilderRuntime?:
    | AutoBuilderRuntimeDependencies
    | (() => Promise<AutoBuilderRuntimeDependencies | null>);
  /** Optional WP1-decoupled GatewayTransport override for WP3 auto-builder. */
  gatewayTransport?: GatewayTransport;
}

/**
 * Upgraded v1.90.0 (RM-247) Google setup wizard.
 * Only non-secret navigation progress is persisted while visiting Google Console.
 */
export function GoogleSetupWizard({
  open,
  onOpenChange,
  desktopDriver,
  autoBuilderRuntime,
  gatewayTransport,
}: GoogleSetupWizardProps) {
  const intl = useIntl();
  const navigate = useNavigate();
  const t = (key: string) => intl.formatMessage({ id: `google.wizard.${key}` });
  const tm = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const admin = useAuthStore((s) => s.user?.role === 'admin');
  const systemEdition = useSystemStore((s) => s.status?.edition_profile);
  const guideLocale = intl.locale.startsWith('zh') ? 'zh-TW/' : intl.locale.startsWith('ja') ? 'ja-JP/' : '';

  const effectiveDesktopDriver = useMemo<GoogleDesktopOnboardingDriver>(() => {
    if (desktopDriver) return desktopDriver;
    if (autoBuilderRuntime) {
      return createAutoBuilderDesktopDriver(
        typeof autoBuilderRuntime === 'function'
          ? { resolveRuntime: autoBuilderRuntime, gateway: gatewayTransport }
          : { runtime: autoBuilderRuntime, gateway: gatewayTransport },
      );
    }
    return tauriDesktopOnboardingDriver;
  }, [desktopDriver, autoBuilderRuntime, gatewayTransport]);

  const [progress, setProgress] = useState<Progress>(resume);
  const [probes, setProbes] = useState<GoogleServiceProbe[]>([]);
  const [directVerified, setDirectVerified] = useState(false);
  const [bridgeVerified, setBridgeVerified] = useState(false);
  const [partial, setPartial] = useState(false);
  const [account, setAccount] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [chatRead, setChatRead] = useState(true);
  const [redirectUri, setRedirectUri] = useState('');
  const [requiredScopes, setRequiredScopes] = useState<string[]>([]);
  const [existingApp, setExistingApp] = useState<GoogleExistingAppInfo>(EMPTY_APP);
  const [connection, setConnection] = useState<GoogleConnectionStageInfo>(EMPTY_CONNECTION);
  const [revocationLocked, setRevocationLocked] = useState(false);
  const [allowInstalledClient, setAllowInstalledClient] = useState(false);
  const [inspectedEdition, setInspectedEdition] = useState<'personal' | 'enterprise' | null>(null);
  const [redirectUriPlan, setRedirectUriPlan] = useState<RedirectUriPlan | null>(null);
  const [importedRedirectUris, setImportedRedirectUris] = useState<string[]>([]);
  const [enterpriseMemberCount, setEnterpriseMemberCount] = useState(0);

  // Desktop environment & WP3 native driver state (strictly non-secret)
  const isDesktop = isTauriDesktop();
  const [desktopDriverAvailable, setDesktopDriverAvailable] = useState(false);
  const [desktopHandle, setDesktopHandle] = useState<DesktopOnboardingHandle | null>(null);
  const [desktopBusy, setDesktopBusy] = useState(false);
  const [builderState, setBuilderState] = useState<BuilderState | null>(null);
  const [humanCheckpoint, setHumanCheckpoint] = useState<HumanCheckpointReason | null>(null);
  const [completedCheckpoints, setCompletedCheckpoints] = useState<ReadonlySet<HumanCheckpointReason>>(
    () => new Set(),
  );
  const [projectIdRenamedFrom, setProjectIdRenamedFrom] = useState<string | null>(null);
  const [preflightReusedApp, setPreflightReusedApp] = useState(false);
  const [pendingConnectActionUrl, setPendingConnectActionUrl] = useState<string | null>(null);
  const [degradationNotice, setDegradationNotice] = useState('');
  const [zeroExposureActive, setZeroExposureActive] = useState(false);
  const [desktopError, setDesktopError] = useState('');

  // Track already-closed sessions to prevent microtask handle races on fast runs.
  const closedSessionsRef = useRef<Set<string>>(new Set());

  // Transient pre-WP1 credentials ref (never put into React state or storage).
  const ephemeralCredentialsRef = useRef<{ clientId: string; clientSecret: string } | null>(null);

  const stepUrls = useMemo(
    () =>
      buildGcpStepUrls({
        lockedProjectId: progress.lockedProjectId,
        authUser: progress.accountEmail,
        includeChatApi: chatRead,
      }),
    [progress.lockedProjectId, progress.accountEmail, chatRead],
  );

  useEffect(() => {
    if (!admin || !open) return;
    let active = true;

    void effectiveDesktopDriver.isAvailable().then((supported) => {
      if (active) setDesktopDriverAvailable(supported);
    }).catch(() => {
      if (active) setDesktopDriverAvailable(false);
    });

    void api.googleCredentials.get().then((status) => {
      if (active) setRequiredScopes(status.required_scopes);
    }).catch(() => {
      if (active) setError(tm('google.error.load'));
    });

    setRedirectUri('');
    setAllowInstalledClient(false);
    setRedirectUriPlan(null);
    setInspectedEdition(null);
    setEnterpriseMemberCount(0);

    const isRpcMethodMissing = (err: unknown): boolean => {
      if (!err || typeof err !== 'object') return false;
      const rec = err as { code?: unknown; message?: unknown };
      const code = typeof rec.code === 'string' ? rec.code.toLowerCase() : '';
      const msg = typeof rec.message === 'string' ? rec.message.toLowerCase() : '';
      return (
        code === 'method_not_found'
        || code === 'unknown_method'
        || code === 'not_found'
        || msg.includes('method not found')
        || msg.includes('unknown method')
      );
    };

    const loadLegacyState = () =>
      Promise.all([
        api.mcp.oauthProviders(),
        api.mcp.oauthStatus('google'),
      ]).then(([providersResult, statusResult]) => {
        if (!active) return;
        const provider = providersResult.providers.find((p) => p.provider_id === 'google');
        if (provider?.redirect_uri) setRedirectUri(provider.redirect_uri);
        const clientId = provider?.client_id ?? '';
        const hasSecret = provider?.has_client_secret ?? false;
        setExistingApp({
          available: Boolean(provider?.configured && clientId),
          client_id: clientId,
          has_secret: hasSecret,
          secret_masked: provider?.client_secret_masked ?? '',
        });
        setConnection({
          connected: Boolean(statusResult.authenticated && !statusResult.needs_reconnect),
          account_email: null,
          status: statusResult.needs_reconnect
            ? 'needs_reconnect'
            : statusResult.authenticated
              ? 'connected'
              : 'disconnected',
          testing_warning: statusResult.testing_warning,
          error_code: statusResult.error_code ?? null,
        });
        setRevocationLocked(false);
      }).catch(() => {
        if (active) setError(tm('google.error.load'));
      });

    // Authoritative WP1 state hydration (`google.onboarding.inspect`), falling
    // back to legacy `mcp.oauth.*` ONLY on pre-WP1 `method_not_found`.
    void googleOnboardingApi.inspect().then((inspected) => {
      if (!active) return;
      const locked = isRevocationLocked(inspected);
      setRevocationLocked(locked);
      setInspectedEdition(inspected.edition);
      setRedirectUriPlan(inspected.redirect_uris);
      setEnterpriseMemberCount(inspected.connection_status.enterprise_personal_connection_count ?? 0);
      setRedirectUri(extractHomeRedirectUri(inspected));
      setExistingApp(deriveExistingAppFromInspect(inspected));
      setConnection(deriveConnectionStageFromInspect(inspected));
      setAllowInstalledClient(isInstalledJsonAllowedForInspect(inspected));
      if (inspected.state?.imported_redirect_uris?.length) {
        setImportedRedirectUris(inspected.state.imported_redirect_uris);
      }
      if (inspected.state) {
        const saved = inspected.state;
        const mappedKind = fromWp1AccountType(saved.account_type);
        setProgress((current) => ({
          ...current,
          lockedProjectId: current.lockedProjectId || saved.locked_project_id || '',
          accountEmail: current.accountEmail || saved.target_email || '',
          accountKind: mappedKind ?? current.accountKind,
          testing:
            saved.publish_mode === 'production'
              ? false
              : saved.publish_mode === 'testing'
                ? true
                : current.testing,
        }));
        const pendingCheckpoint = normalizeHumanCheckpoint(saved.awaiting_human_action);
        if (pendingCheckpoint) {
          setHumanCheckpoint(pendingCheckpoint);
        }
      }
    }).catch((err) => {
      if (!active) return;
      if (isRpcMethodMissing(err)) {
        void loadLegacyState();
        return;
      }
      // Fail closed on WP1 inspect failure so revocation locks cannot silently fail open.
      setRevocationLocked(true);
      setError(tm('google.error.load'));
    });

    return () => {
      active = false;
    };
  }, [admin, open, effectiveDesktopDriver, intl]);

  // Subscribe to WP3 desktop onboarding events while the dialog is open.
  useEffect(() => {
    if (!admin || !open) return;
    return effectiveDesktopDriver.subscribeEvents((event: DesktopOnboardingEvent) => {
      if (event.type === 'builder_state_changed') {
        setBuilderState(event.to);
      } else if (event.type === 'awaiting_human_action') {
        const normalized = normalizeHumanCheckpoint(event.reason);
        if (normalized) setHumanCheckpoint(normalized);
      } else if (event.type === 'human_action_completed') {
        const normalized = normalizeHumanCheckpoint(event.reason);
        if (normalized) {
          setCompletedCheckpoints((prev) => {
            const next = new Set(prev);
            next.add(normalized);
            return next;
          });
          setHumanCheckpoint((current) => (current === normalized ? null : current));
        }
      } else if (event.type === 'step_advanced') {
        setHumanCheckpoint(null);
      } else if (event.type === 'preflight_reused_existing_app') {
        setPreflightReusedApp(true);
        setExistingApp((prev) => ({
          ...prev,
          available: true,
          client_id: event.clientId,
          has_secret: true,
          secret_masked: event.secretMasked || prev.secret_masked || '••••',
        }));
        // Pre-flight reuse skips GCP project creation and lands directly in Stage-2 Connect.
        setProgress((p) => ({ ...p, entryMode: 'reuse_existing', step: 2 }));
      } else if (event.type === 'project_id_locked') {
        setProgress((p) => ({ ...p, lockedProjectId: event.projectId }));
        setProjectIdRenamedFrom(
          event.renamedByGcp && event.initialProjectId ? event.initialProjectId : null,
        );
      } else if (event.type === 'zero_exposure_lock_changed') {
        setZeroExposureActive(event.locked);
      } else if (event.type === 'client_json_imported') {
        setZeroExposureActive(false);
        setHumanCheckpoint(null);
        setExistingApp({
          available: true,
          client_id: event.clientId,
          has_secret: true,
          secret_masked: event.secretMasked,
        });
        // Decoupled verification: JSON imported moves to Stage-2 Connect, never claims connected.
        setConnection((prev) => ({
          ...prev,
          connected: false,
          status: 'disconnected',
        }));
        setProgress((p) => ({ ...p, step: 2 }));
      } else if (event.type === 'connect_action_required') {
        if (event.reusedExistingApp) {
          setPreflightReusedApp(true);
        }
        setPendingConnectActionUrl(event.authorizationUrl);
        setConnection((prev) => ({
          ...prev,
          connected: false,
          account_email: event.loginHint ?? prev.account_email,
          status: 'disconnected',
        }));
        setProgress((p) => ({ ...p, step: 2 }));
      } else if (event.type === 'oauth_authorized') {
        setCompletedCheckpoints((prev) => {
          const next = new Set(prev);
          next.add('oauth_consent');
          return next;
        });
        setHumanCheckpoint(null);
        setPendingConnectActionUrl(null);
        if (event.clientId) {
          setExistingApp((prev) => ({
            ...prev,
            available: true,
            client_id: event.clientId!,
            has_secret: true,
            secret_masked: event.secretMasked || prev.secret_masked || '••••',
          }));
        }
        const primaryEmail = event.accountEmail ?? event.connectedAccounts[0] ?? null;
        setConnection({
          connected: true,
          account_email: primaryEmail,
          status: 'connected',
          connected_accounts: event.connectedAccounts.map((email) => ({ email })),
        });
      } else if (event.type === 'step_failed') {
        if (event.code === 'UNCERTAIN_REVOKE_LOCK') {
          setRevocationLocked(true);
        }
        setDesktopError(tm('google.onboarding.desktop.stepFailed'));
        if (event.autoDegraded) {
          closedSessionsRef.current.add(event.sessionId);
          setDesktopHandle(null);
          setHumanCheckpoint(null);
          setZeroExposureActive(false);
          setDegradationNotice(tm('google.onboarding.desktop.degradedNotice'));
          setProgress((p) => ({
            ...p,
            lockedProjectId: event.lockedProjectId || p.lockedProjectId,
            entryMode: 'external_stepper',
            step: 1,
          }));
        }
      } else if (event.type === 'builder_cancelled') {
        closedSessionsRef.current.add(event.sessionId);
        setDesktopHandle(null);
        setHumanCheckpoint(null);
        setZeroExposureActive(false);
        if (event.lockedProjectId) {
          setProgress((p) => ({ ...p, lockedProjectId: event.lockedProjectId! }));
        }
      } else if (event.type === 'window_closed') {
        closedSessionsRef.current.add(event.sessionId);
        setDesktopHandle(null);
        setZeroExposureActive(false);
      }
    });
  }, [admin, open, effectiveDesktopDriver, intl]);

  useEffect(() => {
    if (!admin) return;
    try {
      sessionStorage.setItem(GOOGLE_SETUP_STORAGE, serializeProgress(progress));
    } catch {
      /* Storage may be unavailable; the active flow still works. */
    }
  }, [progress, admin]);

  const isNonOAuth = progress.path === 'delegation' || progress.path === 'bridge';
  const isOAuth = !isNonOAuth && (progress.entryMode !== null || progress.path === 'internal' || progress.path === 'external');

  const go = (step: number) => {
    setError('');
    if (step < 4) {
      setPartial(false);
      setAccount('');
      setProbes([]);
      setBridgeVerified(false);
      setDirectVerified(false);
    }
    setProgress((p) => ({ ...p, step }));
  };

  const handleSelectEntry = (mode: OnboardingEntryMode) => {
    setError('');
    setDesktopError('');
    setPartial(false);
    setAccount('');
    setProbes([]);
    setBridgeVerified(false);
    setDirectVerified(false);
    if (mode === 'reuse_existing') {
      setProgress((p) => ({
        ...p,
        entryMode: 'reuse_existing',
        path: p.accountKind === 'workspace_internal' ? 'internal' : 'external',
        step: 2,
      }));
      return;
    }
    setProgress((p) => ({
      ...p,
      entryMode: mode,
      path: p.accountKind === 'workspace_internal' ? 'internal' : 'external',
      step: 1,
    }));
  };

  const handleSelectNonOAuthPath = (path: 'delegation' | 'bridge') => {
    setError('');
    setPartial(false);
    setAccount('');
    setProbes([]);
    setBridgeVerified(false);
    setDirectVerified(false);
    setProgress((p) => ({
      ...p,
      path,
      entryMode: null,
      testing: false,
      step: 1,
    }));
  };

  const handleStartDesktopAuto = async (mode: 'assist' | 'side_by_side') => {
    setDesktopBusy(true);
    setDesktopError('');
    setDegradationNotice('');
    setPreflightReusedApp(false);
    setProjectIdRenamedFrom(null);
    setPendingConnectActionUrl(null);
    setCompletedCheckpoints(new Set());
    setBuilderState(null);
    try {
      const handle = await effectiveDesktopDriver.startGuidedSetup({
        mode,
        step: progress.lockedProjectId ? 'apis' : 'project',
        targetUrl: progress.lockedProjectId ? stepUrls.enableApis : stepUrls.projectCreate,
        lockedProjectId: progress.lockedProjectId || undefined,
        authUser: progress.accountEmail || undefined,
        includeChatApi: chatRead,
        userLocale: intl.locale,
      });
      if (!closedSessionsRef.current.has(handle.sessionId)) {
        setDesktopHandle(handle);
      }
    } catch {
      setDesktopError(tm('google.onboarding.desktop.startFailed'));
    } finally {
      setDesktopBusy(false);
    }
  };

  const handleHandoffToExternal = async () => {
    if (desktopHandle) {
      try {
        await effectiveDesktopDriver.handoffToUser(desktopHandle.sessionId);
      } catch {
        /* Switch UI cleanly even if the native shell already closed the window. */
      }
      setDesktopHandle(null);
    }
    setHumanCheckpoint(null);
    setZeroExposureActive(false);
    setBuilderState(null);
    setProgress((p) => ({ ...p, entryMode: 'external_stepper', step: 1 }));
  };

  const handleCancelDesktopAuto = async () => {
    if (desktopHandle) {
      try {
        await effectiveDesktopDriver.closeWindow(desktopHandle.sessionId);
      } catch {
        /* Switch UI cleanly even if the native shell already closed the window. */
      }
      setDesktopHandle(null);
    }
    setHumanCheckpoint(null);
    setZeroExposureActive(false);
    setBuilderState(null);
    setDegradationNotice(tm('google.onboarding.desktop.cancelledNotice'));
    setProgress((p) => ({ ...p, entryMode: 'external_stepper', step: 1 }));
  };

  const handleJsonImported = (result: ImportedGoogleClientResult) => {
    if (result.ephemeralCredentials) {
      ephemeralCredentialsRef.current = result.ephemeralCredentials;
    } else {
      ephemeralCredentialsRef.current = null;
    }
    setExistingApp({
      available: true,
      client_id: result.clientId,
      has_secret: true,
      secret_masked: result.secretMasked,
      redirect_uris_complete: result.missingRedirectUris.length === 0,
      missing_redirect_uris: result.missingRedirectUris,
    });
    if (result.missingRedirectUris.length === 0 && redirectUri) {
      setImportedRedirectUris([]);
    }
    if (result.projectId && !progress.lockedProjectId) {
      setProgress((p) => ({ ...p, lockedProjectId: result.projectId!, step: 2 }));
    } else {
      go(2);
    }
  };

  const consumeEphemeralCredentials = () => {
    const current = ephemeralCredentialsRef.current;
    ephemeralCredentialsRef.current = null;
    return current;
  };

  const saveChatRead = () => {
    setBusy(true);
    setError('');
    void api.googleCredentials
      .setChatRead(chatRead)
      .catch((e) => setError(formatError(e)))
      .finally(() => setBusy(false));
  };

  const alreadyConnected = async () => {
    setBusy(true);
    setError('');
    try {
      const status = await api.googleCredentials.get();
      if (isOAuth) {
        if (status.effective !== 'oauth') {
          setError(t('saveFirst'));
          return;
        }
        await api.googleCredentials.set({ mode: 'oauth', testing: progress.testing });
      } else if (status.effective !== (progress.path === 'bridge' ? 'apps_script' : 'service_account')) {
        setError(t('saveFirst'));
        return;
      }
      go(3);
    } catch (e) {
      setError(formatError(e));
    } finally {
      setBusy(false);
    }
  };

  const verify = async () => {
    setBusy(true);
    setError('');
    setProbes([]);
    setDirectVerified(false);
    setPartial(false);
    setAccount('');
    try {
      const result = await api.googleCredentials.test();
      setProbes(result.services || []);
      setAccount(result.account || '');
      const checks = result.services || [];
      const allGranted =
        checks.length === 5
        && ['gmail', 'calendar', 'drive', 'sheets', 'docs'].every((service) =>
          checks.some((probe) => probe.service === service && probe.ok),
        );
      const complete =
        result.ok && result.result === 'complete' && allGranted && checks.every((probe) => probe.verified);
      const partiallyTested =
        result.result === 'partial'
        && !result.ok
        && allGranted
        && ['gmail', 'calendar', 'drive'].every((service) =>
          checks.some((probe) => probe.service === service && probe.verified),
        );
      const accepted = result.path === 'direct' && !!result.account && (complete || partiallyTested);
      setPartial(accepted && partiallyTested);
      setDirectVerified(accepted);
      if (accepted) {
        setConnection((prev) => ({
          ...prev,
          connected: true,
          account_email: result.account || prev.account_email,
          status: 'connected',
        }));
      } else {
        setError(t('verifyFailed'));
      }
    } catch (e) {
      setError(formatError(e));
    } finally {
      setBusy(false);
    }
  };

  // Bridge has its own health check, rather than unsupported REST probes.
  const verifyBridge = async () => {
    setBusy(true);
    setError('');
    setBridgeVerified(false);
    setPartial(false);
    setAccount('');
    setProbes([]);
    try {
      const result = await api.googleCredentials.test();
      setAccount(result.account || '');
      setBridgeVerified(result.ok && result.path === 'apps_script');
      if (!result.ok || result.path !== 'apps_script') setError(t('verifyFailed'));
    } catch (e) {
      setError(formatError(e));
    } finally {
      setBusy(false);
    }
  };

  if (!admin) return null;

  const effectiveEdition: 'personal' | 'enterprise' =
    inspectedEdition ?? (systemEdition === 'enterprise' ? 'enterprise' : 'personal');
  const verified = progress.path === 'bridge' ? bridgeVerified : directVerified;

  const handleOpenGoogleChatHandoff = (handoffPath: string) => {
    close();
    navigate(handoffPath);
  };

  const handleOpenMemberConnectionsHandoff = () => {
    close();
    navigate('/me/connections');
  };

  const handleOpenGoogleSigninHandoff = () => {
    close();
    const target = document.getElementById('google-signin-admin');
    if (target && typeof target.scrollIntoView === 'function') {
      target.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  };

  const close = () => {
    ephemeralCredentialsRef.current = null;
    if (desktopHandle) {
      void effectiveDesktopDriver.closeWindow(desktopHandle.sessionId).catch(() => {});
      setDesktopHandle(null);
    }
    if (progress.step === 5) {
      setPartial(false);
      setAccount('');
      setProgress(EMPTY);
      setProbes([]);
      setBridgeVerified(false);
      setDirectVerified(false);
    }
    onOpenChange(false);
  };

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? onOpenChange(true) : close())}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-3xl">
        <DialogHeader>
          <DialogTitle>{t('title')}</DialogTitle>
        </DialogHeader>

        <ol className="flex flex-wrap gap-2 text-xs text-muted-foreground" aria-label={t('steps')}>
          {['situation', 'instructions', 'credentials', 'connect', 'verify', 'done'].map((key, index) => (
            <li
              key={key}
              aria-current={progress.step === index ? 'step' : undefined}
              className={progress.step === index ? 'font-semibold text-foreground' : undefined}
            >
              {index + 1}. {t(key)}
            </li>
          ))}
        </ol>

        <a
          className="inline-flex items-center gap-1 text-sm text-brand underline"
          href={`https://github.com/zhixuli0406/DuDuClaw/blob/main/docs/guides/${guideLocale}google-setup.md`}
          target="_blank"
          rel="noopener noreferrer"
          onClick={(event) => {
            if (isDesktop) {
              event.preventDefault();
              void openExternalUrl(
                `https://github.com/zhixuli0406/DuDuClaw/blob/main/docs/guides/${guideLocale}google-setup.md`,
              );
            }
          }}
        >
          {t('guide')}
          <ExternalLink className="size-3.5" />
        </a>

        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}

        {/* Step 0: 3-path entry cards (P0 Desktop Auto / External Stepper / Reuse Existing App / Other) */}
        {progress.step === 0 && (
          <GoogleSetupEntryCards
            isDesktop={isDesktop}
            desktopDriverAvailable={desktopDriverAvailable}
            existingApp={existingApp}
            connection={connection}
            onSelectEntry={handleSelectEntry}
            onSelectNonOAuthPath={handleSelectNonOAuthPath}
          />
        )}

        {/* Step 1A: P0 Desktop Auto-Setup (WP3 Headed Browser Auto-Builder) */}
        {progress.step === 1 && progress.entryMode === 'desktop_auto' && (
          <GoogleDesktopAutoPanel
            isDesktop={isDesktop}
            desktopDriverAvailable={desktopDriverAvailable}
            desktopHandle={desktopHandle}
            desktopBusy={desktopBusy}
            builderState={builderState}
            humanCheckpoint={humanCheckpoint}
            completedCheckpoints={completedCheckpoints}
            zeroExposureActive={zeroExposureActive}
            lockedProjectId={progress.lockedProjectId}
            projectIdRenamedFrom={projectIdRenamedFrom}
            desktopError={desktopError}
            existingAppAvailable={existingApp.available}
            onStartDesktopAuto={(mode) => void handleStartDesktopAuto(mode)}
            onHandoffToExternal={() => void handleHandoffToExternal()}
            onCancelDesktopAuto={() => void handleCancelDesktopAuto()}
            onSwitchToExternal={() => setProgress((p) => ({ ...p, entryMode: 'external_stepper', step: 1 }))}
            onReuseExisting={() => handleSelectEntry('reuse_existing')}
          />
        )}

        {/* Step 1B: Track 3 External Browser Stepper + Dynamic Project ID Lock + JSON Dropzone */}
        {progress.step === 1 && progress.entryMode === 'external_stepper' && (
          <div className="space-y-3">
            {degradationNotice && (
              <div
                role="status"
                data-testid="google-degraded-fallback-notice"
                className="flex items-start gap-2 rounded-xl border border-warning/40 bg-warning/10 p-3 text-xs text-foreground"
              >
                <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warning" />
                <span>{degradationNotice}</span>
              </div>
            )}
            <GoogleExternalStepper
              accountEmail={progress.accountEmail}
              onAccountEmailChange={(email) => setProgress((p) => ({ ...p, accountEmail: email }))}
              accountKind={progress.accountKind}
              onAccountKindChange={(kind) =>
                setProgress((p) => ({
                  ...p,
                  accountKind: kind,
                  path: kind === 'workspace_internal' ? 'internal' : 'external',
                }))
              }
              lockedProjectId={progress.lockedProjectId}
              onLockedProjectIdChange={(projectId) => setProgress((p) => ({ ...p, lockedProjectId: projectId }))}
              testingMode={progress.testing}
              onTestingModeChange={(testing) => setProgress((p) => ({ ...p, testing }))}
              homeRedirectUri={redirectUri}
              requiredScopes={requiredScopes}
              allowInstalledClient={allowInstalledClient}
              chatRead={chatRead}
              onChatReadChange={setChatRead}
              onSaveChatRead={saveChatRead}
              busy={busy}
              onJsonImported={handleJsonImported}
              onManualConnected={() => go(3)}
              onSwitchToServiceAccount={() => handleSelectNonOAuthPath('delegation')}
            />
          </div>
        )}

        {/* Step 1C: Non-OAuth Enterprise Paths (Service Account Delegation / Apps Script Bridge) */}
        {progress.step === 1 && isNonOAuth && progress.path && (
          <div className="space-y-3 text-sm">
            <ol className="list-decimal space-y-2 pl-5">
              {[1, 2, 3, 4].map((n) => (
                <li key={n}>{t(`${progress.path}.${n}`)}</li>
              ))}
            </ol>
            <div className="flex flex-wrap gap-3">
              {(progress.path === 'bridge'
                ? [['https://script.google.com/home', 'script']]
                : [
                    ['https://console.cloud.google.com/iam-admin/serviceaccounts', 'serviceAccounts'],
                    ['https://admin.google.com/ac/owl/domainwidedelegation', 'domainDelegation'],
                    ['https://console.cloud.google.com/apis/library', 'library'],
                  ]
              ).map(([url, label]) => (
                <a
                  key={url}
                  href={url}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="text-brand underline"
                >
                  {t(label)}
                </a>
              ))}
            </div>
            <p className="text-muted-foreground">{t('secrets')}</p>
          </div>
        )}

        {/* Step 2: Stage-2 Connect Card (OAuth) OR Credential Paths (Delegation / Bridge) */}
        {progress.step === 2 && (
          <div className="space-y-4">
            {isOAuth ? (
              <>
                {preflightReusedApp && (
                  <div
                    role="status"
                    data-testid="google-preflight-reused-banner"
                    className="flex items-start gap-2 rounded-xl border border-success/40 bg-success/10 p-3 text-xs text-foreground"
                  >
                    <Repeat className="mt-0.5 size-4 shrink-0 text-success" />
                    <span>{tm('google.onboarding.desktop.preflightReusedBanner')}</span>
                  </div>
                )}

                {humanCheckpoint === 'oauth_consent' && !connection.connected && (
                  <div
                    role="status"
                    data-testid="google-human-checkpoint-banner"
                    className="space-y-2 rounded-xl border border-brand/40 bg-brand/10 p-3 text-xs text-foreground"
                  >
                    <div className="flex items-start gap-2">
                      <Hand className="mt-0.5 size-4 shrink-0 text-brand" />
                      <div>
                        <p className="font-medium">
                          {tm('google.onboarding.desktop.awaitingHumanTitle')}
                        </p>
                        <p className="text-muted-foreground">
                          {tm('google.onboarding.checkpoint.consent')}
                        </p>
                      </div>
                    </div>
                    {pendingConnectActionUrl && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        onClick={() =>
                          void openExternalUrl(pendingConnectActionUrl, {
                            allowedOrigins: [GOOGLE_ACCOUNTS_ORIGIN],
                          })
                        }
                      >
                        <ExternalLink className="size-3.5" />
                        {tm('google.onboarding.popupBlocked.openLink')}
                      </Button>
                    )}
                  </div>
                )}

                <GoogleConnectCard
                  existingApp={existingApp}
                  connection={connection}
                  revocationLocked={revocationLocked}
                  testingMode={progress.testing}
                  stepUrls={stepUrls}
                  consumeEphemeralCredentials={consumeEphemeralCredentials}
                  onAuthorized={() => {
                    setConnection((prev) => ({ ...prev, connected: true, status: 'connected' }));
                    go(3);
                  }}
                  onConfigureApp={() => setProgress((p) => ({ ...p, entryMode: 'external_stepper', step: 1 }))}
                />

                {effectiveEdition === 'enterprise' && existingApp.available && (
                  <GoogleEnterpriseHandoffCard
                    edition={effectiveEdition}
                    isAdmin={admin}
                    lockedProjectId={progress.lockedProjectId}
                    authUser={progress.accountEmail}
                    existingApp={existingApp}
                    connection={connection}
                    enterprisePersonalConnectionCount={enterpriseMemberCount}
                    redirectUriPlan={redirectUriPlan}
                    homeRedirectUri={redirectUri}
                    importedRedirectUris={importedRedirectUris}
                    revocationLocked={revocationLocked}
                    onOpenGoogleChatSetup={(handoffPath) => handleOpenGoogleChatHandoff(handoffPath)}
                    onOpenMemberConnections={handleOpenMemberConnectionsHandoff}
                    onOpenGoogleSigninSettings={handleOpenGoogleSigninHandoff}
                  />
                )}
              </>
            ) : (
              <GoogleCredentialPaths
                initialMode={progress.path === 'bridge' ? 'apps_script' : 'service_account'}
                onSaved={() => go(3)}
              />
            )}

            <div className="space-y-2 rounded-lg border border-surface-border p-3">
              <label className="flex items-center gap-2 text-sm">
                <Checkbox checked={chatRead} onCheckedChange={(value) => setChatRead(value === true)} />
                {tm('google.chatRead.title')}
              </label>
              <Button variant="outline" size="sm" disabled={busy} onClick={saveChatRead}>
                {tm('google.wizard.saveChat')}
              </Button>
            </div>
          </div>
        )}

        {/* Step 3: Credentials & Authorization Ready -> Proceed to Live Service Check */}
        {progress.step === 3 && (
          <div className="space-y-2 text-sm">
            <p>{t('connectedHint')}</p>
            {redirectUri && (
              <p className="break-all font-mono text-xs text-muted-foreground">{redirectUri}</p>
            )}
          </div>
        )}

        {/* Step 4: Live Service Verification */}
        {progress.step === 4 && (
          <div className="space-y-3">
            <Button disabled={busy} onClick={() => void (progress.path === 'bridge' ? verifyBridge() : verify())}>
              {busy ? t('checking') : t('runVerification')}
            </Button>
            {bridgeVerified && <p className="text-sm">{t('bridgeVerified')}</p>}
            {account && <p className="text-sm">{t('account')}: {account}</p>}
            {verified && <p role="status" className="text-sm text-success">{t('finished')}</p>}
            {partial && <p className="text-sm text-muted-foreground">{t('partial')}</p>}
            <GoogleServiceResults probes={probes} />
          </div>
        )}

        {/* Step 5: Done */}
        {progress.step === 5 && (
          <div className="space-y-4 text-sm">
            <div className="space-y-2">
              <p>{t('finished')}</p>
              {partial && <p>{t('partial')}</p>}
              {account && <p>{t('account')}: {account}</p>}
              <GoogleServiceResults probes={probes} />
            </div>
            {effectiveEdition === 'enterprise' && isOAuth && (
              <GoogleEnterpriseHandoffCard
                edition={effectiveEdition}
                isAdmin={admin}
                lockedProjectId={progress.lockedProjectId}
                authUser={progress.accountEmail}
                existingApp={existingApp}
                connection={connection}
                enterprisePersonalConnectionCount={enterpriseMemberCount}
                redirectUriPlan={redirectUriPlan}
                homeRedirectUri={redirectUri}
                importedRedirectUris={importedRedirectUris}
                revocationLocked={revocationLocked}
                onOpenGoogleChatSetup={(handoffPath) => handleOpenGoogleChatHandoff(handoffPath)}
                onOpenMemberConnections={handleOpenMemberConnectionsHandoff}
                onOpenGoogleSigninSettings={handleOpenGoogleSigninHandoff}
              />
            )}
          </div>
        )}

        {/* Footer Navigation */}
        <div className="flex flex-wrap justify-between gap-2 pt-2">
          <Button
            variant="outline"
            disabled={busy || progress.step === 0}
            onClick={() => {
              if (progress.step === 2 && progress.entryMode === 'reuse_existing') {
                go(0);
              } else {
                go(progress.step - 1);
              }
            }}
          >
            {t('back')}
          </Button>
          <div className="flex flex-wrap gap-2">
            {progress.step === 1 && (
              <Button onClick={() => go(2)}>{t('next')}</Button>
            )}
            {progress.step === 2 && (
              <>
                {isOAuth && connection.connected && (
                  <Button onClick={() => go(3)}>{t('next')}</Button>
                )}
                <Button variant="outline" disabled={busy} onClick={() => void alreadyConnected()}>
                  {t('alreadyConnected')}
                </Button>
              </>
            )}
            {progress.step === 3 && (
              <Button onClick={() => go(4)}>{t('next')}</Button>
            )}
            {progress.step === 4 && (
              <Button disabled={!verified || busy} onClick={() => go(5)}>
                {t('done')}
              </Button>
            )}
            {progress.step === 5 && (
              <Button onClick={close}>{t('close')}</Button>
            )}
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
}
