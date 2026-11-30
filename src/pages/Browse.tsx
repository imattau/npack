import { useEffect, useMemo, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { useSeoMeta } from '@unhead/react';
import {
  ArrowUpDown,
  Filter,
  FlaskConical,
  PackageOpen,
  RefreshCw,
  Search,
  ShieldCheck,
  X,
} from 'lucide-react';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Skeleton } from '@/components/ui/skeleton';
import { Switch } from '@/components/ui/switch';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Chip } from '@/components/Chip';
import { PackageRow } from '@/components/PackageCard';
import { useCatalogue } from '@/hooks/useCatalogue';
import { usePublisherNames } from '@/components/PublisherNamesProvider';
import { useTrust } from '@/components/TrustProvider';
import {
  UNCATEGORISED,
  applyFilters,
  categoryCounts,
  platformCounts,
  type BrowseFilters,
  type SortMode,
} from '@/lib/npack/catalogue';
import { setDemoMode } from '@/lib/npack/demoMode';
import { formatRelative } from '@/lib/format';
import { cn } from '@/lib/utils';

const PAGE_SIZE = 24;

const SORTS: { value: SortMode; label: string; title: string }[] = [
  { value: 'recent', label: 'Recent', title: 'Recently updated' },
  { value: 'published', label: 'Newest', title: 'Newest packages' },
  { value: 'name', label: 'Name', title: 'Sort by name' },
];

interface SetParam {
  (name: string, value: string | null): void;
}

