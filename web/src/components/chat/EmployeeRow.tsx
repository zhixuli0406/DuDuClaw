import { useIntl } from 'react-intl';
import { cn } from '@/lib/utils';
import { CharacterAvatar, type AgentLifecycle } from '@/components/character';
import { DuDu } from '@/components/mascot';
import { useAgentActivityStore } from '@/stores/agent-activity-store';
import { presenceLook, presenceOf } from '@/lib/staff-presence';
import { Eye } from 'lucide-react';

/** Minimal agent shape the row needs (a slice of AgentInfo). */
export interface EmployeeRowAgent {
  readonly name: string;
  readonly display_name: string;
  readonly status: AgentLifecycle;
  readonly manager_may_read?: boolean;
}

/**
 * EmployeeRow — the top staff strip on the conversation page (V7 / T7.2). A
 * horizontal row of CharacterAvatars; tapping one picks it as the conversation
 * partner (visual identity swap). The leading DuDu chip returns to DuDu, the
 * office assistant (the default, `selectedId === null`).
 */
export function EmployeeRow({
  agents,
  selectedId,
  onSelect,
  defaultManagerMayRead = false,
}: {
  agents: readonly EmployeeRowAgent[];
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  defaultManagerMayRead?: boolean;
}) {
  const intl = useIntl();
  const activity = useAgentActivityStore(s => s.live);
  const now = Date.now();

  return (
    <div
      role="radiogroup"
      aria-label={intl.formatMessage({ id: 'chat.employees.title', defaultMessage: 'AI staff' })}
      className="flex items-center gap-2 overflow-x-auto px-4 py-2"
    >
      {/* DuDu — the office assistant / default partner. */}
      <button
        type="button"
        role="radio"
        aria-checked={selectedId === null}
        onClick={() => onSelect(null)}
        title={intl.formatMessage({
          id: 'chat.employees.duduHint',
          defaultMessage: 'Back to DuDu (office assistant)',
        })}
        className={cn(
          'flex shrink-0 items-center gap-1.5 rounded-xl px-1.5 py-1 transition-colors',
          'outline-none focus-visible:ring-3 focus-visible:ring-ring/50',
          selectedId === null
            ? 'bg-brand/15 ring-1 ring-inset ring-brand/40'
            : 'hover:bg-muted',
        )}
      >
        <DuDu face="idle" size={24} animated={false} label="DuDu" />
        {defaultManagerMayRead && <Eye className="size-3 text-muted-foreground" aria-label={intl.formatMessage({ id: 'teamHistory.notice' })}><title>{intl.formatMessage({ id: 'teamHistory.notice' })}</title></Eye>}
      </button>

      {agents.map((a) => {
        const selected = a.name === selectedId;
        const state = presenceOf(a, activity, now);
        const description = [a.display_name || a.name, intl.formatMessage({ id: `agents.glyph.${state}` }),
          a.manager_may_read && intl.formatMessage({ id: 'teamHistory.notice' })].filter(Boolean).join(' · ');
        return (
          <button
            key={a.name}
            type="button"
            role="radio"
            aria-checked={selected}
            onClick={() => onSelect(a.name)}
            title={description}
            aria-label={description}
            className={cn(
              'flex shrink-0 items-center rounded-xl p-1 transition-colors',
              'outline-none focus-visible:ring-3 focus-visible:ring-ring/50',
              selected
                ? 'bg-brand/15 ring-1 ring-inset ring-brand/40'
                : 'hover:bg-muted',
            )}
          >
            <CharacterAvatar
              agentId={a.name}
              name={a.display_name}
              size={28}
              variant="avatar"
              {...presenceLook(state)}
              animated={false}
            />
            {a.manager_may_read && <Eye className="size-3 text-muted-foreground" aria-label={intl.formatMessage({ id: 'teamHistory.notice' })} />}
          </button>
        );
      })}
    </div>
  );
}
