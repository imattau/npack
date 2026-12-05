import { useEffect, useMemo, useRef, useState } from 'react';
import { NPool, NRelay1 } from '@nostrify/nostrify';
import type { NostrFilter } from '@nostrify/nostrify';
import { publisherHex } from './publisher';
import { Activity, AlertTriangle, ArrowDownToLine, ArrowLeft, ArrowRight, Check, ChevronDown, ChevronsLeft, ChevronsRight, FileUp, Heart, LayoutGrid, LoaderCircle, Package, RefreshCw, Search, Settings2, ShieldCheck, Trash2, Upload, X } from 'lucide-react';

type Page = 'browse' | 'installed' | 'updates' | 'health' | 'settings';
type Json = Record<string, unknown>;
type PackageRow = Json & { name: string; version: string; publisher: string; npub?: string; trust?: string; app?: Json };
type OperationProgress = { label: string; stage: string; package?: string; detail?: string };

/**
 * The Electron window exposes this through a preload script. The browser store
 * has no bridge and falls back to localStorage.
 */
interface NpackGuiBridge {
  initialRailCollapsed?: boolean;
  setRailCollapsed?: (collapsed: boolean) => void;
}

function guiBridge(): NpackGuiBridge | undefined {
  return (window as unknown as { npackGui?: NpackGuiBridge }).npackGui;
}

function initialRailCollapsed(): boolean {
  const bridge = guiBridge();
  if (bridge && typeof bridge.initialRailCollapsed === 'boolean') {
    return bridge.initialRailCollapsed;
  }
  try {
    return window.localStorage.getItem('npack-web-rail-collapsed') === '1';
  } catch {
    return false;
  }
}

function rememberRailCollapsed(collapsed: boolean): void {
  const bridge = guiBridge();
  if (bridge && typeof bridge.setRailCollapsed === 'function') {
    bridge.setRailCollapsed(collapsed);
    return;
  }
  try {
    window.localStorage.setItem('npack-web-rail-collapsed', collapsed ? '1' : '0');
  } catch {
    // A preference that cannot be saved must not break the page.
  }
}

const launchToken = new URLSearchParams(window.location.hash.slice(1)).get('token');
const token = launchToken ?? sessionStorage.getItem('npack-web-token') ?? '';
if (launchToken) {
  sessionStorage.setItem('npack-web-token', launchToken);
  window.history.replaceState(null, '', window.location.pathname + window.location.search);
}
let requestId = 1;

