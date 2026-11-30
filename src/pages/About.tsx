import { Link } from 'react-router-dom';
import { useSeoMeta } from '@unhead/react';
import {
  ArrowRight,
  Boxes,
  Fingerprint,
  KeyRound,
  Radio,
  ScrollText,
  ShieldCheck,
  Terminal,
  TriangleAlert,
} from 'lucide-react';

import { Button } from '@/components/ui/button';
import { Chip } from '@/components/Chip';
import { NpackMark } from '@/components/Brand';
import { TerminalBlock } from '@/components/TerminalBlock';

const KINDS = [
  {
    kind: '9900',
    name: 'Release',
    body: 'Publisher-signed package metadata: name, version, os, arch, artifact hash, dependencies, capabilities and the store listing.',
    tone: 'accent' as const,
  },
  {
    kind: '1063',
    name: 'Artifact',
    body: 'A NIP-94 file event listing download URLs for the .npk, authored by the same publisher and carrying the same SHA-256.',
    tone: 'default' as const,
  },
  {
    kind: '9901',
    name: 'Revocation',
    body: 'A signed statement that a specific release must not be installed. It remains effective if relays keep the original event.',
    tone: 'destructive' as const,
  },
];

const IMPLEMENTED = [
  'Local package lifecycle: pack, inspect, install, verify, remove',
  'Nostr release events and NIP-94 artifact metadata',
  'NIP-65 relay discovery and Blossom retrieval with mirror fallback',
  'Recursive dependency resolution, conflicts and runtime capabilities',
  'Lockfiles, revocations, trusted publishers and offline replay',
  'A JSON-RPC daemon (npackd) and an egui desktop client',
  'GitHub Actions release workflow with provenance attestation',
];

const NOT_YET = [
  'The wire format is a project protocol, not a registered NIP',
  'No browser installation: this site is a read-only catalogue',
  'Richer publish-time verification and naming policy',
  'NIP-85 reputation is deliberately not an install requirement in v1',
];

