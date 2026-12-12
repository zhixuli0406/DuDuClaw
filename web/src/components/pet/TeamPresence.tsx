import { useEffect, useState } from 'react';
import { client } from '@/lib/ws-client';
import type { ActivityEvent } from '@/lib/api';
import { useVisibleAgents } from '@/lib/data-scope';
import { onTeamMood, sendTeamMood } from '@/lib/pet';
import { petMood, type PetMood } from '@/lib/staff-presence';
import { useAgentActivityStore } from '@/stores/agent-activity-store';
import { useApprovalsStore } from '@/stores/approvals-store';
import { useConnectionStore } from '@/stores/connection-store';

const HEARTBEAT = 10_000;

// The overlay has no authenticated socket. Never forward names, counts or content.
export function TeamPresence() {
  const members = useVisibleAgents(false);
  const live = useAgentActivityStore((s) => s.live);
  const pending = useApprovalsStore((s) => (s.stale ? 0 : s.pendingCount));
  const connected = useConnectionStore((s) => s.state === 'authenticated');

  const [signal, setSignal] = useState<{ id: string; mood: PetMood } | null>(null);
  useEffect(() => {
    if (!connected) {
      setSignal(null);
      return;
    }
    return client.subscribe('activity.new', (raw) => {
      const event = raw as ActivityEvent;
      if (
        !event?.agent_id ||
        !members.some((a) => a.name === event.agent_id && a.status === 'active' && !a.archived)
      )
        return;
      if (event.type === 'task_blocked' || event.type === 'task_completed') {
        setSignal({ id: event.agent_id, mood: event.type === 'task_blocked' ? 'failed' : 'review' });
      }
    });
  }, [members, connected]);
  useEffect(() => {
    if (!signal) return;
    const timeout = window.setTimeout(() => setSignal(null), 5800);
    return () => window.clearTimeout(timeout);
  }, [signal]);
  useEffect(() => {
    const publish = () => {
      const mood = petMood(members, live, pending, Date.now());
      const recent =
        signal && members.some((a) => a.name === signal.id && a.status === 'active' && !a.archived);
      sendTeamMood(!connected ? 'idle' : mood === 'notify' || !recent ? mood : signal.mood);
    };
    publish();
    const timer = window.setInterval(publish, HEARTBEAT);
    return () => window.clearInterval(timer);
  }, [connected, live, members, pending, signal]);
  useEffect(() => () => sendTeamMood('idle'), []);
  return null;
}

export function useTeamMood(): PetMood {
  const [mood, setMood] = useState<PetMood>('idle');
  useEffect(() => {
    let alive = true;
    let timer: number | undefined;
    let stop = () => {};
    void onTeamMood((next) => {
      if (!alive) return;
      window.clearTimeout(timer);
      setMood(next);
      // Recover if the main window closes without sending its final idle event.
      if (next !== 'idle') timer = window.setTimeout(() => setMood('idle'), HEARTBEAT * 3);
    })
      .then((unlisten) => {
        if (alive) stop = unlisten;
        else unlisten();
      })
      .catch(() => {
        /* Older shells may not expose events. */
      });
    return () => {
      alive = false;
      window.clearTimeout(timer);
      stop();
    };
  }, []);
  return mood;
}
