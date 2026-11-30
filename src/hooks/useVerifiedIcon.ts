import { useEffect, useState } from 'react';

import type { ListingIcon } from '@/lib/npack/types';

const MAX_ICON_BYTES = 256 * 1024;
const CORS_PROXY = 'https://proxy.shakespeare.diy/?url=';

export interface IconState {
  status: 'idle' | 'loading' | 'ready' | 'error';
  url?: string;
  error?: string;
}

const iconCache = new Map<string, Promise<string>>();

function toHex(buffer: ArrayBuffer): string {
  return Array.from(new Uint8Array(buffer))
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join('');
}

/**
 * The protocol says an icon's SHA-256 is signed with the release and must be
 * checked before the image is used. A URL is never trusted by itself, so a
 * mismatching or oversized image is simply not shown.
 */
async function loadVerifiedIcon(icon: ListingIcon): Promise<string> {
  const key = `${icon.sha256.toLowerCase()}\u0000${icon.url}`;
  const existing = iconCache.get(key);
  if (existing) return existing;

  const promise = (async () => {
    const absolute = new URL(icon.url, window.location.origin);
    const sameOrigin = absolute.origin === window.location.origin;
    if (!sameOrigin && absolute.protocol !== 'https:') {
      throw new Error('icon URL is not https');
    }

    const attempts = sameOrigin
      ? [absolute.toString()]
      : [absolute.toString(), `${CORS_PROXY}${encodeURIComponent(absolute.toString())}`];

    let bytes: ArrayBuffer | undefined;
    let lastError: unknown;
    for (const attempt of attempts) {
      try {
        const response = await fetch(attempt, {
          signal: AbortSignal.timeout(9000),
          redirect: 'error',
          credentials: 'omit',
        });
        if (!response.ok) throw new Error(`icon request failed (${response.status})`);
        const declared = Number(response.headers.get('content-length') ?? '0');
        if (declared > MAX_ICON_BYTES) throw new Error('icon is too large');
        const buffer = await response.arrayBuffer();
        if (buffer.byteLength > MAX_ICON_BYTES) throw new Error('icon is too large');
        bytes = buffer;
        break;
      } catch (error) {
        lastError = error;
      }
    }
    if (!bytes) throw lastError instanceof Error ? lastError : new Error('icon could not be fetched');

    if (!crypto?.subtle) throw new Error('cannot verify the icon in this browser');
    const digest = toHex(await crypto.subtle.digest('SHA-256', bytes));
    if (digest !== icon.sha256.toLowerCase()) throw new Error('icon hash does not match the signed release');

    const head = new TextDecoder().decode(bytes.slice(0, 2048));
    const isPng =
      bytes.byteLength >= 8 &&
      new Uint8Array(bytes, 0, 8).every((byte, index) => byte === [137, 80, 78, 71, 13, 10, 26, 10][index]);
    const trimmed = head.replace(/^\uFEFF/, '').trimStart();
    const isSvg =
      (trimmed.startsWith('<?xml') || trimmed.startsWith('<svg') || trimmed.startsWith('<!--')) &&
      head.includes('<svg');
    if (!isPng && !isSvg) throw new Error('icon is not a PNG or SVG');

    const blob = new Blob([bytes], { type: isPng ? 'image/png' : 'image/svg+xml' });
    return URL.createObjectURL(blob);
  })();

  iconCache.set(key, promise);
  promise.catch(() => iconCache.delete(key));
  return promise;
}

export function useVerifiedIcon(icon: ListingIcon | undefined): IconState {
  const [state, setState] = useState<IconState>(() =>
    icon ? { status: 'loading' } : { status: 'idle' },
  );

  useEffect(() => {
    let cancelled = false;
    if (!icon) {
      setState({ status: 'idle' });
      return;
    }

    setState({ status: 'loading' });
    loadVerifiedIcon(icon)
      .then((url) => {
        if (!cancelled) setState({ status: 'ready', url });
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setState({
            status: 'error',
            error: error instanceof Error ? error.message : 'icon could not be loaded',
          });
        }
      });

    return () => {
      cancelled = true;
    };
  }, [icon]);

  return state;
}
