import { useMemo } from 'react';
import { Link, useParams } from 'react-router-dom';
import { useSeoMeta } from '@unhead/react';
import {
  ArrowLeft,
  ArrowRight,
  BadgeCheck,
  CalendarDays,
  Copy,
  ExternalLink,
  KeyRound,
  PackageOpen,
  Radio,
} from 'lucide-react';

import { Avatar, AvatarFallback, AvatarImage } from '@/components/ui/avatar';
import { Button } from '@/components/ui/button';
import { Skeleton } from '@/components/ui/skeleton';
import { Chip } from '@/components/Chip';
import { CopyButton } from '@/components/CopyButton';
import { PackageCard } from '@/components/PackageCard';
import { TrustButton } from '@/components/TrustButton';
import { useCatalogue } from '@/hooks/useCatalogue';
import { usePublisher } from '@/hooks/usePublisher';
import { useLoggedInAccounts } from '@/hooks/useLoggedInAccounts';
import { packagesByPublisher } from '@/lib/npack/catalogue';
import { decodePublisher, npubFor } from '@/lib/npub';
import { formatDate, formatNumber, initialsFor, shortenHex } from '@/lib/format';

export default function PublisherPage() {
  const params = useParams<{ npub: string }>();
  const pubkey = decodePublisher(params.npub);
  const publisher = usePublisher(pubkey ?? undefined);
  const { catalogue, isLoading } = useCatalogue();
  const { currentUser } = useLoggedInAccounts();

  const packages = useMemo(
    () => (pubkey ? packagesByPublisher(catalogue, pubkey) : []),
    [catalogue, pubkey],
  );
  const releases = packages.reduce((total, item) => total + item.releaseCount, 0);
  const categories = Array.from(
    new Set(packages.flatMap((item) => item.latest.listing.categories)),
  );
  const firstPublished = packages.length
    ? Math.min(...packages.map((item) => item.firstPublishedAt))
    : undefined;
  const isYou = !!pubkey && currentUser?.pubkey === pubkey;

  useSeoMeta({
    title: publisher.displayName === '' ? 'Publisher — npack store' : `${publisher.displayName} — npack store`,
    description:
      publisher.about ??
      'Software published as signed npack releases on Nostr, with content-addressed artifacts.',
  });

  if (!pubkey) {
    return (
      <div className="container py-20 text-center">
        <h1 className="text-2xl font-semibold tracking-tight">That publisher key is not valid</h1>
        <p className="mt-2 text-sm text-muted-foreground">
          Publisher pages use a Nostr npub or a hex public key.
        </p>
        <Button className="mt-6" asChild>
          <Link to="/browse">
            <ArrowLeft />
            Back to the catalogue
          </Link>
        </Button>
      </div>
    );
  }

  return (
    <div className="container py-10">
      <nav className="flex items-center gap-1.5 text-xs text-muted-foreground">
        <Link to="/browse" className="hover:text-foreground">
          Catalogue
        </Link>
        <span aria-hidden="true">/</span>
        <span className="text-foreground/80">Publisher</span>
      </nav>

      <header className="mt-5 flex flex-col gap-6 border-b border-border/70 pb-8 sm:flex-row sm:items-start">
        <Avatar className="size-20 rounded-2xl sm:size-24">
          <AvatarImage src={publisher.picture} alt="" className="rounded-2xl" />
          <AvatarFallback className="rounded-2xl bg-muted text-xl font-semibold">
            {initialsFor(publisher.displayName)}
          </AvatarFallback>
        </Avatar>

        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h1 className="text-2xl font-semibold tracking-tight sm:text-3xl">
              {publisher.displayName}
            </h1>
            {publisher.verified && (
              <Chip tone="trusted">
                <BadgeCheck className="size-3" />
                NIP-05 verified
              </Chip>
            )}
            {isYou && <Chip tone="accent">this is you</Chip>}
          </div>

          {publisher.nip05.identifier && (
            <p className="mt-1 font-mono text-xs text-muted-foreground">
              {publisher.nip05.identifier}
              {!publisher.verified && publisher.nip05.status !== 'checking' && (
                <span className="ml-2 text-attention">claimed, not verified</span>
              )}
            </p>
          )}

          {publisher.about && (
            <p className="mt-3 max-w-2xl text-sm leading-relaxed whitespace-pre-line text-muted-foreground">
              {publisher.about}
            </p>
          )}

          <div className="mt-4 flex flex-wrap items-center gap-2">
            <TrustButton pubkey={pubkey} />
            <CopyButton
              value={npubFor(pubkey)}
              label="Copy npub"
              variant="outline"
              toastTitle="Publisher npub copied"
            />
            {publisher.website && (
              <Button variant="ghost" size="sm" asChild>
                <a href={publisher.website} target="_blank" rel="noreferrer noopener">
                  <ExternalLink />
                  Website
                </a>
              </Button>
            )}
            {isYou && (
              <Button size="sm" asChild>
                <Link to="/publish">
                  Publish a release
                  <ArrowRight />
                </Link>
              </Button>
            )}
          </div>
        </div>
      </header>

      <div className="mt-6 grid gap-8 lg:grid-cols-[1fr_19rem] lg:items-start">
        <div>
          <div className="flex items-end justify-between">
            <h2 className="text-sm font-medium tracking-tight">
              Packages <span className="font-mono text-xs text-muted-foreground">({packages.length})</span>
            </h2>
            <span className="text-xs text-muted-foreground">
              {formatNumber(releases)} release{releases === 1 ? '' : 's'}
            </span>
          </div>

          {isLoading && packages.length === 0 ? (
            <div className="mt-4 grid gap-3 sm:grid-cols-2">
              <Skeleton className="h-56 rounded-xl" />
              <Skeleton className="h-56 rounded-xl" />
            </div>
          ) : packages.length > 0 ? (
            <div className="mt-4 grid gap-3 sm:grid-cols-2">
              {packages.map((item) => (
                <PackageCard key={item.name} item={item} />
              ))}
            </div>
          ) : (
            <div className="mt-4 rounded-xl border border-dashed border-border bg-card/30 px-6 py-14 text-center">
              <PackageOpen className="mx-auto size-8 text-muted-foreground/60" />
              <h3 className="mt-4 font-medium">No packages from this key yet</h3>
              <p className="mx-auto mt-2 max-w-md text-sm leading-relaxed text-muted-foreground">
                Signed releases authored by this publisher would appear here. If you expected
                something, the relay may not carry the release, or the catalogue may need a
                refresh.
              </p>
              {isYou ? (
                <Button className="mt-5" size="sm" asChild>
                  <Link to="/publish">Publish your first release</Link>
                </Button>
              ) : (
                <Button className="mt-5" variant="outline" size="sm" asChild>
                  <Link to="/browse">Browse the catalogue</Link>
                </Button>
              )}
            </div>
          )}
        </div>

        <aside className="space-y-4 lg:sticky lg:top-24">
          <div className="rounded-xl border border-border/80 bg-card/60 p-4">
            <h2 className="text-xs font-medium tracking-[0.12em] text-muted-foreground uppercase">
              At a glance
            </h2>
            <dl className="mt-3 space-y-2.5 text-sm">
              <div className="flex items-center justify-between gap-3">
                <dt className="flex items-center gap-1.5 text-muted-foreground">
                  <PackageOpen className="size-3.5" />
                  Packages
                </dt>
                <dd className="font-mono">{packages.length}</dd>
              </div>
              <div className="flex items-center justify-between gap-3">
                <dt className="flex items-center gap-1.5 text-muted-foreground">
                  <Radio className="size-3.5" />
                  Releases
                </dt>
                <dd className="font-mono">{releases}</dd>
              </div>
              {firstPublished && (
                <div className="flex items-center justify-between gap-3">
                  <dt className="flex items-center gap-1.5 text-muted-foreground">
                    <CalendarDays className="size-3.5" />
                    First seen
                  </dt>
                  <dd className="text-xs">{formatDate(firstPublished)}</dd>
                </div>
              )}
            </dl>
            {categories.length > 0 && (
              <div className="mt-3 flex flex-wrap gap-1 border-t border-border/60 pt-3">
                {categories.slice(0, 8).map((category) => (
                  <Chip key={category} tone="muted">
                    {category}
                  </Chip>
                ))}
              </div>
            )}
          </div>

          <div className="rounded-xl border border-border/80 bg-card/60 p-4">
            <h2 className="flex items-center gap-1.5 text-xs font-medium tracking-[0.12em] text-muted-foreground uppercase">
              <KeyRound className="size-3.5" />
              Identity
            </h2>
            <p className="mt-3 text-xs leading-relaxed text-muted-foreground">
              A publisher is a Nostr key. The name is a convenience; npack compares the key.
            </p>
            <div className="mt-3 space-y-2">
              <div>
                <div className="text-[10px] tracking-wide text-muted-foreground uppercase">npub</div>
                <div className="mt-0.5 flex items-start gap-1">
                  <code className="min-w-0 flex-1 text-[11px] break-all">{npubFor(pubkey)}</code>
                  <CopyButton value={npubFor(pubkey)} iconOnly size="icon-xs" variant="ghost" />
                </div>
              </div>
              <div>
                <div className="text-[10px] tracking-wide text-muted-foreground uppercase">hex</div>
                <div className="mt-0.5 flex items-start gap-1">
                  <code className="min-w-0 flex-1 text-[11px] break-all text-muted-foreground">
                    {pubkey}
                  </code>
                  <CopyButton
                    value={pubkey}
                    iconOnly
                    size="icon-xs"
                    variant="ghost"
                    toastTitle="Public key copied"
                  />
                </div>
              </div>
              {publisher.nip05.status === 'verified' && (
                <p className="flex items-center gap-1.5 text-xs text-trusted">
                  <BadgeCheck className="size-3.5" />
                  {publisher.nip05.domain} confirms this key
                </p>
              )}
            </div>
          </div>

          <div className="rounded-xl border border-border/70 bg-card/30 p-4 text-xs leading-relaxed text-muted-foreground">
            <p className="flex items-center gap-1.5 font-medium text-foreground/80">
              <Copy className="size-3.5" />
              Check by key, not name
            </p>
            <p className="mt-2">
              Another publisher can copy a display name but not a signature. On a package page,
              compare the full publisher key with the one you meant to trust.
            </p>
          </div>
        </aside>
      </div>

      {packages.length > 0 && (
        <p className="mt-8 font-mono text-[11px] text-muted-foreground/70">
          key {shortenHex(pubkey)} · {packages.length} package
          {packages.length === 1 ? '' : 's'} on this catalogue
        </p>
      )}
    </div>
  );
}
