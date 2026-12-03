import { useSystemStore } from '@/stores/system-store';

// Compatibility for pages migrated in 060-P3; navigation uses the live switch.
export const TASK_ENTRY_POINTS_HIDDEN = true;

export function useTaskEntriesVisible(): boolean {
  return useSystemStore((state) => state.status?.task_entries === true);
}

export function isTaskEntryVisible(path: string, taskEntries = false): boolean {
  return taskEntries === true || !['/tasks', '/goals', '/assign', '/my-tasks'].includes(path);
}

export function chatEntryLabel(previous: string, taskEntries = false): string {
  return taskEntries === true ? previous : 'nav.newChat';
}
