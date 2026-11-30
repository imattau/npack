/** Event parsing and validation for the npack protocol v1. */

import type { NostrEvent } from '@nostrify/nostrify';

import type {
  ArtifactInfo,
  Dependency,
  InstallInputDescriptor,
  NpackRelease,
  PostInstallAction,
  ReleaseListing,
  Revocation,
} from './types';
import { parseVersion } from './semver';

export const RELEASE_KIND = 9900;
export const REVOCATION_KIND = 9901;
export const ARTIFACT_KIND = 1063;
export const PROTOCOL_VERSION = '1';

const MAX_SUMMARY_CHARS = 140;
const MAX_DESCRIPTION_CHARS = 4000;
const MAX_LICENSE_CHARS = 128;
const MAX_RELEASE_NOTES_CHARS = 2000;
const MAX_CATEGORY_CHARS = 32;
const MAX_CATEGORIES = 8;
const MAX_SCREENSHOTS = 6;
const MAX_URL_CHARS = 2048;
const MAX_REASON_CHARS = 500;
/** Above 16 TiB a stated size is garbage, exactly as in npack. */
const MAX_LISTED_SIZE_BYTES = 2 ** 44;

const SINGLETON_TAGS = [
  'd',
  'v',
  'name',
  'version',
  'os',
  'arch',
  'format',
  'x',
  'artifact',
  'repo',
  'commit',
  'kind',
  'fork-of',
  'summary',
  'description',
  'homepage',
  'license',
  'release-date',
  'icon',
  'release-notes',
  'support',
  'download-size',
  'installed-size',
] as const;

const CONTROL_RE = /[\u0000-\u001F\u007F-\u009F]/;
const BIDI_RE = /[\u200E\u200F\u202A-\u202E\u2066-\u2069]/;

export function tagValue(event: NostrEvent, name: string): string | undefined {
  return event.tags.find((tag) => tag[0] === name)?.[1];
}

export function tagValues(event: NostrEvent, name: string): string[][] {
  return event.tags.filter((tag) => tag[0] === name);
}

function hasDuplicateSingletons(event: NostrEvent): boolean {
  return SINGLETON_TAGS.some(
    (name) => event.tags.filter((tag) => tag[0] === name).length > 1,
  );
}

export function isHttpUrl(value: string | undefined): value is string {
  if (!value || value.length > MAX_URL_CHARS) return false;
  if (value.trim() !== value) return false;
  if (CONTROL_RE.test(value) || /\s/.test(value)) return false;
  try {
    const url = new URL(value);
    return (url.protocol === 'http:' || url.protocol === 'https:') && url.hostname.length > 0;
  } catch {
    return false;
  }
}

export function isSha256(value: string | undefined): value is string {
  return !!value && /^[0-9a-fA-F]{64}$/.test(value);
}

export function isEventId(value: string | undefined): value is string {
  return !!value && /^[0-9a-fA-F]{64}$/.test(value);
}

export function isValidReleaseDate(value: string): boolean {
  return /^\d{4}-\d{2}-\d{2}$/.test(value);
}

export function isSafePackageName(name: string): boolean {
  return (
    name.length > 0 &&
    name !== '.' &&
    name !== '..' &&
    !name.includes('/') &&
    !name.includes('\\') &&
    !CONTROL_RE.test(name)
  );
}

function isPlausibleSize(value: number | undefined): number | undefined {
  return value !== undefined && Number.isSafeInteger(value) && value > 0 && value <= MAX_LISTED_SIZE_BYTES
    ? value
    : undefined;
}

/**
 * Cleans text a publisher (a stranger) controls before it is shown: drops
 * control and bidirectional-override characters (newlines only when
 * `multiline`), trims, and caps the length. Identical rules to npack, so the
 * store shows what `npack search` would.
 */
export function cleanListingText(
  text: string | undefined,
  maxChars: number,
  multiline = false,
): string | undefined {
  if (text === undefined) return undefined;
  let cleaned = '';
  for (const character of Array.from(text).slice(0, maxChars)) {
    if (BIDI_RE.test(character)) continue;
    if (CONTROL_RE.test(character) && !(multiline && character === '\n')) continue;
    cleaned += character;
  }
  cleaned = cleaned.trim();
  return cleaned.length > 0 ? cleaned : undefined;
}

function cleanOneLine(text: string | undefined, maxChars: number): string | undefined {
  return cleanListingText(text, maxChars, false);
}

function parseNumber(value: string | undefined): number | undefined {
  if (!value || !/^\d+$/.test(value)) return undefined;
  const parsed = Number.parseInt(value, 10);
  return Number.isSafeInteger(parsed) ? parsed : undefined;
}

