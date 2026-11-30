/**
 * Domain types for the npack store.
 *
 * These mirror the npack package protocol v1 (`docs/package-protocol-v1.md`):
 * releases are publisher-signed kind:9900 events, artifacts are kind:1063
 * NIP-94 events, revocations are kind:9901 events. The store never invents
 * package metadata of its own — everything shown here came from a signed event.
 */

export interface ListingIcon {
  url: string;
  sha256: string;
}

/** Store-listing tags: what a catalogue can show before anything is installed. */
export interface ReleaseListing {
  summary?: string;
  description?: string;
  homepage?: string;
  license?: string;
  categories: string[];
  screenshots: string[];
  releaseDate?: string;
  icon?: ListingIcon;
  releaseNotes?: string;
  supportUrl?: string;
  /** Decimal byte count stated by the publisher. */
  downloadSize?: number;
  /** Decimal byte count stated by the publisher. */
  installedSize?: number;
}

export interface Dependency {
  publisher?: string;
  name: string;
  requirement: string;
}

export interface PostInstallAction {
  action: string;
  path: string;
}

export interface InstallInputDescriptor {
  id: string;
  valueType: string;
  required: boolean;
  sensitive: boolean;
  description?: string;
}

export interface ReleaseDetails {
  depends: Dependency[];
  conflicts: Dependency[];
  requires: string[];
  provides: string[];
  postInstall: PostInstallAction[];
  installInputs: InstallInputDescriptor[];
  repo?: string;
  commit?: string;
}

export interface NpackRelease {
  id: string;
  pubkey: string;
  createdAt: number;
  name: string;
  version: string;
  os: string;
  arch: string;
  format: string;
  sha256: string;
  artifactId: string;
  /** Absent or `package` is installable; anything else is metadata-only. */
  kind: string;
  forkOf?: { publisher: string; name: string; releaseId: string };
  /** Release event content, historically the release notes. */
  content: string;
  listing: ReleaseListing;
  details: ReleaseDetails;
  revokedReason?: string;
}

export interface Revocation {
  id: string;
  pubkey: string;
  createdAt: number;
  releaseId: string;
  name: string;
  version: string;
  sha256: string;
  reason: string;
}

export interface Platform {
  os: string;
  arch: string;
}

export interface NpackPackage {
  publisher: string;
  name: string;
  /** The release a client would install on a matching platform. */
  latest: NpackRelease;
  /** Every os/arch artifact at the latest version. */
  latestArtifacts: NpackRelease[];
  /** Newest first: semver descending, then created_at descending. */
  versions: NpackRelease[];
  platforms: Platform[];
  /** True when every release at the latest version is revoked. */
  revoked: boolean;
  updatedAt: number;
  firstPublishedAt: number;
  releaseCount: number;
  /** Lower-cased text used by search: name, summary, categories, description. */
  searchText: string;
}

export interface Catalogue {
  packages: NpackPackage[];
  releases: NpackRelease[];
  revocations: Revocation[];
  fetchedAt: number;
  /** Present only for the clearly-labelled built-in sample catalogue. */
  demo?: boolean;
}

/** A verified NIP-94 artifact event, as far as the store needs it. */
export interface ArtifactInfo {
  id: string;
  pubkey: string;
  urls: string[];
  mime?: string;
  size?: number;
  sha256: string;
}
