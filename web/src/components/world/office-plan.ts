import type { TaskInfo } from '@/lib/api';
import type { AgentOutfit } from '@/lib/outfit';

export interface Staff {
  name: string;
  display_name: string;
  department?: string | null;
  status: 'active' | 'paused' | 'terminated';
  outfit?: AgentOutfit | null;
  archived?: boolean;
}
export interface Point {
  x: number;
  y: number;
}
export const HEIGHT = 284;
export const SEAT = 181;
export const AISLE = 242;
export const SPINE = 39;
export function planOffice(staff: readonly Staff[], width: number, fallback: string) {
  const groups = new Map<string, Staff[]>();
  for (const person of staff) {
    if (person.archived) continue;
    const department = person.department?.trim() || fallback;
    if (!groups.has(department)) groups.set(department, []);
    groups.get(department)!.push(person);
  }
  const rooms = Array.from(groups).flatMap(([name, people]) =>
    Array.from({ length: Math.ceil(people.length / 3) }, (_, i) => ({
      name,
      part: i,
      members: people.slice(i * 3, i * 3 + 3),
    })),
  );
  const columns = Math.max(1, Math.min(rooms.length, Math.floor((width - 64) / 320)));
  const span = Math.min(500, Math.max(312, (width - 64) / columns));
  const rows = Math.max(1, Math.ceil(rooms.length / columns));
  const seats = new Map<string, Point>();
  const zones = rooms.map((room, i) => {
    const x = 60 + (i % columns) * span,
      y = Math.floor(i / columns) * HEIGHT;
    room.members.forEach((agent, j) =>
      seats.set(agent.name, {
        x: x + ((j + 0.5) * span) / room.members.length,
        y: y + SEAT,
      }),
    );
    return { ...room, x, y };
  });
  return { zones, seats, span, width: span * columns + 64, height: rows * HEIGHT };
}

// All rooms open onto a horizontal aisle. The left passage connects the floors.
export function walkPath(from: Point, to: Point): Point[] {
  const lane = (p: Point) => Math.floor(p.y / HEIGHT) * HEIGHT + AISLE;
  const start = lane(from),
    end = lane(to);
  const points = [
    ...(from.x === SPINE ? [] : [{ x: from.x, y: start }]),
    ...(start === end && from.x !== SPINE
      ? []
      : [
          { x: SPINE, y: from.x === SPINE ? from.y : start },
          { x: SPINE, y: end },
        ]),
    { x: to.x, y: end },
    to,
  ];
  return points.filter((p, i) => {
    const prev = i ? points[i - 1] : from;
    return p.x !== prev.x || p.y !== prev.y;
  });
}

export function taskMap(tasks: readonly TaskInfo[], seats: ReadonlyMap<string, Point>) {
  const visible = tasks.filter((t) => !t.restricted && seats.has(t.assigned_to));
  const byId = new Map(visible.map((t) => [t.id, t]));
  const edges = visible.flatMap((t) => {
    const parent = t.parent_task_id && byId.get(t.parent_task_id);
    if (!parent || parent.assigned_to === t.assigned_to) return [];
    return [{ id: t.id, from: parent.assigned_to, to: t.assigned_to, task: t }];
  });
  return { visible, edges };
}
