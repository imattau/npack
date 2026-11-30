/** Turns signed npack release events into the catalogue the store shows. */

import { nip19 } from 'nostr-tools';

import type {
  Catalogue,
  Dependency,
  NpackPackage,
  NpackRelease,
  Platform,
  Revocation,
} from './types';
import { compareVersions } from './semver';

export const UNCATEGORISED = '__uncategorised__';

export type SortMode = 'recent' | 'name' | 'published';
export type KindFilter = 'all' | 'installable' | 'metadata';

export interface BrowseFilters {
  query: string;
  category: string | null;
  os: string | null;
  arch: string | null;
  kind: KindFilter;
  sort: SortMode;
  onlyTrusted: boolean;
  includeRevoked: boolean;
}

export const DEFAULT_FILTERS: BrowseFilters = {
  query: '',
  category: null,
  os: null,
  arch: null,
  kind: 'all',
  sort: 'recent',
  onlyTrusted: false,
  includeRevoked: false,
};

/** Keeps the newest event per publisher, name, version, os and arch. */
export function newestPerRelease(releases: NpackRelease[]): NpackRelease[] {
  const order: string[] = [];
  const newest = new Map<string, NpackRelease>();
  for (const release of releases) {
    const key = [release.pubkey, release.name, release.version, release.os, release.arch].join('\u0000');
    const existing = newest.get(key);
    if (!existing) {
      newest.set(key, release);
      order.push(key);
      continue;
    }
    if (
      release.createdAt > existing.createdAt ||
      (release.createdAt === existing.createdAt && release.id > existing.id)
    ) {
      newest.set(key, release);
    }
  }
  return order.map((key) => newest.get(key)!).filter(Boolean);
}

function listingScore(release: NpackRelease): number {
  const listing = release.listing;
  return (
    (listing.icon ? 16 : 0) +
    (listing.description ? 8 : 0) +
    (listing.summary ? 4 : 0) +
    listing.screenshots.length +
    (listing.releaseNotes ? 2 : 0)
  );
}

/** The event to feature for a version: the richest listing, then the newest. */
function representative(releases: NpackRelease[]): NpackRelease {
  return [...releases].sort(
    (a, b) => listingScore(b) - listingScore(a) || b.createdAt - a.createdAt,
  )[0];
}

function platformKey(platform: Platform): string {
  return `${platform.os}\u0000${platform.arch}`;
}

function uniquePlatforms(releases: NpackRelease[]): Platform[] {
  const seen = new Set<string>();
  const platforms: Platform[] = [];
  for (const release of releases) {
    const platform = { os: release.os, arch: release.arch };
    const key = platformKey(platform);
    if (seen.has(key)) continue;
    seen.add(key);
    platforms.push(platform);
  }
  return platforms;
}

function buildSearchText(packageName: string, publisher: string, release: NpackRelease): string {
  let npub = '';
  try {
    npub = nip19.npubEncode(publisher);
  } catch {
    npub = '';
  }
  return [
    packageName,
    publisher,
    npub,
    release.listing.summary ?? '',
    release.listing.description ?? '',
    release.listing.license ?? '',
    release.listing.categories.join(' '),
    release.kind,
  ]
    .join(' ')
    .toLowerCase();
}

