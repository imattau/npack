/**
 * Publisher keys appear in two forms in the GUI: release and installed rows
 * carry hexadecimal keys, while the daemon's human-facing update references
 * use an npub. Comparing them needs one canonical form.
 */

const CHARSET = 'qpzry9x8gf2tvdw0s3jn54khce6mua7l';

function polymod(values: number[]): number {
  const generators = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
  let checksum = 1;
  for (const value of values) {
    const top = checksum >>> 25;
    checksum = ((checksum & 0x1ffffff) << 5) ^ value;
    for (let bit = 0; bit < 5; bit += 1) {
      if ((top >>> bit) & 1) checksum ^= generators[bit];
    }
  }
  return checksum >>> 0;
}

function expandHrp(hrp: string): number[] {
  const expanded: number[] = [];
  for (let i = 0; i < hrp.length; i += 1) expanded.push(hrp.charCodeAt(i) >> 5);
  expanded.push(0);
  for (let i = 0; i < hrp.length; i += 1) expanded.push(hrp.charCodeAt(i) & 31);
  return expanded;
}

function convertBits(data: number[], from: number, to: number, pad: boolean): number[] | undefined {
  let accumulator = 0;
  let bits = 0;
  const output: number[] = [];
  for (const value of data) {
    if (value < 0 || value >> from) return undefined;
    accumulator = (accumulator << from) | value;
    bits += from;
    while (bits >= to) {
      bits -= to;
      output.push((accumulator >> bits) & ((1 << to) - 1));
    }
  }
  if (pad) {
    if (bits > 0) output.push((accumulator << (to - bits)) & ((1 << to) - 1));
  } else if (bits >= from || ((accumulator << (to - bits)) & ((1 << to) - 1)) !== 0) {
    return undefined;
  }
  return output;
}

/** Decodes an npub (bech32) into its 64-character hexadecimal key. */
export function npubToHex(value: string): string | undefined {
  const lower = value.toLowerCase();
  if (!lower.startsWith('npub1')) return undefined;
  const separator = lower.lastIndexOf('1');
  if (separator < 1) return undefined;
  const hrp = lower.slice(0, separator);
  const data = Array.from(lower.slice(separator + 1), (character) => CHARSET.indexOf(character));
  if (data.length < 7 || data.some((item) => item === -1)) return undefined;
  if (polymod(expandHrp(hrp).concat(data)) !== 1) return undefined;
  const bytes = convertBits(data.slice(0, -6), 5, 8, false);
  if (!bytes || bytes.length !== 32) return undefined;
  return bytes.map((byte) => byte.toString(16).padStart(2, '0')).join('');
}

/** Canonical, comparable form of a publisher key (hex, npub or nprofile-free). */
export function publisherHex(value: string | undefined): string {
  if (!value) return '';
  const trimmed = value.trim();
  if (/^[0-9a-f]{64}$/i.test(trimmed)) return trimmed.toLowerCase();
  return npubToHex(trimmed) ?? trimmed.toLowerCase();
}
