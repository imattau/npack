import { useQuery } from '@tanstack/react-query';

import { parseNip05 } from '@/lib/format';

const CORS_PROXY = 'https://proxy.shakespeare.diy/?url=';

export type Nip05Status = 'none' | 'checking' | 'verified' | 'claimed' | 'unavailable';

export interface Nip05Result {
  status: Nip05Status;
  /** The NIP-05 identifier, e.g. `lostcause@3nostr.com`. */
  identifier?: string;
  /** The verified display name, present only when the domain confirms the key. */
  name?: string;
  domain?: string;
}

interface NostrJson {
  names?: Record<string, string>;
}

async function fetchNostrJson(url: string): Promise<NostrJson> {
  const response = await fetch(url, {
    signal: AbortSignal.timeout(8000),
    redirect: 'error',
    credentials: 'omit',
    headers: { Accept: 'application/json' },
  });
  if (!response.ok) throw new Error(`NIP-05 lookup failed (${response.status})`);
  const json: unknown = await response.json();
  if (!json || typeof json !== 'object' || !('names' in json)) {
    throw new Error('NIP-05 document has no names');
  }
  return json as NostrJson;
}

/**
 * Verifies a profile's `nip05` field against the domain it names. A name is a
 * display aid only; the pubkey is still the identity. Failure to reach a
 * domain is reported as `unavailable`, never as a verification.
 */
export function useNip05(pubkey: string | undefined, nip05: string | undefined): Nip05Result {
  const parts = parseNip05(nip05);

  const query = useQuery({
    queryKey: ['npack', 'nip05', pubkey ?? '', parts?.domain ?? '', parts?.name ?? ''],
    enabled: !!pubkey && !!parts,
    staleTime: 6 * 60 * 60 * 1000,
    retry: 1,
    refetchOnWindowFocus: false,
    queryFn: async (): Promise<boolean> => {
      if (!pubkey || !parts) return false;
      const url = `https://${parts.domain}/.well-known/nostr.json?name=${encodeURIComponent(parts.name)}`;
      let document: NostrJson;
      try {
        document = await fetchNostrJson(url);
      } catch {
        // Many domains do not send CORS headers; the proxy fetches the same
        // document without changing what is being verified. A failed proxy
        // lookup is reported as "unavailable", never as verified.
        document = await fetchNostrJson(`${CORS_PROXY}${encodeURIComponent(url)}`);
      }
      const expected = document.names?.[parts.name];
      return typeof expected === 'string' && expected.toLowerCase() === pubkey.toLowerCase();
    },
  });

  if (!pubkey || !parts) {
    return { status: 'none', identifier: undefined };
  }

  const identifier = nip05?.trim();

  if (query.isPending) {
    return { status: 'checking', identifier, domain: parts.domain, name: parts.name };
  }

  if (query.data === true) {
    return { status: 'verified', identifier, domain: parts.domain, name: parts.name };
  }

  return {
    status: query.isError ? 'unavailable' : 'claimed',
    identifier,
    domain: parts.domain,
    name: parts.name,
  };
}