export default function About() {
  useSeoMeta({
    title: 'About npack — the package manager on Nostr',
    description:
      'How npack works: publisher-signed release events, content-addressed artifacts, local verification, dependency resolution, and a catalogue you can trust by key.',
  });

  return (
    <div className="container py-10">
      <div className="max-w-3xl">
        <Chip tone="accent" className="font-mono">
          protocol v1 · early prototype
        </Chip>
        <h1 className="mt-4 text-4xl font-semibold tracking-tight">
          A package manager where the publisher is the identity.
        </h1>
        <p className="mt-4 text-[15px] leading-relaxed text-muted-foreground">
          npack distributes software over Nostr and content-addressed storage. It does not need
          APT, RPM or a native package database, and it does not ask you to trust whoever runs an
          index. A release is a signed event; an artifact is bytes whose hash that event names.
        </p>
        <div className="mt-6 flex flex-wrap gap-2">
          <Button asChild>
            <Link to="/browse">
              <Boxes />
              Browse the catalogue
            </Link>
          </Button>
          <Button variant="outline" asChild>
            <Link to="/publish">
              <Terminal />
              Publishing guide
            </Link>
          </Button>
        </div>
      </div>

      <div className="mt-14 grid gap-10 lg:grid-cols-[minmax(0,1fr)_20rem] lg:items-start">
        <div className="space-y-12">
          <section>
            <h2 className="text-xl font-semibold tracking-tight">Why another package manager?</h2>
            <div className="mt-4 space-y-3 text-sm leading-relaxed text-muted-foreground">
              <p>
                Native packaging solves installation well, but distribution is tied to
                repositories run by someone. A repository can disappear, be blocked, or serve
                different bytes to different people. The identity of the publisher is usually
                implied by the repository, not proven by the artifact.
              </p>
              <p>
                npack separates the two. The publisher signs the release metadata with a Nostr
                key. The artifact is fetched from wherever it is available — a Blossom server, a
                release asset, a mirror — and accepted only if its SHA-256 matches the signed
                value. Relays are transport for metadata; Blossom is transport for bytes.
              </p>
              <p>
                Package identity is <span className="font-mono text-xs">publisher/name/version</span>
                . Names are not globally owned, so two people can publish different software
                under the same name without either being able to impersonate the other.
              </p>
            </div>
          </section>

          <section>
            <h2 className="text-xl font-semibold tracking-tight">The path of a release</h2>
            <div className="mt-4 grid gap-2 sm:grid-cols-3">
              {[
                { icon: KeyRound, title: 'Publisher', body: 'Signs kind:9900 and kind:1063, uploads the .npk' },
                { icon: Radio, title: 'Transport', body: 'Relays store events; Blossom stores bytes by hash' },
                { icon: ShieldCheck, title: 'Client', body: 'Verifies signatures and SHA-256, resolves, installs' },
              ].map((step) => {
                const Icon = step.icon;
                return (
                  <div
                    key={step.title}
                    className="rounded-lg border border-border/80 bg-card/50 p-4"
                  >
                    <Icon className="size-4 text-primary" />
                    <h3 className="mt-2.5 text-sm font-medium">{step.title}</h3>
                    <p className="mt-1 text-xs leading-relaxed text-muted-foreground">
                      {step.body}
                    </p>
                  </div>
                );
              })}
            </div>
            <TerminalBlock
              className="mt-4"
              label="relay-backed flow"
              code={
                'npack pack ./myapp --output ./myapp-1.0.0.npk\nnpack publish ./myapp.manifest.json \\\n  --relay wss://relay.example --server https://blossom.example\n\nnpack search myapp --refresh\nnpack install <publisher>/myapp --user'
              }
            />
          </section>

          <section id="events">
            <h2 className="text-xl font-semibold tracking-tight">Events are the database</h2>
            <p className="mt-3 text-sm leading-relaxed text-muted-foreground">
              The store reads ordinary Nostr events; relays need no special package support.
              Unknown tags are ignored for forward compatibility.
            </p>
            <div className="mt-4 space-y-2">
              {KINDS.map((event) => (
                <div
                  key={event.kind}
                  className="flex flex-col gap-1 rounded-lg border border-border/80 bg-card/50 p-4 sm:flex-row sm:gap-5"
                >
                  <div className="flex shrink-0 items-baseline gap-2 sm:w-40">
                    <Chip tone={event.tone} className="font-mono">
                      kind:{event.kind}
                    </Chip>
                    <span className="text-sm font-medium">{event.name}</span>
                  </div>
                  <p className="text-sm leading-relaxed text-muted-foreground">{event.body}</p>
                </div>
              ))}
            </div>
            <p className="mt-3 text-xs leading-relaxed text-muted-foreground">
              A release carries a required <span className="font-mono">v=1</span> tag. Trust
              lists, relay choice and curator policy are client decisions, never fields in the
              protocol.
            </p>
          </section>

          <section id="security">
            <h2 className="text-xl font-semibold tracking-tight">Security model</h2>
            <ul className="mt-4 space-y-2.5 text-sm leading-relaxed text-muted-foreground">
              {[
                'Release events are publisher-signed; artifact metadata uses signed NIP-94 events.',
                'Artifact bytes are accepted only when their SHA-256 matches the release.',
                'Revocations are signed and remain effective if relays retain the original release.',
                'Dependencies and runtime capabilities are declared in signed metadata and resolved before install.',
                'Post-install actions are declarative and capability-gated; services are installed but not started automatically.',
                'A mirror, relay or proxy is never trusted with the decision to install.',
              ].map((line) => (
                <li key={line} className="flex gap-2.5">
                  <ShieldCheck className="mt-0.5 size-4 shrink-0 text-trusted" />
                  <span>{line}</span>
                </li>
              ))}
            </ul>
            <div className="mt-5 flex items-start gap-2.5 rounded-lg border border-attention/25 bg-attention/10 p-4 text-sm leading-relaxed">
              <TriangleAlert className="mt-0.5 size-4 shrink-0 text-attention" />
              <p className="text-muted-foreground">
                Signatures prove <em>who</em> published <em>which bytes</em>. They do not prove
                the software is safe or bug-free. Trust is still a decision you make, by key.
                This store never installs or executes anything.
              </p>
            </div>
          </section>

          <section id="status">
            <h2 className="text-xl font-semibold tracking-tight">Project status</h2>
            <p className="mt-3 text-sm leading-relaxed text-muted-foreground">
              npack is an early working prototype. The package lifecycle, release events,
              artifact metadata, discovery, dependency resolution, lockfiles, revocations,
              offline replay and the release workflow are implemented. The wire format is a
              project protocol and is not yet a registered NIP.
            </p>
            <div className="mt-4 grid gap-2 sm:grid-cols-2">
              <div className="rounded-lg border border-border/80 bg-card/50 p-4">
                <h3 className="flex items-center gap-2 text-sm font-medium">
                  <ScrollText className="size-4 text-trusted" />
                  Implemented
                </h3>
                <ul className="mt-2 space-y-1.5 text-xs leading-relaxed text-muted-foreground">
                  {IMPLEMENTED.map((line) => (
                    <li key={line}>· {line}</li>
                  ))}
                </ul>
              </div>
              <div className="rounded-lg border border-border/80 bg-card/50 p-4">
                <h3 className="flex items-center gap-2 text-sm font-medium">
                  <TriangleAlert className="size-4 text-attention" />
                  Not yet
                </h3>
                <ul className="mt-2 space-y-1.5 text-xs leading-relaxed text-muted-foreground">
                  {NOT_YET.map((line) => (
                    <li key={line}>· {line}</li>
                  ))}
                </ul>
              </div>
            </div>
            <p className="mt-3 text-xs leading-relaxed text-muted-foreground">
              This store is v1 of the online catalogue: search, filtering and package pages. It
              deliberately has no install button; installation stays in the CLI and desktop app,
              where the store's own assumptions cannot be mistaken for the client's.
            </p>
          </section>

          <section>
            <h2 className="text-xl font-semibold tracking-tight">About this site</h2>
            <p className="mt-3 text-sm leading-relaxed text-muted-foreground">
              This is an nsite-compatible static app: HTML, JavaScript and assets, with no
              server-side component. It reads signed events from the relays your browser is
              configured to use and keeps a local copy for fast loads. Signing in with Nostr
              personalises that view — it does not hand the store your key.
            </p>
            <p className="mt-3 text-sm leading-relaxed text-muted-foreground">
              The sample catalogue is demo data, clearly labelled, for reviewing the interface;
              never treat it as published software.
            </p>
            <div className="mt-5 flex flex-wrap items-center gap-3">
              <a
                href="https://shakespeare.diy/clone?url=nostr%3A%2F%2Fnpub1khf5amw8mrupe649a5mhkk3d2d8wjj06urz6kwawpftk4f68tjlstdmd3q%2Frelay.ngit.dev%2Fnpack"
                target="_blank"
                rel="noreferrer noopener"
              >
                <img
                  src="https://shakespeare.diy/badge.svg"
                  alt="Edit with Shakespeare"
                  className="h-auto"
                />
              </a>
              <span className="font-mono text-[11px] text-muted-foreground">
                relay.ngit.dev/npack · MIT
              </span>
            </div>
          </section>

          <section>
            <h2 className="text-xl font-semibold tracking-tight">Keep going</h2>
            <div className="mt-4 grid gap-2 sm:grid-cols-2">
              <Link
                to="/publish"
                className="group rounded-lg border border-border/80 bg-card/50 p-4 transition-colors hover:border-primary/30 hover:bg-card"
              >
                <span className="flex items-center justify-between">
                  <span className="text-sm font-medium">Publish a release</span>
                  <ArrowRight className="size-4 text-muted-foreground group-hover:text-foreground" />
                </span>
                <span className="mt-1 block text-xs leading-relaxed text-muted-foreground">
                  Package, sign, publish, and see it appear.
                </span>
              </Link>
              <Link
                to="/trusted"
                className="group rounded-lg border border-border/80 bg-card/50 p-4 transition-colors hover:border-primary/30 hover:bg-card"
              >
                <span className="flex items-center justify-between">
                  <span className="text-sm font-medium">Trusted publishers</span>
                  <ArrowRight className="size-4 text-muted-foreground group-hover:text-foreground" />
                </span>
                <span className="mt-1 block text-xs leading-relaxed text-muted-foreground">
                  See whose keys you have chosen to follow.
                </span>
              </Link>
            </div>
          </section>
        </div>

        <aside className="space-y-4 lg:sticky lg:top-24">
          <div className="rounded-xl border border-border/80 bg-card/60 p-5">
            <NpackMark className="size-8" />
            <h2 className="mt-3 font-medium tracking-tight">npack</h2>
            <p className="mt-1 text-xs leading-relaxed text-muted-foreground">
              Nostr-native package manager. CLI, background daemon and a small reference desktop
              app.
            </p>
            <dl className="mt-4 space-y-2 text-xs">
              <div className="flex justify-between gap-3">
                <dt className="text-muted-foreground">Identity</dt>
                <dd className="font-mono">publisher/name</dd>
              </div>
              <div className="flex justify-between gap-3">
                <dt className="text-muted-foreground">Artifact</dt>
                <dd className="font-mono">.npk</dd>
              </div>
              <div className="flex justify-between gap-3">
                <dt className="text-muted-foreground">Hash</dt>
                <dd className="font-mono">SHA-256</dd>
              </div>
              <div className="flex justify-between gap-3">
                <dt className="text-muted-foreground">Protocol</dt>
                <dd className="font-mono">v1</dd>
              </div>
              <div className="flex justify-between gap-3">
                <dt className="text-muted-foreground">License</dt>
                <dd className="font-mono">MIT</dd>
              </div>
            </dl>
          </div>

          <div className="rounded-xl border border-border/80 bg-card/60 p-4">
            <h2 className="flex items-center gap-1.5 text-xs font-medium tracking-[0.12em] text-muted-foreground uppercase">
              <Fingerprint className="size-3.5" />
              Core rules
            </h2>
            <ul className="mt-3 space-y-2 text-xs leading-relaxed text-muted-foreground">
              <li>Never trust a mirror URL without the signed SHA-256.</li>
              <li>Verify signatures before interpreting metadata.</li>
              <li>Refuse a revoked release even if it still exists.</li>
              <li>Reject metadata-only kinds at install time.</li>
            </ul>
          </div>
        </aside>
      </div>
    </div>
  );
}
