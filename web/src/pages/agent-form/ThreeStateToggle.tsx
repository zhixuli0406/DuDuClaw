import { useRef, type KeyboardEvent } from 'react';
import { cn } from '@/lib/utils';

export type PermissionMode = 'allow' | 'ask' | 'block';

const MODES: readonly PermissionMode[] = ['allow', 'ask', 'block'];

export interface ThreeStateToggleProps {
  value: PermissionMode;
  ariaLabel: string;
  labels: Record<PermissionMode, string>;
  disabled?: Partial<Record<PermissionMode, boolean>>;
  titles?: Partial<Record<PermissionMode, string>>;
  readOnly?: boolean;
  onChange: (next: PermissionMode) => void;
}

const ACTIVE_CLASS: Record<PermissionMode, string> = {
  allow: 'bg-status-allow-bg text-status-allow-ink ring-1 ring-inset ring-status-allow-border font-medium',
  ask: 'bg-status-ask-bg text-status-ask-ink ring-1 ring-inset ring-status-ask-border font-medium',
  block: 'bg-status-block-bg text-status-block-ink ring-1 ring-inset ring-status-block-border font-medium',
};

/**
 * Connected three-state segmented control (`Allow` / `Ask` / `Block`) with full
 * WAI-ARIA radiogroup semantics and arrow-key navigation.
 */
export function ThreeStateToggle({
  value,
  ariaLabel,
  labels,
  disabled,
  titles,
  readOnly = false,
  onChange,
}: ThreeStateToggleProps) {
  const buttonRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const isDisabled = (mode: PermissionMode): boolean => readOnly || Boolean(disabled?.[mode]);

  const moveFocusAndSelect = (targetIndex: number) => {
    const mode = MODES[targetIndex];
    if (!mode || isDisabled(mode)) return;
    buttonRefs.current[targetIndex]?.focus();
    if (mode !== value) onChange(mode);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLButtonElement>, currentIndex: number) => {
    const enabledIndices = MODES.map((m, idx) => (isDisabled(m) ? -1 : idx)).filter((idx) => idx >= 0);
    if (enabledIndices.length === 0) return;

    if (event.key === 'ArrowRight' || event.key === 'ArrowDown') {
      event.preventDefault();
      const pos = enabledIndices.indexOf(currentIndex);
      const nextIdx = enabledIndices[(pos + 1) % enabledIndices.length];
      moveFocusAndSelect(nextIdx);
    } else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') {
      event.preventDefault();
      const pos = enabledIndices.indexOf(currentIndex);
      const prevIdx = enabledIndices[(pos - 1 + enabledIndices.length) % enabledIndices.length];
      moveFocusAndSelect(prevIdx);
    } else if (event.key === 'Home') {
      event.preventDefault();
      moveFocusAndSelect(enabledIndices[0]);
    } else if (event.key === 'End') {
      event.preventDefault();
      moveFocusAndSelect(enabledIndices[enabledIndices.length - 1]);
    }
  };

  return (
    <div
      role="radiogroup"
      aria-label={ariaLabel}
      data-testid="three-state-toggle"
      className="inline-flex shrink-0 items-center rounded-lg border border-border-control bg-surface-soft p-0.5"
    >
      {MODES.map((mode, index) => {
        const selected = mode === value;
        const optDisabled = isDisabled(mode);
        return (
          <button
            key={mode}
            ref={(el) => {
              buttonRefs.current[index] = el;
            }}
            type="button"
            role="radio"
            aria-checked={selected}
            disabled={optDisabled}
            tabIndex={selected ? 0 : -1}
            title={titles?.[mode]}
            data-mode={mode}
            onClick={() => {
              if (!optDisabled && mode !== value) onChange(mode);
            }}
            onKeyDown={(e) => handleKeyDown(e, index)}
            className={cn(
              'console-transition min-h-7 min-w-14 shrink-0 whitespace-nowrap rounded-md px-2.5 py-1 text-xs outline-none',
              'focus-visible:ring-2 focus-visible:ring-focus-ring focus-visible:ring-offset-1',
              selected ? ACTIVE_CLASS[mode] : 'text-ink-muted hover:bg-surface-hover hover:text-ink',
              optDisabled && !selected && 'cursor-not-allowed opacity-45 hover:bg-transparent hover:text-ink-muted',
              optDisabled && selected && 'cursor-not-allowed opacity-85',
            )}
          >
            {labels[mode]}
          </button>
        );
      })}
    </div>
  );
}
