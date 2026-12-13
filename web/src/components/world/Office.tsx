import { useEffect, useLayoutEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react';
import { Link, useNavigate } from 'react-router';
import { useIntl } from 'react-intl';
import {
  ArrowUpRight,
  Coffee,
  Footprints,
  GitBranch,
  Hand,
  Inbox,
  ListTodo,
  MapPin,
  X,
} from 'lucide-react';
import { CharacterAvatar } from '@/components/character/CharacterAvatar';
import { useAgentActivityStore } from '@/stores/agent-activity-store';
import { canSelectAgent } from '@/stores/callable-agents-store';
import { isWorking, presenceLook, presenceOf } from '@/lib/staff-presence';
import type { TaskInfo } from '@/lib/api';
import { Desk, Wall } from './StudioArt';
import {
  AISLE,
  HEIGHT,
  SEAT,
  SPINE,
  planOffice,
  taskMap,
  walkPath,
  type Point,
  type Staff,
} from './office-plan';
import './office.css';

function Walker({ target, children, reduced }: { target: Point; children: ReactNode; reduced: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  const pos = useRef(target);
  const { x, y } = target;
  useLayoutEffect(() => {
    const el = ref.current!;
    const place = (p: Point) => {
      pos.current = p;
      el.style.transform = `translate3d(${p.x}px,${p.y}px,0)`;
    };
    if (reduced) {
      place({ x, y });
      return;
    }
    place(pos.current);
    const path = walkPath(pos.current, { x, y });
    let last = performance.now(),
      frame = 0;
    const tick = (now: number) => {
      const dest = path[0];
      if (!dest) {
        el.classList.remove('walking');
        return;
      }
      const a = pos.current;
      const d = Math.hypot(dest.x - a.x, dest.y - a.y);
      const ratio = d === 0 ? 1 : Math.min(1, (Math.max(0, now - last) * 0.24) / d);
      last = now;
      place({ x: a.x + (dest.x - a.x) * ratio, y: a.y + (dest.y - a.y) * ratio });
      if (ratio === 1) path.shift();
      frame = requestAnimationFrame(tick);
    };
    if (path.length) {
      el.classList.add('walking');
      frame = requestAnimationFrame(tick);
    }
    return () => {
      cancelAnimationFrame(frame);
      el.classList.remove('walking');
    };
  }, [x, y, reduced]);
  return (
    <div ref={ref} className="office-walker">
      {children}
    </div>
  );
}

interface Props {
  agents: readonly Staff[];
  tasks?: readonly TaskInfo[];
  taskEntries?: boolean;
  manager?: boolean;
  incomplete?: boolean;
}
const none: TaskInfo[] = [];
export function Office({
  agents,
  tasks = none,
  taskEntries = false,
  manager = false,
  incomplete = false,
}: Props) {
  const intl = useIntl();
  const t = (id: string) => intl.formatMessage({ id });
  const navigate = useNavigate();
  const live = useAgentActivityStore((s) => s.live);
  const viewport = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(980);
  const [reduce, setReduce] = useState(
    () => window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? true,
  );
  const [selected, select] = useState('');
  const [walkTo, setWalk] = useState<Point>({ x: SPINE, y: AISLE });
  const [called, call] = useState('');
  const [wave, greet] = useState('');
  const [turn, setTurn] = useState(0);
  const [flows, showFlows] = useState(true);
  const [drawer, setDrawer] = useState(false);
  const fallback = t('office.team');
  const plan = useMemo(() => planOffice(agents, width, fallback), [agents, width, fallback]);
  const members = plan.zones.flatMap((r) => r.members);
  const person = members.find((a) => a.name === selected);
  const { visible, edges } = useMemo(
    () => taskMap(taskEntries ? tasks : none, plan.seats),
    [taskEntries, tasks, plan],
  );
  const active = visible.filter((task) => !['done', 'cancelled', 'canceled'].includes(task.status));

  const marker = useId();
  const now = Date.now();
  const at = (point: Point) => ({
    x: Math.min(plan.width - 40, Math.max(SPINE, point.x)),
    y: Math.min(
      plan.height - HEIGHT + AISLE,
      Math.max(AISLE, Math.floor(point.y / HEIGHT) * HEIGHT + AISLE),
    ),
  });
  const visitor = at(walkTo);
  const layoutKey = plan.width + '-' + plan.height + '-' + plan.span;
  useLayoutEffect(() => {
    const box = viewport.current!;
    const resize = () => setWidth(box.clientWidth || 980);
    resize();
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(resize);
    observer?.observe(box);
    const motion = window.matchMedia?.('(prefers-reduced-motion: reduce)');
    const change = () => setReduce(!!motion?.matches);
    motion?.addEventListener('change', change);
    return () => {
      observer?.disconnect();
      motion?.removeEventListener('change', change);
    };
  }, []);
  useEffect(() => {
    if (reduce) return;
    const id = setInterval(() => {
      if (!document.hidden) setTurn((n) => n + 1);
    }, 7400);
    return () => clearInterval(id);
  }, [reduce]);
  useEffect(() => {
    if (!wave) return;
    const id = setTimeout(() => greet(''), 1800);
    return () => clearTimeout(id);
  }, [wave]);
  useEffect(() => {
    if (!called) return;
    const id = setTimeout(() => call(''), 18000);
    return () => clearTimeout(id);
  }, [called]);
  const move = (p: Point) => {
    const next = at(p);
    setWalk(next);
    const box = viewport.current!;
    if (next.y < box.scrollTop + 65 || next.y > box.scrollTop + box.clientHeight - 20) {
      box.scrollTo?.({
        top: Math.max(0, next.y - box.clientHeight / 2),
        behavior: reduce ? 'instant' : 'smooth',
      });
    }
  };
  const close = () => {
    select('');
    setDrawer(false);
  };
  const open = (name: string) => {
    select(name);
    setDrawer(false);
  };
  const current = person ? active.filter((a) => a.assigned_to === person.name) : active;
  const busyIds = new Set(active.filter((r) => r.status === 'in_progress').map((r) => r.assigned_to));
  const idle = members.filter(
    (a) =>
      presenceOf(a, live, now) === 'idle' &&
      !busyIds.has(a.name) &&
      a.name !== called &&
      a.name !== selected,
  );
  const rover = !reduce && turn % 2 && idle.length ? idle[Math.floor(turn / 2) % idle.length].name : '';
  return (
    <section
      className="office"
      aria-label={t('home.stage.aria')}
      onKeyDown={(e) => {
        if (e.key === 'Escape') close();
      }}
    >
      <div className="office-bar">
        <span className="hidden sm:inline-flex">
          <Footprints size={16} />
          {t('office.help')}
        </span>
        <button
          type="button"
          onClick={() => {
            call('');
            move({ x: SPINE, y: AISLE });
            viewport.current?.focus();
          }}
        >
          <MapPin size={15} />
          {t('office.home')}
        </button>
        <Link to="/inbox">
          <Inbox size={15} />
          {t('nav.inbox')}
        </Link>
        {taskEntries && (
          <>
            <button type="button" aria-pressed={flows} onClick={() => showFlows(!flows)}>
              <GitBranch size={15} />
              {t('office.flows')} {edges.length}
            </button>
            <button
              type="button"
              aria-pressed={drawer}
              onClick={() => {
                select('');
                setDrawer(!drawer);
              }}
            >
              <ListTodo size={15} />
              {t('nav.tasks')} {active.length}
            </button>
          </>
        )}
        {manager && (
          <>
            <Link to="/manage/channels">{t('nav.channels')}</Link>
            <Link to="/manage/billing">{t('manage.billing')}</Link>
          </>
        )}
      </div>
      <div
        className="office-scroll"
        ref={viewport}
        tabIndex={0}
        aria-label={t('office.help')}
        onKeyDown={(e) => {
          if (e.target !== e.currentTarget) return;
          const step: Record<string, Point> = {
            ArrowLeft: { x: -56, y: 0 },
            ArrowRight: { x: 56, y: 0 },
            ArrowUp: { x: 0, y: -HEIGHT },
            ArrowDown: { x: 0, y: HEIGHT },
          };
          const delta = step[e.key];
          if (delta) {
            e.preventDefault();
            move({ x: visitor.x + delta.x, y: visitor.y + delta.y });
          }
        }}
      >
        <div
          className="office-floor"
          style={{ width: plan.width, height: plan.height }}
          onClick={(e) => {
            if ((e.target as Element).closest('button,a')) return;
            const rect = e.currentTarget.getBoundingClientRect();
            close();
            move({ x: e.clientX - rect.left, y: e.clientY - rect.top });
            viewport.current?.focus({ preventScroll: true });
          }}
        >
          {!members.length && <div className="office-empty">{t('office.empty')}</div>}
          {plan.zones.map(({ name, part, x, y, members: team }, i) => (
            <div className="office-zone" key={i} style={{ left: x, top: y, width: plan.span }}>
              <Wall index={i} />
              <div className="office-sign">
                <span>
                  {name}
                  {part > 0 ? ' ' + (part + 1) : ''}
                </span>
                <small>{team.length}</small>
              </div>
              <div
                className="office-rug"
                style={{
                  backgroundColor: ['#a7d4bd', '#f8c88f', '#b7d3e9', '#efb6a2', '#d5c1ec', '#a4d5db'][
                    i % 6
                  ],
                }}
              />
              {team.map((a) => (
                <div className="office-desk" key={a.name} style={{ left: plan.seats.get(a.name)!.x - x }}>
                  <Desk active={isWorking(presenceOf(a, live, now))} index={i} />
                </div>
              ))}
              <div className="office-lane" />
            </div>
          ))}
          {flows && edges.length > 0 && (
            <svg className="office-edges" width={plan.width} height={plan.height} aria-hidden="true">
              <defs>
                <marker id={marker} markerWidth="5" markerHeight="5" refX="4" refY="2" orient="auto">
                  <path d="M0 0L4 2L0 4Z" fill="#155984" />
                </marker>
              </defs>
              {edges.map(({ id, from, to, task }) => {
                const a = plan.seats.get(from)!,
                  b = plan.seats.get(to)!;
                const busy = task.status === 'in_progress';
                return (
                  <path
                    key={id}
                    className={busy ? 'transferring' : ''}
                    d={
                      a.y === b.y
                        ? `M${a.x} ${a.y + 32} C${a.x} ${a.y + 78} ${b.x} ${b.y + 78} ${b.x} ${b.y + 32}`
                        : `M${a.x} ${a.y + 32} V${a.y + AISLE - SEAT} H${SPINE} V${b.y + AISLE - SEAT} H${b.x} V${b.y + 32}`
                    }
                    markerEnd={`url(#${marker})`}
                    fill="none"
                    stroke="#155984"
                    opacity={busy ? 1 : 0.32}
                    strokeWidth={busy ? 3 : 2}
                    strokeDasharray="6 6"
                  />
                );
              })}
            </svg>
          )}
          {members.map((a) => {
            const home = plan.seats.get(a.name)!;
            const state = presenceOf(a, live, now);
            const look = presenceLook(state);
            const title = a.display_name || a.name;
            const task = active.find((r) => r.assigned_to === a.name);
            const target =
              called === a.name && a.status === 'active'
                ? { x: visitor.x + (visitor.x > plan.width - 128 ? -72 : 72), y: visitor.y }
                : rover === a.name
                  ? { x: Math.max(103, home.x - 60), y: home.y + AISLE - SEAT }
                  : home;
            return (
              <Walker key={layoutKey + a.name} target={target} reduced={reduce}>
                <button
                  type="button"
                  className="office-staff"
                  aria-label={title + ' · ' + t('agents.glyph.' + state)}
                  aria-pressed={selected === a.name}
                  onClick={() => open(a.name)}
                  title={task?.title}
                >
                  <CharacterAvatar
                    agentId={a.name}
                    name={title}
                    outfit={a.outfit}
                    avatar={null}
                    size={80}
                    variant="bust"
                    pose={wave === a.name ? 'waving' : look.pose}
                    animated={!reduce}
                  />
                  <span className="office-name">
                    <i className={state} />
                    {title}
                  </span>
                  {wave === a.name ? (
                    <b className="office-welcome">{t('office.hello')}</b>
                  ) : state === 'awaiting_approval' ? (
                    <span className="office-note">!</span>
                  ) : (
                    task && (
                      <span className="office-note">
                        <ListTodo size={13} />
                      </span>
                    )
                  )}
                </button>
              </Walker>
            );
          })}
          <Walker key={layoutKey} target={visitor} reduced={reduce}>
            <div className="office-staff office-me">
              <CharacterAvatar
                agentId="guide-3"
                avatar={null}
                outfit={{
                  schema: 1,
                  tint: 2,
                  hat: '',
                  head: '',
                  body: '',
                  hands: '',
                  feet: 'sneakers',
                  accessory: 'scarf',
                }}
                size={59}
                variant="bust"
                pose={wave ? 'waving' : 'idle'}
                animated={!reduce}
              />
              <span className="office-name">{t('office.me')}</span>
            </div>
          </Walker>
        </div>
      </div>
      {(person || (drawer && taskEntries)) && (
        <aside className="office-detail" aria-label={person?.display_name || t('nav.tasks')}>
          <button type="button" className="office-x" aria-label={t('common.close')} onClick={close}>
            <X size={18} />
          </button>
          {person && (
            <>
              <div className="flex items-center gap-3 pr-6">
                <CharacterAvatar agentId={person.name} size={65} pose={wave ? 'waving' : 'idle'} />
                <div className="min-w-0">
                  <strong className="block truncate">{person.display_name || person.name}</strong>
                  <small>
                    {person.department || fallback} · {t('agents.glyph.' + presenceOf(person, live, now))}
                  </small>
                </div>
              </div>
              <div className="office-actions">
                <button
                  type="button"
                  disabled={person.status !== 'active'}
                  onClick={() => {
                    greet(person.name);
                    const seat = plan.seats.get(person.name)!;
                    move({ x: seat.x + 48, y: seat.y });
                  }}
                >
                  <Hand size={15} />
                  {t('office.wave')}
                </button>
                <button
                  type="button"
                  disabled={person.status !== 'active'}
                  onClick={() => {
                    call(called === person.name ? '' : person.name);
                    close();
                  }}
                >
                  <Coffee size={15} />
                  {t(called === person.name ? 'office.back' : 'office.call')}
                </button>
                <Link to={'/agents/' + encodeURIComponent(person.name)}>
                  {t('office.profile')}
                  <ArrowUpRight size={14} />
                </Link>
                {person.status === 'active' && canSelectAgent(person.name) && (
                  <button
                    type="button"
                    onClick={() => {
                      if (canSelectAgent(person.name))
                        navigate('/chat?agent=' + encodeURIComponent(person.name));
                    }}
                  >
                    {t('office.chat')}
                  </button>
                )}
              </div>
            </>
          )}
          {taskEntries && (
            <>
              <h3>
                {t('nav.tasks')} · {current.length}
              </h3>
              {incomplete && <p role="status">{t('office.partial')}</p>}
              {!incomplete && current.length === 0 && <p>{t('office.clear')}</p>}
              {current.map((r) => {
                const edge = edges.find((e) => e.id === r.id);
                const label = (id: string) => members.find((a) => a.name === id)?.display_name || id;
                return (
                  <Link className="office-task" key={r.id} to={'/tasks/' + encodeURIComponent(r.id)}>
                    <small>
                      {edge ? label(edge.from) + ' → ' : ''}
                      {label(r.assigned_to)}
                    </small>
                    <span>
                      {r.title}
                      <ArrowUpRight size={14} />
                    </span>
                    {['todo', 'in_progress', 'blocked'].includes(r.status) && (
                      <small>{t('tasks.status.' + r.status)}</small>
                    )}
                  </Link>
                );
              })}
              <Link className="office-all" to="/tasks">
                {t('office.board')} ↗
              </Link>
            </>
          )}
        </aside>
      )}
    </section>
  );
}
