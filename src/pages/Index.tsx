import { useMemo, useState } from 'react';
import { Link, useNavigate } from 'react-router-dom';
import { useSeoMeta } from '@unhead/react';
import { nip19 } from 'nostr-tools';
import {
  ArrowRight,
  BadgeCheck,
  Boxes,
  FlaskConical,
  KeyRound,
  PackageOpen,
  Radio,
  RefreshCw,
  Search,
  ShieldCheck,
  Terminal,
} from 'lucide-react';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Skeleton } from '@/components/ui/skeleton';
import { Chip } from '@/components/Chip';
import { PackageCard } from '@/components/PackageCard';
import { NpackMark } from '@/components/Brand';
import { PackageIcon } from '@/components/PackageIcon';
import { PublisherTag } from '@/components/PublisherTag';
import { TerminalBlock } from '@/components/TerminalBlock';
import { useCatalogue } from '@/hooks/useCatalogue';
import { catalogueStats, categoryCounts } from '@/lib/npack/catalogue';
import { setDemoMode } from '@/lib/npack/demoMode';
import type { NpackPackage } from '@/lib/npack/types';
import { formatNumber, formatRelative, shortenHex } from '@/lib/format';

const STEPS = [
  {
    icon: KeyRound,
    title: 'Publish',
    body: 'The publisher signs a kind:9900 release event and a kind:1063 artifact event, then uploads the .npk to any Blossom server.',
    meta: 'signed metadata',
  },
  {
    icon: Radio,
    title: 'Discover',
    body: 'Relays carry the signed events. The store reads them from the relays you already use — your NIP-65 list when signed in.',
    meta: 'no central index',
  },
  {
    icon: Terminal,
    title: 'Install',
    body: 'npack resolves dependencies, downloads the artifact, checks its SHA-256, and installs under an exclusive store lock.',
    meta: 'verified bytes',
  },
];

const GUARANTEES = [
  {
    icon: BadgeCheck,
    title: 'The publisher is the identity',
    body: 'A package is identified by its publisher key and name, not by whoever runs the index. Signatures are checked locally.',
  },
  {
    icon: ShieldCheck,
    title: 'The hash decides',
    body: 'A relay, mirror or proxy can hand over any bytes it likes. npack installs them only if they match the signed SHA-256.',
  },
  {
    icon: RefreshCw,
    title: 'Revocation survives deletion',
    body: 'A signed kind:9901 revocation stays effective even when a relay keeps a copy of the original release.',
  },
  {
    icon: Boxes,
    title: 'Dependencies come first',
    body: 'Declared dependencies and runtime capabilities are resolved before anything is staged, with conflicts rejected.',
  },
];

function HeroSearch() {
  const [value, setValue] = useState('');
  const navigate = useNavigate();

  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        const query = value.trim();
        navigate(query ? `/browse?q=${encodeURIComponent(query)}` : '/browse');
      }}
      className="relative mt-8 max-w-xl"
    >
      <Search className="pointer-events-none absolute top-1/2 left-4 size-5 -translate-y-1/2 text-muted-foreground" />
      <Input
        value={value}
        onChange={(event) => setValue(event.target.value)}
        placeholder="Search software"
        aria-label="Search software"
        className="h-14 rounded-xl border-border bg-card/70 pr-16 pl-12 text-base sm:pr-32 shadow-sm backdrop-blur"
      />
      <Button type="submit" size="lg" className="absolute top-2 right-2 h-10 rounded-lg px-3 sm:px-4">
        <span className="hidden sm:inline">Search</span>
        <ArrowRight />
      </Button>
    </form>
  );
}

function Stat({ value, label }: { value: number | null; label: string }) {
  return (
    <div className="border-l border-border/70 pl-4">
      <div className="font-mono text-2xl font-semibold tracking-tight tabular-nums">
        {value === null ? '—' : formatNumber(value)}
      </div>
      <div className="mt-0.5 text-xs text-muted-foreground">{label}</div>
    </div>
  );
}

