/**
 * Lenient reading of a kind:0 profile.
 *
 * Profile metadata is stranger-controlled JSON. A single unexpected field
 * should not make an otherwise good profile disappear, so every field is read
 * on its own and bad values are dropped.
 */

export interface ProfileMetadata {
  name?: string;
  display_name?: string;
  about?: string;
  picture?: string;
  banner?: string;
  website?: string;
  nip05?: string;
  lud16?: string;
}

function text(value: unknown, max: number): string | undefined {
  if (typeof value !== 'string') return undefined;
  const cleaned = value
    .replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F]/g, '')
    .replace(/[\u200E\u200F\u202A-\u202E\u2066-\u2069]/g, '')
    .slice(0, max)
    .trim();
  return cleaned.length > 0 ? cleaned : undefined;
}

export function parseProfile(content: string | undefined): ProfileMetadata {
  if (!content) return {};
  let raw: unknown;
  try {
    raw = JSON.parse(content);
  } catch {
    return {};
  }
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {};

  const record = raw as Record<string, unknown>;
  return {
    name: text(record.name, 100),
    display_name: text(record.display_name, 100),
    about: text(record.about, 4000),
    picture: text(record.picture, 2048),
    banner: text(record.banner, 2048),
    website: text(record.website, 2048),
    nip05: text(record.nip05, 256),
    lud16: text(record.lud16, 256),
  };
}
