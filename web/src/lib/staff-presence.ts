import type { AgentGlyphState, AgentLiveState } from '@/stores/agent-activity-store';
import type { AgentLifecycle } from '@/components/character/poses';

type Live = Readonly<Record<string, { state: AgentLiveState; expiresAt: number }>>;
type Member = { name: string; status: AgentLifecycle; archived?: boolean };

export function presenceOf(member: Member, live: Live, now: number): AgentGlyphState {
  if (member.archived) return 'terminated';
  if (member.status !== 'active') return member.status;
  const entry = live[member.name];
  return entry && entry.expiresAt > now ? entry.state : 'idle';
}

export function isWorking(state: AgentGlyphState) {
  return state === 'replying' || state === 'tool_running' || state === 'consolidating';
}

export function presenceLook(state: AgentGlyphState) {
  const working = isWorking(state);
  const sleeping = state === 'paused' || state === 'terminated';
  const waiting = state === 'awaiting_approval';
  return {
    live: working,
    pose: sleeping ? 'sleeping' : waiting ? 'blocked' : working ? 'working' : 'idle',
    emote: waiting ? 'awaiting' : state === 'paused' ? 'sleeping' : null,
  } as const;
}

export type PetMood = 'idle' | 'working' | 'notify' | 'review' | 'failed';

// Accept only the roster already filtered for the signed-in viewer.
export function petMood(members: readonly Member[], live: Live, pending: number, now: number): PetMood {
  if (pending > 0) return 'notify';
  let mood: PetMood = 'idle';
  for (const member of members) {
    const state = presenceOf(member, live, now);
    if (state === 'awaiting_approval') return 'notify';
    if (isWorking(state)) mood = 'working';
  }
  return mood;
}
