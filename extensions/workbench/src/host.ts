// What the console's web app expects from its own site, given by super.engineering instead: its `/api` calls go to the
// workbench daemon, which makes them as the signed-in person; its own pages open in a Super tab; links elsewhere open in
// the browser. This module runs before the console's, so the router starts on the page asked for.

import { isPage } from '@pipeline/url';

type Context = { placement: string; worktreePath: string | null; width: number; height: number };

declare global {
  const sc: {
    readonly props: { path?: unknown } | null;
    readonly context: Context;
    fetch(
      url: string,
      options?: { method?: string; headers?: Record<string, string>; body?: string }
    ): Promise<{ status: number; headers: Record<string, string>; body: string }>;
    openUrl(url: string): Promise<void>;
    open(placement: 'tab' | 'pane' | 'dialog' | 'sidebar' | 'pip', props?: unknown, options?: { title?: string }): Promise<unknown>;
    setTitle(title: string): Promise<void>;
    theme(): Record<string, string>;
    app: {
      run(command: string, args?: Record<string, unknown>): Promise<any>;
      on(event: string, fn: (payload: unknown) => void): void;
    };
  };
}

/** The sidebar shows Today and the selected branch's review; any other copy (a tab, a pane, PiP) is the whole console. */
export const inSidebar = sc.context.placement === 'sidebar';

// The daemon's default port; a page can't read WB_PORT or ~/.workbench/config.yaml.
export const CORE = 'http://127.0.0.1:7317';
const FALLBACK = 'https://productpipeline.solea.ai';
let console_ = FALLBACK;

/** The console the daemon is signed in to, for links to its own pages. */
export function consoleUrl(path = ''): string {
  return path.startsWith('http') ? path : `${console_}${path}`;
}

const browserFetch = window.fetch.bind(window);

// Super runs at most four fetches at once for an extension and refuses the rest outright, so they wait their turn here,
// one slot left for the page's own work.
const MOST_AT_ONCE = 3;
let running = 0;
const waiting: (() => void)[] = [];

async function call(url: string, options?: Parameters<typeof sc.fetch>[1]) {
  if (running >= MOST_AT_ONCE) await new Promise<void>((go) => waiting.push(go));
  else running++;
  try {
    return await sc.fetch(url, options);
  } finally {
    const next = waiting.shift();
    if (next) next();
    else running--;
  }
}

window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  if (!url.startsWith('/api/')) return browserFetch(input, init);
  const body = typeof init?.body === 'string' ? init.body : undefined;
  const answer = await call(`${CORE}/console${url}`, {
    method: init?.method ?? 'GET',
    headers: body ? { 'content-type': 'application/json' } : {},
    body,
  });
  const empty = answer.status === 204 || answer.status === 304;
  return new Response(empty ? null : answer.body, {
    status: answer.status,
    headers: { 'content-type': answer.headers['content-type'] ?? 'application/json' },
  });
};

/** The console page a link names, as a path the console's router takes, or null for a link anywhere else. */
export function consolePath(href: string): string | null {
  const url = new URL(href, `${console_}/`);
  if (url.origin !== new URL(console_).origin || !isPage(url.pathname)) return null;
  return `${url.pathname}${url.search}${url.hash}`;
}

/** Opens a console page in a Super tab, where the whole console is. */
export function openTab(path: string): void {
  void sc.open('tab', { path }, { title: 'Pipeline' });
}

// A link to anywhere but the console (Slack, Linear, GitHub) opens in the browser. A console page opens in a tab from the
// sidebar; in the tab, the console's own link handling moves there in place, so its links are given as its own paths.
document.addEventListener(
  'click',
  (event) => {
    const link = (event.target as Element | null)?.closest?.('a[href]');
    if (!link || event.defaultPrevented || event.button !== 0) return;
    const href = link.getAttribute('href') ?? '';
    if (!/^(\/|https?:)/.test(href)) return;
    const path = consolePath(href);
    if (!path || inSidebar || event.metaKey || event.ctrlKey || event.shiftKey) {
      event.preventDefault();
      event.stopPropagation();
      if (path) openTab(path);
      else void sc.openUrl(new URL(href, `${console_}/`).href);
      return;
    }
    if (href !== path) link.setAttribute('href', path);
    link.removeAttribute('target');
  },
  true
);

