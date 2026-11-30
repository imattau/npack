import { useRef, useState } from 'react';
import { Check, Copy } from 'lucide-react';

import { Button } from '@/components/ui/button';
import { toast } from '@/hooks/useToast';
import { copyToClipboard } from '@/lib/clipboard';
import { cn } from '@/lib/utils';

interface CopyButtonProps {
  value: string;
  label?: string;
  iconOnly?: boolean;
  size?: 'xs' | 'sm' | 'icon-xs' | 'icon-sm';
  variant?: 'ghost' | 'outline' | 'secondary';
  className?: string;
  toastTitle?: string;
}

export function CopyButton({
  value,
  label = 'Copy',
  iconOnly = false,
  size = 'sm',
  variant = 'ghost',
  className,
  toastTitle = 'Copied to clipboard',
}: CopyButtonProps) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const handleCopy = async () => {
    const ok = await copyToClipboard(value);
    if (!ok) {
      toast({ title: 'Could not copy that', variant: 'destructive' });
      return;
    }
    setCopied(true);
    toast({ title: toastTitle });
    if (timer.current) clearTimeout(timer.current);
    timer.current = setTimeout(() => setCopied(false), 1600);
  };

  return (
    <Button
      type="button"
      variant={variant}
      size={size}
      onClick={handleCopy}
      className={cn(iconOnly && 'px-0', className)}
      aria-label={label}
    >
      {copied ? <Check className="text-trusted" /> : <Copy />}
      {!iconOnly && <span>{copied ? 'Copied' : label}</span>}
    </Button>
  );
}