function groupPackages(releases: NpackRelease[]): NpackPackage[] {
  const groups = new Map<string, NpackRelease[]>();
  for (const release of releases) {
    const key = `${release.pubkey}\u0000${release.name}`;
    const group = groups.get(key);
    if (group) {
      group.push(release);
    } else {
      groups.set(key, [release]);
    }
  }

  const packages: NpackPackage[] = [];
  for (const group of groups.values()) {
    const versions = [...group].sort(
      (a, b) => compareVersions(b.version, a.version) || b.createdAt - a.createdAt,
    );
    const newestVersion = versions[0].version;
    const atNewestVersion = versions.filter((release) => release.version === newestVersion);

    // A revoked release is not installable, so the catalogue leads with the
    // newest version that is still trusted. If everything is revoked, show
    // the newest version with a warning instead of hiding the package.
    const newestLive = versions.find((release) => !release.revokedReason);
    const latestVersion = newestLive?.version ?? newestVersion;
    const latestArtifacts = versions.filter((release) => release.version === latestVersion);
    const latest = representative(latestArtifacts);
    const liveArtifacts = latestArtifacts.filter((release) => !release.revokedReason);

    const updatedAt = Math.max(...group.map((release) => release.createdAt));
    const firstPublishedAt = Math.min(...group.map((release) => release.createdAt));

    packages.push({
      publisher: latest.pubkey,
      name: latest.name,
      latest,
      latestArtifacts,
      versions,
      platforms: uniquePlatforms(liveArtifacts.length > 0 ? liveArtifacts : atNewestVersion),
      revoked: liveArtifacts.length === 0,
      updatedAt,
      firstPublishedAt,
      releaseCount: versions.length,
      searchText: buildSearchText(latest.name, latest.pubkey, latest),
    });
  }

  return packages;
}

/** Applies revocation events to release events, then groups them by package. */
export function buildCatalogue(
  releases: NpackRelease[],
  revocations: Revocation[],
  fetchedAt: number,
  demo = false,
): Catalogue {
  const newest = newestPerRelease(releases);
  const revocationByRelease = new Map<string, Revocation>();
  for (const revocation of revocations) {
    const key = `${revocation.pubkey}\u0000${revocation.releaseId}`;
    const existing = revocationByRelease.get(key);
    if (!existing || revocation.createdAt > existing.createdAt) {
      revocationByRelease.set(key, revocation);
    }
  }

  const annotated = newest.map((release): NpackRelease => {
    const revocation = revocationByRelease.get(`${release.pubkey}\u0000${release.id}`);
    return revocation ? { ...release, revokedReason: revocation.reason } : release;
  });

  const packages = groupPackages(annotated).sort(
    (a, b) => b.updatedAt - a.updatedAt || a.name.localeCompare(b.name),
  );

  return { packages, releases: annotated, revocations, fetchedAt, demo };
}

/** Whether any of a package's latest artifacts would run on this os/arch. */
export function matchesPlatform(
  item: NpackPackage,
  os: string | null,
  arch: string | null,
): boolean {
  if (!os && !arch) return true;
  return item.platforms.some(
    (platform) =>
      (!os || platform.os === 'any' || platform.os === os) &&
      (!arch || platform.arch === 'any' || platform.arch === arch),
  );
}

function matchesQuery(
  item: NpackPackage,
  query: string,
  publisherName: string | undefined,
): boolean {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return true;
  const haystack = publisherName
    ? `${item.searchText} ${publisherName.toLowerCase()}`
    : item.searchText;
  return tokens.every((token) => haystack.includes(token));
}

function isInstallableKind(kind: string): boolean {
  return kind === 'package';
}

export function applyFilters(
  packages: NpackPackage[],
  filters: BrowseFilters,
  trustedPublishers: string[],
  publisherNameFor?: (pubkey: string) => string,
): NpackPackage[] {
  const trusted = new Set(trustedPublishers.map((value) => value.toLowerCase()));
  const filtered = packages.filter((item) => {
    if (item.revoked && !filters.includeRevoked) return false;
    if (filters.onlyTrusted && !trusted.has(item.publisher.toLowerCase())) return false;
    if (!matchesQuery(item, filters.query, publisherNameFor?.(item.publisher))) return false;
    if (!matchesPlatform(item, filters.os, filters.arch)) return false;
    if (
      filters.kind === 'installable' &&
      !item.latestArtifacts.some((release) => isInstallableKind(release.kind))
    ) {
      return false;
    }
    if (
      filters.kind === 'metadata' &&
      !item.latestArtifacts.some((release) => !isInstallableKind(release.kind))
    ) {
      return false;
    }
    if (filters.category === UNCATEGORISED) {
      return item.latest.listing.categories.length === 0;
    }
    if (
      filters.category &&
      !item.latest.listing.categories.some(
        (category) => category.toLowerCase() === filters.category!.toLowerCase(),
      )
    ) {
      return false;
    }
    return true;
  });

  return sortPackages(filtered, filters.sort);
}

