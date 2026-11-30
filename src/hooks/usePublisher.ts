import { nip19 } from 'nostr-tools';
import { parseProfile, type ProfileMetadata } from '@/lib/profile';
import { useNostr } from '@nostrify/react';
import { useQuery } from '@tanstack/react-query';

import { useDemoMode } from '@/hooks/useCatalogue';
import { useNip05, type Nip05Result } from '@/hooks/useNip05';
import { isHttpUrl } from '@/lib/npack/parse';
import { DEMO_PUBLISHER_NAMES } from '@/lib/npack/demo';
import { shortenNpub } from '@/lib/format';

export interface Publisher {
  pubkey: string;
  npub: string;
  metadata?: ProfileMetadata;
  /** The name to show: verified NIP-05, then profile name, then a short npub. */
  displayName: string;
  /** True when the displayed name is confirmed by its domain. */
  verified: boolean;
  nip05: Nip05Result;
  picture?: string;
  about?: string;
  website?: string;
  isDemo: boolean;
  isLoading: boolean;
}

function sanitiseWebsite(value: string | undefined): string | undefined {
  return isHttpUrl(value) ? value : undefined;
}

export function usePublisher(pubkey: string | undefined): Publisher {
  const { nostr } = useNostr();
  const demo = useDemoMode();
  const npub = pubkey ? nip19.npubEncode(pubkey) : '';

  const author = useQuery({
    queryKey: ['npack', 'profile', demo ? 'demo' : pubkey ?? ''],
    enabled: !!pubkey && !demo,
    staleTime: 5 * 60 * 1000,
    refetchOnWindowFocus: false,
    retry: 1,
    queryFn: async (): Promise<{ metadata?: ProfileMetadata }> => {
      const events = await nostr.query(
        [{ kinds: [0], authors: [pubkey!], limit: 1 }],
        { signal: AbortSignal.timeout(6000) },
      );
      if (!events[0]) return {};
      return { metadata: parseProfile(events[0].content) };
    },
  });

  const metadata = author.data?.metadata;
  const nip05 = useNip05(pubkey, metadata?.nip05);

  const profileName = metadata?.display_name?.trim() || metadata?.name?.trim();
  const demoName = pubkey ? DEMO_PUBLISHER_NAMES[pubkey] : undefined;
  const verifiedName = nip05.status === 'verified' ? nip05.name : undefined;

  const displayName =
    (demo ? demoName : undefined) ??
    verifiedName ??
    profileName ??
    (npub ? shortenNpub(npub) : 'Unknown publisher');

  return {
    pubkey: pubkey ?? '',
    npub,
    metadata,
    displayName,
    verified: nip05.status === 'verified',
    nip05,
    picture: isHttpUrl(metadata?.picture) ? metadata.picture : undefined,
    about: metadata?.about?.trim() || undefined,
    website: sanitiseWebsite(metadata?.website),
    isDemo: demo,
    isLoading: author.isLoading,
  };
}
