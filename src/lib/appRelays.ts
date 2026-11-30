import type { RelayMetadata } from '@/contexts/AppContext';

/**
 * App default relays.
 *
 * These are npack's own built-in discovery relays (npack-cli's DEFAULT_RELAYS),
 * so the store starts from the same place a fresh `npack search` does. When a
 * person signs in, NostrSync replaces them with their NIP-65 read relays.
 */
export const APP_RELAYS: RelayMetadata = {
  relays: [
    { url: 'wss://relay.damus.io/', read: true, write: true },
    { url: 'wss://nos.lol/', read: true, write: true },
    { url: 'wss://relay.primal.net/', read: true, write: true },
  ],
  updatedAt: 0,
};
