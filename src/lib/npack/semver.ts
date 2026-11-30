/**
 * SemVer, as far as the store needs it.
 *
 * npack uses the `semver` crate on the Rust side; release versions are strict
 * `MAJOR.MINOR.PATCH[-prerelease][+build]` with no leading `v`. Comparing
 * releases to find a package's newest version is the only thing the catalogue
 * needs, but it has to agree with what `npack` would install.
 */

export interface SemVer {
  major: number;
  minor: number;
  patch: number;
  prerelease: string[];
}

const VERSION_RE =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/;

export function parseVersion(value: string): SemVer | null {
  const match = VERSION_RE.exec(value.trim());
  if (!match) return null;

  const major = Number.parseInt(match[1], 10);
  const minor = Number.parseInt(match[2], 10);
  const patch = Number.parseInt(match[3], 10);
  if (![major, minor, patch].every((part) => Number.isSafeInteger(part))) {
    return null;
  }

  const prerelease = match[4] ? match[4].split('.') : [];
  // A numeric prerelease identifier must not have leading zeros.
  if (prerelease.some((part) => /^\d+$/.test(part) && part.length > 1 && part.startsWith('0'))) {
    return null;
  }

  return { major, minor, patch, prerelease };
}

/** SemVer precedence; returns <0 when `a` sorts before `b`. */
export function compareVersions(a: string, b: string): number {
  const left = parseVersion(a);
  const right = parseVersion(b);
  if (!left && !right) return 0;
  if (!left) return -1;
  if (!right) return 1;

  for (const key of ['major', 'minor', 'patch'] as const) {
    if (left[key] !== right[key]) return left[key] - right[key];
  }

  // A version with a prerelease has lower precedence than one without.
  if (left.prerelease.length === 0 && right.prerelease.length === 0) return 0;
  if (left.prerelease.length === 0) return 1;
  if (right.prerelease.length === 0) return -1;

  const length = Math.max(left.prerelease.length, right.prerelease.length);
  for (let index = 0; index < length; index += 1) {
    const l = left.prerelease[index];
    const r = right.prerelease[index];
    if (l === undefined) return -1;
    if (r === undefined) return 1;
    if (l === r) continue;

    const lNumeric = /^\d+$/.test(l);
    const rNumeric = /^\d+$/.test(r);
    if (lNumeric && rNumeric) return Number(l) - Number(r);
    if (lNumeric) return -1;
    if (rNumeric) return 1;
    return l < r ? -1 : 1;
  }

  return 0;
}

/** The version shown to people: a bare `v` prefix, still sorted correctly. */
export function displayVersion(version: string): string {
  return version;
}
