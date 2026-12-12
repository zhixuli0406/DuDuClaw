import { useTeamMood } from '@/components/pet/TeamPresence';
import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { PixelPet } from '@/components/pet/PixelPet';
import { useApprovalsStore } from '@/stores/approvals-store';
import { PetRuntime, useDisplayMax } from '@/components/pet/PetRuntime';
import { isTauri, onPetChanged, petLoadActive, type PetRuntimePayload } from '@/lib/pet';

/** Open (or focus) the main dashboard window across desktop / web. */
function openMainWindow(): void {
  const w = window as unknown as {
    __TAURI__?: { core?: { invoke?: (cmd: string) => Promise<unknown> } };
  };
  const invoke = w.__TAURI__?.core?.invoke;
  if (typeof invoke === 'function') {
    void invoke('open_main_window').catch(() => {
      /* fall through to a plain navigation below on failure */
      window.open('/', '_blank');
    });
    return;
  }
  window.open('/', '_blank');
}

export function MascotOverlayPage() {
  const intl = useIntl();
  const mood = useTeamMood();
  const pending = useApprovalsStore((s) => (s.stale ? 0 : s.pendingCount));
  // Track the live window size so the 小/標準/大 menu (which resizes the native
  // window) scales the built-in DuDu too, not just the invisible frame.
  const displayMax = useDisplayMax();
  // Make the overlay window fully transparent (see index.css rule): the default
  // opaque `--app-bg` body would otherwise render a solid rectangle behind the
  // pet. Scoped to this route only; removed on unmount so the main window (which
  // never mounts this page) is never affected.
  useEffect(() => {
    document.body.classList.add('mascot-overlay-body');
    return () => document.body.classList.remove('mascot-overlay-body');
  }, []);

  // Custom pet pack (WP-P3): if the owner generated one from a photo it replaces
  // the built-in pixel cat with the pack runtime. Falls back to the pixel cat when
  // none is active or we're not in the desktop shell.
  const [pet, setPet] = useState<PetRuntimePayload | null>(null);
  useEffect(() => {
    if (!isTauri()) return;
    let alive = true;
    let seq = 0;
    const load = () => {
      const current = ++seq;
      void petLoadActive()
        .then((p) => {
          if (alive && current === seq) setPet(p);
        })
        .catch(() => {
          if (alive && current === seq) setPet(null);
        });
    };
    load();
    let unlisten = () => {};
    void onPetChanged(load).then((fn) => {
      if (alive) unlisten = fn;
      else fn();
    });
    return () => {
      alive = false;
      unlisten();
    };
  }, []);

  const hasPending = pending > 0 || mood === 'notify';
  const hint = intl.formatMessage({
    id: hasPending
      ? 'mascot.overlay.pending'
      : mood === 'failed'
        ? 'pixel.failed'
        : mood === 'review'
          ? 'pixel.review'
          : mood === 'working'
            ? 'mascot.overlay.working'
            : 'mascot.overlay.label',
  });

  // A custom photo pet takes over the whole overlay with its own runtime.
  if (pet) {
    return (
      <PetRuntime
        pet={pet}
        pendingCount={pending}
        mood={mood}
        hint={hint}
        onActivate={openMainWindow}
      />
    );
  }

  return (
    <PixelPet mood={hasPending ? 'notify' : mood} size={displayMax} label={hint} open={openMainWindow} />
  );
}
