import { useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type CompanyToolSource, type McpServerDef } from '@/lib/api';
import { formatError } from '@/lib/toast';
import type { AgentLite } from '@/components/mcp/AgentSelect';
import { Button, Input, Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription, DialogFooter } from '@/components/mds';

export function AssignDialog({ source, agents, onClose, onChanged }: {
  source: CompanyToolSource;
  agents: ReadonlyArray<AgentLite>;
  onClose: () => void;
  onChanged: () => Promise<void>;
}) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `companyTools.${key}` });
  const [selected, setSelected] = useState<string[]>([]);
  const [completed, setCompleted] = useState<string[]>([]);
  const [query, setQuery] = useState('');
  const [definitionText, setDefinitionText] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [probePending, setProbePending] = useState(false);
  const available = agents.filter(a => !source.assigned_agents.includes(a.name) && !completed.includes(a.name));
  const save = async () => {
    setBusy(true); setError(null);
    // Each assignment is durable. Preserve partial success and retry only the remainder.
    try {
      let definition: McpServerDef | undefined;
      if (definitionText.trim()) {
        const value: unknown = JSON.parse(definitionText);
        if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error(t('definitionInvalid'));
        const def = value as Record<string, unknown>;
        if (typeof def.command !== 'string' || !def.command.trim()
          || !Array.isArray(def.args) || !def.args.every(arg => typeof arg === 'string')
          || !def.env || typeof def.env !== 'object' || Array.isArray(def.env)
          || !Object.values(def.env).every(v => typeof v === 'string' && !['set', 'not_set', 'reference'].includes(v))) {
          throw new Error(t('definitionInvalid'));
        }
        definition = { command: def.command, args: def.args as string[], env: def.env as Record<string, string> };
      }
      for (const agent of selected) {
        const result = await api.companyTools.assign(source.server, agent, definition);
        setCompleted(prev => [...prev, agent]);
        setSelected(prev => prev.filter(id => id !== agent));
        if (result.probe?.ok === false) setProbePending(true);
      }
      setDefinitionText('');
      await onChanged();
      setProbePending(true);
    } catch (e) { setError(formatError(e)); await onChanged(); }
    finally { setBusy(false); }
  };
  return <Dialog open onOpenChange={open => { if (!open && !busy) onClose(); }}>
    <DialogContent className="sm:max-w-lg" showClose={false}>
      <DialogHeader><DialogTitle>{t('assign')} · {source.display_name || source.server}</DialogTitle><DialogDescription>{t('assignHint')}</DialogDescription></DialogHeader>
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      {completed.length > 0 && <p role="status" className="text-sm">{t('assignedDone')} {completed.length}</p>}
      {probePending && <p role="status" className="text-sm text-muted-foreground">{t('afterAssign')}</p>}
      {source.kind === 'stdio' && source.origin !== 'manual' && <details className="rounded-lg border border-surface-border p-3">
        <summary className="cursor-pointer text-sm">{t('definitionTitle')}</summary>
        <p className="my-2 text-xs text-muted-foreground">{t('definitionHint')}</p>
        <textarea aria-label={t('definitionTitle')} value={definitionText} onChange={e => setDefinitionText(e.target.value)} disabled={busy} maxLength={65536} rows={6} spellCheck={false} className="w-full rounded-md border border-surface-border bg-surface p-2 font-mono text-xs" placeholder={'{"command":"…","args":[],"env":{}}'} />
      </details>}
      <Input type="search" placeholder={t('searchAgents')} aria-label={t('searchAgents')} value={query} onChange={e => setQuery(e.target.value)} />
      <div className="max-h-72 overflow-y-auto divide-y divide-surface-border rounded-lg border border-surface-border">
        {available.filter(a => `${a.display_name} ${a.name}`.toLocaleLowerCase().includes(query.toLocaleLowerCase())).map(agent => <label key={agent.name} className="flex min-h-11 cursor-pointer items-center gap-3 p-3">
          <input type="checkbox" disabled={busy || !source.enabled || !source.platform_supported} checked={selected.includes(agent.name)} onChange={e => setSelected(prev => e.target.checked ? [...prev, agent.name] : prev.filter(id => id !== agent.name))} />{agent.display_name || agent.name}
        </label>)}
      </div>
      {available.length === 0 && <p className="text-sm text-muted-foreground">{t('noAgents')}</p>}
      <DialogFooter><Button variant="outline" disabled={busy} onClick={onClose}>{t('close')}</Button><Button disabled={busy || !selected.length || !source.enabled || !source.platform_supported} onClick={() => void save()}>{t(busy ? 'saving' : 'assign')} {selected.length || ''}</Button></DialogFooter>
    </DialogContent>
  </Dialog>;
}
