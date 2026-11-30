/** Local npack trust list, kept per Nostr account. */

const PREFIX = 'npack-store:trust:v1:';

export function trustStorageKey(pubkey: string | null | undefined): string {
  return `${PREFIX}${pubkey ? pubkey.toLowerCase() : 'anonymous'}`;
}

export function readTrustList(key: string): string[] {
  if (typeof window === 'undefined') return [];
  try {
    const raw = window.localStorage.getItem(key);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return Array.from(
      new Set(
        parsed.filter(
          (value): value is string =>
            typeof value === 'string' && /^[0-9a-f]{64}$/i.test(value.trim()),
        ).map((value) => value.trim().toLowerCase()),
      ),
    );
  } catch {
    return [];
  }
}

export function writeTrustList(key: string, list: string[]): void {
  try {
    window.localStorage.setItem(key, JSON.stringify(list));
  } catch (error) {
    console.warn('Could not save the npack trust list:', error);
  }
}
