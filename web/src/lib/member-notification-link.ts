const uuidV4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

export function notificationId(item: string | null): string | undefined {
  const id = item?.split(':');
  if (id?.length === 2 && id[0] === 'notification' && uuidV4.test(id[1])) return id[1];
}

/** Return only to the Inbox with one opaque item ID after normal sign-in. */
export function memberNotificationReturn(raw: unknown): string | undefined {
  if (typeof raw !== 'string' || raw.length > 100 || /[\x00-\x20\\#]/.test(raw)
    || !raw.startsWith('/inbox?')) return;
  const query = new URLSearchParams(raw.slice('/inbox?'.length));
  if ([...query.keys()].length !== 1) return;
  const id = notificationId(query.get('item'));
  if (id) return `/inbox?${new URLSearchParams({ item: `notification:${id}` })}`;
}
