/**
 * Typed Desktop Onboarding Driver bridge (WP3 integration seam).
 *
 * Keeps WP2 Dashboard cleanly decoupled from WP3's native Tauri headed browser
 * controller (`src-tauri/src/google_onboarding.rs`), while providing a complete
 * typed contract for:
 * - Track 1 (Guided Assist) & Track 2 (Side-by-Side) browser launch
 * - The 3 mandatory human-only checkpoints (Google sign-in/Passkey, policy
 *   checkbox, final OAuth approval)
 * - Dynamic Project ID lock notifications
 * - Zero-Exposure download interception completion
 * - Seamless mid-flow handoff ("I'll do this step myself" / "Take over")
 */

import { isTauriDesktop } from '@/lib/external-link';
import {
  normalizeHumanCheckpoint,
  type HumanCheckpoint,
  type OnboardingStepId,
} from '@/lib/google-onboarding';
import type {
  BuilderState,
  OAuthVerificationStatus,
  SetupIntent,
  StepCardFallbackPlan,
} from '@/lib/google-auto-builder';

/** Aligned directly with authoritative WP1 `HumanCheckpoint` (`google_login` | `policy_terms` | `oauth_consent`, M-8). */
export type HumanCheckpointReason = HumanCheckpoint;

export type DesktopOnboardingEvent =
  | {
      type: 'awaiting_human_action';
      sessionId: string;
      step: OnboardingStepId;
      reason: HumanCheckpointReason;
      message?: string;
    }
  | {
      type: 'human_action_completed';
      sessionId: string;
      step: OnboardingStepId;
      reason: HumanCheckpointReason;
    }
  | {
      type: 'builder_state_changed';
      sessionId: string;
      from: BuilderState | null;
      to: BuilderState;
    }
  | {
      type: 'preflight_reused_existing_app';
      sessionId: string;
      clientId: string;
      secretMasked?: string;
      existingConnectedCount: number;
    }
  | { type: 'step_advanced'; sessionId: string; step: OnboardingStepId }
  | {
      type: 'project_id_locked';
      sessionId: string;
      projectId: string;
      initialProjectId?: string;
      renamedByGcp?: boolean;
    }
  | { type: 'zero_exposure_lock_changed'; sessionId: string; locked: boolean }
  | {
      type: 'client_json_imported';
      sessionId: string;
      clientId: string;
      secretMasked: string;
      oauthStatus?: OAuthVerificationStatus;
    }
  | {
      type: 'connect_action_required';
      sessionId: string;
      oauthStatus: 'credentials_stored_awaiting_oauth';
      authorizationUrl: string;
      loginHint?: string;
      requiredRedirectUri: string;
      accountPurpose: 'primary' | 'additional';
      reusedExistingApp: boolean;
    }
  | {
      type: 'oauth_authorized';
      sessionId: string;
      accountEmail?: string;
      connectedAccounts: readonly string[];
      reusedExistingApp: boolean;
      clientId?: string;
      secretMasked?: string;
    }
  | {
      type: 'step_failed';
      sessionId: string;
      step: OnboardingStepId;
      consecutiveFailures: number;
      autoDegraded: boolean;
      code: string;
      reason?: string;
      lockedProjectId?: string;
      fallbackPlan?: StepCardFallbackPlan;
    }
  | {
      type: 'builder_cancelled';
      sessionId: string;
      lockedProjectId?: string;
    }
  | { type: 'window_closed'; sessionId: string };

export interface StartDesktopGuidedSetupParams {
  mode: 'assist' | 'side_by_side';
  step: OnboardingStepId;
  targetUrl: string;
  lockedProjectId?: string;
  authUser?: string;
  includeChatApi?: boolean;
  includeMeetApi?: boolean;
  userLocale?: string;
  intent?: SetupIntent;
  forceCreateNewApp?: boolean;
}

export interface DesktopOnboardingHandle {
  sessionId: string;
  mode: 'assist' | 'side_by_side';
}

