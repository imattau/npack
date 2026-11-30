/** Local cache of the last catalogue download, so a visit starts instantly. */

import type { Catalogue, NpackPackage } from './types';

const STORAGE_KEY = 'npack-store:catalogue:v1';
/** A cached catalogue older than this is ignored entirely. */
export const CACHE_MAX_AGE_SECONDS = 7 * 24 * 60 * 60;
export const CACHE_FRESH_SECONDS = 5 * 60;

interface StoredCatalogue {
  version: 1;
  savedAt: number;
  fetchedAt: number;
  packages: NpackPackage[];
  revocations: Catalogue['revocations'];
}

function safeParse(value: string): StoredCatalogue | null {
  try {
    const parsed = JSON.parse(value) as Partial<StoredCatalogue>;
    if (
      parsed.version !== 1 ||
      typeof parsed.savedAt !== 'number' ||
      typeof parsed.fetchedAt !== 'number' ||
      !Array.isArray(parsed.packages) ||
      !Array.isArray(parsed.revocations)
    ) {
      return null;
    }
    return parsed as StoredCatalogue;
  } catch {
    return null;
  }
}

export function loadCachedCatalogue(): Catalogue | undefined {
  if (typeof window === 'undefined') return undefined;
  let raw: string | null = null;
  try {
    raw = window.localStorage.getItem(STORAGE_KEY);
  } catch {
    return undefined;
  }
  if (!raw) return undefined;

  const stored = safeParse(raw);
  if (!stored) return undefined;
  const age = Math.floor(Date.now() / 1000) - stored.savedAt;
  if (age > CACHE_MAX_AGE_SECONDS) return undefined;

  const releases = new Map<string, NpackPackage['versions'][number]>();
  for (const item of stored.packages) {
    for (const release of item.versions) releases.set(release.id, release);
  }

  return {
    packages: stored.packages,
    releases: [...releases.values()],
    revocations: stored.revocations,
    fetchedAt: stored.fetchedAt,
  };
}

export function saveCachedCatalogue(catalogue: Catalogue): void {
  if (typeof window === 'undefined' || catalogue.demo) return;
  const record: StoredCatalogue = {
    version: 1,
    savedAt: catalogue.fetchedAt,
    fetchedAt: catalogue.fetchedAt,
    packages: catalogue.packages,
    revocations: catalogue.revocations,
  };
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(record));
  } catch (error) {
    // Quota exceeded is not an error the person browsing can do anything
    // about, and the live data is still in memory.
    console.warn('Could not cache the npack catalogue:', error);
    try {
      window.localStorage.removeItem(STORAGE_KEY);
    } catch {
      // ignore
    }
  }
}

export function clearCachedCatalogue(): void {
  try {
    window.localStorage.removeItem(STORAGE_KEY);
  } catch {
    // ignore
  }
}
