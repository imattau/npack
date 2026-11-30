import { Link } from 'react-router-dom';

import { cn } from '@/lib/utils';

/** The npack parcel mark: an isometric box, as used by the desktop app. */
export function NpackMark({ className }: { className?: string }) {
  return (
    <svg
      viewBox="0 0 128 128"
      aria-hidden="true"
      className={cn('size-6 text-primary', className)}
    >
      <polygon points="64,10 110,36 64,62 18,36" fill="currentColor" opacity="0.95" />
      <polygon points="18,36 64,62 64,118 18,92" fill="currentColor" opacity="0.6" />
      <polygon points="110,36 64,62 64,118 110,92" fill="currentColor" opacity="0.36" />
      <polygon points="64,62 75,56 75,99 64,105" fill="currentColor" opacity="0.9" />
    </svg>
  );
}

export function Brand({ className, showBadge = true }: { className?: string; showBadge?: boolean }) {
  return (
    <Link
      to="/"
      className={cn('group inline-flex items-center gap-2.5 rounded-md', className)}
      aria-label="npack store home"
    >
      <NpackMark className="size-6 transition-transform group-hover:-translate-y-0.5" />
      <span className="text-[17px] font-semibold tracking-tight">
        npack
        {showBadge && (
          <span className="ml-1.5 align-middle font-mono text-[10px] font-medium uppercase tracking-[0.18em] text-muted-foreground">
            store
          </span>
        )}
      </span>
    </Link>
  );
}
