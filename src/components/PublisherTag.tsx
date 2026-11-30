import { Link } from 'react-router-dom';
import { nip19 } from 'nostr-tools';
import { BadgeCheck } from 'lucide-react';

import { Avatar, AvatarFallback, AvatarImage } from '@/components/ui/avatar';
import { usePublisherNames } from '@/components/PublisherNamesProvider';
import { shortenNpub } from '@/lib/format';
import { cn } from '@/lib/utils';

/**
 * A compact publisher reference for lists. The full name from the profile is
 * shown when known, otherwise a shortened npub. (The package page verifies
 * NIP-05; lists deliberately do not fan out into per-domain requests.)
 */
export function PublisherTag({
  pubkey,
  className,
  withAvatar = false,
  link = true,
  invertOnHover = false,
}: {
  pubkey: string;
  className?: string;
  withAvatar?: boolean;
  link?: boolean;
  invertOnHover?: boolean;
}) {
  const { nameFor, pictureFor } = usePublisherNames();
  let npub = '';
  try {
    npub = nip19.npubEncode(pubkey);
  } catch {
    npub = pubkey;
  }

  const name = nameFor(pubkey);

  const content = (
    <>
      {withAvatar && (
        <Avatar className="size-5">
          <AvatarImage src={pictureFor(pubkey)} alt="" />
          <AvatarFallback className="text-[9px]">
            {name.slice(0, 1).toUpperCase()}
          </AvatarFallback>
        </Avatar>
      )}
      <span className="truncate">{name}</span>
    </>
  );

  if (!link) {
    return (
      <span className={cn('inline-flex min-w-0 items-center gap-1.5 text-sm', className)}>
        {content}
      </span>
    );
  }

  return (
    <Link
      to={`/publisher/${npub || pubkey}`}
      title={npub ? shortenNpub(npub) : undefined}
      className={cn(
        'inline-flex min-w-0 items-center gap-1.5 text-sm transition-colors hover:text-foreground',
        invertOnHover ? 'text-muted-foreground' : 'text-muted-foreground',
        className,
      )}
    >
      {content}
    </Link>
  );
}

export function VerifiedName({ identifier }: { identifier?: string }) {
  if (!identifier) return null;
  return (
    <span className="inline-flex items-center gap-1 text-xs text-trusted">
      <BadgeCheck className="size-3.5" />
      <span className="font-mono">{identifier}</span>
      <span className="text-muted-foreground">verified</span>
    </span>
  );
}
