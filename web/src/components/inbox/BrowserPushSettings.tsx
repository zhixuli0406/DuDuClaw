import { useState } from 'react';
import { Bell } from 'lucide-react';
import { useIntl } from 'react-intl';
import { Button, Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/mds';
import { useAuthStore } from '@/stores/auth-store';
import { browserPushCapability, disableBrowserPush, enableBrowserPush, prepareBrowserPush, pushOwner, PushCleanupPending, type PushDevice } from '@/lib/web-push';

export function BrowserPushSettings() {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `inbox.webPush.${key}` });
  const [open, setOpen] = useState(false);
  const [device, setDevice] = useState<PushDevice>();
  const [pending, setPending] = useState(false);
  const [message, setMessage] = useState('');

  const load = async () => {
    const capability = browserPushCapability();
    setDevice(undefined);
    setMessage('');
    if (capability !== 'available') {
      setMessage(capability);
      return;
    }
    const { jwt } = useAuthStore.getState();
    if (!jwt || !pushOwner(jwt)) {
      setMessage('unavailable');
      return;
    }
    const owner = pushOwner(jwt);
    setPending(true);
    try {
      setDevice(await prepareBrowserPush(jwt, () => pushOwner(useAuthStore.getState().jwt) === owner));
      if (Notification.permission === 'denied') setMessage('denied');
    } catch (error) {
      setMessage(error instanceof PushCleanupPending ? 'cleanupPending' : 'unavailable');
    } finally {
      setPending(false);
    }
  };

  const toggle = async () => {
    const { jwt } = useAuthStore.getState();
    if (!device || pending || !jwt || pushOwner(jwt) !== device.owner) return;
    const current = () => pushOwner(useAuthStore.getState().jwt) === device.owner;
    setPending(true);
    setMessage('');
    try {
      if (device.id) {
        await disableBrowserPush(device);
        setDevice({ ...device, id: null });
      } else {
        const id = await enableBrowserPush(device, jwt, current);
        setDevice({ ...device, id });
      }
    } catch (error) {
      if (error instanceof PushCleanupPending) setMessage('cleanupPending');
      else setMessage(Notification.permission === 'denied'
        || (error instanceof DOMException && error.name === 'NotAllowedError') ? 'denied' : 'unavailable');
    } finally {
      setPending(false);
    }
  };

  const change = (next: boolean) => {
    if (pending) return;
    setOpen(next);
    if (next) void load();
  };

  return <>
    <Button variant="ghost" size="icon-sm" onClick={() => change(true)} title={t('title')} aria-label={t('title')}><Bell /></Button>
    <Dialog open={open} onOpenChange={change}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t('title')}</DialogTitle>
          <DialogDescription>{t('description')}</DialogDescription>
        </DialogHeader>
        <p role="status" className="text-sm text-muted-foreground">
          {t(pending ? 'working' : message || (device?.id ? 'enabled' : 'disabled'))}
        </p>
        {device && <div className="flex justify-end">
          <Button disabled={pending || (!device.id && Notification.permission === 'denied')}
            onClick={() => void toggle()}>{t(device.id ? 'disable' : 'enable')}</Button>
        </div>}
      </DialogContent>
    </Dialog>
  </>;
}
