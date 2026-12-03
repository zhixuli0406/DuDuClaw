import { useTaskEntriesVisible } from '@/lib/task-entry-visibility';
import { useConversationsStore } from '@/stores/conversations-store';
import { useCallback } from 'react';
import { useNavigate } from 'react-router';
import { ASSIGN_PATH, assignState, chatDraftState, type AssignPrefill } from '@/lib/assign-entry';

/**
 * Open assignments when enabled, otherwise start a fresh conversation with a draft.
 */
export function useOpenAssign(): (prefill?: AssignPrefill) => void {
  const navigate = useNavigate();
  const taskEntries = useTaskEntriesVisible();
  return useCallback(
    (prefill?: AssignPrefill) => {
      if (!taskEntries) {
        useConversationsStore.getState().startNew();
        const state = chatDraftState(prefill);
        navigate('/chat', state ? { state } : undefined);
        return;
      }
      const state = assignState(prefill);
      navigate(ASSIGN_PATH, state ? { state } : undefined);
    },
    [navigate, taskEntries],
  );
}
