import { useVerifiedIcon } from '@/hooks/useVerifiedIcon';
import type { ListingIcon } from '@/lib/npack/types';
import { hueFor, initialsFor } from '@/lib/format';
import { cn } from '@/lib/utils';

const SIZES = {
  sm: { box: 'size-9 rounded-md text-[11px]', radius: 'rounded-md' },
  md: { box: 'size-12 rounded-lg text-sm', radius: 'rounded-lg' },
  lg: { box: 'size-16 rounded-xl text-lg sm:size-20', radius: 'rounded-xl' },
} as const;

export function PackageIcon({
  name,
  icon,
  size = 'md',
  className,
}: {
  name: string;
  icon?: ListingIcon;
  size?: keyof typeof SIZES;
  className?: string;
}) {
  const verified = useVerifiedIcon(icon);
  const sizes = SIZES[size];

  if (verified.status === 'ready' && verified.url) {
    return (
      <img
        src={verified.url}
        alt=""
        draggable={false}
        className={cn(
          'shrink-0 border border-border/60 bg-card object-contain',
          sizes.box,
          className,
        )}
      />
    );
  }

  // Keep the fallback tiles in the palette's cool range so a catalogue of
  // icon-less packages still reads as one design.
  const hue = 190 + (hueFor(name) % 120);

  return (
    <div
      aria-hidden="true"
      title={verified.status === 'error' ? verified.error : undefined}
      className={cn(
        'flex shrink-0 items-center justify-center border border-white/5 font-mono font-semibold tracking-tight',
        sizes.box,
        className,
      )}
      style={{
        background: `linear-gradient(145deg, hsl(${hue} 26% 22%), hsl(${(hue + 30) % 360} 32% 12%))`,
        color: `hsl(${hue} 80% 82%)`,
      }}
    >
      {initialsFor(name)}
    </div>
  );
}
