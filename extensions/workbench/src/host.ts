// What the console's web app expects from its own site, given by super.engineering instead: its calls and the pages it
// frames go to the workbench daemon, which makes them as the signed-in person; its own pages open in a Super tab; links
// elsewhere open in the browser. This module runs before the console's, so the router starts on the page asked for.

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
    storage: { get(key: string): Promise<any>; set(key: string, value: unknown): Promise<void> };
    app: {
      run(command: string, args?: Record<string, unknown>): Promise<any>;
      on(event: string, fn: (payload: unknown) => void): void;
    };
  };
}

// Super shows a page's errors to nobody, so they go to the workbench daemon's log (~/.workbench/daemon.log), once each.
const reported = new Set<string>();
function report(what: string) {
  if (reported.has(what) || reported.size >= 30) return;
  reported.add(what);
  sc.fetch('http://127.0.0.1:7317/console-log', { method: 'POST', body: `${window.location.pathname}: ${what}` }).catch(() => {});
}
addEventListener('error', (event) => report(`${event.error?.stack ?? event.message}`));
addEventListener('unhandledrejection', (event) => report(`unhandled: ${event.reason?.stack ?? event.reason}`));
const consoleError = console.error.bind(console);
console.error = (...said: unknown[]) => {
  report(said.map((part) => (part instanceof Error ? part.stack ?? part.message : String(part))).join(' '));
  consoleError(...said);
};

// Super's pages live on a private origin, where WebKit refuses what needs a web origin with "The operation is insecure".
// A live stream can't come through Super anyway, and without EventSource the console reads its comments every few
// seconds instead (artifact/Comments.tsx). Storage and cookies the console only keeps small things in (folded panels,
// drafts, a sidebar choice), so where they're refused they last as long as the page.
// Each stand-in is tried on its own: WebKit keeps some of these fixed on the window, and one it won't let go of must not
// stop the page from starting.
function replace(target: object, name: string, property: PropertyDescriptor) {
  try {
    Object.defineProperty(target, name, { configurable: true, ...property });
  } catch (error) {
    report(`${name} stays as Super gives it: ${error}`);
  }
}

replace(window, 'EventSource', { value: undefined, writable: true });
if (typeof window.EventSource !== 'undefined') {
  try {
    (window as { EventSource?: unknown }).EventSource = undefined;
  } catch (error) {
    report(`EventSource stays: ${error}`);
  }
}

// The console registers a service worker for its installed app, which a page in Super has no use for, and a private
// origin may refuse even reading navigator.serviceWorker. A stand-in that never registers takes its place.
replace(navigator, 'serviceWorker', {
  value: {
    register: () => Promise.reject(new Error('not in Super')),
    ready: new Promise(() => {}),
    getRegistration: async () => undefined,
    getRegistrations: async () => [],
    addEventListener() {},
    removeEventListener() {},
  },
});

function refused(read: () => unknown): boolean {
  try {
    read();
    return false;
  } catch {
    return true;
  }
}

function memoryStorage(): Storage {
  const kept = new Map<string, string>();
  return {
    get length() {
      return kept.size;
    },
    key: (index) => [...kept.keys()][index] ?? null,
    getItem: (key) => kept.get(key) ?? null,
    setItem: (key, value) => void kept.set(key, String(value)),
    removeItem: (key) => void kept.delete(key),
    clear: () => kept.clear(),
  };
}

for (const name of ['localStorage', 'sessionStorage'] as const) {
  if (refused(() => window[name].getItem('workbench'))) replace(window, name, { value: memoryStorage() });
}

