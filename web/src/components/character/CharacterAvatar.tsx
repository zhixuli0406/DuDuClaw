import { useId, useState } from 'react';
import { cn } from '@/lib/utils';
import { characterFor } from '@/lib/character-gen';
import { defaultOutfitFor, effectiveTint, type AgentOutfit } from '@/lib/outfit';
import { useAgentAvatar } from '@/stores/agent-avatar-store';
import { useAgentsStore } from '@/stores/agents-store';
import { StatusEmote, type StatusEmoteKind } from './StatusEmote';
import { Animal } from './OutfitLayers';
import type { CharacterPose } from './poses';

/**
 * CharacterAvatar — the single visual identity of an AI staff member (§3.2).
 * One seed (agent id → `characterFor`) renders three ways: a small round-face
 * `avatar` for list rows, and a `bust` with paws, clothes and shoes for
 * cards / detail heros. Pure SVG + CSS, no dependency, theme-agnostic (the agent
 * gradient tokens read on both light and dark).
 *
 * Motion: eyes blink out of phase (delay from the generated blinkSeed) and the
 * working/waving poses add a micro-motion — all gated behind
 * `prefers-reduced-motion: no-preference` in index.css, so reduced-motion users
 * get the resting frame (eyes open, arms still).
 */

export type { CharacterPose } from './poses';

export interface CharacterAvatarProps {
  /** Agent id — the seed for tint + accessory + blink phase. */
  agentId: string;
  /** Human name for the accessible label; falls back to the id. */
  name?: string;
  /** Pixel box size. <64 renders the `avatar` face; ≥64 renders the `bust`. */
  size?: number;
  /** Force a variant regardless of size. */
  variant?: 'avatar' | 'bust';
  /** Whole-body attitude (bust reflects it fully; avatar only eyes/mouth). */
  pose?: CharacterPose;
  /** Head-top status bubble; omit for a calm face. */
  emote?: StatusEmoteKind | null;
  /** Show a live pulse dot at the corner (an agent mid-run). */
  live?: boolean;
  /** Disable blink / micro-motion even when motion is allowed. Default true. */
  animated?: boolean;
  /**
   * Uploaded avatar image as a data URI (WP4). When provided (a non-empty
   * string) it replaces the generative character. `null`/`''` explicitly means
   * "no upload, use the generative face" and skips the lazy avatar lookup. When
   * omitted (`undefined`) the component resolves any uploaded avatar for
   * `agentId` from the shared cache, so every surface stays consistent.
   */
  avatar?: string | null;
  /**
   * Wardrobe composition. `undefined` resolves the saved outfit from the
   * agents store; `null` explicitly means "no saved outfit" (seeded default).
   * A dressed agent always renders the generative character — a saved outfit
   * outranks an uploaded photo.
   */
  outfit?: AgentOutfit | null;
  className?: string;
}

export function CharacterAvatar({
  agentId,
  name,
  size = 32,
  variant,
  pose = 'idle',
  emote,
  live = false,
  animated = true,
  avatar,
  outfit,
  className,
}: CharacterAvatarProps) {
  const uid = useId().replace(/[:]/g, '');
  const gradId = `char-grad-${uid}`;
  const traits = characterFor(agentId);
  const isBust = variant ? variant === 'bust' : size >= 64;
  const label = name ?? agentId;

  // Resolve the saved outfit. An explicit prop wins (even null = "seeded");
  // when omitted, the agents store (if it has this agent loaded) supplies it.
  const storeOutfit = useAgentsStore((s) =>
    outfit === undefined ? (s.agents.find((a) => a.name === agentId)?.outfit ?? null) : null,
  );
  const savedOutfit = outfit !== undefined ? outfit : storeOutfit;
  const fit = savedOutfit ?? defaultOutfitFor(agentId);

  // Resolve an uploaded avatar. An explicit prop wins (even null = "generative");
  // when omitted we consult the shared cache so any surface picks it up.
  // A DRESSED agent always shows its character — the wardrobe replaces photos.
  const resolved = useAgentAvatar(avatar === undefined && !savedOutfit ? agentId : undefined);
  const [broken, setBroken] = useState<string>();
  const uploadedSrc = savedOutfit ? undefined : avatar !== undefined ? avatar || undefined : resolved;

  const tintIndex = effectiveTint(agentId, savedOutfit);
  const aVar = `var(--agent-${tintIndex}a)`;
  const bVar = `var(--agent-${tintIndex}b)`;
  const canBlink = animated && pose !== 'sleeping';

  return (
    <span
      role="img"
      aria-label={label}
      className={cn('relative inline-block align-middle', className)}
      style={{ width: size, height: size }}
    >
      {uploadedSrc && broken !== uploadedSrc ? (
        <img
          key={uploadedSrc}
          src={uploadedSrc}
          onError={() => setBroken(uploadedSrc)}
          alt=""
          aria-hidden="true"
          className="h-full w-full rounded-full object-cover ring-1 ring-inset ring-black/5 dark:ring-white/10"
        />
      ) : (
        <svg
          viewBox={isBust ? '-6 -4 108 108' : '0 -10 96 96'}
          width={size}
          height={size}
          aria-hidden="true"
          className="overflow-visible"
        >
          <defs>
            <linearGradient id={gradId} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0" stopColor={aVar} />
              <stop offset="1" stopColor={bVar} />
            </linearGradient>
          </defs>

          <Animal
            id={agentId}
            fit={fit}
            full={isBust}
            color={`url(#${gradId})`}
            pose={pose}
            blink={canBlink}
            delay={traits.blinkSeedMs}
          />
        </svg>
      )}

      {emote && (
        <span className="absolute -right-1 -top-1">
          <StatusEmote kind={emote} size={Math.max(14, Math.round(size * 0.5))} />
        </span>
      )}

      {live && (
        <span className="absolute bottom-0 right-0 flex h-2.5 w-2.5" aria-hidden="true">
          {animated && (
            <span className="absolute inline-flex h-full w-full animate-ping rounded-full bg-emerald-400 opacity-70 motion-reduce:animate-none" />
          )}
          <span className="relative inline-flex h-2.5 w-2.5 rounded-full border border-white bg-emerald-500 dark:border-stone-900" />
        </span>
      )}
    </span>
  );
}
