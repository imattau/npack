/**
 * Sample-catalogue switch.
 *
 * Demo mode is a labelled, explicit alternative to live relay data. It is
 * stored per browser and exposed through `useSyncExternalStore` so every
 * component reacts when it changes.
 */

const STORAGE_KEY = 'npack-store:demo';

const listeners = new Set<() => void>();

function snapshot(): boolean {
  if (typeof window === 'undefined') return false;
  try {
    return window.localStorage.getItem(STORAGE_KEY) === '1';
  } catch {
    return false;
  }
}

export function isDemoMode(): boolean {
  return snapshot();
}

export function setDemoMode(enabled: boolean): void {
  try {
    if (enabled) {
      window.localStorage.setItem(STORAGE_KEY, '1');
    } else {
      window.localStorage.removeItem(STORAGE_KEY);
    }
  } catch {
    // ignore
  }
  listeners.forEach((listener) => listener());
}

export function subscribeDemo(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}