function FiltersPanel({
  filters,
  setParam,
  clear,
  categories,
  osOptions,
  archOptions,
  onNavigate,
}: {
  filters: BrowseFilters;
  setParam: SetParam;
  clear: () => void;
  categories: { name: string; count: number }[];
  osOptions: { name: string; count: number }[];
  archOptions: { name: string; count: number }[];
  onNavigate?: () => void;
}) {
  const uncategorisedCount = categories.find((entry) => entry.name === UNCATEGORISED)?.count;
  const visibleCategories = categories.filter((entry) => entry.name !== UNCATEGORISED);
  const activeCount =
    (filters.category ? 1 : 0) +
    (filters.os ? 1 : 0) +
    (filters.arch ? 1 : 0) +
    (filters.kind !== 'all' ? 1 : 0) +
    (filters.onlyTrusted ? 1 : 0) +
    (filters.includeRevoked ? 1 : 0);

  return (
    <div className="space-y-6">
      <div className="flex items-center justify-between">
        <h2 className="text-xs font-medium tracking-[0.14em] text-muted-foreground uppercase">
          Filters
        </h2>
        {activeCount > 0 && (
          <button
            type="button"
            onClick={() => {
              clear();
              onNavigate?.();
            }}
            className="text-xs text-muted-foreground hover:text-foreground"
          >
            Clear all
          </button>
        )}
      </div>

      <div>
        <h3 className="mb-2 text-sm font-medium">Category</h3>
        <div className="space-y-0.5">
          <CategoryButton
            label="All categories"
            count={undefined}
            active={!filters.category}
            onClick={() => {
              setParam('category', null);
              onNavigate?.();
            }}
          />
          {visibleCategories.map((category) => (
            <CategoryButton
              key={category.name}
              label={category.name}
              count={category.count}
              active={filters.category?.toLowerCase() === category.name.toLowerCase()}
              onClick={() => {
                setParam(
                  'category',
                  filters.category?.toLowerCase() === category.name.toLowerCase()
                    ? null
                    : category.name,
                );
                onNavigate?.();
              }}
            />
          ))}
          {uncategorisedCount ? (
            <CategoryButton
              label="Uncategorised"
              count={uncategorisedCount}
              active={filters.category === UNCATEGORISED}
              onClick={() => {
                setParam('category', filters.category === UNCATEGORISED ? null : UNCATEGORISED);
                onNavigate?.();
              }}
            />
          ) : null}
        </div>
      </div>

      <div className="grid grid-cols-2 gap-2">
        <div>
          <h3 className="mb-2 text-sm font-medium">Platform</h3>
          <Select
            value={filters.os ?? 'any'}
            onValueChange={(value) => setParam('os', value === 'any' ? null : value)}
          >
            <SelectTrigger className="w-full" aria-label="Operating system">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="any">Any OS</SelectItem>
              {osOptions.map((entry) => (
                <SelectItem key={entry.name} value={entry.name}>
                  {entry.name} ({entry.count})
                </SelectItem>
              ))}
              {filters.os && !osOptions.some((entry) => entry.name === filters.os) && (
                <SelectItem value={filters.os}>{filters.os}</SelectItem>
              )}
            </SelectContent>
          </Select>
        </div>
        <div>
          <h3 className="mb-2 text-sm font-medium">Architecture</h3>
          <Select
            value={filters.arch ?? 'any'}
            onValueChange={(value) => setParam('arch', value === 'any' ? null : value)}
          >
            <SelectTrigger className="w-full" aria-label="Architecture">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="any">Any arch</SelectItem>
              {archOptions.map((entry) => (
                <SelectItem key={entry.name} value={entry.name}>
                  {entry.name} ({entry.count})
                </SelectItem>
              ))}
              {filters.arch && !archOptions.some((entry) => entry.name === filters.arch) && (
                <SelectItem value={filters.arch}>{filters.arch}</SelectItem>
              )}
            </SelectContent>
          </Select>
        </div>
      </div>

      <div>
        <h3 className="mb-2 text-sm font-medium">Package type</h3>
        <Select
          value={filters.kind}
          onValueChange={(value) => setParam('kind', value === 'all' ? null : value)}
        >
          <SelectTrigger className="w-full" aria-label="Package type">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="all">Everything</SelectItem>
            <SelectItem value="installable">Installable packages</SelectItem>
            <SelectItem value="metadata">Metadata recipes</SelectItem>
          </SelectContent>
        </Select>
      </div>

      <div className="space-y-3 rounded-lg border border-border/70 bg-card/40 p-3">
        <label className="flex cursor-pointer items-start justify-between gap-3">
          <span className="flex gap-2 text-sm">
            <ShieldCheck className="mt-0.5 size-4 text-trusted" />
            <span>
              Only trusted publishers
              <span className="mt-0.5 block text-xs text-muted-foreground">
                Your local list, not a relay signal.
              </span>
            </span>
          </span>
          <Switch
            checked={filters.onlyTrusted}
            onCheckedChange={(checked) => setParam('trusted', checked ? '1' : null)}
            aria-label="Only show publishers I trust"
          />
        </label>
        <label className="flex cursor-pointer items-start justify-between gap-3 border-t border-border/60 pt-3">
          <span className="text-sm">
            Include fully revoked packages
            <span className="mt-0.5 block text-xs text-muted-foreground">
              Packages whose newest release is revoked are hidden by default; they are never installable.
            </span>
          </span>
          <Switch
            checked={filters.includeRevoked}
            onCheckedChange={(checked) => setParam('revoked', checked ? '1' : null)}
            aria-label="Include fully revoked packages"
          />
        </label>
      </div>
    </div>
  );
}

function CategoryButton({
  label,
  count,
  active,
  onClick,
}: {
  label: string;
  count: number | undefined;
  active: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        'flex w-full items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left text-sm transition-colors',
        active
          ? 'bg-accent font-medium text-foreground'
          : 'text-muted-foreground hover:bg-accent/50 hover:text-foreground',
      )}
    >
      <span className="truncate">{label}</span>
      {count !== undefined && (
        <span className="font-mono text-[10.5px] text-muted-foreground">{count}</span>
      )}
    </button>
  );
}

