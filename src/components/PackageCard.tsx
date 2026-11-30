import { Link } from 'react-router-dom';
import { nip19 } from 'nostr-tools';
import { PackageOpen, ShieldCheck } from 'lucide-react';

import { PackageIcon } from '@/components/PackageIcon';
import { PublisherTag } from '@/components/PublisherTag';
import { Chip } from '@/components/Chip';
import { useTrust } from '@/components/TrustProvider';
import type { NpackPackage, Platform } from '@/lib/npack/types';
import { formatBytes, formatRelative } from '@/lib/format';
import { cn } from '@/lib/utils';

function packagePath(item: NpackPackage): string {
  try {
    return `/package/${nip19.npubEncode(item.publisher)}/${encodeURIComponent(item.name)}`;
  } catch {
    return `/package/${item.publisher}/${encodeURIComponent(item.name)}`;
  }
}

function platformLabel(platform: Platform): string {
  if (platform.os === 'any' && platform.arch === 'any') return 'any platform';
  if (platform.os === 'any') return platform.arch;
  if (platform.arch === 'any') return platform.os;
  return `${platform.os} · ${platform.arch}`;
}

function KindChip({ kind }: { kind: string }) {
  if (kind === 'package') return null;
  return (
    <Chip tone="attention" title="This artifact is not installed by npack">
      {kind === 'invalid' ? 'unknown kind' : kind}
    </Chip>
  );
}

function RevokedChip() {
  return (
    <Chip tone="destructive" title="Every version at the newest release is revoked">
      revoked
    </Chip>
  );
}

export function PackageCard({ item, className }: { item: NpackPackage; className?: string }) {
  const { isTrusted } = useTrust();
  const trusted = isTrusted(item.publisher);
  const size = item.latest.listing.downloadSize;
  const categories = item.latest.listing.categories.slice(0, 3);
  const extraCategories = item.latest.listing.categories.length - categories.length;

  return (
    <Link
      to={packagePath(item)}
      className={cn(
        'group relative flex min-h-[13.5rem] min-w-0 flex-col gap-4 overflow-hidden rounded-xl border border-border/80 bg-card/50 p-4 transition-all',
        'hover:-translate-y-0.5 hover:border-primary/35 hover:bg-card hover:shadow-[0_16px_40px_-24px_rgba(0,0,0,0.8)]',
        className,
      )}
    >
      <div className="flex items-start gap-3">
        <PackageIcon name={item.name} icon={item.latest.listing.icon} size="md" />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <h3 className="truncate font-medium tracking-tight">{item.name}</h3>
            <span className="shrink-0 font-mono text-[11px] text-muted-foreground">
              v{item.latest.version}
            </span>
          </div>
          <div className="mt-0.5 flex items-center gap-1.5">
            <PublisherTag pubkey={item.publisher} className="max-w-full text-xs" />
            {trusted && <ShieldCheck className="size-3.5 shrink-0 text-trusted" />}
          </div>
        </div>
      </div>

      <p className="line-clamp-2 text-sm leading-relaxed text-muted-foreground">
        {item.latest.listing.summary ?? 'No summary was published with this release.'}
      </p>

      <div className="mt-auto flex flex-wrap items-center gap-1.5">
        {item.revoked && <RevokedChip />}
        <KindChip kind={item.latest.kind} />
        {categories.map((category) => (
          <Chip key={category} tone="muted">
            {category}
          </Chip>
        ))}
        {extraCategories > 0 && <Chip tone="muted">+{extraCategories}</Chip>}
        {item.platforms[0] && (
          <Chip className="ml-auto font-mono" tone="accent">
            {platformLabel(item.platforms[0])}
            {item.platforms.length > 1 ? ` +${item.platforms.length - 1}` : ''}
          </Chip>
        )}
      </div>

      <div className="flex items-center justify-between border-t border-border/60 pt-2.5 text-[11px] text-muted-foreground">
        <span className="inline-flex items-center gap-1.5">
          <PackageOpen className="size-3.5" />
          {size ? formatBytes(size) : item.latest.format}
        </span>
        <span title="Newest release event">updated {formatRelative(item.updatedAt)}</span>
      </div>
    </Link>
  );
}

export function PackageRow({ item, className }: { item: NpackPackage; className?: string }) {
  const { isTrusted } = useTrust();
  const trusted = isTrusted(item.publisher);
  const size = item.latest.listing.downloadSize;

  return (
    <Link
      to={packagePath(item)}
      className={cn(
        'group grid grid-cols-[auto_1fr_auto] items-center gap-3 rounded-lg border border-transparent px-3 py-3 transition-colors',
        'hover:border-border/70 hover:bg-card/70',
        className,
      )}
    >
      <PackageIcon name={item.name} icon={item.latest.listing.icon} size="sm" />

      <div className="min-w-0">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
          <h3 className="truncate text-sm font-medium tracking-tight">{item.name}</h3>
          <span className="font-mono text-[10.5px] text-muted-foreground">v{item.latest.version}</span>
          {trusted && <ShieldCheck className="size-3.5 text-trusted" />}
          {item.revoked && <RevokedChip />}
          <KindChip kind={item.latest.kind} />
        </div>
        <div className="mt-0.5 flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
          <PublisherTag pubkey={item.publisher} className="max-w-[16rem] text-xs" />
          <span aria-hidden="true">·</span>
          <span className="min-w-0 flex-1 truncate">
            {item.latest.listing.summary ?? 'No summary was published'}
          </span>
        </div>
      </div>

      <div className="hidden shrink-0 flex-col items-end gap-1 text-right sm:flex">
        <div className="flex gap-1">
          {item.latest.listing.categories.slice(0, 2).map((category) => (
            <Chip key={category} tone="muted">
              {category}
            </Chip>
          ))}
        </div>
        <span className="font-mono text-[10.5px] text-muted-foreground">
          {size ? formatBytes(size) : null}
          {size ? ' · ' : ''}
          {formatRelative(item.updatedAt)}
        </span>
      </div>
    </Link>
  );
}
