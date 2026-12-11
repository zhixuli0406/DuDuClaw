import { useId, isValidElement, cloneElement, type ReactNode, type ReactElement } from 'react';
import { useIntl } from 'react-intl';
import { cn } from '@/lib/utils';
import { Input } from '@/components/mds';

export function Field({
  label,
  hint,
  children,
  className,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
  className?: string;
}) {
  const id = useId();
  return (
    <div className={cn('space-y-1.5', className)}>
      <label htmlFor={id} className="text-xs font-medium text-muted-foreground">{label}</label>
      {isValidElement(children) ? cloneElement(children as ReactElement<{ id?: string }>, { id }) : children}
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  );
}

export function EndpointFields({ value, onChange, allowPrivate, onAllowPrivate }: {
  value: string; onChange: (value: string) => void;
  allowPrivate: boolean; onAllowPrivate: (value: boolean) => void;
}) {
  const intl = useIntl();
  return <>
    <Field label={intl.formatMessage({ id: 'accounts.endpoint.url' })} hint={intl.formatMessage({ id: 'accounts.endpoint.hint' })}>
      <Input aria-label={intl.formatMessage({ id: 'accounts.endpoint.url' })} value={value}
        placeholder="https://server.example/v1" onChange={(e) => onChange(e.target.value)} />
    </Field>
    {value.trim() !== '' && <label className="flex items-start gap-2 text-sm">
      <input type="checkbox" checked={allowPrivate} onChange={(e) => onAllowPrivate(e.target.checked)} />
      {intl.formatMessage({ id: 'accounts.endpoint.privateAck' })}
    </label>}
  </>;
}

