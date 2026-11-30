import { useSeoMeta } from '@unhead/react';
import { Link } from 'react-router-dom';
import { ArrowLeft, Compass } from 'lucide-react';

import { Button } from '@/components/ui/button';

export default function NotFound() {
  useSeoMeta({
    title: 'Not found — npack store',
    description: 'This page does not exist in the npack catalogue.',
  });

  return (
    <div className="container flex min-h-[60svh] flex-col items-center justify-center py-20 text-center">
      <div className="flex size-12 items-center justify-center rounded-xl border border-border bg-card">
        <Compass className="size-6 text-muted-foreground" />
      </div>
      <p className="mt-6 font-mono text-xs tracking-[0.2em] text-muted-foreground uppercase">
        404 · not in the catalogue
      </p>
      <h1 className="mt-2 text-3xl font-semibold tracking-tight">That page is not here</h1>
      <p className="mt-2 max-w-md text-sm leading-relaxed text-muted-foreground">
        The link may be wrong, or the package may have been revoked or never published. Signed
        metadata is the only thing the store shows.
      </p>
      <div className="mt-6 flex flex-wrap justify-center gap-2">
        <Button asChild>
          <Link to="/browse">
            <ArrowLeft />
            Browse packages
          </Link>
        </Button>
        <Button variant="outline" asChild>
          <Link to="/">Home</Link>
        </Button>
      </div>
    </div>
  );
}
