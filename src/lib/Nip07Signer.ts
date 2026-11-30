import type { NostrEvent, NostrSigner } from '@nostrify/types';
import { verifyEvent } from 'nostr-tools';

import { awaitNip07Provider, getNip07Provider, hasGetSigner, type Nip07Provider } from '@/lib/nip07';

/**
 * A NIP-07 browser-extension signer, normalizing behavior across extensions
 * as Nostrify's `NBrowserSigner` does.
 *
 * Given the login's `pubkey`, it acts as that account through the
 * extension's `getSigner(pubkey)` where the extension offers it (Din and
 * Tenna do), so switching accounts in the extension doesn't change who the
 * app signs as. A `NotFoundError` from `getSigner` (the extension no longer
 * gives this site that account) is passed on, never answered by acting as
 * another account. Extensions without `getSigner` are called directly.
 */
export class Nip07Signer implements NostrSigner {
  readonly #pubkey: string | undefined;
  readonly #timeout: number;
  #pinned: Promise<NostrSigner> | undefined;

  constructor(opts?: { pubkey?: string; timeout?: number }) {
    this.#pubkey = opts?.pubkey;
    this.#timeout = opts?.timeout ?? 3000;
  }

  /** The signer to call: pinned to the login's account when the extension can, else `window.nostr`. */
  protected async signer(): Promise<Nip07Provider> {
    const nostr = await awaitNip07Provider(this.#timeout);
    if (!this.#pubkey || !hasGetSigner(nostr)) return nostr;
    if (!this.#pinned) {
      const pinned = nostr.getSigner(this.#pubkey);
      this.#pinned = pinned;
      // Ask again next time: the account may be given back to the site.
      pinned.catch(() => {
        if (this.#pinned === pinned) this.#pinned = undefined;
      });
    }
    return this.#pinned;
  }

  async getPublicKey(): Promise<string> {
    const pubkey = await (await this.signer()).getPublicKey();
    if (typeof pubkey !== 'string') {
      throw new Error(`Nostr public key retrieval failed: expected string, got ${JSON.stringify(pubkey)}`);
    }
    return pubkey;
  }

  async signEvent(event: Omit<NostrEvent, 'id' | 'pubkey' | 'sig'>): Promise<NostrEvent> {
    const signed = await (await this.signer()).signEvent(event);
    if (typeof signed !== 'object' || !signed || !signed.id || !signed.pubkey || !signed.sig) {
      throw new Error(
        `Nostr event signing failed: expected object with id, pubkey, and sig, got ${JSON.stringify(signed)}`,
      );
    }
    // Rebuilt from the NIP-01 fields alone, which also drops nostr-tools'
    // cached `verifiedSymbol`, so the signature is really checked.
    const normalized: NostrEvent = {
      id: signed.id,
      pubkey: signed.pubkey,
      kind: signed.kind,
      content: signed.content,
      tags: signed.tags,
      created_at: signed.created_at,
      sig: signed.sig,
    };
    if (!verifyEvent(normalized)) {
      throw new Error('Nostr event signing failed: the extension returned an invalid event');
    }
    return normalized;
  }

  async getRelays(): Promise<Record<string, { read: boolean; write: boolean }>> {
    const signer = await this.signer();
    if (!signer.getRelays) return {};
    const relays = await signer.getRelays();
    if (typeof relays !== 'object' || relays === null) {
      throw new Error(`Nostr getRelays failed: expected object, got ${JSON.stringify(relays)}`);
    }
    return relays;
  }

  get nip04(): NostrSigner['nip04'] {
    return this.#cipher('nip04', 'NIP-04');
  }

  get nip44(): NostrSigner['nip44'] {
    return this.#cipher('nip44', 'NIP-44');
  }

  /**
   * Undefined when a loaded extension lacks the scheme; otherwise (including
   * before the extension has loaded) a wrapper that waits for it.
   */
  #cipher(scheme: 'nip04' | 'nip44', label: string): NostrSigner['nip44'] {
    const loaded = getNip07Provider();
    if (loaded && !loaded[scheme]) return undefined;

    const run = async (op: 'encrypt' | 'decrypt', pubkey: string, text: string): Promise<string> => {
      const what = `${label} ${op === 'encrypt' ? 'encryption' : 'decryption'}`;
      const cipher = (await this.signer())[scheme];
      if (!cipher) throw new Error(`${what} not supported by extension`);
      const result = await cipher[op](pubkey, text);
      if (typeof result !== 'string') {
        throw new Error(`${what} failed: expected string result, got ${JSON.stringify(result)}`);
      }
      return result;
    };

    return {
      encrypt: (pubkey, plaintext) => run('encrypt', pubkey, plaintext),
      decrypt: (pubkey, ciphertext) => run('decrypt', pubkey, ciphertext),
    };
  }
}
