/** Small presentation helpers shared across the store. */

export function formatBytes(bytes: number | undefined): string | undefined {
  if (bytes === undefined || !Number.isFinite(bytes) || bytes <= 0) return undefined;
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let value = bytes;
  let unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  const rounded = value >= 100 || unit === 0 ? Math.round(value) : Number(value.toFixed(1));
  return `${rounded} ${units[unit]}`;
}

export function formatNumber(value: number): string {
  return new Intl.NumberFormat(undefined).format(value);
}

const DATE_FORMAT = new Intl.DateTimeFormat(undefined, {
  day: 'numeric',
  month: 'short',
  year: 'numeric',
});

const DATE_TIME_FORMAT = new Intl.DateTimeFormat(undefined, {
  day: 'numeric',
  month: 'short',
  year: 'numeric',
  hour: '2-digit',
  minute: '2-digit',
});

export function formatDate(seconds: number | undefined): string | undefined {
  if (!seconds) return undefined;
  return DATE_FORMAT.format(new Date(seconds * 1000));
}

export function formatDateTime(seconds: number | undefined): string | undefined {
  if (!seconds) return undefined;
  return DATE_TIME_FORMAT.format(new Date(seconds * 1000));
}

export function formatRelative(seconds: number | undefined): string | undefined {
  if (!seconds) return undefined;
  const delta = Math.max(0, Math.floor(Date.now() / 1000) - seconds);
  if (delta < 60) return 'just now';
  const minutes = Math.floor(delta / 60);
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} h ago`;
  const days = Math.floor(hours / 24);
  if (days === 1) return 'yesterday';
  if (days < 30) return `${days} days ago`;
  const months = Math.floor(days / 30);
  if (months < 12) return `${months} mo ago`;
  const years = Math.floor(days / 365);
  return years === 1 ? '1 year ago' : `${years} years ago`;
}

export function shorten(value: string, leading = 8, trailing = 6): string {
  if (value.length <= leading + trailing + 1) return value;
  return `${value.slice(0, leading)}…${value.slice(-trailing)}`;
}

export function shortenNpub(npub: string): string {
  return shorten(npub, 10, 6);
}

export function shortenHex(hex: string): string {
  return shorten(hex, 8, 6);
}

export interface Nip05Parts {
  name: string;
  domain: string;
}

/** Parses the `nip05` profile field into a name and domain. */
export function parseNip05(value: string | undefined): Nip05Parts | null {
  if (!value) return null;
  const trimmed = value.trim();
  if (!trimmed || /\s/.test(trimmed)) return null;
  const at = trimmed.lastIndexOf('@');
  const local = at === -1 ? '_' : trimmed.slice(0, at);
  const domain = at === -1 ? trimmed : trimmed.slice(at + 1);
  if (!local || !domain) return null;
  if (!/^[A-Za-z0-9._-]+$/.test(local)) return null;
  if (!/^(?=.{4,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,}$/i.test(domain)) {
    return null;
  }
  return { name: local, domain: domain.toLowerCase() };
}

export function initialsFor(name: string): string {
  if (/^npub1/i.test(name.trim())) return 'N';
  const words = name
    .replace(/[^A-Za-z0-9]+/g, ' ')
    .trim()
    .split(/\s+/)
    .filter(Boolean);
  if (words.length === 0) return '?';
  if (words.length === 1) {
    return words[0].slice(0, 2).toUpperCase();
  }
  return (words[0][0] + words[1][0]).toUpperCase();
}

/** Deterministic hue for a package's fallback tile. */
export function hueFor(value: string): number {
  let hash = 0;
  for (let index = 0; index < value.length; index += 1) {
    hash = (hash * 31 + value.charCodeAt(index)) % 360;
  }
  return hash;
}

export function truncate(value: string, max: number): string {
  if (value.length <= max) return value;
  return `${value.slice(0, Math.max(0, max - 1)).trimEnd()}…`;
}