// The console registers a service worker so its installed app opens offline; a page in Super has no use for one.
if (navigator.serviceWorker) navigator.serviceWorker.register = () => Promise.reject(new Error('not in Super'));

if (!inSidebar) {
  const start = typeof sc.props?.path === 'string' && sc.props.path.startsWith('/') ? sc.props.path : '/today';
  window.history.replaceState(null, '', start);
}

/** Follows super.engineering's light or dark theme, which the console's colours read from `prefers-color-scheme`. */
function followTheme() {
  const background = sc.theme().background ?? '#ffffff';
  const [r, g, b] = [1, 3, 5].map((i) => Number.parseInt(background.slice(i, i + 2), 16));
  document.documentElement.dataset.theme = 0.2126 * r + 0.7152 * g + 0.0722 * b < 128 ? 'dark' : 'light';
}

followTheme();
sc.app.on('theme', followTheme);

export async function readConsoleUrl(): Promise<void> {
  try {
    const answer = await call(`${CORE}/pipeline`);
    const url = JSON.parse(answer.body)?.url;
    if (typeof url === 'string' && url.startsWith('https://')) console_ = url.replace(/\/$/, '');
  } catch {
    // The daemon isn't running: the page says so when Today can't be read.
  }
}

// The console's shortcut runner (templates/search/search.js) presses the button a page marks with data-cmdk-key: E for
// Done, H for Snooze, ! for Not useful, Z for Undo. Its pages and search stay on the web; the page's own keys work here.
document.addEventListener(
  'keydown',
  (event) => {
    if (event.defaultPrevented || event.isComposing || event.metaKey || event.ctrlKey || event.altKey) return;
    if (event.key.length !== 1 || document.querySelector('dialog[open], [role=dialog]')) return;
    const target = event.target as HTMLElement;
    if (target.closest?.('input, textarea, select, [contenteditable]:not([contenteditable=false])')) return;
    const button = [...document.querySelectorAll<HTMLButtonElement>('[data-cmdk-key]')].find(
      (b) => b.dataset.cmdkKey === event.key.toLowerCase() && !b.disabled
    );
    if (!button) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    button.click();
  },
  true
);

// People's pictures come from Google, GitHub and Slack, which a page in Super can't reach: the daemon brings each one as
// a data URL, once. A picture it can't bring stays hidden rather than showing a broken image.
const pictures = new Map<string, Promise<string>>();

function pictureOf(url: string): Promise<string> {
  let found = pictures.get(url);
  if (!found) {
    found = call(`${CORE}/console/picture?url=${encodeURIComponent(url)}`)
      .then((answer) => {
        if (answer.status !== 200) throw new Error(`the daemon answered ${answer.status}: ${answer.body.slice(0, 200)}`);
        return String(JSON.parse(answer.body).data ?? '');
      })
      .catch((error) => {
        // Not kept, so the next time it shows it is asked for again.
        pictures.delete(url);
        console.warn(`workbench: no picture from ${new URL(url).host}: ${error}`);
        return '';
      });
    pictures.set(url, found);
  }
  return found;
}

function bring(image: HTMLImageElement) {
  const src = image.getAttribute('src') ?? '';
  if (!/^https?:\/\//.test(src)) return;
  image.style.visibility = 'hidden';
  void pictureOf(src).then((data) => {
    if (image.getAttribute('src') !== src || !data) return;
    image.onerror = () => console.warn(`workbench: a picture from ${new URL(src).host} came back but didn't draw`);
    image.onload = () => (image.style.visibility = '');
    image.src = data;
  });
}

new MutationObserver((changes) => {
  for (const change of changes) {
    if (change.type === 'attributes' && change.target instanceof HTMLImageElement) bring(change.target);
    for (const node of change.addedNodes) {
      if (node instanceof HTMLImageElement) bring(node);
      else if (node instanceof Element) node.querySelectorAll('img').forEach(bring);
    }
  }
}).observe(document.documentElement, { subtree: true, childList: true, attributes: true, attributeFilter: ['src'] });
