import type { StandingSendGrant } from '@/lib/api';
export const standingSendGrant: StandingSendGrant = {
  grant_id: 'private-grant-id', owner_user_id: 'private-owner-id', agent_id: 'private-agent-id', source_id: 'private-source-id',
  owner_name: 'Alice', agent_name: 'Sales assistant', source_name: 'Weekly quote', source_kind: 'cron', skill_name: 'Quote follow-up',
  sender_account: 'alice@example.com', recipients: { to: ['customer@example.com'], cc: ['team@example.com'], bcc: [] },
  mail_binding: { from: 'alice@example.com', reply_to: 'sales@example.com', sender: null, shape: 'new' },
  subject_mode: 'exact', subject_value: 'Weekly quotation', daily_cap: 10, uses_today: 3,
  expires_at: '2099-12-31T00:00:00Z', state: 'active', suspend_reason: null,
};
