import './host';
import './pickUp';
import '@pipeline/adopt';
import '@tokens';
import './generated/tailwind.css';
import '@pipeline/styles.css';
import '@pipeline/charts.css';
import './console-files';
import './super.css';

import { StrictMode } from 'react';
import { QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router';
import { createRoot } from 'react-dom/client';

import { ROW_READS, keepExpected } from '@pipeline/optimistic';
import { queryClient } from '@pipeline/queries';
import { router } from '@pipeline/router';
import { ASKED, SHOWN, inSidebar, limited, readConsoleUrl } from './host';
import { Sidebar } from './Sidebar';

void readConsoleUrl();
// As the console's own entry (web/src/main.tsx): an action's known result stays over reads that land before the
// console caught up, and a bulk action that ended reads its lists again.
keepExpected(queryClient);
document.addEventListener('console:bulk-ended', () => {
  for (const key of ROW_READS) void queryClient.invalidateQueries({ queryKey: key });
});

// The sidebar is one page of its own: its console links open tabs (host.ts), so its router only gives them a home.
function sidebarRouter() {
  return createRouter({
    routeTree: createRootRoute({ component: Sidebar }),
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
}

if (!inSidebar) {
  // While on screen, this tab says so, and goes to the page a sidebar link asks for (host.ts openTab).
  let taken = Date.now();
  const watch = async () => {
    if (document.visibilityState !== 'visible') return;
    await limited(() => sc.storage.set(SHOWN, { at: Date.now() }));
    const asked = await limited(() => sc.storage.get(ASKED));
    if (asked && asked.at > taken && typeof asked.path === 'string') {
      taken = asked.at;
      void router.navigate({ href: asked.path });
    }
  };
  const keepWatching = () => void watch().catch((error) => console.warn(`workbench: ${error}`));
  window.setInterval(keepWatching, 1000);
  document.addEventListener('visibilitychange', keepWatching);
  keepWatching();

  // A tab is named after the page it shows, by the page's own heading.
  router.subscribe('onRendered', () => {
    const heading = document.querySelector('main h1')?.textContent?.trim();
    void sc.setTitle(heading ? `${heading} · Pipeline` : 'Pipeline');
  });
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      {/* Typed against the checkout's own copy of the router package; the build has only one. */}
      <RouterProvider router={(inSidebar ? sidebarRouter() : router) as never} />
    </QueryClientProvider>
  </StrictMode>
);
