// The console's own scripts and styles its web app loads beside itself (next_shell.py SHARED, web/index.html): served
// from /next/console/ on the web, carried in this page here, since it can't fetch them.
import '@templates/console/rail.css';
import '@templates/search/palette.css';
import '@templates/console/diff.css';
import '@templates/console/github.css';
import '@templates/console/aids.css';
import '@templates/console/remind.css';
import '@templates/app/tabs.css';
import '@templates/console/tooltip.css';

import diffCore from '@templates/viewer/diff_core.js?raw';
import jobs from '@templates/console/jobs.js?raw';
import markdown from '@templates/artifacts/markdown.js?raw';
import search from '@templates/search/search.js?raw';
import tooltip from '@templates/console/tooltip.js?raw';

const SCRIPTS: Record<string, string> = {
  'search.js': search,
  'jobs.js': jobs,
  'tooltip.js': tooltip,
  'markdown.js': markdown,
  'diff_core.js': diffCore,
};

// The app adds each as <script src="/next/console/<name>"> (Rail.tsx, artifact/types.ts) and some wait for its load
// event. Such a script runs the carried copy instead, as an inline script runs when it is added, and then says loaded.
const src = Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, 'src')!;
Object.defineProperty(HTMLScriptElement.prototype, 'src', {
  ...src,
  set(this: HTMLScriptElement, value: string) {
    const code = SCRIPTS[/^\/next\/console\/([\w.]+)$/.exec(value)?.[1] ?? ''];
    if (code === undefined) return src.set!.call(this, value);
    this.text = code;
    new MutationObserver((_, watch) => {
      if (!this.isConnected) return;
      watch.disconnect();
      setTimeout(() => this.dispatchEvent(new Event('load')));
    }).observe(document, { subtree: true, childList: true });
  },
});
