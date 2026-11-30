import { useState } from 'react';
import { Link } from 'react-router-dom';
import { useSeoMeta } from '@unhead/react';
import { nip19 } from 'nostr-tools';
import { ShieldCheck, ShieldOff, UserRoundX } from 'lucide-react';

import { Avatar, AvatarFallback, AvatarImage } from '@/components/ui/avatar';
import { Button } from '@/components/ui/button';
import { Chip } from '@/components/Chip';
import { Input } from '@/components/ui/input';
import { CopyButton } from '@/components/CopyButton';
import { TerminalBlock } from '@/components/TerminalBlock';
import { useTrust } from '@/components/TrustProvider';
import { usePublisherNames } from '@/components/PublisherNamesProvider';
import { useCatalogue } from '@/hooks/useCatalogue';
import { useLoggedInAccounts } from '@/hooks/useLoggedInAccounts';
import { toast } from '@/hooks/useToast';
import { packagesByPublisher } from '@/lib/npack/catalogue';
import { initialsFor, shortenNpub } from '@/lib/format';
import { decodePublisher } from '@/lib/npub';

export default function Trusted() {
  useSeoMeta({
    title: 'Trusted publishers — npack store',
    description:
      'The publishers you chose to trust in this store. Trust is a local client decision, kept per Nostr account; npack keeps its own list in config.toml.',
  });

  const { trusted, add, remove, clear } = useTrust();
  const [input, setInput] = useState('');
  const [error, setError] = useState<string | null>(null);
  const { nameFor, pictureFor } = usePublisherNames();
  const { catalogue } = useCatalogue();
  const { currentUser } = useLoggedInAccounts();

  return (
    <div className="container py-10">
      <div className="max-w-3xl">
        <p className="font-mono text-[11px] tracking-[0.16em] text-muted-foreground uppercase">
          Preferences
        </p>
        <h1 className="mt-2 text-3xl font-semibold tracking-tight">Trusted publishers</h1>
        <p className="mt-3 text-sm leading-relaxed text-muted-foreground">
          Trust is a client decision. This list belongs to{' '}
          {currentUser ? 'your signed-in Nostr account in this browser' : 'this browser'} — it is
          not published to relays and it does not change what the catalogue contains. Use it to
          highlight releases and to filter the catalogue down to publishers you have decided to
          follow.
        </p>
        {!currentUser && (
          <p className="mt-2 text-xs text-muted-foreground">
            Sign in to keep a separate list per Nostr account.
          </p>
        )}
      </div>

      <form
        className="mt-6 max-w-xl"
        onSubmit={(event) => {
          event.preventDefault();
          const value = input.trim();
          const pubkey = decodePublisher(value);
          if (!pubkey) {
            setError('Enter an npub, nprofile or 64-character hex public key.');
            return;
          }
          if (trusted.includes(pubkey)) {
            setError('That publisher is already on your list.');
            return;
          }
          add(pubkey);
          setInput('');
          setError(null);
          toast({
            title: 'Publisher added',
            description: 'Trust is local to this store; npack has its own [trust] list.',
          });
        }}
      >
        <label htmlFor="trust-pubkey" className="text-sm font-medium">
          Trust a publisher by key
        </label>
        <div className="mt-2 flex gap-2">
          <Input
            id="trust-pubkey"
            value={input}
            onChange={(event) => {
              setInput(event.target.value);
              setError(null);
            }}
            placeholder="npub1… or 64-character hex key"
            className="font-mono text-xs"
            spellCheck={false}
            autoComplete="off"
          />
          <Button type="submit" variant="outline" disabled={!input.trim()}>
            Add
          </Button>
        </div>
        {error && <p className="mt-1.5 text-xs text-destructive">{error}</p>}
        <p className="mt-1.5 text-xs text-muted-foreground">
          A name is not an identity; paste the key you mean to trust.
        </p>
      </form>

      <div className="mt-8 grid gap-8 lg:grid-cols-[1fr_20rem] lg:items-start">
        <div>
          <div className="flex items-center justify-between gap-3">
            <h2 className="text-sm font-medium">
              {trusted.length} publisher{trusted.length === 1 ? '' : 's'}
            </h2>
            {trusted.length > 0 && (
              <Button variant="ghost" size="sm" onClick={clear}>
                Remove all
              </Button>
            )}
          </div>

          {trusted.length === 0 ? (
            <div className="mt-4 rounded-xl border border-dashed border-border bg-card/30 px-6 py-14 text-center">
              <ShieldOff className="mx-auto size-8 text-muted-foreground/60" />
              <h3 className="mt-4 font-medium">You have not trusted anyone yet</h3>
              <p className="mx-auto mt-2 max-w-md text-sm leading-relaxed text-muted-foreground">
                Open a package page and choose “Trust publisher”, or add the npub of a publisher
                you already know. Trust does not bypass signature or hash checks — it only tells
                this catalogue whose releases you care about.
              </p>
              <Button className="mt-5" size="sm" asChild>
                <Link to="/browse">Browse packages</Link>
              </Button>
            </div>
          ) : (
            <ul className="mt-4 divide-y divide-border/60 overflow-hidden rounded-xl border border-border/70 bg-card/30">
              {trusted.map((pubkey) => {
                let npub = pubkey;
                try {
                  npub = nip19.npubEncode(pubkey);
                } catch {
                  // keep the hex value
                }
                const packages = packagesByPublisher(catalogue, pubkey);
                const name = nameFor(pubkey);
                return (
                  <li key={pubkey} className="flex flex-wrap items-center gap-3 p-4">
                    <Avatar className="size-9">
                      <AvatarImage src={pictureFor(pubkey)} alt="" />
                      <AvatarFallback className="text-xs">{initialsFor(name)}</AvatarFallback>
                    </Avatar>
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <Link
                          to={`/publisher/${npub}`}
                          className="truncate text-sm font-medium hover:text-primary"
                        >
                          {name}
                        </Link>
                        <Chip tone="trusted">
                          <ShieldCheck className="size-3" />
                          trusted
                        </Chip>
                        {packages.length > 0 && (
                          <Chip tone="muted">
                            {packages.length} package{packages.length === 1 ? '' : 's'}
                          </Chip>
                        )}
                      </div>
                      <div className="mt-0.5 flex items-center gap-1.5">
                        <span className="truncate font-mono text-[11px] text-muted-foreground">
                          {shortenNpub(npub)}
                        </span>
                        <CopyButton
                          value={npub}
                          iconOnly
                          size="icon-xs"
                          variant="ghost"
                          toastTitle="npub copied"
                        />
                      </div>
                    </div>
                    <Button variant="ghost" size="sm" onClick={() => remove(pubkey)}>
                      <UserRoundX />
                      Remove
                    </Button>
                  </li>
                );
              })}
            </ul>
          )}
        </div>

        <aside className="space-y-4">
          <div className="rounded-xl border border-border/80 bg-card/60 p-4">
            <h2 className="text-xs font-medium tracking-[0.12em] text-muted-foreground uppercase">
              npack's own trust list
            </h2>
            <p className="mt-2 text-xs leading-relaxed text-muted-foreground">
              The CLI is a separate client with its own list in{' '}
              <span className="font-mono">config.toml</span>. Add the same key there so installs
              and this catalogue agree.
            </p>
            <TerminalBlock
              className="mt-3"
              label="terminal"
              code={'npack trust add <npub>\nnpack trust list --names'}
            />
          </div>

          <div className="rounded-xl border border-border/70 bg-card/30 p-4 text-xs leading-relaxed text-muted-foreground">
            <p className="font-medium text-foreground/80">What trust does not do</p>
            <ul className="mt-2 list-disc space-y-1.5 pl-4">
              <li>It does not verify a package for you.</li>
              <li>It does not override a revocation.</li>
              <li>It does not make a mirrored download trustworthy.</li>
            </ul>
            <p className="mt-3">
              Signatures prove who signed; the SHA-256 proves which bytes belong to the release.
              Nothing else is assumed.
            </p>
          </div>
        </aside>
      </div>
    </div>
  );
}
