import { useState } from 'react';
import { Link } from 'react-router';
import { useIntl } from 'react-intl';
import { Search, X } from 'lucide-react';
import { CharacterAvatar } from '@/components/character/CharacterAvatar';
import { DuDu } from '@/components/mascot';
import type { WorldStageAgent } from '@/components/home/WorldStagePlaceholder';
import { useAgentActivityStore } from '@/stores/agent-activity-store';
import { isWorking, presenceLook, presenceOf } from '@/lib/staff-presence';

type Member = WorldStageAgent;
type Filter = 'all' | 'working' | 'waiting';

export function WorldRoster({ agents }: { agents: readonly Member[] }) {
  const intl = useIntl();
  const live = useAgentActivityStore(s => s.live);
  const [filter, setFilter] = useState<Filter>('all');
  const [query, setQuery] = useState('');
  const t = (id: string) => intl.formatMessage({ id });
  const now = Date.now();
  const members = agents.filter(a => !a.archived).map(agent => ({
    agent, state: presenceOf(agent, live, now),
  }));
  if (!members.length) return null;
  const counts = {
    all: members.length,
    working: members.filter(m => isWorking(m.state)).length,
    waiting: members.filter(m => m.state === 'awaiting_approval').length,
  };
  const needle = query.trim().toLowerCase();
  const shown = members.filter(({ agent, state }) =>
    (filter === 'all' || (filter === 'working' ? isWorking(state) : state === 'awaiting_approval')) &&
    [agent.name, agent.display_name, agent.department].some(s => s?.toLowerCase().includes(needle)),
  );
  const filters = { all: 'common.all', waiting: 'agents.glyph.awaiting_approval', working: 'world.roster.working' };
  return (
    <section aria-label={t('world.roster.label')} className="shrink-0 border-t border-surface-border bg-surface px-3 py-2 sm:px-5">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <div className="flex items-center gap-1" role="group" aria-label={t('world.roster.label')}>
          <span className="mr-1 hidden sm:block" aria-hidden="true">
            <DuDu size={36} face={counts.waiting ? 'curious' : counts.working ? 'writing' : 'idle'} />
          </span>
          {(['all', 'waiting', 'working'] as const).map(key => (
            <button type="button" key={key} aria-pressed={filter === key}
              onClick={() => setFilter(key)}
              className="inline-flex min-h-9 items-center gap-1.5 rounded-full px-2.5 text-xs font-medium text-muted-foreground hover:bg-muted aria-pressed:bg-foreground aria-pressed:text-background">
              {t(filters[key])}
              <span className="tabular-nums">{counts[key]}</span>
            </button>
          ))}
        </div>
        <div className="ml-auto flex min-w-32 flex-1 items-center gap-2 rounded-lg bg-muted px-2 focus-within:ring-2 focus-within:ring-ring sm:max-w-64">
          <Search size={15} aria-hidden="true" />
          <input className="h-9 min-w-0 flex-1 bg-transparent text-sm outline-none"
            value={query} placeholder={t('world.roster.find')} aria-label={t('world.roster.find')}
            onChange={e => setQuery(e.target.value)} onKeyDown={e => { if (e.key === 'Escape') setQuery(''); }} />
          {query && <button type="button" aria-label={t('world.roster.clear')} className="p-1" onClick={() => setQuery('')}><X size={15} /></button>}
        </div>
      </div>
      <div className="mt-1 flex min-h-16 items-center gap-2 overflow-x-auto p-1">
        {!shown.length && <p role="status" className="px-2 text-sm text-muted-foreground">{t('world.roster.empty')}</p>}
        {shown.map(({ agent, state }) => (
          <Link key={agent.name} to={`/agents/${encodeURIComponent(agent.name)}`}
            className="flex w-44 shrink-0 items-center gap-3 rounded-xl border border-surface-border px-3 py-2 hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring">
            <CharacterAvatar agentId={agent.name} name={agent.display_name || agent.name}
              className="shrink-0" size={38} {...presenceLook(state)} />
            <span className="min-w-0">
              <span className="block truncate text-sm font-medium">{agent.display_name || agent.name}</span>
              <span className="block truncate text-xs text-muted-foreground">
                {t(`agents.glyph.${state}`)}{agent.department && ` · ${agent.department}`}
              </span>
            </span>
          </Link>
        ))}
      </div>
    </section>
  );
}
