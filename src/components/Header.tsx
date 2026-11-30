import { useEffect, useState } from 'react';
import { Link, NavLink, useLocation, useNavigate } from 'react-router-dom';
import { Menu, Search } from 'lucide-react';

import { Brand } from '@/components/Brand';
import { LoginArea } from '@/components/auth/LoginArea';
import { ThemeToggle } from '@/components/ThemeToggle';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Sheet,
  SheetContent,
  SheetHeader,
  SheetTitle,
  SheetTrigger,
} from '@/components/ui/sheet';
import { cn } from '@/lib/utils';

const LINKS = [
  { to: '/browse', label: 'Browse' },
  { to: '/publish', label: 'Publish' },
  { to: '/about', label: 'About' },
];

function HeaderSearch({ className, autoFocus }: { className?: string; autoFocus?: boolean }) {
  const navigate = useNavigate();
  const location = useLocation();
  const current = new URLSearchParams(location.search).get('q') ?? '';
  const [value, setValue] = useState(current);

  useEffect(() => {
    if (location.pathname === '/browse') setValue(current);
  }, [current, location.pathname]);

  return (
    <form
      role="search"
      className={cn('relative', className)}
      onSubmit={(event) => {
        event.preventDefault();
        const query = value.trim();
        navigate(query ? `/browse?q=${encodeURIComponent(query)}` : '/browse');
      }}
    >
      <Search className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground" />
      <Input
        value={value}
        autoFocus={autoFocus}
        onChange={(event) => setValue(event.target.value)}
        placeholder="Search packages"
        aria-label="Search packages"
        className="h-9 rounded-full border-border/80 bg-card/60 pl-9 text-sm"
      />
    </form>
  );
}

function navClass({ isActive }: { isActive: boolean }): string {
  return cn(
    'relative py-1 text-sm transition-colors hover:text-foreground',
    isActive ? 'text-foreground' : 'text-muted-foreground',
    'after:absolute after:-bottom-0.5 after:left-0 after:h-px after:w-full after:bg-primary after:transition-opacity',
    isActive ? 'after:opacity-100' : 'after:opacity-0',
  );
}

export function Header() {
  const [open, setOpen] = useState(false);

  return (
    <header className="sticky top-0 z-40 border-b border-border/70 bg-background/80 backdrop-blur-xl">
      <div className="container flex h-16 items-center gap-3">
        <Brand />

        <nav className="ml-6 hidden items-center gap-6 md:flex" aria-label="Main">
          {LINKS.map((link) => (
            <NavLink key={link.to} to={link.to} className={navClass}>
              {link.label}
            </NavLink>
          ))}
        </nav>

        <div className="ml-auto flex items-center gap-1.5">
          <HeaderSearch className="hidden w-56 lg:block" />
          <ThemeToggle />
          <div className="hidden sm:block">
            <LoginArea className="[&_button]:rounded-full" />
          </div>

          <Sheet open={open} onOpenChange={setOpen}>
            <SheetTrigger asChild>
              <Button variant="ghost" size="icon" className="md:hidden" aria-label="Open menu">
                <Menu />
              </Button>
            </SheetTrigger>
            <SheetContent side="right" className="w-[19rem] p-5">
              <SheetHeader className="p-0">
                <SheetTitle asChild>
                  <Brand />
                </SheetTitle>
              </SheetHeader>
              <div className="mt-6 space-y-5">
                <HeaderSearch autoFocus />
                <nav className="flex flex-col gap-1" aria-label="Mobile">
                  {LINKS.map((link) => (
                    <NavLink
                      key={link.to}
                      to={link.to}
                      onClick={() => setOpen(false)}
                      className={({ isActive }) =>
                        cn(
                          'rounded-md px-3 py-2 text-sm',
                          isActive
                            ? 'bg-accent text-foreground'
                            : 'text-muted-foreground hover:bg-accent/60 hover:text-foreground',
                        )
                      }
                    >
                      {link.label}
                    </NavLink>
                  ))}
                  <Link
                    to="/trusted"
                    onClick={() => setOpen(false)}
                    className="rounded-md px-3 py-2 text-sm text-muted-foreground hover:bg-accent/60 hover:text-foreground"
                  >
                    Trusted publishers
                  </Link>
                </nav>
                <div className="sm:hidden">
                  <LoginArea className="w-full [&>div]:w-full [&_button]:w-full" />
                </div>
              </div>
            </SheetContent>
          </Sheet>
        </div>
      </div>
    </header>
  );
}
