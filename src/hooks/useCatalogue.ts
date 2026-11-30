import { useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { useNostr } from '@nostrify/react';
import { useQuery } from '@tanstack/react-query';

import { useAppContext } from '@/hooks/useAppContext';
import { CACHE_FRESH_SECONDS, loadCachedCatalogue, saveCachedCatalogue } from '@/lib/npack/cache';
import { demoCatalogue } from '@/lib/npack/demo';
import { isDemoMode, subscribeDemo } from '@/lib/npack/demoMode';
import { fetchCatalogue } from '@/lib/npack/fetch';
import type { Catalogue } from '@/lib/npack/types';

export function useDemoMode(): boolean {
  return useSyncExternalStore(subscribeDemo, isDemoMode, () => false);
}

/**
 * The catalogue shared by every page.
 *
 * A cached download renders immediately; TanStack Query refetches in the
 * background when it is older than five minutes. Relays are the app's read
 * relays (the person's NIP-65 list when signed in), never a hard-coded list
 * belonging to the store.
 */
export function useCatalogue() {
  const { nostr } = useNostr();
  const { config } = useAppContext();
  const demo = useDemoMode();
  const [cached] = useState<Catalogue | undefined>(() => (demo ? undefined : loadCachedCatalogue()));

  const relays = useMemo(
    () => config.relayMetadata.relays.filter((relay) => relay.read).map((relay) => relay.url),
    [config.relayMetadata.relays],
  );
  const relayKey = useMemo(() => [...relays].sort().join('|'), [relays]);

  const query = useQuery<Catalogue>({
    queryKey: ['npack', 'catalogue', demo ? 'demo' : 'live', demo ? 'demo' : relayKey],
    queryFn: async () => (demo ? demoCatalogue() : fetchCatalogue(nostr)),
    initialData: demo ? demoCatalogue() : cached,
    initialDataUpdatedAt: demo
      ? Date.now()
      : cached
        ? cached.fetchedAt * 1000
        : undefined,
    staleTime: demo ? Number.POSITIVE_INFINITY : CACHE_FRESH_SECONDS * 1000,
    gcTime: Number.POSITIVE_INFINITY,
    refetchOnMount: demo ? false : true,
    refetchOnWindowFocus: false,
    retry: 1,
  });

  useEffect(() => {
    if (query.data && !demo) saveCachedCatalogue(query.data);
  }, [query.data, demo]);

  const catalogue = query.data;
  const fetchedAt = catalogue?.fetchedAt ?? 0;
  const isStale = !demo && !!fetchedAt && Date.now() / 1000 - fetchedAt > CACHE_FRESH_SECONDS;

  return {
    catalogue,
    demo,
    relays,
    /** True while the first download (with no cache to show) is running. */
    isLoading: query.isLoading,
    /** True while any download is running, including a background refresh. */
    isRefreshing: query.isFetching,
    error: query.error as Error | null,
    refresh: query.refetch,
    fetchedAt,
    isStale,
  };
}
