import { BrowserRouter, Route, Routes } from "react-router-dom";
import { ScrollToTop } from "./components/ScrollToTop";
import { AppShell } from "./components/AppShell";

import Index from "./pages/Index";
import Browse from "./pages/Browse";
import PackagePage from "./pages/Package";
import PublisherPage from "./pages/Publisher";
import Publish from "./pages/Publish";
import About from "./pages/About";
import Trusted from "./pages/Trusted";
import { NIP19Page } from "./pages/NIP19Page";
import NotFound from "./pages/NotFound";

export function AppRouter() {
  return (
    <BrowserRouter>
      <ScrollToTop />
      <Routes>
        <Route element={<AppShell />}>
          <Route path="/" element={<Index />} />
          <Route path="/browse" element={<Browse />} />
          <Route path="/package/:publisher/:name" element={<PackagePage />} />
          <Route path="/publisher/:npub" element={<PublisherPage />} />
          <Route path="/publish" element={<Publish />} />
          <Route path="/about" element={<About />} />
          <Route path="/trusted" element={<Trusted />} />
          {/* NIP-19 route for npub1, note1, naddr1, nevent1, nprofile1 */}
          <Route path="/:nip19" element={<NIP19Page />} />
          <Route path="*" element={<NotFound />} />
        </Route>
      </Routes>
    </BrowserRouter>
  );
}
export default AppRouter;