function ReleasePreview({ item }: { item?: NpackPackage }) {
  const release = item?.latest;
  const name = release?.name ?? 'npack';
  const version = release?.version ?? '0.9.4';

  let npub = '';
  if (release) {
    try {
      npub = nip19.npubEncode(release.pubkey);
    } catch {
      npub = release.pubkey;
    }
  }

  return (
    <div className="relative min-w-0">
      <div
        aria-hidden="true"
        className="absolute -inset-6 rounded-[2rem] bg-primary/10 blur-3xl"
      />
      <div className="relative overflow-hidden rounded-2xl border border-border/80 bg-card/85 shadow-2xl backdrop-blur min-w-0">
        <div className="flex items-center justify-between border-b border-border/70 px-4 py-2.5">
          <span className="font-mono text-[10.5px] tracking-[0.12em] text-muted-foreground uppercase">
            kind:9900 · release
          </span>
          <span className="inline-flex items-center gap-1.5 text-[11px] text-trusted">
            <BadgeCheck className="size-3.5" />
            signature valid
          </span>
        </div>

        <div className="space-y-5 p-5">
          <div className="flex items-start gap-3">
            <PackageIcon name={name} icon={release?.listing.icon} size="md" />
            <div className="min-w-0">
              <div className="flex items-baseline gap-2">
                <span className="truncate font-medium tracking-tight">{name}</span>
                <span className="font-mono text-[11px] text-muted-foreground">v{version}</span>
              </div>
              {release ? (
                <PublisherTag pubkey={release.pubkey} className="mt-0.5 text-xs" />
              ) : (
                <span className="mt-0.5 block font-mono text-xs text-muted-foreground">
                  npub1… example release
                </span>
              )}
            </div>
          </div>

          <dl className="space-y-1.5 rounded-lg border border-border/60 bg-background/50 p-3 font-mono text-[11px]">
            {[
              ['x', release ? shortenHex(release.sha256) : '8f3a…c9d2'],
              ['artifact', 'kind:1063 · NIP-94'],
              ['os / arch', release ? `${release.os} / ${release.arch}` : 'linux / x86_64'],
              [
                'depends',
                release?.details.depends.length
                  ? `${release.details.depends[0].name} ${release.details.depends[0].requirement}`
                  : 'none declared',
              ],
            ].map(([key, value]) => (
              <div key={key} className="flex items-baseline justify-between gap-6">
                <dt className="text-muted-foreground">{key}</dt>
                <dd className="min-w-0 truncate text-foreground/85">{value}</dd>
              </div>
            ))}
          </dl>

          <div className="rounded-lg border border-border/60 bg-muted/40 px-3 py-2.5 font-mono text-[11px] break-all whitespace-pre-wrap">
            <span className="text-muted-foreground">$ </span>
            <span className="text-foreground/90">
              npack install {npub ? `${npub}/${name}` : '<publisher>/<name>'} --user
            </span>
          </div>

          <p className="text-[11px] leading-relaxed text-muted-foreground">
            {release
              ? 'Read live from your relays. Copy the command into a terminal — this page never installs anything.'
              : 'An example of the signed metadata npack reads. Search to find real releases on your relays.'}
          </p>
        </div>
      </div>
    </div>
  );
}

function EmptyCatalogue({ onRefresh, refreshing }: { onRefresh: () => void; refreshing: boolean }) {
  return (
    <div className="rounded-xl border border-dashed border-border bg-card/40 p-6 sm:p-8">
      <div className="flex flex-col gap-4 sm:flex-row sm:items-start">
        <div className="flex size-10 shrink-0 items-center justify-center rounded-lg border border-border bg-muted/50">
          <PackageOpen className="size-5 text-muted-foreground" />
        </div>
        <div className="min-w-0 flex-1">
          <h3 className="font-medium">No releases on these relays yet</h3>
          <p className="mt-1 max-w-2xl text-sm leading-relaxed text-muted-foreground">
            The catalogue is built from signed kind:9900 events published to the relays you
            read. If a publisher has not announced anything yet, there is nothing to show. You
            can refresh, or look around a clearly-labelled sample catalogue.
          </p>
          <div className="mt-4 flex flex-wrap gap-2">
            <Button variant="outline" size="sm" onClick={onRefresh} disabled={refreshing}>
              <RefreshCw className={refreshing ? 'animate-spin' : undefined} />
              Refresh relays
            </Button>
            <Button variant="ghost" size="sm" onClick={() => setDemoMode(true)}>
              <FlaskConical />
              View sample catalogue
            </Button>
            <Button variant="ghost" size="sm" asChild>
              <Link to="/publish">
                Publish the first release
                <ArrowRight />
              </Link>
            </Button>
          </div>
        </div>
      </div>
    </div>
  );
}

