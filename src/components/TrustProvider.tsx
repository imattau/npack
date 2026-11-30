import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';

import { useLoggedInAccounts } from '@/hooks/useLoggedInAccounts';
import { readTrustList, trustStorageKey, writeTrustList } from '@/lib/trust';

interface TrustContextValue {
  /** Lower-case hex publishers this person chose to trust. */
  trusted: string[];
  isTrusted: (pubkey: string) => boolean;
  add: (pubkey: string) => void;
  remove: (pubkey: string) => void;
  toggle: (pubkey: string) => void;
  clear: () => void;
}

const TrustContext = createContext<TrustContextValue | undefined>(undefined);

/**
 * The store's trust list is a client-side decision, exactly like
 * `[trust].publishers` in npack's config.toml. It is not published to Nostr
 * and it never changes what is shown unless the person asks to filter.
 */
export function TrustProvider({ children }: { children: ReactNode }) {
  const { currentUser } = useLoggedInAccounts();
  const storageKey = trustStorageKey(currentUser?.pubkey);
  const [trusted, setTrusted] = useState<string[]>(() => readTrustList(storageKey));

  useEffect(() => {
    setTrusted(readTrustList(storageKey));
  }, [storageKey]);

  const value = useMemo<TrustContextValue>(() => {
    const save = (next: string[]) => {
      const unique = Array.from(new Set(next));
      setTrusted(unique);
      writeTrustList(storageKey, unique);
    };

    return {
      trusted,
      isTrusted: (pubkey) => trusted.includes(pubkey.toLowerCase()),
      add: (pubkey) => {
        const key = pubkey.toLowerCase();
        if (!trusted.includes(key)) save([...trusted, key]);
      },
      remove: (pubkey) => {
        const key = pubkey.toLowerCase();
        save(trusted.filter((value) => value !== key));
      },
      toggle: (pubkey) => {
        const key = pubkey.toLowerCase();
        save(trusted.includes(key) ? trusted.filter((value) => value !== key) : [...trusted, key]);
      },
      clear: () => save([]),
    };
  }, [storageKey, trusted]);

  return <TrustContext.Provider value={value}>{children}</TrustContext.Provider>;
}

export function useTrust(): TrustContextValue {
  const context = useContext(TrustContext);
  if (!context) throw new Error('useTrust must be used within TrustProvider');
  return context;
}
