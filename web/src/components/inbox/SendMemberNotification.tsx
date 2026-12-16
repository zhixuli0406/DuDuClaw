import { useState, type FormEvent } from 'react';
import { BellPlus } from 'lucide-react';
import { useIntl } from 'react-intl';
import { api, type MemberNotificationReceipt, type UserInfo } from '@/lib/api';
import { Button, Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/mds';

export function SendMemberNotification({ agents, onChange }: {
  agents: Record<string, string>;
  onChange: () => void;
}) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `inbox.notification.${key}` });
  const [open, setOpen] = useState(false);
  const [users, setUsers] = useState<UserInfo[]>([]);
  const [recipient, setRecipient] = useState('');
  const [agent, setAgent] = useState('');
  const [eventKey, setEventKey] = useState('');
  const [receipt, setReceipt] = useState<MemberNotificationReceipt | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');

  const loadUsers = async () => {
    setPending(true);
    setError('');
    setUsers([]);
    try {
      const { users } = await api.users.list();
      setUsers(users.filter((user) => user.status === 'active'));
    } catch {
      setError('membersUnavailable');
    } finally {
      setPending(false);
    }
  };

  const changeOpen = (next: boolean) => {
    if (pending) return;
    setOpen(next);
    if (next) void loadUsers();
  };

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!recipient || !agent || pending || receipt) return;
    setError('');
    setPending(true);
    try {
      // getRandomValues is also available on local HTTP dashboards.
      const bytes = crypto.getRandomValues(new Uint8Array(16));
      bytes[6] = (bytes[6] & 0x0f) | 0x40;
      bytes[8] = (bytes[8] & 0x3f) | 0x80;
      const hex = Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('');
      const key = eventKey || `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
      setEventKey(key);
      setReceipt(await api.memberNotifications.send(recipient, agent, key));
      onChange();
    } catch {
      setError('sendUnavailable');
    } finally {
      setPending(false);
    }
  };

  const cancel = async () => {
    if (!receipt || pending) return;
    setPending(true);
    setError('');
    try {
      const { canceled_at } = await api.memberNotifications.cancel(receipt.id);
      setReceipt({ ...receipt, canceled_at });
      onChange();
    } catch {
      setError('cancelUnavailable');
    } finally {
      setPending(false);
    }
  };

  const reset = () => {
    setReceipt(null);
    setEventKey('');
    setError('');
  };

  return <>
    <Button variant="ghost" size="icon-sm" onClick={() => changeOpen(true)} title={t('send')} aria-label={t('send')}><BellPlus /></Button>
    <Dialog open={open} onOpenChange={changeOpen}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t('send')}</DialogTitle>
          <DialogDescription>{t('sendHelp')}</DialogDescription>
        </DialogHeader>
        <form className="space-y-4" onSubmit={submit}>
          <label className="block space-y-1 text-sm">
            <span>{t('member')}</span>
            <select className="block w-full rounded-md border border-input bg-background px-2 py-2"
              value={recipient} disabled={pending || !!receipt} required
              onChange={e => { setRecipient(e.target.value); reset(); }}>
              <option value="">{t('choose')}</option>
              {users.map(user => <option key={user.id} value={user.id}>{user.display_name} · {user.email}</option>)}
            </select>
          </label>
          <label className="block space-y-1 text-sm">
            <span>{t('conversation')}</span>
            <select className="block w-full rounded-md border border-input bg-background px-2 py-2"
              value={agent} disabled={pending || !!receipt} required
              onChange={e => { setAgent(e.target.value); reset(); }}>
              <option value="">{t('choose')}</option>
              {Object.entries(agents).map(([id, name]) => <option key={id} value={id}>{name}</option>)}
            </select>
          </label>
          {error && <p role="alert" className="text-sm text-destructive">{t(error)}</p>}
          {receipt && <p role="status" className="text-sm">
            {t(receipt.canceled_at ? 'canceled' : receipt.delivered_at ? 'delivered' : 'written')}
          </p>}
          <div className="flex flex-wrap justify-end gap-2">
            {receipt ? <>
              {!receipt.canceled_at && <Button type="button" variant="outline" disabled={pending} onClick={() => void cancel()}>{t('cancel')}</Button>}
              <Button type="button" disabled={pending} onClick={reset}>{t('another')}</Button>
            </> : <Button type="submit" disabled={pending || !recipient || !agent}>{t('send')}</Button>}
          </div>
        </form>
      </DialogContent>
    </Dialog>
  </>;
}