export default function Index() {
  useSeoMeta({
    title: 'npack store — signed software, discoverable',
    description:
      'Browse software published as signed Nostr events and installable with npack. Releases are publisher-signed, artifacts are content-addressed, and every hash is verified.',
  });

  const { catalogue, isLoading, isRefreshing, refresh, error, fetchedAt, relays, demo } = useCatalogue();
  const stats = useMemo(
    () => (catalogue ? catalogueStats(catalogue) : null),
    [catalogue],
  );
  const categories = useMemo(
    () => (catalogue ? categoryCounts(catalogue.packages) : []),
    [catalogue],
  );
  const recent = catalogue?.packages.filter((item) => !item.revoked).slice(0, 6) ?? [];
  const feature =
    catalogue?.packages.find((item) => item.name === 'npack' && !item.revoked) ??
    catalogue?.packages.find((item) => !item.revoked) ??
    catalogue?.packages[0];
  const npackSelf = catalogue?.packages.find((item) => item.name === 'npack');

  let installCommand = 'npack install <publisher>/npack --user';
  if (npackSelf) {
    try {
      installCommand = `npack install ${nip19.npubEncode(npackSelf.publisher)}/npack --user`;
    } catch {
      installCommand = `npack install ${npackSelf.publisher}/npack --user`;
    }
  }

  return (
    <>
      {/* Hero */}
      <section className="relative overflow-hidden border-b border-border/70">
        <div aria-hidden="true" className="surface-grid pointer-events-none absolute inset-0" />
        <div className="container relative grid gap-14 py-16 lg:grid-cols-[1.1fr_0.9fr] lg:items-center lg:py-24">
          <div className="animate-rise">
            <Chip tone="accent" className="font-mono tracking-wide">
              npack protocol v1 · catalogue
            </Chip>
            <h1 className="mt-5 text-4xl leading-[1.05] font-semibold tracking-tight sm:text-5xl lg:text-6xl">
              <span className="block text-gradient">Software, signed</span>
              <span className="block">by the people who make it.</span>
            </h1>
            <p className="mt-5 max-w-xl text-[15px] leading-relaxed text-muted-foreground">
              npack is a package manager built on Nostr. Publishers sign their releases, artifacts
              live on content-addressed servers, and the client verifies every hash before
              installing. This is the catalogue — search it, inspect it, then install from your
              terminal.
            </p>

            <HeroSearch />

            <div className="mt-6 flex flex-wrap items-center gap-x-5 gap-y-2 text-xs text-muted-foreground">
              <span className="inline-flex items-center gap-1.5">
                <ShieldCheck className="size-3.5 text-trusted" />
                SHA-256 checked
              </span>
              <span className="inline-flex items-center gap-1.5">
                <Radio className="size-3.5" />
                relay-native
              </span>
              <span className="inline-flex items-center gap-1.5">
                <Boxes className="size-3.5" />
                dependency-aware
              </span>
              <Link
                to="/trusted"
                className="ml-auto hidden text-xs text-muted-foreground underline-offset-4 hover:text-foreground hover:underline sm:inline"
              >
                Manage trusted publishers
              </Link>
            </div>

            <div className="mt-10 grid max-w-xl grid-cols-2 gap-y-5 sm:grid-cols-4">
              <Stat value={stats?.packages ?? null} label="packages" />
              <Stat value={stats?.publishers ?? null} label="publishers" />
              <Stat value={stats?.releases ?? null} label="releases" />
              <Stat value={stats?.categories ?? null} label="categories" />
            </div>
          </div>

          <div className="animate-rise min-w-0 lg:pl-4">
            <ReleasePreview item={feature} />
          </div>
        </div>
      </section>

      {/* How it works */}
      <section className="border-b border-border/70">
        <div className="container py-16">
          <div className="flex flex-wrap items-end justify-between gap-4">
            <div>
              <p className="font-mono text-[11px] tracking-[0.16em] text-muted-foreground uppercase">
                How it fits together
              </p>
              <h2 className="mt-2 text-2xl font-semibold tracking-tight sm:text-3xl">
                Relays carry metadata. Blossom carries bytes.
              </h2>
            </div>
            <Link
              to="/about"
              className="inline-flex items-center gap-1.5 text-sm text-muted-foreground hover:text-foreground"
            >
              Read the protocol overview
              <ArrowRight className="size-4" />
            </Link>
          </div>

          <div className="mt-8 grid gap-4 md:grid-cols-3">
            {STEPS.map((step, index) => {
              const Icon = step.icon;
              return (
                <div
                  key={step.title}
                  className="relative rounded-xl border border-border/80 bg-card/50 p-5 transition-colors hover:bg-card"
                >
                  <div className="flex items-center justify-between">
                    <div className="flex size-9 items-center justify-center rounded-lg border border-primary/25 bg-primary/10 text-primary">
                      <Icon className="size-4" />
                    </div>
                    <span className="font-mono text-[11px] text-muted-foreground">
                      0{index + 1}
                    </span>
                  </div>
                  <h3 className="mt-4 font-medium tracking-tight">{step.title}</h3>
                  <p className="mt-1.5 text-sm leading-relaxed text-muted-foreground">
                    {step.body}
                  </p>
                  <p className="mt-4 font-mono text-[10px] tracking-[0.14em] text-muted-foreground/70 uppercase">
                    {step.meta}
                  </p>
                </div>
              );
            })}
          </div>
        </div>
      </section>

      {/* Categories */}
      <section className="border-b border-border/70">
        <div className="container py-14">
          <div className="flex flex-wrap items-end justify-between gap-4">
            <div>
              <p className="font-mono text-[11px] tracking-[0.16em] text-muted-foreground uppercase">
                Browse
              </p>
              <h2 className="mt-2 text-2xl font-semibold tracking-tight">Categories</h2>
            </div>
            <Link
              to="/browse"
              className="inline-flex items-center gap-1.5 text-sm text-muted-foreground hover:text-foreground"
            >
              All packages
              <ArrowRight className="size-4" />
            </Link>
          </div>

          {isLoading ? (
            <div className="mt-6 grid gap-2 sm:grid-cols-2 lg:grid-cols-4">
              {Array.from({ length: 8 }).map((_, index) => (
                <Skeleton key={index} className="h-12 rounded-lg" />
              ))}
            </div>
          ) : categories.length > 0 ? (
            <div className="mt-6 grid gap-2 sm:grid-cols-2 lg:grid-cols-4">
              {categories.slice(0, 8).map((category) => (
                <Link
                  key={category.name}
                  to={`/browse?category=${encodeURIComponent(category.name)}`}
                  className="group flex items-center justify-between gap-3 rounded-lg border border-border/70 bg-card/40 px-4 py-3 transition-colors hover:border-primary/30 hover:bg-card"
                >
                  <span className="truncate text-sm">{category.name}</span>
                  <span className="font-mono text-[11px] text-muted-foreground group-hover:text-foreground">
                    {category.count}
                  </span>
                </Link>
              ))}
            </div>
          ) : (
            <p className="mt-6 rounded-lg border border-dashed border-border px-4 py-6 text-sm text-muted-foreground">
              Categories appear when publishers include them in a release listing.
            </p>
          )}
        </div>
      </section>

      {/* Recent packages */}
      <section className="border-b border-border/70">
        <div className="container py-14">
          <div className="flex flex-wrap items-end justify-between gap-4">
            <div>
              <p className="font-mono text-[11px] tracking-[0.16em] text-muted-foreground uppercase">
                Recently published
              </p>
              <h2 className="mt-2 text-2xl font-semibold tracking-tight">Fresh on the relays</h2>
              <p className="mt-1 text-xs text-muted-foreground">
                {demo
                  ? 'Sample catalogue — demonstration data, not read from relays'
                  : fetchedAt
                    ? `Updated ${formatRelative(fetchedAt)} · ${relays.length} relay${relays.length === 1 ? '' : 's'}`
                    : 'Reading relays…'}
              </p>
            </div>
            <div className="flex items-center gap-3">
              <Button variant="ghost" size="sm" onClick={() => refresh()} disabled={isRefreshing}>
                <RefreshCw className={isRefreshing ? 'animate-spin' : undefined} />
                Refresh
              </Button>
              <Link
                to="/browse"
                className="inline-flex items-center gap-1.5 text-sm text-muted-foreground hover:text-foreground"
              >
                Browse all
                <ArrowRight className="size-4" />
              </Link>
            </div>
          </div>

          {error && !catalogue && (
            <p className="mt-6 rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">
              Relays could not be reached: {error.message}
            </p>
          )}

          {isLoading ? (
            <div className="mt-6 grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
              {Array.from({ length: 6 }).map((_, index) => (
                <Skeleton key={index} className="h-56 rounded-xl" />
              ))}
            </div>
          ) : recent.length > 0 ? (
            <div className="mt-6 grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
              {recent.map((item) => (
                <PackageCard key={`${item.publisher}/${item.name}`} item={item} />
              ))}
            </div>
          ) : (
            <div className="mt-6">
              <EmptyCatalogue onRefresh={() => refresh()} refreshing={isRefreshing} />
            </div>
          )}
        </div>
      </section>

      {/* Guarantees */}
      <section className="border-b border-border/70">
        <div className="container grid gap-10 py-16 lg:grid-cols-[0.9fr_1.1fr] lg:items-start">
          <div>
            <p className="font-mono text-[11px] tracking-[0.16em] text-muted-foreground uppercase">
              Security model
            </p>
            <h2 className="mt-2 text-2xl font-semibold tracking-tight sm:text-3xl">
              Discovery is transport. Verification is local.
            </h2>
            <p className="mt-4 max-w-md text-sm leading-relaxed text-muted-foreground">
              Anyone can run a relay, a mirror or this store. None of them is trusted with the
              decision to install. Signatures prove who published a release; the signed hash
              proves which bytes belong to it.
            </p>
            <div className="mt-6">
              <TerminalBlock
                label="verify a release"
                code={'npack inspect ./myapp-1.0.0.npk\nnpack verify ./myapp-1.0.0.npk'}
              />
            </div>
            <Link
              to="/about#security"
              className="mt-5 inline-flex items-center gap-1.5 text-sm text-muted-foreground hover:text-foreground"
            >
              Read the full security model
              <ArrowRight className="size-4" />
            </Link>
          </div>

          <div className="grid gap-3 sm:grid-cols-2">
            {GUARANTEES.map((item) => {
              const Icon = item.icon;
              return (
                <div
                  key={item.title}
                  className="rounded-xl border border-border/80 bg-card/50 p-4"
                >
                  <Icon className="size-4 text-primary" />
                  <h3 className="mt-3 text-sm font-medium">{item.title}</h3>
                  <p className="mt-1 text-[13px] leading-relaxed text-muted-foreground">
                    {item.body}
                  </p>
                </div>
              );
            })}
          </div>
        </div>
      </section>

      {/* Bootstrap + publish */}
      <section className="container py-16">
        <div className="grid gap-4 lg:grid-cols-2">
          <div className="rounded-2xl border border-border/80 bg-card/60 p-6 sm:p-8">
            <NpackMark className="mb-4 size-8" />
            <h2 className="text-xl font-semibold tracking-tight">Bootstrap npack itself</h2>
            <p className="mt-2 text-sm leading-relaxed text-muted-foreground">
              The first npack package is npack. A bootstrap binary installs every future release,
              including updates to itself. Use <span className="font-mono text-xs">--user</span>{' '}
              for your home directory or the system store for the whole machine.
            </p>
            <TerminalBlock className="mt-5" label="terminal" code={installCommand} />
            <div className="mt-4 flex flex-wrap gap-2">
              <Button variant="outline" size="sm" asChild>
                <Link to="/browse">
                  <Search />
                  Find software
                </Link>
              </Button>
              <Button variant="ghost" size="sm" asChild>
                <Link to="/about#status">
                  Project status
                  <ArrowRight />
                </Link>
              </Button>
            </div>
          </div>

          <div className="rounded-2xl border border-border/80 bg-card/60 p-6 sm:p-8">
            <KeyRound className="mb-4 size-6 text-primary" />
            <h2 className="text-xl font-semibold tracking-tight">Publishing is just signing</h2>
            <p className="mt-2 text-sm leading-relaxed text-muted-foreground">
              A release is a signed event, not an upload to a company. Sign in with Nostr to get
              copyable commands stamped with your publisher key, then announce your software on
              the relays your users already read.
            </p>
            <TerminalBlock
              className="mt-5"
              label="publisher"
              code={
                'npack pack ./myapp --output ./myapp-1.0.0.npk\nnpack publish ./myapp.manifest.json --secret-key <hex-key> \\\n  --relay wss://relay.example --server https://blossom.example'
              }
            />
            <div className="mt-4 flex flex-wrap gap-2">
              <Button size="sm" asChild>
                <Link to="/publish">
                  Publishing guide
                  <ArrowRight />
                </Link>
              </Button>
              <Button variant="ghost" size="sm" asChild>
                <Link to="/browse?sort=published">Newest releases</Link>
              </Button>
            </div>
          </div>
        </div>
      </section>
    </>
  );
}
