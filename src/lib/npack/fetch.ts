/**
 * Relay access for the catalogue.
 *
 * Relays cap how many events one request may return, so broad queries are
 * paged with `until`, oldest page last — the same approach as npack's
 * `fetch_events_paged`. Every event from a relay has already had its id and
 * signature checked by the connection pool.
 */

import type { NostrEvent, NostrFilter } from '@nostrify/nostrify';

import { buildCatalogue } from './catalogue';
import { loadCachedCatalogue } from './cache';
import {
  ARTIFACT_KIND,
  RELEASE_KIND,
  REVOCATION_KIND,
  artifactMatchesRelease,
  parseArtifact,
  parseRelease,
  parseRevocation,
} from './parse';
import type { ArtifactInfo, Catalogue, NpackRelease, Revocation } from './types';

export interface Queryable {
  query(filters: NostrFilter[], opts?: { signal?: AbortSignal }): Promise<NostrEvent[]>;
}

const PAGE_LIMIT = 500;
const QUERY_TIMEOUT_MS = 15_000;
const RELEASE_MAX_PAGES = 6;
const REVOCATION_MAX_PAGES = 2;

async function fetchPaged(
  nostr: Queryable,
  kind: number,
  maxPages: number,
): Promise<NostrEvent[]> {
  const seen = new Map<string, NostrEvent>();
  let until: number | undefined;

  for (let page = 0; page < maxPages; page += 1) {
    const filter: NostrFilter = { kinds: [kind], limit: PAGE_LIMIT };
    if (until !== undefined) filter.until = until;

    const batch = await nostr.query([filter], { signal: AbortSignal.timeout(QUERY_TIMEOUT_MS) });
    let added = 0;
    let oldest = Number.POSITIVE_INFINITY;

    for (const event of batch) {
      if (event.kind !== kind) continue;
      oldest = Math.min(oldest, event.created_at);
      if (!seen.has(event.id)) {
        seen.set(event.id, event);
        added += 1;
      }
    }

    // A short page is the end. A full page of duplicates means the relays
    // have stopped making progress; asking again would loop forever.
    if (batch.length < PAGE_LIMIT || added === 0) break;
    if (!Number.isFinite(oldest)) break;

    const next = oldest - 1;
    if (until !== undefined && next >= until) break;
    until = next;
  }

  return [...seen.values()];
}

/** Downloads the whole release + revocation catalogue from the configured relays. */
export async function fetchCatalogue(nostr: Queryable): Promise<Catalogue> {
  const [releaseEvents, revocationEvents] = await Promise.all([
    fetchPaged(nostr, RELEASE_KIND, RELEASE_MAX_PAGES),
    fetchPaged(nostr, REVOCATION_KIND, REVOCATION_MAX_PAGES).catch((): NostrEvent[] => []),
  ]);

  const releases = releaseEvents
    .map(parseRelease)
    .filter((release): release is NpackRelease => release !== null);
  const revocations = revocationEvents
    .map(parseRevocation)
    .filter((revocation): revocation is Revocation => revocation !== null);

  // Relays answer with only what they hold right now, and a slow relay or a
  // short page can make software disappear from the catalogue. Merge with what
  // was already discovered (keyed by event id), exactly as `npack refresh`
  // merges its new download into the durable local catalogue.
  const cached = loadCachedCatalogue();
  const mergedReleases = new Map<string, NpackRelease>();
  for (const release of cached?.releases ?? []) mergedReleases.set(release.id, release);
  for (const release of releases) mergedReleases.set(release.id, release);

  const mergedRevocations = new Map<string, Revocation>();
  for (const revocation of cached?.revocations ?? []) mergedRevocations.set(revocation.id, revocation);
  for (const revocation of revocations) mergedRevocations.set(revocation.id, revocation);

  return buildCatalogue(
    [...mergedReleases.values()],
    [...mergedRevocations.values()],
    Math.floor(Date.now() / 1000),
  );
}

/** A single publisher's releases, for a deep link before the catalogue arrives. */
export async function fetchPublisherCatalogue(
  nostr: Queryable,
  publisher: string,
): Promise<Catalogue> {
  const [releaseEvents, revocationEvents] = await Promise.all([
    nostr.query([{ kinds: [RELEASE_KIND], authors: [publisher], limit: 500 }], {
      signal: AbortSignal.timeout(QUERY_TIMEOUT_MS),
    }),
    nostr
      .query([{ kinds: [REVOCATION_KIND], authors: [publisher], limit: 200 }], {
        signal: AbortSignal.timeout(QUERY_TIMEOUT_MS),
      })
      .catch((): NostrEvent[] => []),
  ]);

  const releases = releaseEvents
    .map(parseRelease)
    .filter((release): release is NpackRelease => release !== null);
  const revocations = revocationEvents
    .map(parseRevocation)
    .filter((revocation): revocation is Revocation => revocation !== null);

  const cached = loadCachedCatalogue();
  const mergedReleases = new Map<string, NpackRelease>();
  for (const release of cached?.releases ?? []) {
    if (release.pubkey === publisher) mergedReleases.set(release.id, release);
  }
  for (const release of releases) mergedReleases.set(release.id, release);

  const mergedRevocations = new Map<string, Revocation>();
  for (const revocation of cached?.revocations ?? []) {
    if (revocation.pubkey === publisher) mergedRevocations.set(revocation.id, revocation);
  }
  for (const revocation of revocations) mergedRevocations.set(revocation.id, revocation);

  return buildCatalogue(
    [...mergedReleases.values()],
    [...mergedRevocations.values()],
    Math.floor(Date.now() / 1000),
  );
}

/** Fetches and validates one release's NIP-94 artifact event. */
export async function fetchArtifact(
  nostr: Queryable,
  release: NpackRelease,
): Promise<ArtifactInfo | null> {
  const events = await nostr.query(
    [{ kinds: [ARTIFACT_KIND], ids: [release.artifactId], authors: [release.pubkey] }],
    { signal: AbortSignal.timeout(QUERY_TIMEOUT_MS) },
  );

  for (const event of events) {
    const artifact = parseArtifact(event);
    if (artifact && artifactMatchesRelease(artifact, release)) return artifact;
  }
  return null;
}