if (refused(() => document.cookie)) {
  const jar = new Map<string, string>();
  replace(document, 'cookie', {
    get: () => [...jar].map(([name, value]) => `${name}=${value}`).join('; '),
    set: (cookie: string) => {
      const [pair] = cookie.split(';');
      const at = pair.indexOf('=');
      if (at > 0) jar.set(pair.slice(0, at).trim(), pair.slice(at + 1).trim());
    },
  });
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

// Super runs at most four fetches and storage calls at once for an extension and refuses the rest outright, so they wait
// their turn here, one slot left for the page's own work.
const MOST_AT_ONCE = 3;
let running = 0;
const waiting: (() => void)[] = [];

export async function limited<T>(work: () => Promise<T>): Promise<T> {
  if (running >= MOST_AT_ONCE) await new Promise<void>((go) => waiting.push(go));
  else running++;
  try {
    return await work();
  } finally {
    const next = waiting.shift();
    if (next) next();
    else running--;
  }
}

function call(url: string, options?: Parameters<typeof sc.fetch>[1]) {
  return limited(() => sc.fetch(url, options));
}

/** The console path a URL names (one of its own, or a path on this page's origin, which stands in for it), else null. */
function consoleTarget(url: string): string | null {
  if (!url || url.startsWith('data:') || url.startsWith('blob:') || url.startsWith('about:')) return null;
  const at = new URL(url, window.location.href);
  if (at.origin !== window.location.origin && at.origin !== new URL(console_).origin) return null;
  return `${at.pathname}${at.search}`;
}

// What a fetch sends, as text: the console posts JSON, and a few forms (presence, reminders) as fields. A file can't go
// through Super's fetch, so a form's files are left out.
function sent(init?: RequestInit): { body?: string; type?: string } {
  const body = init?.body;
  const given = new Headers(init?.headers).get('content-type') ?? undefined;
  if (body == null) return {};
  if (typeof body === 'string') return { body, type: given ?? 'text/plain;charset=UTF-8' };
  if (body instanceof URLSearchParams) return { body: body.toString(), type: 'application/x-www-form-urlencoded' };
  if (body instanceof FormData) {
    const fields = new URLSearchParams();
    for (const [name, value] of body) if (typeof value === 'string') fields.append(name, value);
    return { body: fields.toString(), type: 'application/x-www-form-urlencoded' };
  }
  return {};
}

window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const target = consoleTarget(url);
  if (!target) return browserFetch(input, init);
  const { body, type } = sent(init);
  const answer = await call(`${CORE}/console${target}`, {
    method: init?.method ?? 'GET',
    headers: type ? { 'content-type': type } : {},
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

// A Workbench tab on screen says so here every second or so, and takes the page a sidebar link asks for (main.tsx). Super
// has no way to bring a tab forward or reach it, so only a tab already showing can take one; else a new tab opens.
export const SHOWN = 'shown-tab';
export const ASKED = 'asked-page';
const SHOWN_WITHIN_MS = 3500;

/** Opens a console page where the whole console is: the Workbench tab on screen, or a new one. */
export function openTab(path: string): void {
  void (async () => {
    const shown = await limited(() => sc.storage.get(SHOWN)).catch(() => null);
    if (shown && Date.now() - shown.at < SHOWN_WITHIN_MS) {
      await limited(() => sc.storage.set(ASKED, { path, at: Date.now() }));
      return;
    }
    await sc.open('tab', { path }, { title: 'Pipeline' });
  })();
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



if (!inSidebar) {
  const start = typeof sc.props?.path === 'string' && sc.props.path.startsWith('/') ? sc.props.path : '/today';
  window.history.replaceState(null, '', start);
}

/** Follows super.engineering's light or dark theme, which the console's colours read from `prefers-color-scheme`. */
// By its text, which is always opaque: a translucent theme's background can be fully transparent black.
function followTheme() {
  const text = sc.theme().text ?? '#000000';
  const [r, g, b] = [1, 3, 5].map((i) => Number.parseInt(text.slice(i, i + 2), 16));
  document.documentElement.dataset.theme = 0.2126 * r + 0.7152 * g + 0.0722 * b < 128 ? 'light' : 'dark';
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
  const own = consoleTarget(src);
  const from = own ? consoleUrl(own) : /^https?:\/\//.test(src) ? src : null;
  if (!from) return;
  image.style.visibility = 'hidden';
  void pictureOf(from).then((data) => {
    if (image.getAttribute('src') !== src || !data) return;
    image.onerror = () => console.warn(`workbench: a picture from ${new URL(from).host} came back but didn't draw`);
    image.onload = () => (image.style.visibility = '');
    image.src = data;
  });
}

// A page the console frames (an artifact, a design) is one of its own: the daemon brings its HTML, which the frame then
// loads from a blob, its links and files named from where it lives. A frame whose src failed doesn't load a srcdoc set
// afterwards in WebKit, while a new src always loads. Files it loads beside it can't come.
const blobs = new WeakMap<HTMLIFrameElement, string>();

function frame(iframe: HTMLIFrameElement) {
  const src = iframe.getAttribute('src') ?? '';
  const own = consoleTarget(src);
  if (!own || iframe.dataset.brought === src) return;
  iframe.dataset.brought = src;
  void call(`${CORE}/console${own}`).then(
    (answer) => {
      if (iframe.getAttribute('src') !== src) return;
      const html =
        answer.status === 200
          ? based(answer.body, consoleUrl(own))
          : `<p style="font:13px system-ui;color:#888;padding:16px">This page didn't load (${answer.status}).</p>`;
      const was = blobs.get(iframe);
      if (was) URL.revokeObjectURL(was);
      const blob = URL.createObjectURL(new Blob([html], { type: 'text/html' }));
      blobs.set(iframe, blob);
      iframe.setAttribute('src', blob);
    },
    (error) => report(`a framed page didn't come: ${error}`)
  );
}

/** The page with a <base> inside its head, so a doctype before it still keeps the page out of quirks mode. */
function based(html: string, url: string): string {
  const base = `<base href="${url.replace(/"/g, '&quot;')}">`;
  const head = /<head(\s[^>]*)?>/i.exec(html);
  return head ? html.replace(head[0], head[0] + base) : base + html;
}

// A pull request's screen recording (a <video>, or its <source>) comes the same way as a picture, and plays from a blob,
// which WebKit plays where a long data URL may not. The console's #t=… picks the frame it opens on.
const played = new Map<string, Promise<string>>();

function playable(from: string): Promise<string> {
  let found = played.get(from);
  if (!found) {
    found = pictureOf(from).then(async (data) => (data ? URL.createObjectURL(await (await fetch(data)).blob()) : ''));
    played.set(from, found);
    found.then((blob) => blob || played.delete(from));
  }
  return found;
}

function play(media: HTMLVideoElement | HTMLSourceElement) {
  const src = media.getAttribute('src') ?? '';
  const [address, moment] = src.split('#');
  const own = consoleTarget(address);
  const from = own ? consoleUrl(own) : /^https?:\/\//.test(address) ? address : null;
  if (!from) return;
  void playable(from).then((blob) => {
    if (!blob || media.getAttribute('src') !== src) return;
    media.setAttribute('src', moment ? `${blob}#${moment}` : blob);
    if (media instanceof HTMLSourceElement) media.parentElement instanceof HTMLVideoElement && media.parentElement.load();
  });
}

function look(node: Node) {
  if (node instanceof HTMLImageElement) bring(node);
  else if (node instanceof HTMLIFrameElement) frame(node);
  else if (node instanceof HTMLVideoElement || node instanceof HTMLSourceElement) play(node);
  else if (node instanceof Element) {
    node.querySelectorAll('img').forEach(bring);
    node.querySelectorAll('iframe').forEach(frame);
    node.querySelectorAll<HTMLVideoElement | HTMLSourceElement>('video, source').forEach(play);
  }
}

new MutationObserver((changes) => {
  for (const change of changes) {
    if (change.type === 'attributes') look(change.target);
    for (const node of change.addedNodes) look(node);
  }
}).observe(document.documentElement, { subtree: true, childList: true, attributes: true, attributeFilter: ['src'] });
