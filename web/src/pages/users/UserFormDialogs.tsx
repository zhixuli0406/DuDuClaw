// Create / edit user dialogs of the Users page (moved out of UsersPage.tsx
// unchanged).
import { settingsRefusal } from '@/lib/settings-refusal';
import { useState } from 'react';
import { useAgentDisplayName } from './UserRowParts';
import { useIntl } from 'react-intl';
import { api, type UserDetail } from '@/lib/api';
import {
  useErrorMessage,
  Button,
  Input,
  Select,
  SelectTrigger,
  SelectValue,
  SelectContent,
  SelectItem,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
} from '@/components/mds';
import { toast } from '@/lib/toast';
import { dashboardBaseUrl } from '@/lib/dashboard-base';
import type { UserInviteResult } from '@/lib/api';
import { InviteEmailPreview } from './InviteControls';
import { ManagerSelect } from './ManagerSelect';
import { RevokeUserSessions } from '@/components/mfa/RevokeUserSessions';
import { DialogField, DepartmentInput, roleOptions, useDepartmentNames, userWriteError } from './dialog-common';

export function CreateUserDialog({
  users,
  onClose,
  onCreated,
}: {
  users: UserDetail[];
  onClose: () => void;
  onCreated: (invite?: UserInviteResult) => void;
}) {
  const intl = useIntl();
  const [email, setEmail] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [password, setPassword] = useState('');
  const [invite, setInvite] = useState(false);
  const [userRole, setUserRole] = useState('employee');
  const [department, setDepartment] = useState('');
  const [managerId, setManagerId] = useState('');
  const [error, setError] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const deptOptions = useDepartmentNames();
  const roles = roleOptions(intl);

  const handleSubmit = async () => {
    setError('');
    // Frontend validation (MEDIUM-1 fix). Do NOT require a dotted domain: the
    // seed admin account is `admin@local` and internal hostnames like
    // `manager.test@local` are legitimate (Bug#6). Match the backend's lenient
    // rule — a non-empty local part, an `@`, and a non-empty domain.
    if (!/^[^\s@]+@[^\s@]+$/.test(email)) {
      setError(intl.formatMessage({ id: 'users.error.invalidEmail' }));
      return;
    }
    if (!invite && password.length < 8) {
      setError(intl.formatMessage({ id: 'users.error.passwordTooShort' }));
      return;
    }
    setSubmitting(true);
    try {
      const result = await api.users.create({
        email, display_name: displayName, ...(invite ? { invite: true, public_url: dashboardBaseUrl() } : { password }), role: userRole,
        ...(department.trim() ? { department: department.trim() } : {}),
        ...(managerId ? { manager_user_id: managerId } : {}),
      });
      if (invite) toast[result.invite?.sent ? 'success' : 'info'](intl.formatMessage({ id: result.invite?.sent ? 'users.invite.sent' : 'users.invite.notSent' }));
      onCreated(result.invite);
    } catch (e) {
      setError(userWriteError(e, intl));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{intl.formatMessage({ id: 'users.create' })}</DialogTitle>
        </DialogHeader>
        <div className="space-y-4">
          {error && (
            <div className="rounded-lg bg-destructive/10 px-3 py-2 text-sm text-destructive">{error}</div>
          )}
          <DialogField label={intl.formatMessage({ id: 'users.field.email' })}>
            <Input
              type="email"
              placeholder={intl.formatMessage({ id: 'users.field.email' })}
              value={email}
              onChange={(e) => setEmail(e.target.value)}
            />
          </DialogField>
          <DialogField label={intl.formatMessage({ id: 'users.field.display_name' })}>
            <Input
              placeholder={intl.formatMessage({ id: 'users.field.display_name' })}
              value={displayName}
              onChange={(e) => setDisplayName(e.target.value)}
            />
          </DialogField>
          <label className="flex items-center gap-2 text-sm"><input type="checkbox" checked={invite} onChange={e => { setInvite(e.target.checked); setPassword(''); }} />{intl.formatMessage({ id: 'users.invite.send' })}</label>
          {invite && <InviteEmailPreview email={email} />}
          {!invite && <DialogField label={intl.formatMessage({ id: 'users.field.password' })}>
            <Input
              type="password"
              placeholder={intl.formatMessage({ id: 'users.field.password' })}
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </DialogField>}
          <DialogField label={intl.formatMessage({ id: 'users.col.role' })}>
            <Select value={userRole} onValueChange={(v) => setUserRole(String(v))}>
              <SelectTrigger className="w-full">
                <SelectValue>{roles.find((r) => r.value === userRole)?.label}</SelectValue>
              </SelectTrigger>
              <SelectContent>
                {roles.map((r) => (
                  <SelectItem key={r.value} value={r.value}>{r.label}</SelectItem>
                ))}
              </SelectContent>
            </Select>
          </DialogField>
          <DialogField
            label={intl.formatMessage({ id: 'users.field.department' })}
            help={intl.formatMessage({ id: 'users.field.departmentHint' })}
          >
            <DepartmentInput value={department} onChange={setDepartment} options={deptOptions} />
          </DialogField>
          <DialogField
            label={intl.formatMessage({ id: 'users.manager.label' })}
            help={intl.formatMessage({ id: 'users.manager.hint' })}
          >
            <ManagerSelect users={users} userId={null} value={managerId} onChange={setManagerId} />
          </DialogField>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {intl.formatMessage({ id: 'common.cancel' })}
          </Button>
          <Button
            variant="brand"
            onClick={handleSubmit}
            disabled={submitting || !email || !displayName || (!invite && !password)}
          >
            {intl.formatMessage({ id: 'common.create' })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export function EditUserDialog({
  user,
  users,
  onClose,
  onUpdated,
}: {
  user: UserDetail;
  users: UserDetail[];
  onClose: () => void;
  onUpdated: () => void;
}) {
  const intl = useIntl();
  const errorText = useErrorMessage();
  const [roleError, setRoleError] = useState<string | null>(null);
  const agentName = useAgentDisplayName();
  const assignablePrimaryAgents = user.assignable_primary_agents ?? [];
  const primaryPersonalExcluded = user.primary_personal_excluded ?? false;
  const [primary, setPrimary] = useState(user.avatar_agent_id ?? '');
  const [preferredAgent, setPreferredAgent] = useState(user.primary_agent_id ?? '');
  const savePrimary = async () => {
    setSubmitting(true);
    setError('');
    try {
      await api.users.setAvatar(user.id, primary || null);
      onUpdated();
    } catch (e) { setError(userWriteError(e, intl)); }
    finally { setSubmitting(false); }
  };
  const [displayName, setDisplayName] = useState(user.display_name);
  const [userRole, setUserRole] = useState<string>(user.role);
  const [department, setDepartment] = useState(user.department ?? '');
  const [managerId, setManagerId] = useState(user.manager_user_id ?? '');
  const [newPassword, setNewPassword] = useState('');
  const [error, setError] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const savePreferredAgent = async () => {
    setSubmitting(true);
    setError('');
    try {
      await api.users.setPrimaryAgent(preferredAgent || null, user.id);
      onUpdated();
    } catch (e) { setError(userWriteError(e, intl)); }
    finally { setSubmitting(false); }
  };
  const deptOptions = useDepartmentNames();
  const roles = roleOptions(intl);

  const handleSubmit = async () => {
    setError('');
    setRoleError(null);
    // Match CreateUserDialog's client-side rule so the user gets a clear
    // message instead of an opaque backend rejection.
    if (newPassword && newPassword.length < 8) {
      setError(intl.formatMessage({ id: 'users.error.passwordTooShort' }));
      return;
    }
    setSubmitting(true);
    try {
      // Send department only when it changed. An empty string clears it.
      const deptChanged = department.trim() !== (user.department ?? '').trim();
      // Same for the direct manager; `null` clears it.
      const managerChanged = managerId !== (user.manager_user_id ?? '');
      await api.users.update({
        user_id: user.id,
        display_name: displayName !== user.display_name ? displayName : undefined,
        role: userRole !== user.role ? userRole : undefined,
        password: newPassword || undefined,
        ...(deptChanged ? { department: department.trim() } : {}),
        ...(managerChanged ? { manager_user_id: managerId || null } : {}),
      });
      onUpdated();
    } catch (e) {
      if (e && typeof e === 'object' && 'code' in e && e.code === 'role_requires_local_password') {
        setRoleError(settingsRefusal(e, errorText(e)));
      } else setError(userWriteError(e, intl));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{intl.formatMessage({ id: 'users.action.edit' })}</DialogTitle>
        </DialogHeader>
        <div className="space-y-4">
          {error && (
            <div className="rounded-lg bg-destructive/10 px-3 py-2 text-sm text-destructive">{error}</div>
          )}
          <DialogField label={intl.formatMessage({ id: 'users.field.display_name' })}>
            <Input value={displayName} onChange={(e) => setDisplayName(e.target.value)} />
          </DialogField>
          <DialogField label={intl.formatMessage({ id: 'users.col.role' })}>
            <Select value={userRole} onValueChange={(v) => setUserRole(String(v))}>
              <SelectTrigger className="w-full">
                <SelectValue>{roles.find((r) => r.value === userRole)?.label}</SelectValue>
              </SelectTrigger>
              <SelectContent>
                {roles.map((r) => (
                  <SelectItem key={r.value} value={r.value}>{r.label}</SelectItem>
                ))}
              </SelectContent>
            </Select>
            {user.has_password === false && <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'users.memberSignin.noPassword' })}</p>}
            {roleError && <p role="alert" className="text-sm text-destructive">{roleError}</p>}
          </DialogField>
          <DialogField
            label={intl.formatMessage({ id: 'users.field.department' })}
            help={intl.formatMessage({ id: 'users.field.departmentHint' })}
          >
            <DepartmentInput value={department} onChange={setDepartment} options={deptOptions} />
          </DialogField>
          <DialogField
            label={intl.formatMessage({ id: 'users.manager.label' })}
            help={intl.formatMessage({ id: 'users.manager.hint' })}
          >
            <ManagerSelect users={users} userId={user.id} value={managerId} onChange={setManagerId} />
          </DialogField>
          <DialogField label={intl.formatMessage({ id: 'users.field.new_password' })}>
            <Input
              type="password"
              placeholder={intl.formatMessage({ id: 'users.field.new_password' })}
              value={newPassword}
              onChange={(e) => setNewPassword(e.target.value)}
            />
          </DialogField>
          <DialogField label={intl.formatMessage({ id: 'users.avatar.label' })}>
            <Select value={primary || '__none__'} onValueChange={v => setPrimary(v === '__none__' ? '' : String(v))}>
              <SelectTrigger className="w-full" aria-label={intl.formatMessage({ id: 'users.avatar.label' })}><SelectValue>{primary ? agentName(primary) : intl.formatMessage({ id: 'users.manager.none' })}</SelectValue></SelectTrigger>
              <SelectContent>
                <SelectItem value="__none__">{intl.formatMessage({ id: 'users.manager.none' })}</SelectItem>
                {assignablePrimaryAgents.map(agentId => (
                  <SelectItem key={agentId} value={agentId}>{agentName(agentId)}</SelectItem>
                ))}
              </SelectContent>
            </Select>
            {assignablePrimaryAgents.length === 0 && <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'users.primary.empty' })}</p>}
            {primaryPersonalExcluded && <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'users.primary.personalSelf' })}</p>}
            <Button variant="outline" disabled={submitting || primary === (user.avatar_agent_id ?? '')} onClick={() => void savePrimary()}>
              {intl.formatMessage({ id: 'users.avatar.save' })}
            </Button>
          </DialogField>
          {!user.avatar_agent_id && <DialogField label={intl.formatMessage({ id: 'users.primary.label' })}>
            <Select value={preferredAgent || '__none__'} onValueChange={value => setPreferredAgent(value === '__none__' ? '' : String(value))}>
              <SelectTrigger aria-label={intl.formatMessage({ id: 'users.primary.label' })}>
                <SelectValue>{preferredAgent ? agentName(preferredAgent) : intl.formatMessage({ id: 'users.manager.none' })}</SelectValue>
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="__none__">{intl.formatMessage({ id: 'users.manager.none' })}</SelectItem>
                {assignablePrimaryAgents.map(agentId => <SelectItem key={agentId} value={agentId}>{agentName(agentId)}</SelectItem>)}
              </SelectContent>
            </Select>
            <Button variant="outline" disabled={submitting || preferredAgent === (user.primary_agent_id ?? '')} onClick={() => void savePreferredAgent()}>
              {intl.formatMessage({ id: 'users.primary.save' })}
            </Button>
          </DialogField>}
          <RevokeUserSessions userId={user.id} name={user.display_name || user.email} />
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {intl.formatMessage({ id: 'common.cancel' })}
          </Button>
          <Button variant="brand" onClick={handleSubmit} disabled={submitting}>
            {intl.formatMessage({ id: 'common.save' })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