export function sortPackages(packages: NpackPackage[], sort: SortMode): NpackPackage[] {
  const sorted = [...packages];
  switch (sort) {
    case 'name':
      return sorted.sort(
        (a, b) =>
          a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }) ||
          a.publisher.localeCompare(b.publisher),
      );
    case 'published':
      return sorted.sort((a, b) => b.firstPublishedAt - a.firstPublishedAt);
    case 'recent':
    default:
      return sorted.sort((a, b) => b.updatedAt - a.updatedAt || a.name.localeCompare(b.name));
  }
}

export interface CategoryCount {
  /** Display spelling, chosen deterministically from spelling variants. */
  name: string;
  count: number;
}

/**
 * Category counts with spelling variants merged ("Development" and
 * "development" are one category), matching how `npack categories` merges
 * them. The most common spelling wins; ties prefer the capitalised one.
 */
export function categoryCounts(packages: NpackPackage[]): CategoryCount[] {
  const variants = new Map<string, Map<string, number>>();
  for (const item of packages) {
    if (item.revoked) continue;
    for (const category of item.latest.listing.categories) {
      const key = category.toLowerCase();
      const spellings = variants.get(key) ?? new Map<string, number>();
      spellings.set(category, (spellings.get(category) ?? 0) + 1);
      variants.set(key, spellings);
    }
  }

  const counts: CategoryCount[] = [];
  for (const spellings of variants.values()) {
    const ranked = [...spellings.entries()].sort((a, b) => {
      if (b[1] !== a[1]) return b[1] - a[1];
      const aCapitalised = a[0][0] === a[0][0]?.toUpperCase();
      const bCapitalised = b[0][0] === b[0][0]?.toUpperCase();
      if (aCapitalised !== bCapitalised) return aCapitalised ? -1 : 1;
      return a[0].localeCompare(b[0]);
    });
    const [name] = ranked[0];
    counts.push({ name, count: ranked.reduce((total, [, count]) => total + count, 0) });
  }

  return counts.sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
}

export function platformCounts(packages: NpackPackage[]): {
  os: CategoryCount[];
  arch: CategoryCount[];
} {
  const os = new Map<string, number>();
  const arch = new Map<string, number>();
  for (const item of packages) {
    if (item.revoked) continue;
    for (const platform of item.platforms) {
      os.set(platform.os, (os.get(platform.os) ?? 0) + 1);
      arch.set(platform.arch, (arch.get(platform.arch) ?? 0) + 1);
    }
  }
  const ranked = (counts: Map<string, number>) =>
    [...counts.entries()]
      .map(([name, count]) => ({ name, count }))
      .sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
  return { os: ranked(os), arch: ranked(arch) };
}

export interface CatalogueStats {
  packages: number;
  publishers: number;
  releases: number;
  categories: number;
}

export function catalogueStats(catalogue: Catalogue): CatalogueStats {
  const live = catalogue.packages.filter((item) => !item.revoked);
  return {
    packages: live.length,
    publishers: new Set(live.map((item) => item.publisher)).size,
    releases: catalogue.releases.filter((release) => !release.revokedReason).length,
    categories: categoryCounts(live).length,
  };
}

export function findPackage(
  catalogue: Catalogue | undefined,
  publisher: string,
  name: string,
): NpackPackage | undefined {
  return catalogue?.packages.find(
    (item) =>
      item.publisher.toLowerCase() === publisher.toLowerCase() && item.name === name,
  );
}

export function packagesByPublisher(
  catalogue: Catalogue | undefined,
  publisher: string,
): NpackPackage[] {
  return (
    catalogue?.packages.filter(
      (item) => item.publisher.toLowerCase() === publisher.toLowerCase(),
    ) ?? []
  );
}

export function dependencyLabel(dependency: Dependency): string {
  const subject = dependency.publisher
    ? `${dependency.publisher}/${dependency.name}`
    : dependency.name;
  return `${subject} ${dependency.requirement}`;
}
