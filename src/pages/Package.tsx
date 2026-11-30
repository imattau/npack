import { useMemo, useState, type ReactNode } from 'react';
import { Link, useParams } from 'react-router-dom';
import { useSeoMeta } from '@unhead/react';
import {
  AlertTriangle,
  ArrowLeft,
  ArrowUpRight,
  BadgeCheck,
  CircleSlash,
  Download,
  ExternalLink,
  Fingerprint,
  GitBranch,
  Info,
  KeyRound,
  PackageCheck,
  RefreshCw,
  ShieldCheck,
} from 'lucide-react';

import { Button } from '@/components/ui/button';
import { Avatar, AvatarFallback, AvatarImage } from '@/components/ui/avatar';
import { Skeleton } from '@/components/ui/skeleton';
import { Chip } from '@/components/Chip';
import { CopyButton } from '@/components/CopyButton';
import { PackageIcon } from '@/components/PackageIcon';
import { TerminalBlock } from '@/components/TerminalBlock';
import { TrustButton } from '@/components/TrustButton';
import { useArtifact, usePackage } from '@/hooks/usePackage';
import { usePublisher } from '@/hooks/usePublisher';
import { useTrust } from '@/components/TrustProvider';
import { dependencyLabel } from '@/lib/npack/catalogue';
import { decodePublisher, npubFor } from '@/lib/npub';
import {
  formatBytes,
  formatDate,
  formatRelative,
  initialsFor,
  shortenHex,
} from '@/lib/format';
import type { NpackRelease } from '@/lib/npack/types';

function platformText(release: NpackRelease): string {
  if (release.os === 'any' && release.arch === 'any') return 'any platform';
  return `${release.os} · ${release.arch}`;
}

function ExternalLinkButton({ href, children }: { href: string; children: ReactNode }) {
  return (
    <Button variant="outline" size="sm" asChild>
      <a href={href} target="_blank" rel="noreferrer noopener">
        {children}
        <ArrowUpRight />
      </a>
    </Button>
  );
}

function Section({
  id,
  title,
  aside,
  children,
}: {
  id?: string;
  title: string;
  aside?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section id={id} className="border-t border-border/70 pt-6">
      <div className="mb-3 flex items-center justify-between gap-3">
        <h2 className="text-sm font-medium tracking-tight">{title}</h2>
        {aside}
      </div>
      {children}
    </section>
  );
}

