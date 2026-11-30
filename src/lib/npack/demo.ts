/**
 * A clearly-labelled sample catalogue.
 *
 * This exists so the store can be reviewed and demonstrated before real
 * packages are published to the relays it reads. It is never mixed with live
 * data: the UI shows a persistent banner, and the store refuses to present
 * these entries as signed Nostr events.
 */

import type { Catalogue, NpackRelease, Revocation } from './types';
import { buildCatalogue } from './catalogue';

const DAY = 86_400;

function daysAgo(days: number): number {
  return Math.floor(Date.now() / 1000) - days * DAY;
}

function isoDate(seconds: number): string {
  return new Date(seconds * 1000).toISOString().slice(0, 10);
}

const PUBLISHERS = {
  npack: 'a1'.repeat(32),
  northfield: 'b2'.repeat(32),
  quill: 'c3'.repeat(32),
  driftwood: 'd4'.repeat(32),
} as const;

const ICONS = {
  npack: {
    url: '/app-icons/npack.svg',
    sha256: 'ca69673d86e6ac5d5722a4e7ff03a118da1ad667aabceb5c9bb22ab727d903ed',
  },
  inkwell: {
    url: '/app-icons/inkwell.svg',
    sha256: '797c8f90dff51559ff2e59793d9bba4c72da36418cbbdd099ee43b9116e3b2b1',
  },
  harbor: {
    url: '/app-icons/harbor.svg',
    sha256: '3c2ee49d0c9dfa599a76192bf32c0527bae652812f32b73add9ecb51c85337cd',
  },
  tally: {
    url: '/app-icons/tally.svg',
    sha256: 'b9511aa716e5be0ffb26bec1255214f4dc210ce14a36194266b94542934aab61',
  },
  lumen: {
    url: '/app-icons/lumen.svg',
    sha256: 'c902a1032281595dbf1dd9d5a32f7fcf484059330ea44c99e0c558efc7453ed9',
  },
  relaymap: {
    url: '/app-icons/relaymap.svg',
    sha256: '3cbc7a7ecc551de63c71f31028a1a4a47fdb58ad870c41b67cffa113a1c625aa',
  },
  drift: {
    url: '/app-icons/drift.svg',
    sha256: '140157b14f2af9894b6dbbac2deea5915807dff16423dc7183a746907a214c00',
  },
} as const;

interface DemoReleaseInput {
  publisher: keyof typeof PUBLISHERS;
  name: string;
  version: string;
  days: number;
  os?: string;
  arch?: string;
  kind?: string;
  summary: string;
  description: string;
  categories: string[];
  icon?: keyof typeof ICONS;
  license: string;
  homepage?: string;
  support?: string;
  releaseNotes?: string;
  downloadSize?: number;
  installedSize?: number;
  depends?: NpackRelease['details']['depends'];
  requires?: string[];
  provides?: string[];
  postInstall?: NpackRelease['details']['postInstall'];
  repo?: string;
  commit?: string;
}

function release(input: DemoReleaseInput): NpackRelease {
  const createdAt = daysAgo(input.days);
  const icon = input.icon ? ICONS[input.icon] : undefined;
  const os = input.os ?? 'linux';
  const arch = input.arch ?? 'x86_64';
  const hashSeed = `${input.name}-${input.version}-${os}-${arch}`;
  const sha256 = Array.from({ length: 64 }, (_, index) =>
    '0123456789abcdef'[(hashSeed.charCodeAt(index % hashSeed.length) + index) % 16],
  ).join('');

  return {
    id: Array.from({ length: 64 }, (_, index) =>
      '0123456789abcdef'[(hashSeed.charCodeAt((index * 7) % hashSeed.length) + index * 3) % 16],
    ).join(''),
    pubkey: PUBLISHERS[input.publisher],
    createdAt,
    name: input.name,
    version: input.version,
    os,
    arch,
    format: 'npk',
    sha256,
    artifactId: Array.from({ length: 64 }, (_, index) =>
      'fedcba9876543210'[(hashSeed.charCodeAt((index * 5) % hashSeed.length) + index) % 16],
    ).join(''),
    kind: input.kind ?? 'package',
    content: input.releaseNotes ?? '',
    listing: {
      summary: input.summary,
      description: input.description,
      categories: input.categories,
      screenshots: [],
      releaseDate: isoDate(createdAt),
      license: input.license,
      icon,
      releaseNotes: input.releaseNotes,
      homepage: input.homepage,
      supportUrl: input.support,
      downloadSize: input.downloadSize,
      installedSize: input.installedSize,
    },
    details: {
      depends: input.depends ?? [],
      conflicts: [],
      requires: input.requires ?? [],
      provides: input.provides ?? [],
      postInstall: input.postInstall ?? [],
      installInputs: [],
      repo: input.repo,
      commit: input.commit,
    },
  };
}

