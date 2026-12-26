import type { AnchorHTMLAttributes } from 'react';

// The console's router moves between its pages in place. Here every page link opens the console in the browser (host.ts
// sends any link there), so a link is only a link.
export function PageLink(props: AnchorHTMLAttributes<HTMLAnchorElement> & { href: string }) {
  return <a {...props} />;
}