export default function Browse() {
  useSeoMeta({
    title: 'Browse packages — npack store',
    description:
      'Search and filter signed npack packages by category, platform and publisher trust. Inspect releases before installing with npack.',
  });

  const [searchParams, setSearchParams] = useSearchParams();
  const { nameFor } = usePublisherNames();
  const { catalogue, isLoading, isRefreshing, refresh, error, fetchedAt, relays, demo } = useCatalogue();
  const { trusted } = useTrust();
  const [visible, setVisible] = useState(PAGE_SIZE);
  const [sheetOpen, setSheetOpen] = useState(false);

  const filters = useMemo<BrowseFilters>(() => {
    const kind = searchParams.get('kind');
    const sort = searchParams.get('sort');
    return {
      query: searchParams.get('q') ?? '',
      category: searchParams.get('category'),
      os: searchParams.get('os'),
      arch: searchParams.get('arch'),
      kind: kind === 'installable' || kind === 'metadata' ? kind : 'all',
      sort: sort === 'name' || sort === 'published' ? sort : 'recent',
      onlyTrusted: searchParams.get('trusted') === '1',
      includeRevoked: searchParams.get('revoked') === '1',
    };
  }, [searchParams]);

  const [text, setText] = useState(filters.query);

  useEffect(() => {
    setText(filters.query);
  }, [filters.query]);

  const setParam: SetParam = (name, value) => {
    const next = new URLSearchParams(searchParams);
    if (value === null || value === '') {
      next.delete(name);
    } else {
      next.set(name, value);
    }
    setSearchParams(next, { replace: true });
  };

  // Typing updates the URL a beat later, so filtering stays shareable without
  // rewriting history on every keystroke.
  useEffect(() => {
    if (text === filters.query) return;
    const timer = setTimeout(() => setParam('q', text.trim() || null), 250);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [text, filters.query]);

  useEffect(() => {
    setVisible(PAGE_SIZE);
  }, [searchParams]);

  const clear = () => setSearchParams(new URLSearchParams(), { replace: true });

  const categories = useMemo(
    () => (catalogue ? categoryCounts(catalogue.packages) : []),
    [catalogue],
  );
  const platforms = useMemo(
    () => (catalogue ? platformCounts(catalogue.packages) : { os: [], arch: [] }),
    [catalogue],
  );
  // "any" is the wildcard platform, not a choice; the "Any OS" / "Any arch"
  // items already cover it, and a real package named "any" would collide with
  // the sentinel value.
  const osOptions = platforms.os.filter((entry) => entry.name !== 'any');
  const archOptions = platforms.arch.filter((entry) => entry.name !== 'any');

  const results = useMemo(
    () => (catalogue ? applyFilters(catalogue.packages, filters, trusted, nameFor) : []),
    [catalogue, filters, trusted, nameFor],
  );

  const shown = results.slice(0, visible);
  const activeFilterCount =
    (filters.category ? 1 : 0) +
    (filters.os ? 1 : 0) +
    (filters.arch ? 1 : 0) +
    (filters.kind !== 'all' ? 1 : 0) +
    (filters.onlyTrusted ? 1 : 0) +
    (filters.includeRevoked ? 1 : 0);

  const activeChips: { label: string; onRemove: () => void }[] = [];
  if (filters.category) {
    activeChips.push({
      label: filters.category === UNCATEGORISED ? 'Uncategorised' : filters.category,
      onRemove: () => setParam('category', null),
    });
  }
  if (filters.os) activeChips.push({ label: filters.os, onRemove: () => setParam('os', null) });
  if (filters.arch)
    activeChips.push({ label: filters.arch, onRemove: () => setParam('arch', null) });
  if (filters.kind !== 'all') {
    activeChips.push({ label: filters.kind, onRemove: () => setParam('kind', null) });
  }
  if (filters.onlyTrusted) {
    activeChips.push({ label: 'trusted only', onRemove: () => setParam('trusted', null) });
  }
  if (filters.includeRevoked) {
    activeChips.push({ label: 'including revoked', onRemove: () => setParam('revoked', null) });
  }

  return (
    <div className="container py-10">
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <p className="font-mono text-[11px] tracking-[0.16em] text-muted-foreground uppercase">
            Catalogue
          </p>
          <h1 className="mt-2 text-3xl font-semibold tracking-tight">Browse packages</h1>
          <p className="mt-2 max-w-2xl text-sm text-muted-foreground">
            Every entry is a publisher-signed release event. Search by name, summary or category;
            narrow by the platform you actually run.
          </p>
        </div>
        <div className="text-right text-xs text-muted-foreground">
          {demo ? (
            <>
              <div className="flex items-center justify-end gap-2">
                <FlaskConical className="size-3.5 text-attention" />
                sample catalogue
              </div>
              <div className="mt-1">not read from relays</div>
            </>
          ) : (
            <>
              <div className="flex items-center justify-end gap-2">
                <span className="size-1.5 rounded-full bg-trusted" aria-hidden="true" />
                {relays.length} relay{relays.length === 1 ? '' : 's'} configured
              </div>
              <div className="mt-1">
                catalogue {fetchedAt ? `updated ${formatRelative(fetchedAt)}` : 'not loaded'}
              </div>
            </>
          )}
        </div>
      </div>

      <div className="mt-6 flex flex-col gap-3 lg:flex-row lg:items-center">
        <div className="relative flex-1">
          <Search className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground" />
          <Input
            value={text}
            onChange={(event) => setText(event.target.value)}
            placeholder="Search name, summary or category"
            aria-label="Search packages"
            className="h-10 pl-9"
          />
          {text && (
            <button
              type="button"
              aria-label="Clear search"
              onClick={() => setText('')}
              className="absolute top-1/2 right-3 -translate-y-1/2 text-muted-foreground hover:text-foreground"
            >
              <X className="size-4" />
            </button>
          )}
        </div>

        <div className="flex gap-2">
          <Select value={filters.sort} onValueChange={(value) => setParam('sort', value === 'recent' ? null : value)}>
            <SelectTrigger
              className="h-10 w-[8.75rem] sm:w-[10rem]"
              aria-label="Sort packages"
              title={SORTS.find((sort) => sort.value === filters.sort)?.title}
            >
              <ArrowUpDown className="size-4" />
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {SORTS.map((sort) => (
                <SelectItem key={sort.value} value={sort.value}>
                  {sort.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>

          <Button
            variant="outline"
            className="h-10 lg:hidden"
            onClick={() => setSheetOpen(true)}
          >
            <Filter />
            Filters
            {activeFilterCount > 0 && (
              <span className="ml-0.5 rounded-full bg-primary px-1.5 font-mono text-[10px] text-primary-foreground">
                {activeFilterCount}
              </span>
            )}
          </Button>

          <Button variant="outline" className="h-10" onClick={() => refresh()} disabled={isRefreshing}>
            <RefreshCw className={isRefreshing ? 'animate-spin' : undefined} />
            <span className="hidden sm:inline">Refresh</span>
          </Button>
        </div>
      </div>

      {(activeChips.length > 0 || filters.query) && (
        <div className="mt-3 flex flex-wrap items-center gap-1.5">
          {filters.query && (
            <Chip tone="accent">
              “{filters.query}”
              <button type="button" aria-label="Remove search" onClick={() => setText('')}>
                <X className="size-3" />
              </button>
            </Chip>
          )}
          {activeChips.map((chip) => (
            <Chip key={chip.label} tone="muted">
              {chip.label}
              <button type="button" aria-label={`Remove ${chip.label}`} onClick={chip.onRemove}>
                <X className="size-3" />
              </button>
            </Chip>
          ))}
          <button
            type="button"
            onClick={clear}
            className="ml-1 text-xs text-muted-foreground underline-offset-4 hover:text-foreground hover:underline"
          >
            Clear all
          </button>
        </div>
      )}

      <div className="mt-6 grid gap-8 lg:grid-cols-[15rem_1fr]">
        <aside className="hidden lg:block">
          <div className="sticky top-24 rounded-xl border border-border/70 bg-card/30 p-4">
            <FiltersPanel
              filters={filters}
              setParam={setParam}
              clear={clear}
              categories={categories}
              osOptions={osOptions}
              archOptions={archOptions}
            />
          </div>
        </aside>

        <Sheet open={sheetOpen} onOpenChange={setSheetOpen}>
          <SheetContent side="left" className="w-[19rem] overflow-y-auto p-5">
            <SheetHeader className="p-0 pb-3">
              <SheetTitle className="sr-only">Filters</SheetTitle>
            </SheetHeader>
            <FiltersPanel
              filters={filters}
              setParam={setParam}
              clear={clear}
              categories={categories}
              osOptions={osOptions}
              archOptions={archOptions}
              onNavigate={() => setSheetOpen(false)}
            />
          </SheetContent>
        </Sheet>

        <div>
          <div className="mb-3 flex items-center justify-between text-sm">
            <p className="text-muted-foreground">
              {isLoading ? (
                'Reading relays…'
              ) : (
                <>
                  <span className="font-medium text-foreground">{results.length}</span>{' '}
                  {results.length === 1 ? 'package' : 'packages'}
                  {results.length > shown.length ? ` · showing ${shown.length}` : ''}
                </>
              )}
            </p>
            {isRefreshing && !isLoading && (
              <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
                <RefreshCw className="size-3 animate-spin" />
                refreshing
              </span>
            )}
          </div>

          {error && !catalogue && (
            <div className="rounded-lg border border-destructive/30 bg-destructive/10 p-4 text-sm text-destructive">
              The relays could not be reached: {error.message}
            </div>
          )}

          {isLoading ? (
            <div className="divide-y divide-border/60 overflow-hidden rounded-xl border border-border/70">
              {Array.from({ length: 8 }).map((_, index) => (
                <div key={index} className="flex items-center gap-3 p-4">
                  <Skeleton className="size-9 rounded-md" />
                  <div className="flex-1 space-y-2">
                    <Skeleton className="h-3.5 w-40" />
                    <Skeleton className="h-3 w-72 max-w-full" />
                  </div>
                </div>
              ))}
            </div>
          ) : shown.length > 0 ? (
            <>
              <div className="divide-y divide-border/60 overflow-hidden rounded-xl border border-border/70 bg-card/20">
                {shown.map((item) => (
                  <PackageRow key={`${item.publisher}/${item.name}`} item={item} />
                ))}
              </div>
              {results.length > shown.length && (
                <div className="mt-4 flex justify-center">
                  <Button variant="outline" onClick={() => setVisible((value) => value + PAGE_SIZE)}>
                    Show {Math.min(PAGE_SIZE, results.length - shown.length)} more
                  </Button>
                </div>
              )}
            </>
          ) : (
            <div className="rounded-xl border border-dashed border-border bg-card/30 px-6 py-14 text-center">
              <PackageOpen className="mx-auto size-8 text-muted-foreground/60" />
              <h2 className="mt-4 font-medium">
                {catalogue && catalogue.packages.length > 0
                  ? 'No packages match these filters'
                  : 'No releases have been published yet'}
              </h2>
              <p className="mx-auto mt-2 max-w-md text-sm leading-relaxed text-muted-foreground">
                {catalogue && catalogue.packages.length > 0
                  ? 'Try a different category or platform, clear the filters, or widen the publisher trust filter.'
                  : 'The catalogue is built from signed kind:9900 events on your relays. Refresh, or look at the labelled sample catalogue to see what a populated store looks like.'}
              </p>
              <div className="mt-5 flex flex-wrap justify-center gap-2">
                {activeFilterCount > 0 || filters.query ? (
                  <Button variant="outline" size="sm" onClick={clear}>
                    Clear filters
                  </Button>
                ) : (
                  <Button variant="outline" size="sm" onClick={() => refresh()} disabled={isRefreshing}>
                    <RefreshCw className={isRefreshing ? 'animate-spin' : undefined} />
                    Refresh relays
                  </Button>
                )}
                <Button variant="ghost" size="sm" onClick={() => setDemoMode(true)}>
                  Sample catalogue
                </Button>
                <Button variant="ghost" size="sm" asChild>
                  <Link to="/publish">Publish a release</Link>
                </Button>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
