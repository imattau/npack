import { describe, expect, it } from 'vitest';
import type { NostrEvent } from '@nostrify/nostrify';

import {
  UNCATEGORISED,
  applyFilters,
  buildCatalogue,
  categoryCounts,
  catalogueStats,
  DEFAULT_FILTERS,
  type BrowseFilters,
} from './catalogue';
import { parseRelease } from './parse';
import type { NpackPackage, NpackRelease, Revocation } from './types';

const PUBKEY = 'a'.repeat(64);
const SHA = 'c'.repeat(64);
const ARTIFACT_ID = 'd'.repeat(64);

function event(
  version: string,
  createdAt: number,
  options: {
    name?: string;
    id?: string;
    os?: string;
    arch?: string;
    categories?: string[];
    revoked?: string;
  } = {},
): NostrEvent {
  return {
    id: options.id ?? `${createdAt}`.padStart(64, '0'),
    pubkey: PUBKEY,
    kind: 9900,
    created_at: createdAt,
    content: '',
    sig: '0'.repeat(128),
    tags: [
      ['d', `${options.name ?? 'myapp'}/${version}/${options.arch ?? 'x86_64'}`],
      ['v', '1'],
      ['name', options.name ?? 'myapp'],
      ['version', version],
      ['os', options.os ?? 'linux'],
      ['arch', options.arch ?? 'x86_64'],
      ['format', 'npk'],
      ['x', SHA],
      ['artifact', ARTIFACT_ID],
      ['summary', `Version ${version}`],
      ...(options.categories ?? ['Utility']).map((category) => ['category', category]),
    ],
  };
}

function release(
  version: string,
  createdAt: number,
  options: { name?: string; os?: string; arch?: string; categories?: string[] } = {},
): NpackRelease {
  const parsed = parseRelease(event(version, createdAt, options));
  if (!parsed) throw new Error('fixture did not parse');
  return parsed;
}

function revocation(releaseToRevoke: NpackRelease): Revocation {
  return {
    id: 'e'.repeat(64),
    pubkey: PUBKEY,
    createdAt: releaseToRevoke.createdAt + 10,
    releaseId: releaseToRevoke.id,
    name: releaseToRevoke.name,
    version: releaseToRevoke.version,
    sha256: releaseToRevoke.sha256,
    reason: 'broken',
  };
}

function packageFrom(releases: NpackRelease[]): NpackPackage {
  const catalogue = buildCatalogue(releases, [], 1);
  return catalogue.packages[0];
}

const filter = (overrides: Partial<BrowseFilters>): BrowseFilters => ({
  ...DEFAULT_FILTERS,
  ...overrides,
});

describe('buildCatalogue', () => {
  it('keeps the newest event per release coordinate', () => {
    const older = { ...release('1.0.0', 100), id: '1'.repeat(64) };
    const newer = { ...release('1.0.0', 200), id: '2'.repeat(64) };
    const item = packageFrom([older, newer]);
    expect(item.versions).toHaveLength(1);
    expect(item.versions[0].createdAt).toBe(200);
  });

  it('leads with the newest non-revoked version', () => {
    const live = release('1.0.0', 100);
    const revoked = release('2.0.0', 200);
    // Without the revocation, 2.0.0 is latest.
    expect(packageFrom([live, revoked]).latest.version).toBe('2.0.0');

    const catalogue = buildCatalogue([live, revoked], [revocation(revoked)], 1);
    expect(catalogue.packages[0].latest.version).toBe('1.0.0');
    expect(catalogue.packages[0].revoked).toBe(false);
    expect(catalogue.packages[0].versions.some((version) => version.revokedReason)).toBe(true);
  });

  it('marks a package revoked when every release is revoked', () => {
    const revoked = release('1.0.0', 100);
    const catalogue = buildCatalogue([revoked], [revocation(revoked)], 1);
    expect(catalogue.packages[0].revoked).toBe(true);
    expect(catalogue.packages[0].latest.revokedReason).toBe('broken');
    expect(catalogueStats(catalogue).packages).toBe(0);
  });

  it('treats an "any" platform as a wildcard', () => {
    const item = packageFrom([release('1.0.0', 100, { os: 'any', arch: 'any' })]);
    expect(applyFilters([item], filter({ os: 'linux' }), [])).toHaveLength(1);
    expect(applyFilters([item], filter({ arch: 'aarch64' }), [])).toHaveLength(1);
  });
});

describe('applyFilters', () => {
  const utility = release('1.0.0', 100, {
    name: 'utility-app',
    categories: ['Utility'],
  });
  const games = release('2.0.0', 200, {
    name: 'game-app',
    categories: ['Games'],
    arch: 'aarch64',
  });

  it('searches names, summaries and categories', () => {
    const packages = buildCatalogue([utility, games], [], 1).packages;
    expect(applyFilters(packages, filter({ query: 'utility' }), [])).toHaveLength(1);
    expect(applyFilters(packages, filter({ query: 'version 2' }), [])).toHaveLength(1);
    expect(applyFilters(packages, filter({ query: 'game-app' }), [])).toHaveLength(1);
  });

  it('includes publisher display names in the search when provided', () => {
    const packages = buildCatalogue([utility], [], 1).packages;
    expect(
      applyFilters(packages, filter({ query: 'northfield' }), [], () => 'Northfield Software'),
    ).toHaveLength(1);
  });

  it('filters by category and records uncategorised packages', () => {
    const bare = release('3.0.0', 300, { name: 'bare-app', categories: [] });
    const packages = buildCatalogue([utility, bare], [], 1).packages;
    expect(
      applyFilters(packages, filter({ category: 'Utility' }), []).map((item) => item.name),
    ).toEqual(['utility-app']);
    const none = applyFilters(packages, filter({ category: UNCATEGORISED }), []);
    expect(none).toHaveLength(1);
    expect(none[0].latest.version).toBe('3.0.0');
  });

  it('filters by publisher trust and hides revoked packages by default', () => {
    const live = release('1.0.0', 100);
    const revoked = release('2.0.0', 200);
    const catalogue = buildCatalogue([live, revoked], [revocation(revoked)], 1);
    expect(applyFilters(catalogue.packages, filter({}), [])).toHaveLength(1);
    expect(applyFilters(catalogue.packages, filter({ onlyTrusted: true }), [PUBKEY])).toHaveLength(
      1,
    );
    expect(applyFilters(catalogue.packages, filter({ onlyTrusted: true }), [])).toHaveLength(0);
  });
});

describe('categoryCounts', () => {
  it('merges spelling variants and prefers the capitalised spelling on a tie', () => {
    const first = release('1.0.0', 100, {
      name: 'dev-one',
      categories: ['Development'],
    });
    const second = release('1.0.0', 200, {
      name: 'dev-two',
      categories: ['development'],
      arch: 'aarch64',
    });
    const packages = buildCatalogue([first, second], [], 1).packages;
    expect(categoryCounts(packages)).toEqual([{ name: 'Development', count: 2 }]);
  });
});