async function rpc<T>(method: string, params: Json = {}): Promise<T> {
  const response = await fetch('/api/rpc', {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${token}` },
    body: JSON.stringify({ id: requestId++, method, params }),
  });
  const payload = await response.json() as { result?: T; error?: string; error_code?: string };
  if (!response.ok || payload.error) throw new Error(payload.error ?? `Request failed (${response.status})`);
  return payload.result as T;
}

function asList<T>(value: unknown): T[] { return Array.isArray(value) ? value as T[] : []; }
function str(value: unknown, fallback = ''): string { return typeof value === 'string' ? value : fallback; }
function displayName(row: PackageRow): string { return str((row.app as Json | undefined)?.name, row.name); }
function summary(row: PackageRow): string { return str((row.app as Json | undefined)?.summary, 'A Nostr-published package for your Linux system.'); }
function packageCapabilities(row: PackageRow): string[] {
  const details = row.details as Json | undefined;
  const effects = asList<string>(details?.post_install);
  const capabilities: string[] = [];
  if (effects.some((effect) => effect.startsWith('register-service'))) capabilities.push('service-manager');
  if (effects.some((effect) => effect.startsWith('run-script'))) capabilities.push('post-install-script');
  return capabilities;
}
function capabilityExplanation(capability: string): string {
  if (capability === 'service-manager') return 'Install a systemd unit for this package. npack will not enable or start it.';
  if (capability === 'post-install-script') return 'Run the package’s post-install script as you. It can create or change files in your home, and its changes are not rolled back.';
  return 'Allow this capability for this install.';
}
function publisherTrusted(config: Json, publisher: string): boolean {
  const target = str(publisher);
  if (!target) return false;
  return asList<Json>(config.trusted_publishers).some((entry) => str(entry.publisher) === target || str(entry.npub) === target);
}
function autoAllowsCapability(config: Json, publisher: string, capability: string): boolean {
  // Only the script capability is covered by this preference; a local .npk
  // has no verified publisher and never reaches this path.
  return capability === 'post-install-script'
    && config.allow_post_install_from_trusted === true
    && publisherTrusted(config, publisher);
}
function referencePublisher(item: Json): string {
  return referenceParts(str(item.reference)).publisher;
}
function publisherShort(value: string): string { return value.startsWith('npub1') ? `${value.slice(0, 12)}…${value.slice(-6)}` : `${value.slice(0, 10)}…`; }
function size(value: unknown): string {
  if (typeof value !== 'number' || value <= 0) return 'Size not listed';
  const units = ['B', 'KB', 'MB', 'GB']; let n = value; let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i += 1; }
  return `${n < 10 ? n.toFixed(1) : Math.round(n)} ${units[i]}`;
}

export default function Store() {
  const [page, setPage] = useState<Page>('browse');
  const [config, setConfig] = useState<Json>({});
  const [installed, setInstalled] = useState<PackageRow[]>([]);
  const [results, setResults] = useState<PackageRow[]>([]);
  const [categories, setCategories] = useState<{ category: string; count: number }[]>([]);
  const [query, setQuery] = useState('');
  const [category, setCategory] = useState('');
  const [railCollapsed, setRailCollapsed] = useState(initialRailCollapsed);
  const [selected, setSelected] = useState<PackageRow | null>(null);
  const [updates, setUpdates] = useState<Json[]>([]);
  const [health, setHealth] = useState<Json | null>(null);
  const [busy, setBusy] = useState(false);
  const [operation, setOperation] = useState<OperationProgress | null>(null);
  const [loading, setLoading] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [notice, setNotice] = useState('');
  const [error, setError] = useState('');
  const [trustConfirm, setTrustConfirm] = useState(false);
  const [allowedCapabilities, setAllowedCapabilities] = useState<string[]>([]);
  const [updateConfirm, setUpdateConfirm] = useState<{ items: Json[]; all: boolean; manual: string[] } | null>(null);
  const [updateAllowed, setUpdateAllowed] = useState<string[]>([]);
  const [removeConfirm, setRemoveConfirm] = useState<PackageRow | null>(null);
  const [upload, setUpload] = useState<{ id: string; preview: Json } | null>(null);
  const [localAllowed, setLocalAllowed] = useState<string[]>([]);
  const [dropActive, setDropActive] = useState(false);
  const [nostrCount, setNostrCount] = useState<number | null>(null);
  const [icons, setIcons] = useState<Record<string, string>>({});
  const requestedIcons = useRef(new Set<string>());
  // The direct relay discovery below (`kinds: [9900]`) does not depend on the
  // category or search text, only on which relays are configured, so it is
  // cached and only redone on an explicit refresh or a relay-list change —
  // not on every category click or search.
  const discoveryCache = useRef<{ key: string; ids: Set<string> } | null>(null);

  const relays = useMemo(() => asList<string>(config.relays), [config]);
  const updateCount = updates.filter((item) => typeof item.available_version === 'string').length;
  const updateByReference = useMemo(() => {
    const map = new Map<string, Json>();
    for (const item of updates) {
      if (typeof item.available_version !== 'string') continue;
      const { name, publisher } = referenceParts(str(item.reference));
      if (name && publisher) map.set(`${publisherHex(publisher)}\u0000${name}`, item);
    }
    return map;
  }, [updates]);

  function updateForRow(row: PackageRow): Json | undefined {
    return updateByReference.get(`${publisherHex(row.publisher)}\u0000${row.name}`);
  }

  async function loadIcon(row: PackageRow) {
    const id = str(row.release_event_id);
    if (!id || !(row.app as Json | undefined)?.icon || requestedIcons.current.has(id)) return;
    requestedIcons.current.add(id);
    try {
      const icon = await rpc<Json>('GetIcon', { release_event_id: id });
      const data = str(icon.data);
      const mediaType = str(icon.media_type);
      if (data && mediaType) setIcons((prev) => ({ ...prev, [id]: `data:${mediaType};base64,${data}` }));
    } catch { /* keep the glyph fallback */ }
  }

  async function loadInstalled() {
    setInstalled(await rpc<PackageRow[]>('ListInstalled'));
  }

  async function browse(refresh = false, categoryFilter = category, queryFilter = query, relayList = relays) {
    setLoading(true); setError('');
    try {
      const relayKey = relayList.join(',');
      const needsDiscovery = refresh || discoveryCache.current?.key !== relayKey;
      const discover = needsDiscovery ? (async () => {
        const relayEvents = new NPool({
          open: (url) => new NRelay1(url),
          reqRouter: (filters: NostrFilter[]) => new Map(relayList.map((url) => [url, filters])),
          eventRouter: () => [],
          eoseTimeout: 1500,
        });
        try { return await relayEvents.query([{ kinds: [9900], limit: 1000 }]); }
        catch { return []; }
        finally { await relayEvents.close(); }
      })() : Promise.resolve(null);
      const [found, rows, cats] = await Promise.all([
        discover,
        rpc<PackageRow[]>('Search', { query: queryFilter, relay: relayList, include_untrusted: true, host_only: true, category: categoryFilter || undefined, refresh, sort: 'recent', limit: 96 }),
        rpc<{ category: string; count: number }[]>('ListCategories', { relay: relayList, include_untrusted: true, host_only: true }),
      ]);
      const discoveredIds = found ? new Set(found.map((event) => event.id)) : discoveryCache.current!.ids;
      if (found) {
        discoveryCache.current = { key: relayKey, ids: discoveredIds };
        setNostrCount(found.length);
      }
      setResults(rows.filter((row) => discoveredIds.has(str(row.release_event_id))));
      setCategories(cats);
    } catch (reason) { setError(reason instanceof Error ? reason.message : 'Could not load the software catalogue.'); }
    finally { setLoading(false); }
  }

  async function loadBase() {
    setError('');
    try {
      const nextConfig = await rpc<Json>('GetConfig'); setConfig(nextConfig);
      await loadInstalled();
      void loadUpdatesQuietly();
      void browse(false, category, query, asList<string>(nextConfig.relays));
    } catch (reason) { setError(reason instanceof Error ? reason.message : 'Could not connect to npackd.'); }
  }

  async function refreshInstalled() {
    setRefreshing(true); setError('');
    try { await loadInstalled(); }
    catch (reason) { setError(reason instanceof Error ? reason.message : 'Could not load installed packages.'); }
    finally { setRefreshing(false); }
  }

  async function checkUpdates() {
    setRefreshing(true); setError('');
    try { setUpdates(await rpc<Json[]>('CheckUpdates')); }
    catch (reason) { setError(reason instanceof Error ? reason.message : 'Could not check for updates.'); }
    finally { setRefreshing(false); }
  }

  // Discover uses update state for its badge and card tint. This check must not
  // put the page into a loading state or show an error banner when it fails:
  // browsing still works without badges.
  async function loadUpdatesQuietly() {
    try { setUpdates(await rpc<Json[]>('CheckUpdates')); } catch { /* badges are optional */ }
  }

  async function runHealth() {
    setRefreshing(true); setError('');
    try { setHealth(await rpc<Json>('RunDoctor', { user: true })); }
    catch (reason) { setError(reason instanceof Error ? reason.message : 'Could not run the health check.'); }
    finally { setRefreshing(false); }
  }

  useEffect(() => { void loadBase(); }, []);
  useEffect(() => {
    if (page === 'updates') void checkUpdates();
    if (page === 'health') void runHealth();
  }, [page]);
  useEffect(() => { results.forEach((row) => void loadIcon(row)); }, [results]);
  useEffect(() => { if (selected) void loadIcon(selected); }, [selected]);

  async function install(row: PackageRow, trustOnce: boolean) {
    setBusy(true); setError(''); setNotice(''); setOperation({ label: `Installing ${row.name}`, stage: 'starting' }); setTrustConfirm(false);
    try {
      const capabilities = packageCapabilities(row);
      const auto = capabilities.filter((capability) => autoAllowsCapability(config, row.publisher, capability));
      const allow = capabilities.filter((capability) => auto.includes(capability) || allowedCapabilities.includes(capability));
      const value = await rpc<Json>('Install', { package: `${row.publisher}/${row.name}`, relay: relays, trust_once: trustOnce && row.trust !== 'trusted' ? [row.publisher] : [], allow_capability: allow, async: true });
      await pollTransaction(value, `Installing ${row.name}`); await refreshAfterMutation(); setNotice(`${row.name} is installed.`);
      setSelected(null);
    } catch (reason) { setError(reason instanceof Error ? reason.message : 'Install failed.'); }
    finally { setBusy(false); setOperation(null); }
  }

  async function pollTransaction(value: Json, label: string) {
    const id = value.transaction_id;
    if (typeof id !== 'number') return;
    for (let attempt = 0; attempt < 600; attempt += 1) {
      const state = await rpc<Json>('GetTransaction', { transaction_id: id });
      const progress = state.progress as Json | undefined;
      if (state.status === 'running') setOperation({ label, stage: str(progress?.stage, 'working'), package: str(progress?.package) || undefined, detail: str(progress?.detail) || undefined });
      if (state.status === 'succeeded') { setOperation({ label, stage: 'completed' }); return; }
      if (state.status === 'failed' || state.status === 'cancelled') throw new Error(str(state.error, 'Package operation failed.'));
      await new Promise((resolve) => window.setTimeout(resolve, 500));
    }
    throw new Error('The operation is taking longer than expected. Check the installed list for its result.');
  }

  async function refreshAfterMutation() {
    await loadInstalled();
    // On the Updates screen the list itself must refresh before the operation
    // is reported done; elsewhere the badges can catch up in the background.
    if (page === 'updates') await loadUpdatesQuietly();
    else void loadUpdatesQuietly();
  }

  async function remove(row: PackageRow) {
    setBusy(true); setRemoveConfirm(null);
    const reference = row.publisher ? `${row.publisher}/${row.name}` : row.name;
    try { await rpc('Remove', { package: reference }); await refreshAfterMutation(); setNotice(`${row.name} was removed.`); }
    catch (reason) { setError(reason instanceof Error ? reason.message : 'Removal failed.'); }
    finally { setBusy(false); }
  }

  function updateCapabilitySets(items: Json[]): { auto: string[]; manual: string[] } {
    const auto = new Set<string>();
    const manual = new Set<string>();
    for (const item of items) {
      const publisher = referencePublisher(item);
      for (const capability of asList<string>(item.required_capabilities)) {
        if (autoAllowsCapability(config, publisher, capability)) auto.add(capability);
        else manual.add(capability);
      }
    }
    return { auto: [...auto].sort(), manual: [...manual].sort() };
  }

  async function updateAll(allowed: string[] = []) {
    setBusy(true); setError(''); setNotice(''); setOperation({ label: 'Updating installed software', stage: 'starting' });
    try { await pollTransaction(await rpc<Json>('Update', { relay: relays, allow_capability: allowed, async: true }), 'Updating installed software'); await refreshAfterMutation(); setNotice('Software is up to date.'); }
    catch (reason) { setError(reason instanceof Error ? reason.message : 'Update failed.'); }
    finally { setBusy(false); setOperation(null); }
  }

  async function updateOne(item: Json, allowed: string[] = []) {
    const reference = str(item.reference);
    const name = referenceParts(reference).name || reference;
    setBusy(true); setError(''); setNotice(''); setOperation({ label: `Updating ${name}`, stage: 'starting' });
    try {
      const value = await rpc<Json>('Update', { package: reference, relay: relays, allow_capability: allowed, async: true });
      await pollTransaction(value, `Updating ${name}`);
      await refreshAfterMutation();
      setNotice(`${name} is up to date.`);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : `Could not update ${name}.`);
    } finally {
      setBusy(false); setOperation(null);
    }
  }

  function requestUpdate(items: Json[], all: boolean) {
    const { auto, manual } = updateCapabilitySets(items);
    if (manual.length === 0) {
      void (all ? updateAll(auto) : updateOne(items[0], auto));
      return;
    }
    setUpdateAllowed(auto);
    setUpdateConfirm({ items, all, manual });
  }

  async function trustPublisher(row: PackageRow) {
    setBusy(true); setError('');
    try {
      await rpc('AddTrustedPublisher', { publisher: row.publisher });
      const trustedRow = { ...row, trust: 'trusted' };
      setSelected(trustedRow);
      setResults((current) => current.map((item) => item.publisher === row.publisher ? { ...item, trust: 'trusted' } : item));
      setNotice(`Publisher ${row.npub ?? publisherShort(row.publisher)} is now trusted.`);
    } catch (reason) { setError(reason instanceof Error ? reason.message : 'Could not trust this publisher.'); }
    finally { setBusy(false); }
  }

  async function refreshCatalogue() {
    setBusy(true);
    try { await rpc('RefreshCatalogue', { relay: relays }); await browse(true); void loadUpdatesQuietly(); setNotice('Catalogue refreshed.'); }
    catch (reason) { setError(reason instanceof Error ? reason.message : 'Catalogue refresh failed.'); }
    finally { setBusy(false); }
  }

  async function inspectFile(file: File) {
    if (!file.name.toLowerCase().endsWith('.npk')) { setError('Choose a .npk package file.'); return; }
    setBusy(true); setError('');
    try {
      const response = await fetch('/api/local/inspect', { method: 'POST', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/octet-stream' }, body: file });
      const body = await response.json() as { preview?: Json; error?: string };
      const uploadId = str(body.preview?.upload_id);
      if (!response.ok || !uploadId || !body.preview) throw new Error(body.error ?? 'Could not inspect this package.');
      setUpload({ id: uploadId, preview: body.preview }); setLocalAllowed([]);
    } catch (reason) { setError(reason instanceof Error ? reason.message : 'Could not inspect this package.'); }
    finally { setBusy(false); }
  }

  async function installUpload() {
    if (!upload) return;
    setBusy(true);
    try {
      const response = await fetch('/api/local/install', { method: 'POST', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' }, body: JSON.stringify({ upload_id: upload.id, allow_capability: localAllowed }) });
      const payload = await response.json() as { result?: Json; error?: string };
      if (!response.ok || payload.error || !payload.result) throw new Error(payload.error ?? 'Local install failed.');
      const transaction = payload.result;
      setOperation({ label: `Installing ${str(upload.preview.name)}`, stage: 'starting' });
      await pollTransaction(transaction, `Installing ${str(upload.preview.name)}`); setUpload(null); await refreshAfterMutation(); setNotice('Local package installed.');
    } catch (reason) { setError(reason instanceof Error ? reason.message : 'Local install failed.'); }
    finally { setBusy(false); setOperation(null); }
  }

  function discardUpload() {
    if (busy) return;
    if (upload) void fetch('/api/local/discard', { method: 'POST', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' }, body: JSON.stringify({ upload_id: upload.id }) });
    setUpload(null);
  }

  function toggleRail() {
    setRailCollapsed((collapsed) => {
      const next = !collapsed;
      rememberRailCollapsed(next);
      return next;
    });
  }

  function select(row: PackageRow) { setSelected(row); setAllowedCapabilities([]); setTrustConfirm(false); }

  return <div className={`shell ${dropActive ? 'drop-active' : ''} ${railCollapsed ? 'rail-collapsed' : ''}`}
    onDragOver={(event) => { event.preventDefault(); setDropActive(true); }}
    onDragLeave={(event) => { if (event.currentTarget === event.target) setDropActive(false); }}
    onDrop={(event) => { event.preventDefault(); setDropActive(false); const file = event.dataTransfer.files.item(0); if (file) void inspectFile(file); }}>
    <aside className="rail">
      <button className="brand" aria-label="npack" onClick={() => { setPage('browse'); setSelected(null); }}><span className="brand-mark"><Package size={21} /></span><span><b>npack</b><small>SOFTWARE, SIMPLY</small></span></button>
      <div className="rail-label">LIBRARY</div>
      <nav>
        <NavButton active={page === 'browse'} icon={<LayoutGrid />} label="Discover" onClick={() => { setPage('browse'); setSelected(null); }} />
        <NavButton active={page === 'installed'} icon={<Package />} label="Installed" count={installed.length} onClick={() => { setPage('installed'); setSelected(null); }} />
        <NavButton active={page === 'updates'} icon={<ArrowDownToLine />} label="Updates" count={updateCount || undefined} countTone="attention" onClick={() => { setPage('updates'); setSelected(null); }} />
      </nav>
      <div className="rail-bottom">
        <NavButton active={page === 'health'} icon={<Activity />} label="System health" onClick={() => { setPage('health'); setSelected(null); }} />
        <NavButton active={page === 'settings'} icon={<Settings2 />} label="Preferences" onClick={() => { setPage('settings'); setSelected(null); }} />
        <div className="scope"><span className="scope-dot" />Installing for <b>you</b><ChevronDown size={14} /></div>
        <div className="rail-foot"><ShieldCheck size={16} /> Signed releases. Verified files.</div>
      </div>
    </aside>
    <main className="main">
      <header className="topbar">
        <div className="topbar-left">
          <button className="icon-button rail-toggle" title={railCollapsed ? 'Expand sidebar' : 'Collapse sidebar'} aria-label={railCollapsed ? 'Expand sidebar' : 'Collapse sidebar'} aria-expanded={!railCollapsed} onClick={toggleRail}>
            {railCollapsed ? <ChevronsRight size={17} /> : <ChevronsLeft size={17} />}
          </button>
          <div className="crumb">npack <span>/</span> {selected ? displayName(selected) : pageTitle(page)}</div>
        </div>
        <div className="top-actions"><button className="icon-button" title="Refresh" disabled={loading || refreshing} onClick={() => { if (page === 'browse') { void browse(true); void loadUpdatesQuietly(); } else if (page === 'updates') void checkUpdates(); else if (page === 'health') void runHealth(); else void refreshInstalled(); }}><RefreshCw size={17} className={(loading || refreshing) ? 'spin' : ''} /></button><span className="connection"><i /> LOCAL SERVICE</span></div>
      </header>
      <div className="content">
        {error && <div className="banner error-banner"><AlertTriangle size={17} /><span>{error}</span><button onClick={() => setError('')}><X size={16} /></button></div>}
        {notice && <div className="banner success-banner"><Check size={17} /><span>{notice}</span><button onClick={() => setNotice('')}><X size={16} /></button></div>}
        {operation && <div className="operation-panel" role="status" aria-live="polite"><LoaderCircle className="spin" size={18} /><div className="operation-copy"><b>{operation.label}</b><span>{progressText(operation)}</span>{operation.package && <small>{operation.package}</small>}</div><div className="operation-track"><span /></div></div>}
        {selected ? <PackageDetails row={selected} icon={icons[str(selected.release_event_id)]} onBack={() => setSelected(null)} onInstall={() => {
  const auto = packageCapabilities(selected).filter((capability) => autoAllowsCapability(config, selected.publisher, capability));
  const visible = packageCapabilities(selected).filter((capability) => !auto.includes(capability));
  if (selected.trust === 'trusted' && visible.length === 0) {
    setAllowedCapabilities(auto);
    void install(selected, false);
  } else {
    setAllowedCapabilities(auto);
    setTrustConfirm(true);
  }
}} onTrust={() => void trustPublisher(selected)} busy={busy} installed={installed.some((item) => item.name === selected.name && item.publisher === selected.publisher)} />
          : page === 'browse' ? <section>
            <div className="eyebrow">THE NPACK CATALOGUE</div><div className="hero-row"><div><h1>Find your next <br /><em>favourite tool.</em></h1><p>Software published on Nostr, checked before it reaches your system.</p></div><button className="file-button" onClick={() => document.getElementById('npk-file')?.click()}><Upload size={17} /> Install a .npk file</button><input id="npk-file" hidden type="file" accept=".npk" onChange={(event) => { const file = event.target.files?.[0]; if (file) void inspectFile(file); event.currentTarget.value = ''; }} /></div>
            <label className="searchbox"><Search size={19} /><input value={query} onChange={(event) => setQuery(event.target.value)} onKeyDown={(event) => { if (event.key === 'Enter') void browse(); }} placeholder="Search apps, tools and utilities" /><kbd>Enter</kbd></label>
            <div className="catalogue-meta"><span>{loading ? 'Finding packages…' : `${results.length} packages`}</span><span>{nostrCount === null ? 'Nostrify discovery' : `Nostrify checked ${nostrCount} release events`}</span><button onClick={() => void refreshCatalogue()} disabled={busy}><RefreshCw size={14} className={busy ? 'spin' : ''} /> {busy ? 'Refreshing…' : 'Refresh catalogue'}</button></div>
            <div className="browse-layout"><aside className="categories"><div className="section-label">CATEGORIES</div><button className={!category ? 'chosen' : ''} onClick={() => { setCategory(''); void browse(false, ''); }}>Everything <span>{results.length}</span></button>{categories.map((item) => <button key={item.category} className={category === item.category ? 'chosen' : ''} onClick={() => { setCategory(item.category); void browse(false, item.category); }}>{item.category}<span>{item.count}</span></button>)}</aside>
              <div className="results-grid">{loading ? <div className="empty"><LoaderCircle className="spin" /><span>Connecting to relays…</span></div> : results.length ? results.map((row) => <PackageCard key={`${row.publisher}/${row.name}/${row.version}`} row={row} icon={icons[str(row.release_event_id)]} onClick={() => select(row)} update={updateForRow(row)} />) : <div className="empty"><Search size={24} /><b>No packages found</b><span>Try a different search or refresh the catalogue.</span></div>}</div>
            </div>
          </section> : page === 'installed' ? <section><PageHeading eyebrow="YOUR LIBRARY" title="Installed software" description="The packages currently on this computer." action={<button className="quiet-button" onClick={() => void refreshInstalled()} disabled={refreshing}><RefreshCw size={15} className={refreshing ? 'spin' : ''} /> {refreshing ? 'Refreshing…' : 'Refresh'}</button>} />{installed.length ? <div className="installed-list">{installed.map((row) => <div className="installed-row" key={`${row.publisher}/${row.name}`}><div className="app-glyph"><Package /></div><div className="installed-info"><b>{displayName(row)}</b><span>{row.version} <i>·</i> {publisherShort(row.npub ?? row.publisher)}</span></div><button className="quiet-button danger-text" onClick={() => setRemoveConfirm(row)}><Trash2 size={15} /> Remove</button></div>)}</div> : refreshing ? <div className="empty"><LoaderCircle className="spin" /><span>Loading installed packages…</span></div> : <EmptyState title="Nothing installed yet" detail="Browse the catalogue to find software for your system." action={<button className="primary-button" onClick={() => setPage('browse')}>Explore packages</button>} />}</section>
            : page === 'updates' ? <UpdatesPage updates={updates} refreshing={refreshing} busy={busy} onCheck={() => void checkUpdates()} onUpdateAll={() => requestUpdate(updates.filter((item) => typeof item.available_version === 'string'), true)} onUpdate={(item) => requestUpdate([item], false)} onRemove={(item) => { const { name, publisher } = referenceParts(str(item.reference)); setRemoveConfirm({ name, version: str(item.current_version), publisher, app: { name } }); }} />
            : page === 'health' ? <section><PageHeading eyebrow="LOCAL SERVICE" title="System health" description="A quick check of npack’s configuration and package store." action={<button className="quiet-button" onClick={() => void runHealth()} disabled={refreshing}><RefreshCw size={15} className={refreshing ? 'spin' : ''} /> {refreshing ? 'Checking…' : 'Run check'}</button>} />{refreshing ? <div className="empty"><LoaderCircle className="spin" /><span>Running health check…</span></div> : health && <div className="health-card"><div className="health-mark"><ShieldCheck /></div><div><b>{health.healthy === true ? 'Everything looks good' : 'Review these findings'}</b><p>{asList<Json>(health.findings).length} checks from the npack service</p></div></div>}{!refreshing && <Findings value={health} />}</section>
            : <Settings config={config} busy={busy} onSave={async (relaysText, blossomText, allowPostInstall) => {
                setBusy(true); setError(''); setNotice('');
                try { const saved = await rpc<Json>('SaveConfig', { relays: relaysText.split('\n').map((x) => x.trim()).filter(Boolean), blossom: blossomText.split('\n').map((x) => x.trim()).filter(Boolean), allow_post_install_from_trusted: allowPostInstall }); setConfig(saved); setNotice('Preferences saved.'); void browse(true, category, query, asList<string>(saved.relays)); }
                catch (reason) { setError(reason instanceof Error ? reason.message : 'Could not save preferences.'); }
                finally { setBusy(false); }
              }} />}
      </div>
    </main>
    {trustConfirm && selected && <Modal title="Review before installing" close={() => setTrustConfirm(false)}>{selected.trust !== 'trusted' && <div className="trust-note"><ShieldCheck size={20} /><div><b>This publisher isn’t in your trusted list.</b><p>npack verifies the publisher’s signed release and checks the downloaded file’s SHA-256. Trust confirms who published it; it does not guarantee that the software is safe.</p></div></div>}<div className="publisher-card"><span className="publisher-avatar">{displayName(selected).slice(0, 1).toUpperCase()}</span><div><b>{displayName(selected)}</b><small>{selected.npub ?? publisherShort(selected.publisher)}</small></div><span className={`badge ${selected.trust === 'trusted' ? 'trusted' : 'unknown'}`}>{selected.trust === 'trusted' ? 'TRUSTED' : 'UNTRUSTED'}</span></div>{packageCapabilities(selected).filter((capability) => !autoAllowsCapability(config, selected.publisher, capability)).map((capability) => <label className="capability-choice" key={capability}><input type="checkbox" checked={allowedCapabilities.includes(capability)} onChange={(event) => setAllowedCapabilities(event.target.checked ? [...allowedCapabilities, capability] : allowedCapabilities.filter((item) => item !== capability))} /><span>Allow <b>{capability}</b>. {capabilityExplanation(capability)}</span></label>)}<div className="modal-actions"><button className="quiet-button" onClick={() => { setTrustConfirm(false); setAllowedCapabilities([]); }}>Cancel</button><button className="primary-button" onClick={() => void install(selected, selected.trust !== 'trusted')} disabled={busy || packageCapabilities(selected).filter((capability) => !autoAllowsCapability(config, selected.publisher, capability)).some((capability) => !allowedCapabilities.includes(capability))}>{busy ? 'Installing…' : selected.trust === 'trusted' ? 'Install with approval' : 'Trust once and install'}</button></div></Modal>}
    {updateConfirm && (() => {
      const capabilities = updateConfirm.manual;
      const name = updateConfirm.all ? 'all available updates' : (referenceParts(str(updateConfirm.items[0]?.reference)).name || 'this package');
      return <Modal title={updateConfirm.all ? 'Review before updating' : `Update ${name}`} close={() => { setUpdateConfirm(null); setUpdateAllowed([]); }}>
        <p className="modal-copy">The new version{updateConfirm.all ? 's' : ''} of {name} needs permission for these post-install actions. Capabilities already allowed by Preferences are not listed.</p>
        {capabilities.map((capability) => <label className="capability-choice" key={capability}><input type="checkbox" checked={updateAllowed.includes(capability)} onChange={(event) => setUpdateAllowed(event.target.checked ? [...updateAllowed, capability] : updateAllowed.filter((item) => item !== capability))} /><span>Allow <b>{capability}</b>. {capabilityExplanation(capability)}</span></label>)}
        <div className="modal-actions">
          <button className="quiet-button" onClick={() => { setUpdateConfirm(null); setUpdateAllowed([]); }}>Cancel</button>
          <button className="primary-button" onClick={() => { const pending = updateConfirm; setUpdateConfirm(null); const allow = updateAllowed; setUpdateAllowed([]); if (pending.all) void updateAll(allow); else void updateOne(pending.items[0], allow); }} disabled={busy || capabilities.some((capability) => !updateAllowed.includes(capability))}>{busy ? 'Updating…' : updateConfirm.all ? 'Update all with approval' : 'Update with approval'}</button>
        </div>
      </Modal>;
    })()}
    {removeConfirm && <Modal title={`Remove ${displayName(removeConfirm)}?`} close={() => setRemoveConfirm(null)}><p className="modal-copy">This removes version {removeConfirm.version} and its installed files. Other packages that depend on it may stop working.</p><div className="publisher-card"><span className="app-glyph"><Package /></span><div><b>{displayName(removeConfirm)}</b><small>Version {removeConfirm.version}</small></div></div><div className="modal-actions"><button className="quiet-button" onClick={() => setRemoveConfirm(null)}>Keep package</button><button className="danger-button" onClick={() => void remove(removeConfirm)} disabled={busy}><Trash2 size={15} /> Remove package</button></div></Modal>}
    {upload && <Modal title="Unsigned package" close={discardUpload}><div className="trust-note warning-note"><AlertTriangle size={20} /><div><b>This file has no publisher signature.</b><p>The package archive hash and manifest were checked. Its claimed publisher cannot be verified.</p></div></div><div className="publisher-card"><span className="app-glyph"><FileUp /></span><div><b>{str(upload.preview.name)}</b><small>Version {str(upload.preview.version)} · {size(upload.preview.size)}</small></div></div>{typeof upload.preview.blocked_by === 'string' ? <p className="blocked-note">{upload.preview.blocked_by}</p> : null}{asList<string>(upload.preview.required_capabilities).map((capability) => <label className="capability-choice" key={capability}><input type="checkbox" checked={localAllowed.includes(capability)} onChange={(event) => setLocalAllowed(event.target.checked ? [...localAllowed, capability] : localAllowed.filter((item) => item !== capability))} /><span>Allow <b>{capability}</b> for this install</span></label>)}<div className="modal-actions"><button className="quiet-button" onClick={discardUpload} disabled={busy}>Cancel</button><button className="primary-button" onClick={() => void installUpload()} disabled={busy || Boolean(upload.preview.blocked_by) || asList<string>(upload.preview.required_capabilities).some((item) => !localAllowed.includes(item))}>{busy ? 'Installing…' : 'Install unsigned file'}</button></div></Modal>}
    {dropActive && <div className="drop-overlay"><div><Upload size={30} /><b>Drop an .npk file to inspect it</b><span>It won’t install until you review and confirm.</span></div></div>}
  </div>;
}

function NavButton({ active, icon, label, count, countTone, onClick }: { active: boolean; icon: React.ReactNode; label: string; count?: number; countTone?: 'attention'; onClick: () => void }) {
  const accessible = count !== undefined ? `${label} (${count})` : label;
  return <button className={`nav-button ${active ? 'active' : ''}`} title={accessible} aria-label={accessible} onClick={onClick}>{icon}<span>{label}</span>{count !== undefined && <small className={countTone === 'attention' ? 'count-attention' : undefined}>{count}</small>}</button>;
}
function pageTitle(page: Page) { return ({ browse: 'Discover', installed: 'Installed', updates: 'Updates', health: 'System health', settings: 'Preferences' })[page]; }
function progressText(progress: OperationProgress): string {
  if (progress.stage === 'completed') return 'Finishing up…';
  const stages: Record<string, string> = { starting: 'Starting…', connecting: 'Connecting to release sources…', resolving: 'Checking package and dependencies…', downloading: 'Downloading and verifying files…', installing: 'Installing package files…', installed: 'Package installed…', updating: 'Checking for updates…' };
  return progress.detail || stages[progress.stage] || 'Working…';
}
function PageHeading({ eyebrow, title, description, action }: { eyebrow: string; title: string; description: string; action?: React.ReactNode }) { return <div className="page-heading"><div><div className="eyebrow">{eyebrow}</div><h1>{title}</h1><p>{description}</p></div>{action}</div>; }
function AppIcon({ icon, className }: { icon?: string; className: string }) {
  return icon ? <img className={className} src={icon} alt="" /> : <span className={className}><Package /></span>;
}
function PackageCard({ row, icon, onClick, update }: { row: PackageRow; icon?: string; onClick: () => void; update?: Json }) {
  const cats = asList<string>((row.app as Json | undefined)?.categories);
  const available = update ? str(update.available_version) : '';
  const current = update ? str(update.current_version) : '';
  return <button className={`package-card ${update ? 'has-update' : ''}`} onClick={onClick}><div className="card-top"><AppIcon icon={icon} className={`app-glyph glyph-${Math.abs(row.name.length % 5)}`} /><div className="card-badges">{available && <span className="badge update" title={`Update ${current ? `${current} → ` : ''}${available} is available`}>UPDATE</span>}<span className={`badge ${row.trust === 'trusted' ? 'trusted' : 'unknown'}`}>{row.trust === 'trusted' ? 'TRUSTED' : 'NEW PUBLISHER'}</span></div></div><b className="card-title">{displayName(row)}</b><p>{summary(row)}</p><div className="card-bottom"><span>{cats[0] ?? 'Software'}</span>{available ? <span className="card-update-version">{current ? `v${current} → ` : ''}v{available}</span> : <span>v{row.version}</span>}</div></button>;
}
function PackageDetails({ row, icon, onBack, onInstall, onTrust, busy, installed }: { row: PackageRow; icon?: string; onBack: () => void; onInstall: () => void; onTrust: () => void; busy: boolean; installed: boolean }) {
  const app = row.app ?? {};
  const details = row.details as Json | undefined;
  return <section><button className="back-button" onClick={onBack}><ArrowLeft size={16} /> Back to catalogue</button><div className="detail-hero"><AppIcon icon={icon} className="app-glyph large" /><div><div className="eyebrow">PACKAGE DETAILS</div><h1>{displayName(row)}</h1><p>{summary(row)}</p></div><button className="primary-button" onClick={onInstall} disabled={installed}>{installed ? <><Check size={16} /> Installed</> : <><ArrowDownToLine size={16} /> Install</>}</button></div><div className="detail-columns"><article><h2>About this package</h2><p className="description">{str(app.description, summary(row))}</p>{typeof app.release_notes === 'string' && <><h2>What’s new</h2><p className="description">{app.release_notes}</p></>}{asList<string>(details?.post_install).length > 0 && <><h2>Install actions</h2><ul className="action-list">{asList<string>(details?.post_install).map((effect) => <li key={effect}>{effect}</li>)}</ul></>}{asList<string>(details?.requires).length > 0 && <><h2>Runtime requirements</h2><ul className="action-list">{asList<string>(details?.requires).map((requirement) => <li key={requirement}>{requirement}</li>)}</ul></>}</article><aside className="facts"><div><span>Publisher</span><b>{row.npub ?? publisherShort(row.publisher)}</b></div><div><span>Trust</span><b>{row.trust === 'trusted' ? 'Trusted by you' : 'Not trusted'}</b></div>{row.trust !== 'trusted' && <button className="quiet-button" onClick={onTrust} disabled={busy}><ShieldCheck size={15} className={busy ? 'spin' : ''} /> {busy ? 'Trusting…' : 'Trust publisher'}</button>}<div><span>Version</span><b>{row.version}</b></div><div><span>Download</span><b>{size(app.download_size)}</b></div><div><span>License</span><b>{str(app.license, 'Not listed')}</b></div>{typeof app.homepage === 'string' && app.homepage.startsWith('https://') && <a href={app.homepage} target="_blank" rel="noreferrer">Project website ↗</a>}</aside></div></section>;
}
function referenceParts(reference: string): { name: string; publisher: string } {
  const slash = reference.indexOf('/');
  if (slash === -1) return { name: reference, publisher: '' };
  return { name: reference.slice(slash + 1), publisher: reference.slice(0, slash) };
}

function UpdatesPage({ updates, refreshing, busy, onCheck, onUpdateAll, onUpdate, onRemove }: {
  updates: Json[];
  refreshing: boolean;
  busy: boolean;
  onCheck: () => void;
  onUpdateAll: () => void;
  onUpdate: (item: Json) => void;
  onRemove: (item: Json) => void;
}) {
  const available = updates.filter((item) => typeof item.available_version === 'string');
  const revokedOnly = updates.filter(
    (item) => typeof item.available_version !== 'string' && str(item.revoked),
  );
  const revokedCount = updates.filter((item) => str(item.revoked)).length;

  return <section>
    <PageHeading
      eyebrow="KEEP THINGS CURRENT"
      title="Updates"
      description="Review each new version, then update one package or everything at once."
      action={<div className="heading-actions">
        <button className="quiet-button" onClick={onCheck} disabled={refreshing}>
          <RefreshCw size={15} className={refreshing ? 'spin' : ''} /> {refreshing ? 'Checking…' : 'Check again'}
        </button>
        <button className="primary-button" onClick={onUpdateAll} disabled={busy || refreshing || available.length === 0}>
          <ArrowDownToLine size={16} /> Update all
        </button>
      </div>}
    />
    <div className="updates-summary">
      <span><b>{available.length}</b> update{available.length === 1 ? '' : 's'} available</span>
      {revokedCount > 0 && <span className="updates-summary-alert"><AlertTriangle size={13} /> {revokedCount} installed release{revokedCount === 1 ? '' : 's'} revoked</span>}
    </div>
    {refreshing ? <div className="empty"><LoaderCircle className="spin" /><span>Checking for updates…</span></div>
      : available.length || revokedOnly.length ? <>
        {available.length > 0 && <div className="updates-list">
          {available.map((item) => {
            const reference = str(item.reference);
            const { name, publisher } = referenceParts(reference);
            const notes = str(item.release_notes);
            const revoked = str(item.revoked);
            const download = typeof item.download_size === 'number' ? size(item.download_size) : null;
            return <article className="update-card" key={reference}>
              <div className="app-glyph"><ArrowDownToLine /></div>
              <div className="update-body">
                <div className="update-heading">
                  <div className="update-identity"><b>{name}</b>{publisher && <span>{publisherShort(publisher)}</span>}</div>
                  {revoked && <span className="badge revoked">REVOKED</span>}
                </div>
                <div className="update-versions">
                  <span className="version-chip">{str(item.current_version)}</span>
                  <ArrowRight size={13} className="update-arrow" />
                  <span className="version-chip next">{str(item.available_version)}</span>
                  {download && <span className="update-size">{download} download</span>}
                </div>
                {revoked && <div className="update-revoked"><AlertTriangle size={15} /><span><b>Installed release revoked.</b> {revoked}</span></div>}
                <div className="update-notes">
                  <div className="update-notes-label">WHAT’S NEW IN {str(item.available_version)}</div>
                  <p>{notes || 'No release notes were published with this version.'}</p>
                </div>
              </div>
              <button className="quiet-button update-action" onClick={() => onUpdate(item)} disabled={busy || refreshing}>
                <ArrowDownToLine size={15} /> Update
              </button>
            </article>;
          })}
        </div>}
        {revokedOnly.length > 0 && <div className="updates-attention">
          <div className="section-label">NEEDS ATTENTION</div>
          {revokedOnly.map((item) => {
            const reference = str(item.reference);
            const { name, publisher } = referenceParts(reference);
            return <article className="update-card" key={reference}>
              <div className="app-glyph revoked-glyph"><AlertTriangle /></div>
              <div className="update-body">
                <div className="update-heading">
                  <div className="update-identity"><b>{name}</b>{publisher && <span>{publisherShort(publisher)}</span>}</div>
                  <span className="badge revoked">REVOKED</span>
                </div>
                <div className="update-versions"><span className="version-chip">Installed {str(item.current_version)}</span></div>
                <div className="update-revoked"><AlertTriangle size={15} /><span><b>This installed release was revoked.</b> {str(item.revoked)}</span></div>
                <div className="update-attention-actions">
                  <p className="update-attention-copy">No newer release is available yet. Remove the package or wait for the publisher to publish a fixed version.</p>
                  <button className="quiet-button danger-text" onClick={() => onRemove(item)} disabled={busy}><Trash2 size={15} /> Remove</button>
                </div>
              </div>
            </article>;
          })}
        </div>}
      </> : <EmptyState title="You’re all caught up" detail="We’ll show available updates here." action={<button className="quiet-button" onClick={onCheck} disabled={refreshing}><RefreshCw size={15} className={refreshing ? 'spin' : ''} /> Check again</button>} />}
  </section>;
}

function EmptyState({ title, detail, action }: { title: string; detail: string; action: React.ReactNode }) { return <div className="empty-state"><span className="empty-icon"><Heart size={19} /></span><b>{title}</b><p>{detail}</p>{action}</div>; }
function Findings({ value }: { value: Json | null }) { const findings = asList<Json>(value?.findings); return <div className="findings">{findings.map((item, index) => <div key={`${str(item.title)}-${index}`} className="finding"><span className={`finding-dot ${item.level === 'fail' ? 'fail' : item.level === 'warn' ? 'warn' : ''}`} /><div><b>{str(item.title)}</b>{typeof item.detail === 'string' && <p>{item.detail}</p>}{typeof item.fix === 'string' && <small>Suggested fix: {item.fix}</small>}</div><span className="finding-level">{str(item.level).toUpperCase()}</span></div>)}</div>; }
function Settings({ config, busy, onSave }: { config: Json; busy: boolean; onSave: (relays: string, blossom: string, allowPostInstall: boolean) => Promise<void> }) {
  const [relays, setRelays] = useState(asList<string>(config.relays).join('\n'));
  const [servers, setServers] = useState(asList<string>(config.blossom).join('\n'));
  const [allowPostInstall, setAllowPostInstall] = useState(config.allow_post_install_from_trusted === true);
  useEffect(() => { setRelays(asList<string>(config.relays).join('\n')); setServers(asList<string>(config.blossom).join('\n')); setAllowPostInstall(config.allow_post_install_from_trusted === true); }, [config]);
  const trustedCount = asList<Json>(config.trusted_publishers).length;
  return <section><PageHeading eyebrow="YOUR PREFERENCES" title="Preferences" description="Choose where npack discovers releases and retrieves package files." /><div className="settings-panel"><label>Discovery relays<span>One ws:// or wss:// relay per line.</span><textarea value={relays} onChange={(event) => setRelays(event.target.value)} rows={5} /></label><label>Download servers<span>Blossom servers, one URL per line.</span><textarea value={servers} onChange={(event) => setServers(event.target.value)} rows={4} /></label><label className="settings-toggle"><input type="checkbox" checked={allowPostInstall} onChange={(event) => setAllowPostInstall(event.target.checked)} disabled={trustedCount === 0} /><span><b>Always allow post-install scripts from trusted publishers</b><small>{trustedCount === 0 ? 'Trust a publisher from a package page first; this setting does nothing while your trusted list is empty.' : `Skips the post-install-script checkbox for the ${trustedCount === 1 ? 'publisher' : `${trustedCount} publishers`} you trust. Untrusted publishers still ask, and service-manager always asks.`}</small></span></label><div className="security-copy"><ShieldCheck size={18} /><span>Every release signature and artifact hash is checked by npack before installation.</span></div><button className="primary-button" onClick={() => void onSave(relays, servers, allowPostInstall)} disabled={busy}>{busy ? 'Saving…' : 'Save preferences'}</button></div></section>;
}
function Modal({ title, close, children }: { title: string; close: () => void; children: React.ReactNode }) { return <div className="modal-backdrop" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget) close(); }}><section className="modal" role="dialog" aria-modal="true" aria-label={title}><div className="modal-heading"><h2>{title}</h2><button className="icon-button" onClick={close} aria-label="Close"><X size={18} /></button></div>{children}</section></div>; }
