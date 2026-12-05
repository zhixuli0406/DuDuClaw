import type { AssignedTaskRef } from '@/stores/chat-store';
import { ChatTaskCard } from './ChatTaskCard';

/** Compatibility for the legacy assistant_done.task field. Read permissions
 *  and hidden-mode behavior are identical to server card references. */
export function AssignedTaskCard({ task }: { task: AssignedTaskRef }) {
  return <div className="mt-2"><ChatTaskCard id={task.id} /></div>;
}
