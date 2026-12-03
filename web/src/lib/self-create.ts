import { client } from '@/lib/ws-client';
export interface SelfCreateStatus {
  available: boolean;
  reason?: string;
  limit: number;
  used: number;
  remaining: number;
  company_seats_full: boolean;
}
export interface SelfCreateTemplate {
  template_id: string;
  revision: number;
  name: string;
  description: string;
  skills: string[];
  disabled: string[];
}
export interface SelfCreatedEmployee {
  agent_name: string;
  display_name: string;
  template_name: string;
  created_at: string;
  status: string;
}
export const selfCreateApi = {
  status: () => client.call('me.self_create.status', {}) as Promise<SelfCreateStatus>,
  templates: () => client.call('me.self_create.templates', {}) as Promise<SelfCreateTemplate[]>,
  list: () => client.call('me.self_create.list', {}) as Promise<SelfCreatedEmployee[]>,
  create: (template: SelfCreateTemplate, display_name: string) => client.call('me.self_create.create', {
    template_id: template.template_id, revision: template.revision, display_name,
  }) as Promise<{ agent_name: string; display_name: string }>,
  delete: (agent_name: string) => client.call('me.self_create.delete', { agent_name, confirm: true }) as Promise<{ deleted: boolean; warning?: string }>,
};