function parseListing(event: NostrEvent): ReleaseListing {
  const categories = tagValues(event, 'category')
    .map((tag) => cleanOneLine(tag[1], MAX_CATEGORY_CHARS))
    .filter((value): value is string => !!value && !/\s/.test(value))
    .slice(0, MAX_CATEGORIES);

  const screenshots = tagValues(event, 'screenshot')
    .map((tag) => tag[1])
    .filter(isHttpUrl)
    .slice(0, MAX_SCREENSHOTS);

  const iconTag = tagValues(event, 'icon')[0];
  const icon =
    iconTag && iconTag.length === 3 && isHttpUrl(iconTag[1]) && isSha256(iconTag[2])
      ? { url: iconTag[1], sha256: iconTag[2].toLowerCase() }
      : undefined;

  const releaseDate = tagValue(event, 'release-date');

  return {
    summary: cleanOneLine(tagValue(event, 'summary'), MAX_SUMMARY_CHARS),
    description: cleanListingText(tagValue(event, 'description'), MAX_DESCRIPTION_CHARS, true),
    homepage: isHttpUrl(tagValue(event, 'homepage')) ? tagValue(event, 'homepage') : undefined,
    license: cleanOneLine(tagValue(event, 'license'), MAX_LICENSE_CHARS),
    categories: Array.from(new Set(categories)),
    screenshots: Array.from(new Set(screenshots)),
    releaseDate: releaseDate && isValidReleaseDate(releaseDate) ? releaseDate : undefined,
    icon,
    releaseNotes: cleanListingText(
      tagValue(event, 'release-notes'),
      MAX_RELEASE_NOTES_CHARS,
      true,
    ),
    supportUrl: isHttpUrl(tagValue(event, 'support')) ? tagValue(event, 'support') : undefined,
    downloadSize: isPlausibleSize(parseNumber(tagValue(event, 'download-size'))),
    installedSize: isPlausibleSize(parseNumber(tagValue(event, 'installed-size'))),
  };
}

function parseDependencies(event: NostrEvent, name: 'depends' | 'conflicts'): Dependency[] {
  const dependencies: Dependency[] = [];
  for (const tag of tagValues(event, name)) {
    if (tag.length !== 3 && tag.length !== 4) continue;
    const [packageName, requirement, publisher] =
      tag.length === 3 ? [tag[1], tag[2], undefined] : [tag[2], tag[3], tag[1]];
    if (!isSafePackageName(packageName) || !requirement.trim()) continue;
    if (publisher !== undefined && !publisher.trim()) continue;
    dependencies.push({
      publisher: publisher?.trim(),
      name: packageName,
      requirement: requirement.trim().slice(0, 128),
    });
  }
  return dependencies;
}

function parseCapabilities(event: NostrEvent, name: 'requires' | 'provides'): string[] {
  return Array.from(
    new Set(
      tagValues(event, name)
        .map((tag) => cleanOneLine(tag[1], 128))
        .filter((value): value is string => !!value),
    ),
  );
}

function parsePostInstall(event: NostrEvent): PostInstallAction[] {
  return tagValues(event, 'post-install')
    .filter((tag) => tag.length === 3)
    .map((tag) => ({
      action: cleanOneLine(tag[1], 64) ?? '',
      path: cleanOneLine(tag[2], 512) ?? '',
    }))
    .filter((action) => action.action.length > 0 && action.path.length > 0);
}

function parseInstallInputs(event: NostrEvent): InstallInputDescriptor[] {
  const inputs: InstallInputDescriptor[] = [];
  for (const tag of tagValues(event, 'install-input')) {
    if (tag.length !== 2) continue;
    let raw: unknown;
    try {
      raw = JSON.parse(tag[1]);
    } catch {
      continue;
    }
    if (!raw || typeof raw !== 'object') continue;
    const record = raw as Record<string, unknown>;
    const id = typeof record.id === 'string' ? record.id : undefined;
    const valueType =
      typeof record.value_type === 'string'
        ? record.value_type
        : typeof record.valueType === 'string'
          ? record.valueType
          : undefined;
    if (!id || !valueType || !valueType.includes(':')) continue;
    inputs.push({
      id,
      valueType,
      required: record.required === true,
      sensitive: record.sensitive === true,
      description: cleanOneLine(
        typeof record.description === 'string' ? record.description : undefined,
        200,
      ),
    });
  }
  return inputs;
}

function parseForkOf(event: NostrEvent): NpackRelease['forkOf'] {
  const tag = tagValues(event, 'fork-of')[0];
  if (!tag || tag.length !== 4) return undefined;
  if (!isEventId(tag[1]) || !isSafePackageName(tag[2]) || !isEventId(tag[3])) return undefined;
  return { publisher: tag[1].toLowerCase(), name: tag[2], releaseId: tag[3].toLowerCase() };
}

