// What the console's page expects from its own site, given by super.engineering instead: its `/api` calls go to the
// workbench daemon, which makes them as the signed-in person, and its links open in the browser.

declare global {
  const sc: {
    fetch(
      url: string,
      options?: { method?: string; headers?: Record<string, string>; body?: string }
    ): Promise<{ status: number; headers: Record<string, string>; body: string }>;
    openUrl(url: string): Promise<void>;
    theme(): Record<string, string>;
    app: { on(event: string, fn: (payload: unknown) => void): void };
  };
}

// The daemon's default port; a page can't read WB_PORT or ~/.workbench/config.yaml.
export const CORE = 'http://127.0.0.1:7317';
const FALLBACK = 'https://productpipeline.solea.ai';
let console_ = FALLBACK;

/** The console the daemon is signed in to, for links to its own pages. */
export function consoleUrl(path = ''): string {
  return path.startsWith('http') ? path : `${console_}${path}`;
}

const browserFetch = window.fetch.bind(window);

window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  if (!url.startsWith('/api/')) return browserFetch(input, init);
  const body = typeof init?.body === 'string' ? init.body : undefined;
  const answer = await sc.fetch(`${CORE}/console${url}`, {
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

// A link in the console's page leaves for the browser: its own pages by path, the rest as they are.
document.addEventListener(
  'click',
  (event) => {
    const link = (event.target as Element | null)?.closest?.('a[href]');
    if (!link || event.defaultPrevented) return;
    const href = link.getAttribute('href') ?? '';
    if (!href.startsWith('/') && !/^https?:/.test(href)) return;
    event.preventDefault();
    void sc.openUrl(consoleUrl(href));
  },
  true
);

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
    const answer = await sc.fetch(`${CORE}/pipeline`);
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
    found = sc
      .fetch(`${CORE}/console/picture?url=${encodeURIComponent(url)}`)
      .then((answer) => (answer.status === 200 ? String(JSON.parse(answer.body).data ?? '') : ''))
      .catch(() => '');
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
    image.src = data;
    image.style.visibility = '';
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
