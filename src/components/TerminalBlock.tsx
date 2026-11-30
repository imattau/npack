import type { ReactNode } from 'react';

import { CopyButton } from '@/components/CopyButton';
import { cn } from '@/lib/utils';

interface TerminalBlockProps {
  children?: ReactNode;
  code?: string;
  label?: string;
  className?: string;
  /** Hide the copy affordance for examples that must not be run verbatim. */
  copyable?: boolean;
  /** Wrap long commands instead of scrolling them horizontally. */
  wrap?: boolean;
}

export function TerminalBlock({
  children,
  code,
  label = 'terminal',
  className,
  copyable = true,
  wrap = false,
}: TerminalBlockProps) {
  const value = code ?? (typeof children === 'string' ? children : '');

  return (
    <div className={cn('overflow-hidden rounded-lg border border-border/80 bg-card/80', className)}>
      <div className="flex items-center gap-2 border-b border-border/60 bg-muted/40 px-3 py-1.5">
        <span className="flex gap-1" aria-hidden="true">
          <span className="size-1.5 rounded-full bg-border" />
          <span className="size-1.5 rounded-full bg-border" />
          <span className="size-1.5 rounded-full bg-border" />
        </span>
        <span className="font-mono text-[10px] tracking-[0.14em] text-muted-foreground uppercase">
          {label}
        </span>
        {copyable && value && (
          <CopyButton
            value={value}
            iconOnly
            size="icon-xs"
            variant="ghost"
            className="ml-auto text-muted-foreground"
          />
        )}
      </div>
      <pre
        className={cn(
          'px-3.5 py-3 font-mono text-[12.5px] leading-relaxed text-foreground/90',
          wrap ? 'break-all whitespace-pre-wrap' : 'overflow-x-auto',
        )}
      >
        {children ?? code}
      </pre>
    </div>
  );
}
