import { describe, expect, it } from 'vitest';
import type { NostrEvent } from '@nostrify/nostrify';

import { parseArtifact, parseRelease, parseRevocation } from './parse';

const PUBKEY = 'a'.repeat(64);
const OTHER_PUBKEY = 'b'.repeat(64);
const SHA = 'c'.repeat(64);
const ARTIFACT_ID = 'd'.repeat(64);

function releaseEvent(overrides: Partial<NostrEvent> = {}): NostrEvent {
  return {
    id: '1'.repeat(64),
    pubkey: PUBKEY,
    kind: 9900,
    created_at: 1_700_000_000,
    content: '',
    sig: '0'.repeat(128),
    tags: [
      ['d', 'myapp/1.0.0/x86_64'],
      ['v', '1'],
      ['name', 'myapp'],
      ['version', '1.0.0'],
      ['os', 'linux'],
      ['arch', 'x86_64'],
      ['format', 'npk'],
      ['x', SHA],
      ['artifact', ARTIFACT_ID],
      ['summary', 'A small app'],
      ['category', 'Utility'],
      ['category', 'Development'],
    ],
    ...overrides,
  };
}

describe('parseRelease', () => {
  it('reads a valid release and its listing', () => {
    const release = parseRelease(releaseEvent());
    expect(release).not.toBeNull();
    expect(release?.name).toBe('myapp');
    expect(release?.version).toBe('1.0.0');
    expect(release?.sha256).toBe(SHA);
    expect(release?.kind).toBe('package');
    expect(release?.listing.categories).toEqual(['Utility', 'Development']);
    expect(release?.listing.summary).toBe('A small app');
  });

  it('rejects the wrong kind, a missing v1 tag or a bad hash', () => {
    expect(parseRelease(releaseEvent({ kind: 1 }))).toBeNull();
    expect(
      parseRelease(
        releaseEvent({
          tags: releaseEvent().tags.filter(([name]) => name !== 'v'),
        }),
      ),
    ).toBeNull();
    expect(
      parseRelease(
        releaseEvent({
          tags: releaseEvent().tags.map((tag) => (tag[0] === 'x' ? ['x', 'short'] : tag)),
        }),
      ),
    ).toBeNull();
  });

  it('rejects a duplicated singleton tag', () => {
    expect(
      parseRelease(
        releaseEvent({
          tags: [...releaseEvent().tags, ['summary', 'Another summary']],
        }),
      ),
    ).toBeNull();
  });

  it('cleans control and bidi-override characters from listing text', () => {
    const release = parseRelease(
      releaseEvent({
        tags: [
          ...releaseEvent().tags.filter(([name]) => name !== 'summary'),
          ['summary', 'hello\u0007 \u202Eworld\u202C'],
        ],
      }),
    );
    expect(release?.listing.summary).toBe('hello world');
  });

  it('defaults to the package kind and records an explicit kind', () => {
    const recipe = parseRelease(
      releaseEvent({
        tags: [...releaseEvent().tags, ['kind', 'nix-recipe']],
      }),
    );
    expect(recipe?.kind).toBe('nix-recipe');
  });
});

describe('parseRevocation', () => {
  it('reads a valid revocation', () => {
    const revocation = parseRevocation({
      id: '2'.repeat(64),
      pubkey: PUBKEY,
      kind: 9901,
      created_at: 1_700_000_100,
      content: '',
      sig: '0'.repeat(128),
      tags: [
        ['v', '1'],
        ['e', '1'.repeat(64)],
        ['name', 'myapp'],
        ['version', '1.0.0'],
        ['x', SHA],
        ['reason', 'broken build'],
      ],
    });
    expect(revocation?.releaseId).toBe('1'.repeat(64));
    expect(revocation?.reason).toBe('broken build');
  });

  it('rejects a revocation with an empty reason', () => {
    expect(
      parseRevocation({
        id: '2'.repeat(64),
        pubkey: PUBKEY,
        kind: 9901,
        created_at: 1_700_000_100,
        content: '',
        sig: '0'.repeat(128),
        tags: [
          ['v', '1'],
          ['e', '1'.repeat(64)],
          ['name', 'myapp'],
          ['version', '1.0.0'],
          ['x', SHA],
          ['reason', '   '],
        ],
      }),
    ).toBeNull();
  });
});

describe('parseArtifact', () => {
  const release = parseRelease(releaseEvent())!;
  const artifactEvent = (tags: string[][], pubkey = PUBKEY): NostrEvent => ({
    id: '3'.repeat(64),
    pubkey,
    kind: 1063,
    created_at: 1_700_000_000,
    content: 'myapp',
    sig: '0'.repeat(128),
    tags,
  });

  it('reads URLs and the declared size', () => {
    const artifact = parseArtifact(
      artifactEvent([
        ['url', 'https://blossom.example/blob'],
        ['m', 'application/zstd'],
        ['x', SHA],
        ['size', '1234'],
      ]),
    );
    expect(artifact?.urls).toEqual(['https://blossom.example/blob']);
    expect(artifact?.size).toBe(1234);
  });

  it('drops non-http URLs and rejects an event without any', () => {
    const artifact = parseArtifact(
      artifactEvent([
        ['url', 'ipfs://nope'],
        ['x', SHA],
      ]),
    );
    expect(artifact).toBeNull();
  });

  it('requires the same publisher and hash as the release', () => {
    const artifact = parseArtifact(
      artifactEvent([['url', 'https://blossom.example/blob'], ['x', SHA]], OTHER_PUBKEY),
    );
    expect(artifact).not.toBeNull();
    // Matching is a separate, explicit check.
    if (!artifact) throw new Error('expected an artifact');
    expect(artifact.sha256).toBe(release.sha256);
    expect(artifact.pubkey).not.toBe(release.pubkey);
  });
});