function parseArtifactKind(event: NostrEvent): string {
  const kind = tagValue(event, 'kind');
  if (!kind) return 'package';
  const cleaned = cleanOneLine(kind, 64);
  return cleaned && /^[a-z0-9-]+$/.test(cleaned) ? cleaned : 'invalid';
}

const REPO_ADDRESS_RE = /^30617:[0-9a-fA-F]{64}:.+$/;

/**
 * Parses a kind:9900 release event. Returns `null` for anything npack would
 * refuse to install: wrong kind, missing v1 tag, duplicate singleton tags,
 * malformed hashes, or a non-SemVer version.
 */
export function parseRelease(event: NostrEvent): NpackRelease | null {
  if (event.kind !== RELEASE_KIND) return null;
  if (tagValue(event, 'v') !== PROTOCOL_VERSION) return null;
  if (hasDuplicateSingletons(event)) return null;

  const name = tagValue(event, 'name');
  const version = tagValue(event, 'version');
  const os = tagValue(event, 'os');
  const arch = tagValue(event, 'arch');
  const format = tagValue(event, 'format');
  const sha256 = tagValue(event, 'x');
  const artifactId = tagValue(event, 'artifact');

  if (
    !name ||
    !isSafePackageName(name) ||
    !version ||
    !parseVersion(version) ||
    !os ||
    !arch ||
    !format ||
    !isSha256(sha256) ||
    !isEventId(artifactId)
  ) {
    return null;
  }

  const listing = parseListing(event);
  const repo = tagValue(event, 'repo');

  return {
    id: event.id,
    pubkey: event.pubkey,
    createdAt: event.created_at,
    name,
    version,
    os,
    arch,
    format,
    sha256: sha256.toLowerCase(),
    artifactId: artifactId.toLowerCase(),
    kind: parseArtifactKind(event),
    forkOf: parseForkOf(event),
    content: event.content ?? '',
    listing,
    details: {
      depends: parseDependencies(event, 'depends'),
      conflicts: parseDependencies(event, 'conflicts'),
      requires: parseCapabilities(event, 'requires'),
      provides: parseCapabilities(event, 'provides'),
      postInstall: parsePostInstall(event),
      installInputs: parseInstallInputs(event),
      repo: repo && REPO_ADDRESS_RE.test(repo) ? repo : undefined,
      commit: cleanOneLine(tagValue(event, 'commit'), 128),
    },
  };
}

/** Parses a kind:9901 revocation event, mirroring `revocation_event_is_v1`. */
export function parseRevocation(event: NostrEvent): Revocation | null {
  if (event.kind !== REVOCATION_KIND) return null;
  if (tagValue(event, 'v') !== PROTOCOL_VERSION) return null;
  for (const tag of ['v', 'e', 'name', 'version', 'x', 'reason']) {
    if (event.tags.filter((candidate) => candidate[0] === tag).length !== 1) return null;
  }

  const releaseId = tagValue(event, 'e');
  const name = tagValue(event, 'name');
  const version = tagValue(event, 'version');
  const sha256 = tagValue(event, 'x');
  const reason = cleanListingText(tagValue(event, 'reason'), MAX_REASON_CHARS, false);

  if (
    !isEventId(releaseId) ||
    !name ||
    !isSafePackageName(name) ||
    !version ||
    !parseVersion(version) ||
    !isSha256(sha256) ||
    !reason
  ) {
    return null;
  }

  return {
    id: event.id,
    pubkey: event.pubkey,
    createdAt: event.created_at,
    releaseId: releaseId.toLowerCase(),
    name,
    version,
    sha256: sha256.toLowerCase(),
    reason,
  };
}

/** Reads a kind:1063 NIP-94 event; call `artifactMatchesRelease` before showing it. */
export function parseArtifact(event: NostrEvent): ArtifactInfo | null {
  if (event.kind !== ARTIFACT_KIND) return null;
  const sha256 = tagValue(event, 'x');
  if (!isSha256(sha256)) return null;
  const urls = tagValues(event, 'url')
    .map((tag) => tag[1])
    .filter(isHttpUrl);
  if (urls.length === 0) return null;
  return {
    id: event.id,
    pubkey: event.pubkey,
    urls,
    mime: cleanOneLine(tagValue(event, 'm'), 128),
    size: parseNumber(tagValue(event, 'size')),
    sha256: sha256.toLowerCase(),
  };
}

/** The NIP-94 event must be the publisher's and hash the same bytes as the release. */
export function artifactMatchesRelease(artifact: ArtifactInfo, release: NpackRelease): boolean {
  return (
    artifact.pubkey === release.pubkey &&
    artifact.sha256 === release.sha256
  );
}
