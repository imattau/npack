import { Link } from 'react-router-dom';
import { useSeoMeta } from '@unhead/react';
import {
  ArrowRight,
  Boxes,
  CheckCircle2,
  KeyRound,
  PackagePlus,
  Radio,
  ShieldAlert,
} from 'lucide-react';

import { Button } from '@/components/ui/button';
import { Chip } from '@/components/Chip';
import { CopyButton } from '@/components/CopyButton';
import { TerminalBlock } from '@/components/TerminalBlock';
import { LoginArea } from '@/components/auth/LoginArea';
import { useCatalogue } from '@/hooks/useCatalogue';
import { useLoggedInAccounts } from '@/hooks/useLoggedInAccounts';
import { npubFor } from '@/lib/npub';

const MANIFEST_EXAMPLE = `{
  "publisher": "<your npub>",
  "name": "myapp",
  "version": "0.1.0",
  "artifact": "myapp-0.1.0.npk",
  "sha256": "",
  "app": {
    "summary": "A short, one-line description",
    "description": "What it does, in a few paragraphs.\\n\\nBlank lines are kept.",
    "homepage": "https://example.com/myapp",
    "license": "MIT",
    "categories": ["Utility", "Development"],
    "icon": "share/icons/myapp.png",
    "screenshots": ["https://example.com/myapp/shot.png"],
    "release_notes": "What changed in this version.",
    "support_url": "https://example.com/myapp/help"
  }
}`;

const LISTING_TAGS = [
  { tag: 'summary', detail: 'One line under the package name (140 characters).' },
  { tag: 'description', detail: 'The About section, newlines preserved (4000 characters).' },
  { tag: 'category', detail: 'Repeatable, up to 8. Drives the catalogue sidebar and filters.' },
  { tag: 'icon', detail: 'A PNG or SVG from the package, uploaded to Blossom with its hash.' },
  { tag: 'screenshot', detail: 'Repeatable, up to 6 public image URLs.' },
  { tag: 'license', detail: 'An SPDX-style expression.' },
  { tag: 'release-notes', detail: 'The What’s new block, up to 2000 characters.' },
  { tag: 'homepage / support', detail: 'Links the store shows but never fetches for you.' },
  { tag: 'download-size / installed-size', detail: 'Measured by npack publish, not written by hand.' },
];

