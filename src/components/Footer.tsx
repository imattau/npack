import { Link } from 'react-router-dom';
import { ExternalLink } from 'lucide-react';

import { Brand } from '@/components/Brand';

export function Footer() {
  return (
    <footer className="mt-24 border-t border-border/70">
      <div className="container grid gap-10 py-12 sm:grid-cols-2 lg:grid-cols-4">
        <div className="space-y-3">
          <Brand showBadge={false} />
          <p className="max-w-xs text-sm leading-relaxed text-muted-foreground">
            An online catalogue of software published on Nostr and installable with{' '}
            <span className="font-mono text-xs">npack</span>. Releases are signed; artifacts are
            content-addressed.
          </p>
          <p className="font-mono text-[11px] text-muted-foreground/70">
            protocol v1 · catalogue preview
          </p>
        </div>

        <div>
          <h2 className="mb-3 text-xs font-medium tracking-[0.14em] text-muted-foreground uppercase">
            Store
          </h2>
          <ul className="space-y-2 text-sm">
            <li>
              <Link to="/browse" className="text-muted-foreground hover:text-foreground">
                Browse packages
              </Link>
            </li>
            <li>
              <Link to="/publish" className="text-muted-foreground hover:text-foreground">
                Publish a release
              </Link>
            </li>
            <li>
              <Link to="/trusted" className="text-muted-foreground hover:text-foreground">
                Trusted publishers
              </Link>
            </li>
            <li>
              <Link to="/about" className="text-muted-foreground hover:text-foreground">
                About npack
              </Link>
            </li>
          </ul>
        </div>

        <div>
          <h2 className="mb-3 text-xs font-medium tracking-[0.14em] text-muted-foreground uppercase">
            Protocol
          </h2>
          <ul className="space-y-2 text-sm">
            <li>
              <Link to="/about#events" className="text-muted-foreground hover:text-foreground">
                Event kinds
              </Link>
            </li>
            <li>
              <Link to="/about#security" className="text-muted-foreground hover:text-foreground">
                Security model
              </Link>
            </li>
            <li>
              <Link to="/about#status" className="text-muted-foreground hover:text-foreground">
                Project status
              </Link>
            </li>
            <li>
              <span className="text-muted-foreground/70">
                Not yet a registered NIP
              </span>
            </li>
          </ul>
        </div>

        <div>
          <h2 className="mb-3 text-xs font-medium tracking-[0.14em] text-muted-foreground uppercase">
            Elsewhere
          </h2>
          <ul className="space-y-2 text-sm">
            <li>
              <a
                href="https://shakespeare.diy"
                target="_blank"
                rel="noreferrer"
                className="inline-flex items-center gap-1.5 text-muted-foreground hover:text-foreground"
              >
                Vibed with Shakespeare
                <ExternalLink className="size-3" />
              </a>
            </li>
            <li>
              <a
                href="https://shakespeare.diy/clone?url=nostr%3A%2F%2Fnpub1khf5amw8mrupe649a5mhkk3d2d8wjj06urz6kwawpftk4f68tjlstdmd3q%2Frelay.ngit.dev%2Fnpack"
                target="_blank"
                rel="noreferrer"
                className="inline-flex items-center gap-1.5 text-muted-foreground hover:text-foreground"
              >
                Edit with Shakespeare
                <ExternalLink className="size-3" />
              </a>
            </li>
            <li className="pt-1 font-mono text-[11px] leading-relaxed text-muted-foreground/60">
              relay.ngit.dev/npack
              <br />
              MIT licensed
            </li>
          </ul>
        </div>
      </div>

      <div className="border-t border-border/60">
        <div className="container flex flex-col gap-3 py-5 text-xs text-muted-foreground sm:flex-row sm:items-center sm:justify-between">
          <p>
            This is a read-only catalogue. Installing happens in a terminal with{' '}
            <span className="font-mono">npack</span>; nothing on this page runs package code.
          </p>
          <p className="shrink-0 font-mono text-[11px]">signed metadata · verified hashes</p>
        </div>
      </div>
    </footer>
  );
}
