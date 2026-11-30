import { Outlet } from 'react-router-dom';

import { Footer } from '@/components/Footer';
import { Header } from '@/components/Header';
import { DemoBanner } from '@/components/DemoBanner';
import { DemoParamSync } from '@/components/DemoParamSync';
import { PublisherNamesProvider } from '@/components/PublisherNamesProvider';

export function AppShell() {
  return (
    <div className="flex min-h-svh flex-col">
      <DemoParamSync />
      <Header />
      <DemoBanner />
      <main className="flex-1">
        <PublisherNamesProvider>
          <Outlet />
        </PublisherNamesProvider>
      </main>
      <Footer />
    </div>
  );
}