export default function Publish() {
  useSeoMeta({
    title: 'Publish a release — npack store',
    description:
      'Package and publish software to the npack catalogue: sign a release event, upload the artifact to Blossom, and appear in the store.',
  });

  const { currentUser } = useLoggedInAccounts();
  const { relays } = useCatalogue();
  const publisher = currentUser ? npubFor(currentUser.pubkey) : '<your npub>';

  const relayFlags = relays.length
    ? relays.map((relay) => `--relay ${relay}`).join(' \\\n  ')
    : '--relay wss://relay.example';

  return (
    <div className="container py-10">
      <div className="max-w-3xl">
        <p className="font-mono text-[11px] tracking-[0.16em] text-muted-foreground uppercase">
          For publishers
        </p>
        <h1 className="mt-2 text-3xl font-semibold tracking-tight sm:text-4xl">
          Publishing is signing, not uploading
        </h1>
        <p className="mt-3 text-[15px] leading-relaxed text-muted-foreground">
          Anyone can list software here. You keep the artifact and the signing key; relays carry
          a signed release event and Blossom carries the bytes. This page only collects the
          commands — it never sees your secret key and cannot publish on your behalf.
        </p>
      </div>

      <div className="mt-8 grid gap-8 lg:grid-cols-[minmax(0,1fr)_21rem] lg:items-start">
        <div className="space-y-8">
          <section className="rounded-xl border border-border/80 bg-card/50 p-5 sm:p-6">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2.5">
                <span className="flex size-7 items-center justify-center rounded-full border border-border bg-muted font-mono text-[11px]">
                  01
                </span>
                <h2 className="font-medium tracking-tight">Create the package</h2>
              </div>
              <Chip tone="muted" className="font-mono">
                npack init
              </Chip>
            </div>
            <p className="mt-3 text-sm leading-relaxed text-muted-foreground">
              Start with a scaffold. It records the publisher key, the package name, the version
              and the host OS and architecture. Add your files beneath the directory.
            </p>
            <TerminalBlock
              className="mt-4"
              label="terminal"
              code={`npack init ./myapp --name myapp --version 0.1.0 --publisher ${publisher}`}
            />
            <p className="mt-3 text-xs leading-relaxed text-muted-foreground">
              Targeting another machine? Add <span className="font-mono">--os</span> and{' '}
              <span className="font-mono">--arch</span>, and publish one artifact per platform.
            </p>
          </section>

          <section className="rounded-xl border border-border/80 bg-card/50 p-5 sm:p-6">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2.5">
                <span className="flex size-7 items-center justify-center rounded-full border border-border bg-muted font-mono text-[11px]">
                  02
                </span>
                <h2 className="font-medium tracking-tight">Describe it for the store</h2>
              </div>
              <Chip tone="muted" className="font-mono">
                .npack/manifest.json
              </Chip>
            </div>
            <p className="mt-3 text-sm leading-relaxed text-muted-foreground">
              The optional <span className="font-mono">app</span> object becomes the store
              listing. Edit it before packing; <span className="font-mono">icon</span> is a path
              inside the package, not a URL.
            </p>
            <TerminalBlock className="mt-4" label="manifest.json" code={MANIFEST_EXAMPLE} />
            <div className="mt-4 overflow-hidden rounded-lg border border-border/70">
              <table className="w-full text-left text-xs">
                <thead>
                  <tr className="border-b border-border/70 bg-muted/40 text-[10px] tracking-[0.08em] text-muted-foreground uppercase">
                    <th className="px-3 py-2 font-medium">Tag</th>
                    <th className="px-3 py-2 font-medium">Where it appears</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border/60">
                  {LISTING_TAGS.map((row) => (
                    <tr key={row.tag}>
                      <td className="px-3 py-2 font-mono text-[11px] whitespace-nowrap">
                        {row.tag}
                      </td>
                      <td className="px-3 py-2 text-muted-foreground">{row.detail}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <p className="mt-3 text-xs leading-relaxed text-muted-foreground">
              A release with no summary or categories still works, but it is much harder to find
              and the store cannot describe it well.
            </p>
          </section>

          <section className="rounded-xl border border-border/80 bg-card/50 p-5 sm:p-6">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2.5">
                <span className="flex size-7 items-center justify-center rounded-full border border-border bg-muted font-mono text-[11px]">
                  03
                </span>
                <h2 className="font-medium tracking-tight">Pack, inspect, and publish</h2>
              </div>
              <Chip tone="muted" className="font-mono">
                npack pack → publish
              </Chip>
            </div>
            <p className="mt-3 text-sm leading-relaxed text-muted-foreground">
              An <span className="font-mono">.npk</span> is a deterministic tar archive
              compressed with zstd. Packing runs static path checks; nothing inside the package
              is executed.
            </p>
            <TerminalBlock
              className="mt-4"
              label="terminal"
              code={`npack pack ./myapp --output ./myapp-0.1.0.npk
npack inspect ./myapp-0.1.0.npk
npack manifest ./myapp-0.1.0.npk --output ./myapp.manifest.json`}
            />
            <p className="mt-4 text-sm leading-relaxed text-muted-foreground">
              Register a dedicated publisher key once, then upload the artifact and sign both
              events. Every configured relay gets the release and artifact events.
            </p>
            <TerminalBlock
              className="mt-4"
              label="terminal"
              code={`npack register
npack publish ./myapp.manifest.json \\\n  ${relayFlags} \\\n  --server https://blossom.example`}
            />
            <div className="mt-4 flex items-start gap-2 rounded-lg border border-attention/25 bg-attention/10 p-3 text-xs leading-relaxed">
              <ShieldAlert className="mt-0.5 size-4 shrink-0 text-attention" />
              <p className="text-muted-foreground">
                Use a dedicated release key, not your primary social identity — especially in
                CI. The npack release workflow expects a protected{' '}
                <span className="font-mono text-foreground/80">NOSTR_SECRET_KEY</span> and a
                dedicated <span className="font-mono text-foreground/80">npack register</span>{' '}
                keyring entry.
              </p>
            </div>
          </section>

          <section className="rounded-xl border border-border/80 bg-card/50 p-5 sm:p-6">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2.5">
                <span className="flex size-7 items-center justify-center rounded-full border border-border bg-muted font-mono text-[11px]">
                  04
                </span>
                <h2 className="font-medium tracking-tight">Check it in the catalogue</h2>
              </div>
              <Chip tone="muted" className="font-mono">
                npack search
              </Chip>
            </div>
            <p className="mt-3 text-sm leading-relaxed text-muted-foreground">
              A release is discoverable as soon as a relay stores it. The store refreshes in the
              background, or you can press Refresh on the browse page. To check from a terminal:
            </p>
            <TerminalBlock
              className="mt-4"
              label="terminal"
              wrap
              code={`npack search myapp --refresh ${relayFlags.replace(/ \\\n  /g, ' ')}`}
            />
            <div className="mt-4 flex flex-wrap gap-2">
              <Button size="sm" asChild>
                <Link to="/browse">
                  <Radio />
                  Open the catalogue
                </Link>
              </Button>
              <Button size="sm" variant="outline" asChild>
                <Link to="/about#events">
                  <Boxes />
                  Event format
                </Link>
              </Button>
            </div>
          </section>
        </div>

        <aside className="space-y-4 lg:sticky lg:top-24">
          <div className="rounded-xl border border-border/80 bg-card/60 p-4">
            <h2 className="flex items-center gap-1.5 text-xs font-medium tracking-[0.12em] text-muted-foreground uppercase">
              <KeyRound className="size-3.5" />
              Your publisher key
            </h2>
            {currentUser ? (
              <>
                <p className="mt-3 text-xs leading-relaxed text-muted-foreground">
                  The commands above are stamped with your signed-in npub. Signing happens
                  locally, in your terminal or keyring.
                </p>
                <div className="mt-3 rounded-md border border-border/70 bg-muted/30 p-2">
                  <div className="font-mono text-[10.5px] break-all">{publisher}</div>
                  <CopyButton
                    value={publisher}
                    label="Copy npub"
                    variant="ghost"
                    size="xs"
                    className="mt-1 px-0"
                  />
                </div>
                <Button className="mt-3 w-full" variant="outline" size="sm" asChild>
                  <Link to={`/publisher/${publisher}`}>
                    View your publisher page
                    <ArrowRight />
                  </Link>
                </Button>
              </>
            ) : (
              <>
                <p className="mt-3 text-xs leading-relaxed text-muted-foreground">
                  Sign in with Nostr to fill the publisher key into the commands and see your
                  publisher page. You can publish without signing in here — the store is only a
                  reader.
                </p>
                <div className="mt-3">
                  <LoginArea className="w-full [&>div]:w-full [&_button]:w-full" />
                </div>
              </>
            )}
          </div>

          <div className="rounded-xl border border-border/80 bg-card/60 p-4">
            <h2 className="flex items-center gap-1.5 text-xs font-medium tracking-[0.12em] text-muted-foreground uppercase">
              <PackagePlus className="size-3.5" />
              Where the store reads
            </h2>
            <p className="mt-2 text-xs leading-relaxed text-muted-foreground">
              Publish to at least one relay this catalogue reads. Signed in, that is your NIP-65
              read list; otherwise npack's public defaults.
            </p>
            <ul className="mt-3 space-y-1">
              {relays.map((relay) => (
                <li
                  key={relay}
                  className="flex items-center gap-1.5 font-mono text-[10.5px] text-muted-foreground"
                >
                  <span className="size-1 rounded-full bg-trusted" aria-hidden="true" />
                  <span className="truncate">{relay}</span>
                </li>
              ))}
              {relays.length === 0 && (
                <li className="text-xs text-muted-foreground">No read relays configured.</li>
              )}
            </ul>
          </div>

          <div className="rounded-xl border border-border/70 bg-card/30 p-4 text-xs leading-relaxed text-muted-foreground">
            <p className="flex items-center gap-1.5 font-medium text-foreground/80">
              <CheckCircle2 className="size-3.5 text-trusted" />
              What a store entry is not
            </p>
            <p className="mt-2">
              A listing is not a vetting decision. Anyone can publish; trust is your local list
              of keys, and npack still verifies signatures and hashes on install.
            </p>
          </div>
        </aside>
      </div>
    </div>
  );
}
