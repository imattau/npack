import { type NostrEvent } from '@nostrify/nostrify';
import { useNostr } from '@nostrify/react';
import { useQuery } from '@tanstack/react-query';

import { parseProfile, type ProfileMetadata } from '@/lib/profile';

/**
 * A kind:0 profile, read leniently.
 *
 * Profile metadata is arbitrary JSON from a stranger. A single surprising
 * field (an `nsite://` website, an unusual key) must not hide the name and
 * picture, so fields are read one by one with `parseProfile`.
 */
export function useAuthor(pubkey: string | undefined) {
  const { nostr } = useNostr();

  return useQuery<{ event?: NostrEvent; metadata?: ProfileMetadata }>({
    queryKey: ['nostr', 'author', pubkey ?? ''],
    queryFn: async () => {
      if (!pubkey) {
        return {};
      }

      const [event] = await nostr.query(
        [{ kinds: [0], authors: [pubkey!], limit: 1 }],
        { signal: AbortSignal.timeout(6000) },
      );

      if (!event) {
        throw new Error('No event found');
      }

      return { metadata: parseProfile(event.content), event };
    },
    staleTime: 5 * 60 * 1000, // Keep cached data fresh for 5 minutes
    retry: 2,
  });
}
