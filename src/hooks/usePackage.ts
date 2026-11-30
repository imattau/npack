import { useMemo } from 'react';
import { useNostr } from '@nostrify/react';
import { useQuery } from '@tanstack/react-query';

import { useCatalogue } from '@/hooks/useCatalogue';
import { findPackage } from '@/lib/npack/catalogue';
import { demoCatalogue } from '@/lib/npack/demo';
import { fetchArtifact, fetchPublisherCatalogue } from '@/lib/npack/fetch';
import type { ArtifactInfo, NpackPackage, NpackRelease } from '@/lib/npack/types';

/**
 * One package, from the shared catalogue where possible and from a
 * publisher-scoped relay query otherwise (so a deep link works while the full
 * catalogue is still downloading, and for packages a cached catalogue lacks).
 */
export function usePackage(publisher: string | undefined, name: string | undefined) {
  const { nostr } = useNostr();
  const { catalogue, demo, isLoading: catalogueLoading } = useCatalogue();

  const fromCatalogue = useMemo(
    () => (publisher && name ? findPackage(catalogue, publisher, name) : undefined),
    [catalogue, publisher, name],
  );

  const targeted = useQuery({
    queryKey: ['npack', 'publisher', demo ? 'demo' : publisher ?? '', demo ? 'demo' : 'live'],
    queryFn: async () =>
      demo ? demoCatalogue() : fetchPublisherCatalogue(nostr, publisher!),
    enabled: !!publisher && !demo && !fromCatalogue,
    staleTime: 5 * 60 * 1000,
    refetchOnWindowFocus: false,
    retry: 1,
  });

  const fromTargeted = useMemo(() => {
    if (!publisher || !name || !targeted.data) return undefined;
    return findPackage(targeted.data, publisher, name);
  }, [targeted.data, publisher, name]);

  const item = fromCatalogue ?? fromTargeted;

  return {
    package: item as NpackPackage | undefined,
    catalogue,
    demo,
    isLoading: !item && (catalogueLoading || targeted.isLoading),
    error: (targeted.error as Error | null) ?? null,
  };
}

/** The signed NIP-94 artifact event behind a release, for download links. */
export function useArtifact(release: NpackRelease | undefined, demo: boolean) {
  const { nostr } = useNostr();

  return useQuery<ArtifactInfo | null>({
    queryKey: ['npack', 'artifact', release?.artifactId ?? '', release?.pubkey ?? ''],
    queryFn: async () => (release ? fetchArtifact(nostr, release) : null),
    enabled: !!release && !demo,
    staleTime: 10 * 60 * 1000,
    refetchOnWindowFocus: false,
    retry: 1,
  });
}
