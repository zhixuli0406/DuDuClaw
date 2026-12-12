import { useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { finishPetDrag, isTauri, openPetContextMenu, petMoveBy, startWindowDrag } from '@/lib/pet';
import type { PetMood } from '@/lib/staff-presence';
import sheet from './dudu-pixel.png';

import { clips, direction, type Clip } from './spriteLayout';
export function PixelFrame({
  clip,
  source = sheet,
  look,
  size,
  still = false,
  rest = false,
}: {
  clip: Clip;
  source?: string;
  look?: number;
  size: number;
  still?: boolean;
  rest?: boolean;
}) {
  const [row, length, ms] = clips[clip];
  const [frame, setFrame] = useState(0);
  useEffect(() => {
    setFrame(0);
    if (still || look !== undefined || rest) return;
    const timer = setInterval(() => setFrame((n) => (n + 1) % length), ms);
    return () => clearInterval(timer);
  }, [clip, length, ms, still, look, rest]);
  const x = look === undefined ? (rest ? 4 : frame % length) : look % 8;
  const y = look === undefined ? (rest ? 0 : row) : 9 + Math.floor(look / 8);
  return (
    <div
      aria-hidden="true"
      data-clip={rest ? 'rest' : look === undefined ? clip : 'look'}
      data-cell={y * 8 + x}
      style={{
        pointerEvents: 'none',
        height: size,
        width: (size * 12) / 13,
        imageRendering: 'pixelated',
        backgroundImage: `url("${source}")`,
        backgroundSize: '800% 1100%',
        backgroundPosition: `${(100 * x) / 7}% ${10 * y}%`,
      }}
    />
  );
}

type Props = { mood: PetMood; size: number; label: string; open: () => void };
export function PixelPet({ mood, size, label, open }: Props) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: 'pixel.' + key });
  const [reduced, setReduced] = useState(
    () => window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false,
  );
  const [hidden, setHidden] = useState(document.hidden);
  const [menu, setMenu] = useState(false);
  const [rest, setRest] = useState(false);
  const [action, act] = useState<Clip | null>(null);
  const [look, setLook] = useState<number>();
  const press = useRef<{ x: number; y: number; id: number; drag: boolean } | null>(null);
  const button = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const duration = useRef(0);

  const walkUntil = useRef(0);
  const [drag, setDrag] = useState<Clip | null>(null);
  const dragTimer = useRef(0);
  const playFor = (how: Clip, ms: number) => {
    window.clearTimeout(duration.current);
    act(how);
    duration.current = window.setTimeout(() => act(null), ms);
  };
  function clearMotion() {
    window.clearTimeout(duration.current);
    act(null);
    setLook(undefined);
  }
  useEffect(() => {
    const media = window.matchMedia?.('(prefers-reduced-motion: reduce)');
    const change = () => setReduced(!!media?.matches);
    function reset() {
      press.current = null;
      setDrag(null);
      setMenu(false);
      clearMotion();
    }
    function visibility() {
      setHidden(document.hidden);
      if (document.hidden) reset();
    }
    window.addEventListener('blur', reset);
    document.addEventListener('visibilitychange', visibility);
    media?.addEventListener('change', change);
    return () => {
      window.removeEventListener('blur', reset);
      document.removeEventListener('visibilitychange', visibility);
      media?.removeEventListener('change', change);
      for (const timer of [duration, dragTimer]) window.clearTimeout(timer.current);
    };
  }, []);
  useEffect(() => {
    if (mood !== 'idle') clearMotion();
  }, [mood]);
  useEffect(() => {
    if (menu) list.current?.querySelector('button')?.focus();
  }, [menu]);
  // Only move the native window while wandering. Dragging belongs to the OS.
  useEffect(() => {
    if (
      !isTauri() ||
      hidden ||
      reduced ||
      menu ||
      rest ||
      drag ||
      mood !== 'idle' ||
      (action !== 'left' && action !== 'right')
    )
      return;
    let stopped = false,
      timer = 0;
    const step = async () => {
      if (stopped || press.current || Date.now() >= walkUntil.current) return;
      try {
        const hit = await petMoveBy(action === 'right' ? 4 : -4);
        if (stopped) return;
        if (hit) {
          act(action === 'right' ? 'left' : 'right');
          return;
        }
        timer = window.setTimeout(step, 48);
      } catch {
        if (!stopped) act(null);
      }
    };
    timer = window.setTimeout(step, 48);
    return () => {
      stopped = true;
      window.clearTimeout(timer);
    };
  }, [action, mood, drag, menu, rest, hidden, reduced]);
  useEffect(() => {
    if (reduced || hidden || menu || rest || drag || action || mood !== 'idle' || look !== undefined)
      return;
    const timer = window.setTimeout(() => {
      if (press.current || document.hidden) return;
      playFor('jump', 545);
    }, 26000);
    return () => window.clearTimeout(timer);
  }, [action, menu, reduced, rest, drag, mood, look, hidden]);
  const base: Clip = mood === 'notify' ? 'waiting' : mood;
  const state = drag ?? action ?? base;
  const openMenu = () => {
    clearMotion();
    setMenu(true);
  };
  const dismiss = () => {
    setMenu(false);
    button.current?.focus();
  };
  const play = (key: string) => {
    dismiss();
    if (key === 'rest' || key === 'resume') {
      setRest(key === 'rest');
      return;
    }
    if (key === 'more') {
      void openPetContextMenu();
      return;
    }
    if (key === 'open') {
      open();
      return;
    }
    setRest(false);
    if (key === 'walk') {
      walkUntil.current = Date.now() + 4400;
      playFor('right', 4400);
    } else if (key === 'wave') playFor('wave', 1160);
    else playFor('jump', 545);
  };
  const options = [
    'wave',
    'jump',
    ...(reduced || mood !== 'idle' ? [] : ['walk']),
    rest ? 'resume' : 'rest',
    'open',
    ...(isTauri() ? ['more'] : []),
  ];
  return (
    <div
      className="relative grid h-dvh w-screen place-items-center select-none"
      onKeyDown={(e) => {
        if (e.key === 'Escape' && menu) {
          e.preventDefault();
          dismiss();
        }
        if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
          e.preventDefault();
          openMenu();
        }
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        openMenu();
      }}
    >
      <button
        type="button"
        ref={button}
        aria-label={label}
        title={label}
        aria-haspopup="menu"
        aria-expanded={menu}
        className="relative grid h-full w-full touch-none cursor-grab place-items-center active:cursor-grabbing"
        onClick={(e) => {
          if (e.detail === 0) open();
        }}
        onPointerDown={(e) => {
          if (e.button !== 0 || !e.isPrimary) return;
          if (menu) {
            dismiss();
            return;
          }
          window.clearTimeout(dragTimer.current);
          setDrag(null);
          clearMotion();
          press.current = { x: e.clientX, y: e.clientY, id: e.pointerId, drag: false };
          e.currentTarget.setPointerCapture?.(e.pointerId);
        }}
        onPointerMove={(e) => {
          const start = press.current;
          if (start) {
            if (e.pointerId !== start.id || start.drag) return;
            const dx = e.clientX - start.x;
            if (Math.hypot(dx, e.clientY - start.y) < 6) return;
            start.drag = true;
            setDrag(dx < 0 ? 'left' : 'right');
            window.clearTimeout(dragTimer.current);
            dragTimer.current = window.setTimeout(() => {
              setDrag(null);
              press.current = null;
            }, 2800);
            void startWindowDrag();
            return;
          }
          if (reduced || menu || action || rest || mood !== 'idle') return;
          const bounds = e.currentTarget.getBoundingClientRect();
          const dx = e.clientX - bounds.left - bounds.width / 2,
            dy = e.clientY - bounds.top - bounds.height / 2;
          setLook(Math.hypot(dx, dy) < 6 ? undefined : direction(dx, dy));
        }}
        onPointerLeave={() => setLook(undefined)}
        onPointerCancel={() => {
          press.current = null;
          setDrag(null);
        }}
        onPointerUp={(e) => {
          const start = press.current;
          if (!start || start.id !== e.pointerId) return;
          press.current = null;
          setDrag(null);
          if (start.drag || Math.hypot(e.clientX - start.x, e.clientY - start.y) >= 6) {
            finishPetDrag(e.clientX - start.x, e.clientY - start.y);
            return;
          }
          setRest(false);
          if (mood === 'notify' || mood === 'failed') {
            open();
            return;
          }
          playFor('wave', 1160);
        }}
        onDoubleClick={() => {
          if (mood !== 'notify' && mood !== 'failed' && !press.current) open();
        }}
      >
        <PixelFrame
          size={size}
          clip={state}
          still={hidden || reduced || menu}
          rest={rest && !drag && mood === 'idle'}
          look={state === 'idle' && !rest ? look : undefined}
        />
        {(mood === 'notify' || mood === 'failed') && (
          <b className="absolute right-1 top-1 rounded-full bg-orange-600 px-2 text-white">!</b>
        )}
      </button>
      {menu && (
        <div
          ref={list}
          role="menu"
          aria-label={t('menu')}
          className="absolute inset-0 grid content-start gap-0.5 overflow-auto rounded-xl border border-slate-300 bg-white p-1 text-xs text-slate-900 shadow-lg"
          onKeyDown={(e) => {
            const buttons = Array.from(e.currentTarget.querySelectorAll('button'));
            const i = buttons.indexOf(document.activeElement as HTMLButtonElement);
            if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
              e.preventDefault();
              buttons[(i + (e.key === 'ArrowDown' ? 1 : -1) + buttons.length) % buttons.length].focus();
            }
          }}
        >
          {options.map((key) => (
            <button
              type="button"
              role="menuitem"
              key={key}
              className="rounded-md px-1 py-1 text-left hover:bg-slate-100 focus:bg-sky-100"
              onClick={() => play(key)}
            >
              {t(key)}
            </button>
          ))}
          <button
            type="button"
            role="menuitem"
            className="rounded-md py-1 hover:bg-slate-100"
            onClick={dismiss}
          >
            {intl.formatMessage({ id: 'common.close' })}
          </button>
        </div>
      )}
    </div>
  );
}
