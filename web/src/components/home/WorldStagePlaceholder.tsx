import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { Maximize2 } from 'lucide-react';
import { Office } from '@/components/world/Office';
import type { Staff } from '@/components/world/office-plan';

export type WorldStageAgent = Staff;
export interface WorldStageProps {
  agents: readonly Staff[];
  variant?: 'band' | 'full';
}

// Home embeds the same keyboard-accessible, WebGL-free floor as /world.
export function WorldStagePlaceholder({ agents, variant = 'band' }: WorldStageProps) {
  const intl = useIntl();
  if (variant === 'full') return <Office agents={agents} />;
  return (
    <div className="relative h-[38vh] min-h-[260px] overflow-hidden rounded-2xl">
      <Office agents={agents} />
      <Link
        className="absolute bottom-3 right-3 rounded-lg bg-background p-2"
        to="/world"
        aria-label={intl.formatMessage({ id: 'nav.world' })}
      >
        <Maximize2 size={16} />
      </Link>
    </div>
  );
}