export interface GoogleDesktopOnboardingDriver {
  /** Whether the native WP3 headed browser controller is available in this runtime. */
  isAvailable: () => Promise<boolean>;
  /** Launch or attach the controlled desktop browser window for Track 1 / Track 2. */
  startGuidedSetup: (params: StartDesktopGuidedSetupParams) => Promise<DesktopOnboardingHandle>;
  /** Immediately release automation lock so the human completes the current step manually. */
  handoffToUser: (sessionId: string) => Promise<void>;
  /** Resume guided automation after the user finishes a manual step. */
  resumeAutomation: (sessionId: string) => Promise<void>;
  /** Close the controlled desktop onboarding window. */
  closeWindow: (sessionId: string) => Promise<void>;
  /** Subscribe to native desktop onboarding progress and checkpoint events. */
  subscribeEvents: (listener: (event: DesktopOnboardingEvent) => void) => () => void;
}

interface TauriRuntime {
  core?: {
    invoke?: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
  };
  event?: {
    listen?: (
      eventName: string,
      handler: (event: { payload: DesktopOnboardingEvent }) => void,
    ) => Promise<() => void>;
  };
}

function getTauriRuntime(): TauriRuntime | undefined {
  if (typeof window === 'undefined') return undefined;
  return (window as unknown as { __TAURI__?: TauriRuntime }).__TAURI__;
}

/**
 * Default Tauri IPC implementation of {@link GoogleDesktopOnboardingDriver}.
 * Fails closed (`isAvailable() -> false`) outside Tauri or before WP3 registers
 * the native `google_onboarding_*` commands.
 */
export const tauriDesktopOnboardingDriver: GoogleDesktopOnboardingDriver = {
  async isAvailable(): Promise<boolean> {
    if (!isTauriDesktop()) return false;
    const invoke = getTauriRuntime()?.core?.invoke;
    if (!invoke) return false;
    try {
      const result = await invoke('google_onboarding_capabilities') as { supported?: boolean } | null;
      return result?.supported === true;
    } catch {
      return false;
    }
  },

  async startGuidedSetup(params: StartDesktopGuidedSetupParams): Promise<DesktopOnboardingHandle> {
    const invoke = getTauriRuntime()?.core?.invoke;
    if (!invoke) {
      throw new Error('desktop_driver_unavailable');
    }
    const result = await invoke('google_onboarding_open_window', {
      mode: params.mode,
      step: params.step,
      targetUrl: params.targetUrl,
      lockedProjectId: params.lockedProjectId ?? null,
      authUser: params.authUser ?? null,
    }) as { session_id?: string; sessionId?: string; mode?: 'assist' | 'side_by_side' };
    const sessionId = result?.sessionId ?? result?.session_id;
    if (!sessionId) {
      throw new Error('desktop_driver_invalid_session');
    }
    return { sessionId, mode: result?.mode ?? params.mode };
  },

  async handoffToUser(sessionId: string): Promise<void> {
    const invoke = getTauriRuntime()?.core?.invoke;
    if (!invoke) return;
    await invoke('google_onboarding_take_control', { sessionId, owner: 'user' });
  },

  async resumeAutomation(sessionId: string): Promise<void> {
    const invoke = getTauriRuntime()?.core?.invoke;
    if (!invoke) return;
    await invoke('google_onboarding_take_control', { sessionId, owner: 'assist' });
  },

  async closeWindow(sessionId: string): Promise<void> {
    const invoke = getTauriRuntime()?.core?.invoke;
    if (!invoke) return;
    await invoke('google_onboarding_close_window', { sessionId });
  },

  subscribeEvents(listener: (event: DesktopOnboardingEvent) => void): () => void {
    const listen = getTauriRuntime()?.event?.listen;
    if (!listen) return () => {};
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen('google-onboarding://event', (ev) => {
      if (!disposed && ev?.payload) {
        const payload = ev.payload;
        if (payload.type === 'awaiting_human_action' || payload.type === 'human_action_completed') {
          const normalized = normalizeHumanCheckpoint(payload.reason);
          if (!normalized) return;
          listener({ ...payload, reason: normalized });
          return;
        }
        listener(payload);
      }
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    }).catch(() => {
      /* Event bus unavailable on older shells; caller remains functional in fallback mode. */
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  },
};
