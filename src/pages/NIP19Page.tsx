import { nip19 } from 'nostr-tools';
import { useQuery } from '@tanstack/react-query';
import { useNostr } from '@nostrify/react';
import { Link, Navigate, useParams } from 'react-router-dom';
import type { ReactNode } from 'react';
import { ArrowLeft, PackageOpen } from 'lucide-react';

import { Button } from '@/components/ui/button';
import { Skeleton } from '@/components/ui/skeleton';
import { parseRelease, RELEASE_KIND } from '@/lib/npack/parse';
import { npubFor } from '@/lib/npub';

function Frame({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="container py-20 text-center">
      <PackageOpen className="mx-auto size-9 text-muted-foreground/60" />
      <h1 className="mt-4 text-2xl font-semibold tracking-tight">{title}</h1>
      <div className="mx-auto mt-2 max-w-lg text-sm leading-relaxed text-muted-foreground">
        {children}
      </div>
      <Button className="mt-6" asChild>
        <Link to="/browse">
          <ArrowLeft />
          Browse the catalogue
        </Link>
      </Button>
    </div>
  );
}

function NeventRedirect({ id }: { id: string }) {
  const { nostr } = useNostr();
  const query = useQuery({
    queryKey: ['npack', 'event', id],
    staleTime: 5 * 60 * 1000,
    retry: 1,
    refetchOnWindowFocus: false,
    queryFn: async () => {
      const events = await nostr.query([{ ids: [id], limit: 1 }], {
        signal: AbortSignal.timeout(8000),
      });
      return events[0];
    },
  });

  if (query.isLoading) {
    return (
      <div className="container py-20">
        <Skeleton className="mx-auto h-6 w-64" />
        <Skeleton className="mx-auto mt-3 h-4 w-96 max-w-full" />
      </div>
    );
  }

  const event = query.data;
  if (!event || event.kind !== RELEASE_KIND) {
    return (
      <Frame title="That link is not a package release">
        The event could not be found on your relays, or it is not a kind:9900 npack release.
        Releases on relays can be deleted, and revocation does not require the original event to
        stay available.
      </Frame>
    );
  }

  const release = parseRelease(event);
  if (!release) {
    return (
      <Frame title="That release is not valid npack v1 metadata">
        The event exists but is missing required tags or does not parse as a release. npack would
        refuse it too.
      </Frame>
    );
  }

  return (
    <Navigate
      to={`/package/${npubFor(release.pubkey)}/${encodeURIComponent(release.name)}`}
      replace
    />
  );
}

export function NIP19Page() {
  const { nip19: identifier } = useParams<{ nip19: string }>();

  if (!identifier) {
    return <Frame title="Nothing to show">This address has no Nostr identifier in it.</Frame>;
  }

  let decoded: ReturnType<typeof nip19.decode>;
  try {
    decoded = nip19.decode(identifier);
  } catch {
    return <Frame title="That is not a valid Nostr address">The link could not be decoded.</Frame>;
  }

  switch (decoded.type) {
    case 'npub':
      return <Navigate to={`/publisher/${nip19.npubEncode(decoded.data)}`} replace />;
    case 'nprofile':
      return <Navigate to={`/publisher/${npubFor(decoded.data.pubkey)}`} replace />;
    case 'nevent':
      return <NeventRedirect id={decoded.data.id} />;
    case 'naddr':
      return (
        <Frame title="This link is not a package">
          npack packages are regular kind:9900 events addressed by whenever they were published,
          so there is no stable naddr for a package. Use the publisher page instead.
        </Frame>
      );
    default:
      return (
        <Frame title="This link is not a package">
          The identifier is not an npub, nprofile, nevent or naddr the catalogue understands.
        </Frame>
      );
  }
}
