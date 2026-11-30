import { FlaskConical, X } from 'lucide-react';

import { Button } from '@/components/ui/button';
import { useDemoMode } from '@/hooks/useCatalogue';
import { setDemoMode } from '@/lib/npack/demoMode';

export function DemoBanner() {
  const demo = useDemoMode();
  if (!demo) return null;

  return (
    <div className="border-b border-attention/30 bg-attention/10">
      <div className="container flex flex-wrap items-center gap-x-3 gap-y-2 py-2.5 text-sm">
        <FlaskConical className="size-4 shrink-0 text-attention" />
        <p className="min-w-0 flex-1 text-attention">
          <span className="font-medium">Sample catalogue.</span>{' '}
          <span className="text-foreground/80">
            These packages are demonstration data, not signed events published on Nostr.
          </span>
        </p>
        <Button
          size="xs"
          variant="outline"
          className="border-attention/40 text-attention hover:bg-attention/10 hover:text-attention"
          onClick={() => setDemoMode(false)}
        >
          <X />
          Use live relays
        </Button>
      </div>
    </div>
  );
}
