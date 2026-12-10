import { AlertTriangle } from 'lucide-react';
import { useIntl } from 'react-intl';
import type { LicenseSnapshot } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';

const REASON_MESSAGES: Record<string, string> = {
  weak_binding: 'license.validation.weakBinding',
  machine_mismatch: 'license.validation.machineMismatch',
  hardware_identity_unavailable: 'license.validation.hardwareUnavailable',
  expired: 'license.validation.expired',
  revoked: 'license.validation.revoked',
  invalid_signature: 'license.validation.invalidSignature',
  unreadable: 'license.validation.unreadable',
  grace_period_expired: 'license.validation.graceExpired',
  invalid_license: 'license.validation.invalidLicense',
};

const BINDING_PROBLEMS = new Set(['machine_mismatch', 'weak_binding', 'grace_period_expired']);

/**
 * Extra line under the red warning. A pending rebind means the gateway already
 * sent the request. `needs_approval` with no rebind state is the closed-set
 * stand-in for automatic binding updates being off (or a binding that cannot
 * convert). Unknown server text is never interpolated.
 */
function validationFollowUp(snapshot: LicenseSnapshot): string | null {
  const warning = snapshot.validation_warning;
  if (!warning) return null;
  const state = snapshot.rebind_state;
  if (state === 'pending' || state === 'pending_manufacturer') {
    return 'license.validation.rebindSent';
  }
  if (
    state == null
    && snapshot.binding_migration === 'needs_approval'
    && BINDING_PROBLEMS.has(warning)
  ) {
    return 'license.validation.autoRebindOff';
  }
  return null;
}

/** Only show fixed, translated reasons; never render server error text or identifiers. */
export function LicenseValidationWarning({ snapshot }: { snapshot: LicenseSnapshot | null }) {
  const intl = useIntl();
  const isAdmin = useAuthStore(s => s.user?.role === 'admin');
  if (!isAdmin || !snapshot?.installed || snapshot.mode !== 'opensource' || !snapshot.validation_warning) {
    return null;
  }
  const reason = Object.hasOwn(REASON_MESSAGES, snapshot.validation_warning)
    ? REASON_MESSAGES[snapshot.validation_warning]
    : 'license.validation.invalidLicense';
  const followUp = validationFollowUp(snapshot);
  return (
    <div role="alert" className="flex items-start gap-3 rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">
      <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
      <div>
        <p className="font-medium">{intl.formatMessage({ id: reason })}</p>
        {followUp && <p className="mt-1">{intl.formatMessage({ id: followUp })}</p>}
        <p className="mt-1">{intl.formatMessage({ id: 'license.validation.help' })}</p>
      </div>
    </div>
  );
}
