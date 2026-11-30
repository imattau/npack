import type { ReactNode } from 'react';

import { cn } from '@/lib/utils';

type Tone = 'default' | 'accent' | 'muted' | 'attention' | 'destructive' | 'trusted';

const TONES: Record<Tone, string> = {
  default: 'border-border bg-secondary/60 text-secondary-foreground',
  accent: 'border-primary/30 bg-primary/10 text-primary',
  muted: 'border-border/70 bg-transparent text-muted-foreground',
  attention: 'border-attention/30 bg-attention/10 text-attention',
  destructive: 'border-destructive/30 bg-destructive/10 text-destructive',
  trusted: 'border-trusted/30 bg-trusted/10 text-trusted',
};

export function Chip({
  children,
  tone = 'default',
  className,
  title,
}: {
  children: ReactNode;
  tone?: Tone;
  className?: string;
  title?: string;
}) {
  return (
    <span
      title={title}
      className={cn(
        'inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] leading-5 font-medium whitespace-nowrap',
        TONES[tone],
        className,
      )}
    >
      {children}
    </span>
  );
}
