import { useEffect, useState } from 'react';

/**
 * The selected worktree's change, as the pipeline keys it, when its branch has a pull request: `pr` is the pull request's
 * short name (`solea#2092`), which picks it among the change's, and `number` its number.
 */
export type Change = { key: string; pr: string; number: number; branch: string; title: string };

type Worktree = {
  path: string;
  branch: string | null;
  issue_key?: string | null;
  title: string;
  selected: boolean;
  pr: { number: number; url: string } | null;
};

// The pipeline names a change after the Linear issue in its pull request's title or branch, else `branch:<name>`
// (reviews.py `_own_key`), and a stack after its bottom pull request. So the change is looked up by its pull request in
// the pipeline's list, and only guessed from the branch when the list doesn't have it.
const ISSUE = /(?:^|[/_-])([a-z]{2,5}-\d+)(?=[/_-]|$)/i;
const LIST_FRESH_MS = 60_000;
let listed: { at: number; changes: Promise<unknown> } | null = null;

function openChanges(): Promise<unknown> {
  if (!listed || Date.now() - listed.at > LIST_FRESH_MS) {
    const changes = fetch('/api/reviews').then((answer) => (answer.ok ? answer.json() : null));
    listed = { at: Date.now(), changes };
    changes.catch(() => (listed = null));
  }
  return listed.changes;
}

/** The change whose pull requests include this one, found anywhere in the Reviews page's answer. */
function holding(value: unknown, repo: string, number: number): { key: string; short: string } | null {
  if (Array.isArray(value)) {
    for (const each of value) {
      const found = holding(each, repo, number);
      if (found) return found;
    }
    return null;
  }
  if (!value || typeof value !== 'object') return null;
  const record = value as { key?: unknown; prs?: unknown };
  if (typeof record.key === 'string' && Array.isArray(record.prs)) {
    const pr = (record.prs as { repo?: string; number?: number; short?: string }[]).find(
      (each) => each.repo === repo && each.number === number
    );
    if (pr?.short) return { key: record.key, short: pr.short };
  }
  return holding(Object.values(value), repo, number);
}

async function changeOf(worktree: Worktree | undefined): Promise<Change | null> {
  if (!worktree?.branch || !worktree.pr) return null;
  const { number, url } = worktree.pr;
  const repo = /github\.com\/([^/]+\/[^/]+)\/pull\//.exec(url)?.[1] ?? '';
  const found = repo ? holding(await openChanges().catch(() => null), repo, number) : null;
  const issue = worktree.issue_key || ISSUE.exec(worktree.branch)?.[1];
  return {
    key: found?.key ?? (issue ? issue.toUpperCase() : `branch:${worktree.branch}`),
    pr: found?.short ?? `${repo.split('/')[1] ?? ''}#${number}`,
    number,
    branch: worktree.branch,
    title: worktree.title,
  };
}

async function selectedWorktree(): Promise<Worktree | undefined> {
  const { workspaces } = await sc.app.run('list_workspaces');
  const all: Worktree[] = [];
  for (const workspace of workspaces ?? []) {
    for (const section of workspace.sections ?? []) {
      all.push(...(section.items ?? []));
      for (const project of section.projects ?? []) all.push(...(project.items ?? []));
    }
  }
  const here = sc.context.worktreePath;
  return all.find((w) => w.path === here) ?? all.find((w) => w.selected);
}

/** Follows the worktree selected in Super: its change, or null when its branch has no pull request. */
export function useSelectedChange(): { change: Change | null; read: boolean } {
  const [state, setState] = useState<{ change: Change | null; read: boolean }>({ change: null, read: false });
  useEffect(() => {
    let reading = false;
    let again = false;
    const read = async () => {
      if (reading) {
        again = true;
        return;
      }
      reading = true;
      do {
        again = false;
        try {
          const change = await changeOf(await selectedWorktree());
          setState((was) => (JSON.stringify(was.change) === JSON.stringify(change) && was.read ? was : { change, read: true }));
        } catch (error) {
          console.warn(`workbench: can't read the selected worktree: ${error}`);
          setState((was) => ({ ...was, read: true }));
        }
      } while (again);
      reading = false;
    };
    void read();
    sc.app.on('context', () => void read());
    sc.app.on('worktrees', () => void read());
  }, []);
  return state;
}