export default function PackagePage() {
  const params = useParams<{ publisher: string; name: string }>();
  const pubkey = decodePublisher(params.publisher);
  const name = params.name;

  const { package: item, isLoading, demo } = usePackage(pubkey ?? undefined, name);
  const publisher = usePublisher(pubkey ?? undefined);
  const { isTrusted } = useTrust();
  const [showAllVersions, setShowAllVersions] = useState(false);
  const [showScreenshots, setShowScreenshots] = useState(false);
  const artifact = useArtifact(item?.latest, demo);

  const trusted = pubkey ? isTrusted(pubkey) : false;
  const publisherNpub = pubkey ? npubFor(pubkey) : '';

  const releaseNotes = useMemo(() => {
    if (!item) return undefined;
    // Release notes come from the signed `release-notes` listing tag. Older
    // releases wrote arbitrary announcement text in the event content, which
    // would make a misleading "What's new" block here.
    return item.latest.listing.releaseNotes;
  }, [item]);

  useSeoMeta({
    title: item
      ? `${item.name} ${item.latest.version} — npack store`
      : 'Package — npack store',
    description:
      item?.latest.listing.summary ??
      'A signed npack package: publisher-signed release metadata, content-addressed artifact, verified SHA-256.',
  });

  if (!pubkey) {
    return (
      <div className="container py-20 text-center">
        <h1 className="text-2xl font-semibold tracking-tight">That publisher key is not valid</h1>
        <p className="mx-auto mt-2 max-w-md text-sm text-muted-foreground">
          Package paths use a publisher npub (or hex public key) followed by the package name.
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

  if (isLoading && !item) {
    return (
      <div className="container py-10">
        <Skeleton className="h-4 w-56" />
        <div className="mt-6 flex gap-4">
          <Skeleton className="size-20 rounded-xl" />
          <div className="flex-1 space-y-3">
            <Skeleton className="h-8 w-64" />
            <Skeleton className="h-4 w-96 max-w-full" />
            <Skeleton className="h-4 w-80 max-w-full" />
          </div>
        </div>
        <div className="mt-8 grid gap-8 lg:grid-cols-[1fr_20rem]">
          <div className="space-y-3">
            <Skeleton className="h-4 w-40" />
            <Skeleton className="h-24 w-full" />
            <Skeleton className="h-4 w-40" />
            <Skeleton className="h-40 w-full" />
          </div>
          <Skeleton className="h-80 w-full rounded-xl" />
        </div>
      </div>
    );
  }

  if (!item) {
    return (
      <div className="container py-20 text-center">
        <PackageIcon name={name ?? '?'} size="lg" className="mx-auto" />
        <h1 className="mt-5 text-2xl font-semibold tracking-tight">
          No package named “{name}” here
        </h1>
        <p className="mx-auto mt-2 max-w-lg text-sm leading-relaxed text-muted-foreground">
          No valid signed release for <span className="font-mono">{name}</span> was found from
          publisher <span className="font-mono">{shortenHex(pubkey)}</span> on your relays. A
          release may be unpublished, revoked, or missing its v1 tags.
        </p>
        <div className="mt-6 flex flex-wrap justify-center gap-2">
          <Button asChild>
            <Link to="/browse">
              <ArrowLeft />
              Browse packages
            </Link>
          </Button>
          <Button variant="outline" asChild>
            <Link to={`/publisher/${publisherNpub}`}>View publisher</Link>
          </Button>
        </div>
      </div>
    );
  }

  const latest = item.latest;
  const listing = latest.listing;
  const command = `npack install ${publisherNpub}/${item.name} --user`;
  const updateCommand = `npack update ${publisherNpub}/${item.name} --user`;
  const details = latest.details;
  const repoParts = details.repo?.split(':');
  const hasRequirements =
    details.depends.length > 0 ||
    details.conflicts.length > 0 ||
    details.requires.length > 0 ||
    details.provides.length > 0 ||
    details.installInputs.length > 0;

  return (
    <div className="container py-8">
      <nav className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
        <Link to="/browse" className="hover:text-foreground">
          Catalogue
        </Link>
        <span aria-hidden="true">/</span>
        <Link to={`/publisher/${publisherNpub}`} className="hover:text-foreground">
          {publisher.displayName}
        </Link>
        <span aria-hidden="true">/</span>
        <span className="font-mono text-foreground/80">{item.name}</span>
      </nav>

      {item.revoked && (
        <div className="mt-4 flex items-start gap-3 rounded-xl border border-destructive/30 bg-destructive/10 p-4">
          <CircleSlash className="mt-0.5 size-5 shrink-0 text-destructive" />
          <div>
            <h2 className="text-sm font-medium text-destructive">Every release is revoked</h2>
            <p className="mt-1 text-sm text-muted-foreground">
              The publisher signed a revocation for this package. npack will refuse to install it.
              {latest.revokedReason ? ` Reason: ${latest.revokedReason}` : ''}
            </p>
          </div>
        </div>
      )}

      <header className="mt-6 flex flex-col gap-5 border-b border-border/70 pb-8 sm:flex-row sm:items-start">
        <PackageIcon name={item.name} icon={listing.icon} size="lg" />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h1 className="text-3xl font-semibold tracking-tight">{item.name}</h1>
            <Chip tone="accent" className="font-mono">
              v{latest.version}
            </Chip>
            {latest.kind !== 'package' && (
              <Chip tone="attention" title="Metadata only: npack will not install this artifact">
                {latest.kind === 'invalid' ? 'unknown kind' : latest.kind}
              </Chip>
            )}
            {trusted && (
              <Chip tone="trusted">
                <ShieldCheck className="size-3" />
                trusted publisher
              </Chip>
            )}
          </div>

          <p className="mt-2 max-w-2xl text-[15px] leading-relaxed text-muted-foreground">
            {listing.summary ?? 'No summary was published with this release.'}
          </p>

          <div className="mt-4 flex flex-wrap items-center gap-2">
            <Link
              to={`/publisher/${publisherNpub}`}
              className="inline-flex items-center gap-2 rounded-full border border-border/70 bg-card/50 py-1 pr-3 pl-1 transition-colors hover:border-primary/30 hover:bg-card"
            >
              <Avatar className="size-6">
                <AvatarImage src={publisher.picture} alt="" />
                <AvatarFallback className="text-[10px]">
                  {initialsFor(publisher.displayName)}
                </AvatarFallback>
              </Avatar>
              <span className="text-xs font-medium">{publisher.displayName}</span>
              {publisher.verified && <BadgeCheck className="size-3.5 text-trusted" />}
            </Link>

            {listing.categories.map((category) => (
              <Link key={category} to={`/browse?category=${encodeURIComponent(category)}`}>
                <Chip tone="muted" className="hover:border-primary/30 hover:text-foreground">
                  {category}
                </Chip>
              </Link>
            ))}
            {item.platforms.slice(0, 3).map((platform) => (
              <Chip key={`${platform.os}/${platform.arch}`} tone="accent" className="font-mono">
                {platform.os === 'any' && platform.arch === 'any'
                  ? 'any platform'
                  : platform.arch === 'any'
                    ? platform.os
                    : `${platform.os} · ${platform.arch}`}
              </Chip>
            ))}
            {item.platforms.length > 3 && <Chip tone="muted">+{item.platforms.length - 3}</Chip>}
          </div>

          <div className="mt-4 flex flex-wrap gap-2">
            <Button size="sm" asChild>
              <a href={`#install`}>
                <Download />
                Install command
              </a>
            </Button>
            <TrustButton pubkey={item.publisher} />
            {listing.homepage && <ExternalLinkButton href={listing.homepage}>Homepage</ExternalLinkButton>}
            {listing.supportUrl && (
              <ExternalLinkButton href={listing.supportUrl}>Support</ExternalLinkButton>
            )}
          </div>
        </div>
      </header>

      <div className="mt-8 grid min-w-0 gap-10 lg:grid-cols-[minmax(0,1fr)_20rem] lg:items-start">
        <div className="min-w-0 space-y-8">
          {listing.description && (
            <Section title="About">
              <div className="max-w-3xl text-sm leading-relaxed whitespace-pre-line text-foreground/85">
                {listing.description}
              </div>
            </Section>
          )}

          {releaseNotes && (
            <Section
              title={`What's new in ${latest.version}`}
              aside={
                listing.releaseDate ? (
                  <span className="font-mono text-[11px] text-muted-foreground">
                    {listing.releaseDate}
                  </span>
                ) : undefined
              }
            >
              <div className="rounded-lg border border-border/70 bg-card/40 p-4 text-sm leading-relaxed whitespace-pre-line text-muted-foreground">
                {releaseNotes}
              </div>
            </Section>
          )}

          {listing.screenshots.length > 0 && (
            <Section
              title="Screenshots"
              aside={
                !showScreenshots ? (
                  <Button
                    variant="outline"
                    size="xs"
                    onClick={() => setShowScreenshots(true)}
                  >
                    Load {listing.screenshots.length} screenshot
                    {listing.screenshots.length === 1 ? '' : 's'}
                  </Button>
                ) : undefined
              }
            >
              {showScreenshots ? (
                <div className="grid gap-2 sm:grid-cols-2">
                  {listing.screenshots.map((screenshot) => (
                    <a
                      key={screenshot}
                      href={screenshot}
                      target="_blank"
                      rel="noreferrer noopener"
                      className="group overflow-hidden rounded-lg border border-border/70 bg-card/40"
                    >
                      <img
                        src={screenshot}
                        alt={`Screenshot of ${item.name}`}
                        loading="lazy"
                        className="aspect-video w-full object-cover transition-opacity group-hover:opacity-90"
                      />
                    </a>
                  ))}
                </div>
              ) : (
                <p className="text-sm leading-relaxed text-muted-foreground">
                  Screenshot URLs come from the publisher. Nothing is fetched from them until
                  you choose to load them. Their images live on {listing.screenshots.length}{' '}
                  external host{listing.screenshots.length === 1 ? '' : 's'}.
                </p>
              )}
            </Section>
          )}

          <Section
            title="Versions"
            aside={
              <span className="text-xs text-muted-foreground">
                {item.releaseCount} artifact{item.releaseCount === 1 ? '' : 's'} · newest first
              </span>
            }
          >
            <div className="w-full overflow-x-auto rounded-lg border border-border/70">
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b border-border/70 bg-muted/40 text-left text-[11px] tracking-[0.08em] text-muted-foreground uppercase">
                    <th className="px-3 py-2 font-medium">Version</th>
                    <th className="px-3 py-2 font-medium">Platform</th>
                    <th className="hidden px-3 py-2 font-medium sm:table-cell">Size</th>
                    <th className="hidden px-3 py-2 font-medium md:table-cell">Released</th>
                    <th className="px-3 py-2 font-medium">Status</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border/60">
                  {(showAllVersions ? item.versions : item.versions.slice(0, 6)).map((release) => {
                    const revoked = !!release.revokedReason;
                    const isLatest = release.version === latest.version;
                    return (
                      <tr key={release.id} className="align-middle">
                        <td className="px-3 py-2.5">
                          <span className="font-mono text-[12.5px]">{release.version}</span>
                          {isLatest && (
                            <Chip tone="accent" className="ml-2">
                              latest
                            </Chip>
                          )}
                        </td>
                        <td className="px-3 py-2.5 font-mono text-[11.5px] text-muted-foreground">
                          {platformText(release)}
                        </td>
                        <td className="hidden px-3 py-2.5 text-xs text-muted-foreground sm:table-cell">
                          {formatBytes(release.listing.downloadSize) ?? '—'}
                        </td>
                        <td className="hidden px-3 py-2.5 text-xs text-muted-foreground md:table-cell">
                          {formatDate(release.createdAt)}
                        </td>
                        <td className="px-3 py-2.5">
                          {revoked ? (
                            <Chip tone="destructive" title={release.revokedReason}>
                              revoked
                            </Chip>
                          ) : (
                            <span className="inline-flex items-center gap-1 text-xs text-trusted">
                              <PackageCheck className="size-3.5" />
                              installable
                            </span>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
            <p className="mt-2 text-xs text-muted-foreground">
              Revoked releases remain listed so the reason stays visible; npack never installs
              them.
            </p>
            {item.versions.length > 6 && (
              <Button
                variant="ghost"
                size="sm"
                className="mt-1 px-0 text-muted-foreground hover:text-foreground"
                onClick={() => setShowAllVersions((value) => !value)}
              >
                {showAllVersions
                  ? 'Show fewer versions'
                  : `Show all ${item.versions.length} version artifacts`}
              </Button>
            )}
          </Section>

          <Section title="Requirements and effects">
            {hasRequirements ? (
              <div className="space-y-4">
                {details.depends.length > 0 && (
                  <div>
                    <h3 className="mb-1.5 text-xs font-medium tracking-wide text-muted-foreground uppercase">
                      Depends on
                    </h3>
                    <div className="flex flex-wrap gap-1.5">
                      {details.depends.map((dependency, index) => (
                        <Chip key={`${dependency.name}-${index}`} tone="default" className="font-mono">
                          {dependencyLabel(dependency)}
                        </Chip>
                      ))}
                    </div>
                  </div>
                )}
                {details.conflicts.length > 0 && (
                  <div>
                    <h3 className="mb-1.5 text-xs font-medium tracking-wide text-muted-foreground uppercase">
                      Conflicts with
                    </h3>
                    <div className="flex flex-wrap gap-1.5">
                      {details.conflicts.map((dependency, index) => (
                        <Chip key={`${dependency.name}-${index}`} tone="destructive" className="font-mono">
                          {dependencyLabel(dependency)}
                        </Chip>
                      ))}
                    </div>
                  </div>
                )}
                {details.requires.length > 0 && (
                  <div>
                    <h3 className="mb-1.5 text-xs font-medium tracking-wide text-muted-foreground uppercase">
                      Runtime capabilities required
                    </h3>
                    <div className="flex flex-wrap gap-1.5">
                      {details.requires.map((capability) => (
                        <Chip key={capability} tone="default" className="font-mono">
                          {capability}
                        </Chip>
                      ))}
                    </div>
                  </div>
                )}
                {details.provides.length > 0 && (
                  <div>
                    <h3 className="mb-1.5 text-xs font-medium tracking-wide text-muted-foreground uppercase">
                      Provides
                    </h3>
                    <div className="flex flex-wrap gap-1.5">
                      {details.provides.map((capability) => (
                        <Chip key={capability} tone="trusted" className="font-mono">
                          {capability}
                        </Chip>
                      ))}
                    </div>
                  </div>
                )}
                {details.installInputs.length > 0 && (
                  <div>
                    <h3 className="mb-1.5 text-xs font-medium tracking-wide text-muted-foreground uppercase">
                      Install inputs
                    </h3>
                    <ul className="space-y-1 text-sm text-muted-foreground">
                      {details.installInputs.map((input) => (
                        <li key={input.id} className="flex flex-wrap items-center gap-2">
                          <span className="font-mono text-xs text-foreground/85">{input.id}</span>
                          <Chip tone="muted" className="font-mono">
                            {input.valueType}
                          </Chip>
                          {input.required && <Chip tone="attention">required</Chip>}
                          {input.sensitive && <Chip tone="muted">sensitive</Chip>}
                          {input.description && <span className="text-xs">{input.description}</span>}
                        </li>
                      ))}
                    </ul>
                  </div>
                )}
              </div>
            ) : (
              <p className="text-sm text-muted-foreground">
                No dependencies, conflicts or runtime capabilities were declared.
              </p>
            )}

            {details.postInstall.length > 0 && (
              <div className="mt-5 rounded-lg border border-border/70 bg-card/40 p-4">
                <h3 className="flex items-center gap-2 text-xs font-medium tracking-wide text-muted-foreground uppercase">
                  <Info className="size-3.5" />
                  Post-install actions
                </h3>
                <ul className="mt-2 space-y-1.5 text-sm">
                  {details.postInstall.map((action, index) => (
                    <li key={`${action.action}-${index}`} className="flex flex-wrap items-center gap-2">
                      <Chip tone="attention" className="font-mono">
                        {action.action}
                      </Chip>
                      <span className="font-mono text-xs text-muted-foreground">{action.path}</span>
                    </li>
                  ))}
                </ul>
                <p className="mt-2 text-xs leading-relaxed text-muted-foreground">
                  Actions are declarative and capability-gated. Services are installed but not
                  enabled or started automatically.
                </p>
              </div>
            )}
          </Section>

          <Section title="Provenance">
            <dl className="grid gap-2 text-sm sm:grid-cols-[8rem_1fr]">
              <dt className="text-muted-foreground">Publisher key</dt>
              <dd className="flex min-w-0 items-center gap-1.5">
                <span className="truncate font-mono text-xs">{publisherNpub}</span>
                <CopyButton value={publisherNpub} iconOnly size="icon-xs" variant="ghost" />
              </dd>

              <dt className="text-muted-foreground">Release event</dt>
              <dd className="flex min-w-0 items-center gap-1.5">
                <span className="truncate font-mono text-xs">{shortenHex(latest.id)}</span>
                <CopyButton value={latest.id} iconOnly size="icon-xs" variant="ghost" />
              </dd>

              <dt className="text-muted-foreground">Artifact event</dt>
              <dd className="flex min-w-0 items-center gap-1.5">
                <span className="truncate font-mono text-xs">{shortenHex(latest.artifactId)}</span>
                <CopyButton value={latest.artifactId} iconOnly size="icon-xs" variant="ghost" />
              </dd>

              <dt className="text-muted-foreground">SHA-256</dt>
              <dd className="flex min-w-0 items-center gap-1.5">
                <span className="truncate font-mono text-xs">{latest.sha256}</span>
                <CopyButton value={latest.sha256} iconOnly size="icon-xs" variant="ghost" />
              </dd>

              {details.repo && (
                <>
                  <dt className="text-muted-foreground">Repository</dt>
                  <dd className="flex min-w-0 items-center gap-1.5">
                    <GitBranch className="size-3.5 shrink-0 text-muted-foreground" />
                    <span className="truncate font-mono text-xs">
                      {repoParts && repoParts.length === 3
                        ? `${repoParts[2]} · ${shortenHex(repoParts[1])}`
                        : details.repo}
                    </span>
                    <CopyButton value={details.repo} iconOnly size="icon-xs" variant="ghost" />
                  </dd>
                </>
              )}
              {details.commit && (
                <>
                  <dt className="text-muted-foreground">Commit</dt>
                  <dd className="font-mono text-xs">{details.commit}</dd>
                </>
              )}
              {latest.forkOf && (
                <>
                  <dt className="text-muted-foreground">Fork of</dt>
                  <dd className="font-mono text-xs">
                    {latest.forkOf.name} @ {shortenHex(latest.forkOf.releaseId)} — provenance
                    only, not a trust signal
                  </dd>
                </>
              )}
              <dt className="text-muted-foreground">First published</dt>
              <dd className="text-xs">{formatDate(item.firstPublishedAt)}</dd>
            </dl>
          </Section>
        </div>

        <aside className="min-w-0 space-y-4 lg:sticky lg:top-24">
          <div id="install" className="rounded-xl border border-border/80 bg-card/60 p-4">
            <div className="flex items-center justify-between gap-2">
              <h2 className="text-sm font-medium">Install with npack</h2>
              <Chip tone="muted" className="font-mono">
                terminal
              </Chip>
            </div>
            <TerminalBlock className="mt-3" label="shell" code={command} wrap />
            <p className="mt-2 text-xs leading-relaxed text-muted-foreground">
              Installs into <span className="font-mono">$HOME/.local</span>. Omit{' '}
              <span className="font-mono">--user</span> for the system store. This page is a
              catalogue; it never runs package code.
            </p>

            <dl className="mt-4 space-y-2 border-t border-border/60 pt-4 text-xs">
              <div className="flex justify-between gap-4">
                <dt className="text-muted-foreground">Latest</dt>
                <dd className="font-mono">{latest.version}</dd>
              </div>
              <div className="flex justify-between gap-4">
                <dt className="text-muted-foreground">Download</dt>
                <dd>{formatBytes(listing.downloadSize ?? artifact.data?.size) ?? 'not stated'}</dd>
              </div>
              {listing.installedSize && (
                <div className="flex justify-between gap-4">
                  <dt className="text-muted-foreground">Installed</dt>
                  <dd>{formatBytes(listing.installedSize)}</dd>
                </div>
              )}
              {listing.license && (
                <div className="flex justify-between gap-4">
                  <dt className="text-muted-foreground">License</dt>
                  <dd className="font-mono">{listing.license}</dd>
                </div>
              )}
              <div className="flex justify-between gap-4">
                <dt className="text-muted-foreground">Updated</dt>
                <dd>{formatRelative(item.updatedAt)}</dd>
              </div>
            </dl>

            <div className="mt-4 border-t border-border/60 pt-4">
              <h3 className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                <Download className="size-3.5" />
                Artifact
              </h3>

              {demo ? (
                <p className="mt-2 text-xs leading-relaxed text-muted-foreground">
                  Sample catalogue: no real artifact event is fetched.
                </p>
              ) : artifact.isLoading ? (
                <Skeleton className="mt-2 h-14 w-full rounded-md" />
              ) : artifact.data ? (
                <div className="mt-2 space-y-2">
                  {artifact.data.urls.map((url) => (
                    <a
                      key={url}
                      href={url}
                      target="_blank"
                      rel="noreferrer noopener"
                      className="flex min-w-0 items-center gap-1.5 truncate rounded-md border border-border/60 bg-muted/30 px-2 py-1.5 font-mono text-[11px] text-muted-foreground hover:border-primary/30 hover:text-foreground"
                    >
                      <ExternalLink className="size-3 shrink-0" />
                      <span className="truncate">{url}</span>
                    </a>
                  ))}
                  <div className="flex items-start gap-1.5 text-[11px] leading-relaxed text-muted-foreground">
                    <Fingerprint className="mt-0.5 size-3.5 shrink-0" />
                    <span>
                      Downloading is transport only. npack accepts these bytes only if their
                      SHA-256 is{' '}
                      <span className="font-mono text-foreground/80">{shortenHex(latest.sha256)}</span>.
                    </span>
                  </div>
                </div>
              ) : (
                <div className="mt-2 space-y-2 text-xs leading-relaxed text-muted-foreground">
                  <p>
                    {artifact.isError
                      ? 'The artifact event could not be fetched from your relays right now.'
                      : 'Your relays did not return the NIP-94 artifact event for this release just now.'}{' '}
                    Without the signed hash and URL, npack cannot install it.
                  </p>
                  <Button
                    variant="outline"
                    size="xs"
                    onClick={() => {
                      void artifact.refetch();
                    }}
                    disabled={artifact.isFetching}
                  >
                    <RefreshCw className={artifact.isFetching ? 'animate-spin' : undefined} />
                    Try again
                  </Button>
                </div>
              )}
            </div>

            <div className="mt-4 border-t border-border/60 pt-4">
              <BigTrust pubkey={item.publisher} />
            </div>
          </div>

          <div className="rounded-xl border border-border/80 bg-card/60 p-4">
            <h2 className="text-xs font-medium tracking-[0.12em] text-muted-foreground uppercase">
              Publisher
            </h2>
            <Link
              to={`/publisher/${publisherNpub}`}
              className="mt-3 flex min-w-0 items-center gap-2.5"
            >
              <Avatar className="size-9">
                <AvatarImage src={publisher.picture} alt="" />
                <AvatarFallback className="text-xs">
                  {initialsFor(publisher.displayName)}
                </AvatarFallback>
              </Avatar>
              <div className="min-w-0">
                <div className="flex items-center gap-1.5">
                  <span className="truncate text-sm font-medium">{publisher.displayName}</span>
                  {publisher.verified && <BadgeCheck className="size-3.5 shrink-0 text-trusted" />}
                </div>
                <span className="block truncate font-mono text-[10.5px] text-muted-foreground">
                  {shortenHex(item.publisher)}
                </span>
              </div>
            </Link>

            <div className="mt-3 space-y-1 text-xs text-muted-foreground">
              {publisher.nip05.identifier && (
                <p className="flex items-start gap-1.5">
                  <KeyRound className="mt-0.5 size-3.5 shrink-0" />
                  <span className="break-all font-mono">{publisher.nip05.identifier}</span>
                </p>
              )}
              {publisher.verified ? (
                <p className="flex items-center gap-1.5 text-trusted">
                  <BadgeCheck className="size-3.5" />
                  NIP-05 verified by {publisher.nip05.domain}
                </p>
              ) : publisher.nip05.identifier ? (
                <p className="flex items-start gap-1.5">
                  <AlertTriangle className="mt-0.5 size-3.5 shrink-0 text-attention" />
                  <span>
                    NIP-05 name is claimed, not verified
                    {publisher.nip05.status === 'unavailable' ? ' (lookup failed)' : ''}.
                  </span>
                </p>
              ) : null}
              {publisher.website && (
                <a
                  href={publisher.website}
                  target="_blank"
                  rel="noreferrer noopener"
                  className="flex items-center gap-1 pt-1 hover:text-foreground"
                >
                  <ExternalLink className="size-3.5" />
                  Publisher website
                </a>
              )}
            </div>
          </div>

          <div className="rounded-xl border border-border/70 bg-card/30 p-4">
            <h2 className="text-xs font-medium tracking-[0.12em] text-muted-foreground uppercase">
              Updating
            </h2>
            <TerminalBlock className="mt-2.5" label="shell" code={updateCommand} wrap />
            <p className="mt-2 text-xs leading-relaxed text-muted-foreground">
              Checks the same signed metadata and installs only a newer version. Add{' '}
              <span className="font-mono">--check</span> to report without installing.
            </p>
          </div>
        </aside>
      </div>
    </div>
  );
}

function BigTrust({ pubkey }: { pubkey: string }) {
  return <TrustButton pubkey={pubkey} full size="default" />;
}
