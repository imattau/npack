import { ShieldCheck, ShieldOff } from 'lucide-react';

import { Button } from '@/components/ui/button';
import { useTrust } from '@/components/TrustProvider';
import { toast } from '@/hooks/useToast';
import { usePublisherNames } from '@/components/PublisherNamesProvider';
import { cn } from '@/lib/utils';

export function TrustButton({
  pubkey,
  className,
  size = 'sm',
  full = false,
}: {
  pubkey: string;
  className?: string;
  size?: 'xs' | 'sm' | 'default';
  full?: boolean;
}) {
  const { isTrusted, toggle } = useTrust();
  const { nameFor } = usePublisherNames();
  const trusted = isTrusted(pubkey);

  return (
    <Button
      type="button"
      size={size}
      variant={trusted ? 'secondary' : 'outline'}
      className={cn(full && 'w-full', className)}
      onClick={() => {
        toggle(pubkey);
        toast({
          title: trusted ? 'Removed from trusted publishers' : `Trusting ${nameFor(pubkey)}`,
          description: trusted
            ? 'It will no longer be highlighted or included when you filter by trust.'
            : 'This only changes your list here. npack keeps its own [trust] list in config.toml.',
        });
      }}
    >
      {trusted ? <ShieldCheck className="text-trusted" /> : <ShieldOff />}
      {trusted ? 'Trusted publisher' : 'Trust publisher'}
    </Button>
  );
}
