import { createContext, useContext, useMemo, type ReactNode } from 'react';
import { nip19 } from 'nostr-tools';
import { parseProfile, type ProfileMetadata } from '@/lib/profile';
import { useNostr } from '@nostrify/react';
import { useQuery } from '@tanstack/react-query';

import { useCatalogue } from '@/hooks/useCatalogue';
import { DEMO_PUBLISHER_NAMES } from '@/lib/npack/demo';
import { shortenNpub } from '@/lib/format';

interface PublisherNamesValue {
  nameFor: (pubkey: string) => string;
  pictureFor: (pubkey: string) => string | undefined;
  known: boolean;
}

const PublisherNamesContext = createContext<PublisherNamesValue | undefined>(undefined);

function fallbackName(pubkey: string): string {
  try {
    return shortenNpub(nip19.npubEncode(pubkey));
  } catch {
    return `${pubkey.slice(0, 10)}…`;
  }
}

/**
 * Resolves publisher display names once for the whole catalogue.
 *
 * Package cards would otherwise each fetch a kind:0 profile. Names shown here
 * are claimed profile names; a package page additionally verifies NIP-05.
 */
export function PublisherNamesProvider({ children }: { children: ReactNode }) {
  const { nostr } = useNostr();
  const { catalogue, demo } = useCatalogue();

  const pubkeys = useMemo(
    () => Array.from(new Set((catalogue?.packages ?? []).map((item) => item.publisher))).sort(),
    [catalogue],
  );

  const profiles = useQuery({
    queryKey: ['npack', 'profiles', demo ? 'demo' : 'live', pubkeys],
    enabled: !demo && pubkeys.length > 0,
    staleTime: 10 * 60 * 1000,
    refetchOnWindowFocus: false,
    retry: 1,
    queryFn: async (): Promise<Record<string, ProfileMetadata>> => {
      const events = await nostr.query(
        [{ kinds: [0], authors: pubkeys.slice(0, 500), limit: 500 }],
        { signal: AbortSignal.timeout(9000) },
      );
      const result: Record<string, ProfileMetadata> = {};
      for (const event of events) {
        result[event.pubkey] = parseProfile(event.content);
      }
      return result;
    },
  });

  const value = useMemo<PublisherNamesValue>(() => {
    const metadata = profiles.data ?? {};
    const names: Record<string, string> = {};

    for (const pubkey of pubkeys) {
      const demoName = demo ? DEMO_PUBLISHER_NAMES[pubkey] : undefined;
      const profile = metadata[pubkey];
      const profileName = profile?.display_name?.trim() || profile?.name?.trim();
      names[pubkey] = demoName ?? profileName ?? fallbackName(pubkey);
    }

    return {
      nameFor: (pubkey) => names[pubkey] ?? fallbackName(pubkey),
      pictureFor: (pubkey) => {
        const picture = metadata[pubkey]?.picture;
        return typeof picture === 'string' && /^https?:\/\//.test(picture) ? picture : undefined;
      },
      known: demo || profiles.isSuccess,
    };
  }, [demo, profiles.data, profiles.isSuccess, pubkeys]);

  return (
    <PublisherNamesContext.Provider value={value}>{children}</PublisherNamesContext.Provider>
  );
}

export function usePublisherNames(): PublisherNamesValue {
  const context = useContext(PublisherNamesContext);
  if (!context) throw new Error('usePublisherNames must be used within PublisherNamesProvider');
  return context;
}