function demoReleases(): NpackRelease[] {
  return [
    // npack itself: several platforms and versions, plus a revoked release.
    release({
      publisher: 'npack',
      name: 'npack',
      version: '0.9.4',
      days: 12,
      icon: 'npack',
      summary: 'The Nostr-native package manager',
      description:
        'npack installs signed software directly from Nostr relays. Releases are publisher-signed events, artifacts are content-addressed, and every byte is checked against the SHA-256 you saw in the signed metadata before it reaches your system.\n\nIt is an independent package manager: it does not need APT, RPM or a native package database, and it can install into your home directory with --user or for the whole machine with the system store.',
      categories: ['Development', 'System'],
      license: 'MIT',
      homepage: 'https://shakespeare.diy',
      releaseNotes:
        'Faster catalogue details on large relays, and a new health check in the desktop app. Packages now publish their store listing, so `npack search` can show summaries and categories.',
      downloadSize: 4_380_000,
      installedSize: 12_100_000,
      provides: ['npack', 'npackd'],
      postInstall: [{ action: 'register-service', path: 'share/systemd/user/npackd.service' }],
      requires: ['libc>=2.31'],
      repo: `30617:${PUBLISHERS.npack}:npack`,
      commit: 'c61c11d',
    }),
    release({
      publisher: 'npack',
      name: 'npack',
      version: '0.9.4',
      days: 12,
      arch: 'aarch64',
      icon: 'npack',
      summary: 'The Nostr-native package manager',
      description:
        'npack installs signed software directly from Nostr relays. Releases are publisher-signed events, artifacts are content-addressed, and every byte is checked against the SHA-256 you saw in the signed metadata before it reaches your system.',
      categories: ['Development', 'System'],
      license: 'MIT',
      downloadSize: 3_910_000,
      installedSize: 11_600_000,
      provides: ['npack', 'npackd'],
      requires: ['libc>=2.31'],
    }),
    release({
      publisher: 'npack',
      name: 'npack',
      version: '0.9.2',
      days: 31,
      icon: 'npack',
      summary: 'The Nostr-native package manager',
      description: 'Earlier release of npack with the catalogue-first package details view.',
      categories: ['Development', 'System'],
      license: 'MIT',
      downloadSize: 4_300_000,
      provides: ['npack', 'npackd'],
    }),
    release({
      publisher: 'npack',
      name: 'npack',
      version: '0.8.1',
      days: 68,
      icon: 'npack',
      summary: 'The Nostr-native package manager',
      description: 'Superseded release. Revoked because the generated man page was missing.',
      categories: ['Development', 'System'],
      license: 'MIT',
      downloadSize: 4_100_000,
      provides: ['npack'],
    }),
    release({
      publisher: 'npack',
      name: 'npack',
      version: '0.7.0',
      days: 122,
      icon: 'npack',
      summary: 'The Nostr-native package manager',
      description: 'The first release with Nostr-backed updates and rollback history.',
      categories: ['Development', 'System'],
      license: 'MIT',
      downloadSize: 3_800_000,
      provides: ['npack'],
    }),

    release({
      publisher: 'northfield',
      name: 'inkwell',
      version: '2.3.0',
      days: 3,
      icon: 'inkwell',
      summary: 'Plain-text notes that sync over Blossom',
      description:
        'inkwell is a keyboard-first Markdown editor. Notes are ordinary files in a folder you choose, and optional sync keeps them on your own Blossom servers rather than someone else’s cloud.\n\nIt ships with a command palette, a distraction-free mode and a small CLI for capture from a terminal.',
      categories: ['Productivity', 'Writing'],
      license: 'MPL-2.0',
      homepage: 'https://example.org/inkwell',
      support: 'https://example.org/inkwell/support',
      releaseNotes: 'Wiki-style links, a new outline panel, and much faster startup on large vaults.',
      downloadSize: 18_400_000,
      installedSize: 46_000_000,
      requires: ['glibc>=2.31', 'gtk4>=4.10'],
      depends: [{ name: 'inkwell-core', requirement: '>=1.4, <2' }],
      postInstall: [{ action: 'create-directory', path: 'share/inkwell/templates' }],
    }),
    release({
      publisher: 'northfield',
      name: 'inkwell',
      version: '2.3.0',
      days: 3,
      os: 'macos',
      arch: 'aarch64',
      icon: 'inkwell',
      summary: 'Plain-text notes that sync over Blossom',
      description: 'inkwell is a keyboard-first Markdown editor with optional Blossom sync.',
      categories: ['Productivity', 'Writing'],
      license: 'MPL-2.0',
      downloadSize: 17_100_000,
      installedSize: 44_200_000,
    }),

    release({
      publisher: 'northfield',
      name: 'harbor',
      version: '1.6.2',
      days: 9,
      icon: 'harbor',
      summary: 'Browse and mirror Blossom servers from your desktop',
      description:
        'harbor is a small file manager for content-addressed storage. Paste a server URL to browse what it holds, copy a blob by SHA-256, or mirror a folder into your own server.\n\nIt speaks plain BUD-01 and BUD-02, so it works with any Blossom implementation.',
      categories: ['Files', 'Networking'],
      license: 'Apache-2.0',
      releaseNotes: 'Drag-and-drop uploads, resumable downloads, and a media-type inspector.',
      downloadSize: 9_600_000,
      installedSize: 24_800_000,
      requires: ['glibc>=2.31', 'gtk4>=4.10'],
    }),

    release({
      publisher: 'quill',
      name: 'tally',
      version: '0.4.1',
      days: 21,
      icon: 'tally',
      summary: 'Time tracking that lives in your terminal',
      description:
        'A single binary that records what you are working on. Start a timer, stop it, and export the week as JSON. Projects are just names; reports are piped into whatever you already use.',
      categories: ['Utility', 'Development'],
      license: 'MIT',
      releaseNotes: 'CSV export and a --quiet flag for scripts.',
      downloadSize: 2_100_000,
      installedSize: 5_400_000,
      provides: ['tally'],
    }),
    release({
      publisher: 'quill',
      name: 'tally',
      version: '0.4.1',
      days: 21,
      arch: 'aarch64',
      icon: 'tally',
      summary: 'Time tracking that lives in your terminal',
      description: 'A single binary that records what you are working on.',
      categories: ['Utility', 'Development'],
      license: 'MIT',
      downloadSize: 1_980_000,
      installedSize: 5_100_000,
      provides: ['tally'],
    }),
    release({
      publisher: 'quill',
      name: 'lumen',
      version: '3.0.0',
      days: 40,
      icon: 'lumen',
      summary: 'Fast image optimisation with sane defaults',
      description:
        'lumen re-encodes PNG, JPEG and WebP files without visible quality loss. Point it at a directory and it reports what it saved. Every change is verified before the original is replaced.',
      categories: ['Graphics', 'Utility'],
      license: 'MIT',
      releaseNotes: 'AVIF output, colour-profile preservation, and a dry-run summary.',
      downloadSize: 6_700_000,
      installedSize: 15_200_000,
    }),
    release({
      publisher: 'quill',
      name: 'rust-toolchain',
      version: '1.87.0',
      days: 5,
      kind: 'nix-recipe',
      summary: 'A pinned Rust toolchain recipe for Nix',
      description:
        'This is metadata-only: npack resolves the recipe and Nix builds it. There is nothing to download or install with npack itself.\n\nUse it through `npack resolve --recursive` and `packaging/nix` to keep toolchains reproducible across machines.',
      categories: ['Development'],
      license: 'MIT',
      releaseNotes: 'Track Rust 1.87.0 and the matching rust-analyzer.',
      downloadSize: 3_800,
      installedSize: 0,
    }),

    release({
      publisher: 'driftwood',
      name: 'relaymap',
      version: '0.2.3',
      days: 15,
      icon: 'relaymap',
      summary: 'See which relays actually carry your events',
      description:
        'relaymap publishes a test event, follows it to every configured relay, and reports who stored it and who ignored it. Useful before you trust a new relay with your release metadata.',
      categories: ['Networking', 'Development'],
      license: 'AGPL-3.0-only',
      releaseNotes: 'Latency chart, read/write markers, and support for AUTH-required relays.',
      downloadSize: 7_400_000,
      installedSize: 19_300_000,
    }),
    release({
      publisher: 'driftwood',
      name: 'drift',
      version: '1.1.0',
      days: 27,
      icon: 'drift',
      summary: 'A calm reader for long-form Nostr writing',
      description:
        'drift collects long-form posts and keeps them available offline. Highlights and reading position stay on your machine, and there is no algorithm deciding what you see next.',
      categories: ['News', 'Reading'],
      license: 'MIT',
      releaseNotes: 'Offline reading, per-publication follows, and a reading-time estimate.',
      downloadSize: 12_900_000,
      installedSize: 33_500_000,
      requires: ['glibc>=2.31', 'gtk4>=4.10'],
    }),
  ];
}

function demoRevocations(): Revocation[] {
  const revoked = demoReleases().find(
    (item) => item.name === 'npack' && item.version === '0.8.1',
  );
  if (!revoked) return [];
  return [
    {
      id: 'e'.repeat(64),
      pubkey: revoked.pubkey,
      createdAt: daysAgo(52),
      releaseId: revoked.id,
      name: revoked.name,
      version: revoked.version,
      sha256: revoked.sha256,
      reason: 'Packaging regression: the generated man page was missing from this artifact.',
    },
  ];
}

let cached: Catalogue | null = null;

export function demoCatalogue(): Catalogue {
  if (!cached) {
    cached = buildCatalogue(demoReleases(), demoRevocations(), Math.floor(Date.now() / 1000), true);
  }
  return cached;
}

export const DEMO_PUBLISHERS = PUBLISHERS;

/** Display names for the sample catalogue's publishers. */
export const DEMO_PUBLISHER_NAMES: Record<string, string> = {
  [PUBLISHERS.npack]: 'npack project',
  [PUBLISHERS.northfield]: 'Northfield Software',
  [PUBLISHERS.quill]: 'Quill Works',
  [PUBLISHERS.driftwood]: 'Driftwood Labs',
};
