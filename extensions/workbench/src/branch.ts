import { useEffect, useState } from 'react';

/** The selected worktree's change, as the pipeline keys it, when its branch has a pull request. */
export type Change = { key: string; pr: string; branch: string; title: string };

type Worktree = {
  path: string;
  branch: string | null;
  issue_key?: string | null;
  title: string;
  selected: boolean;
  pr: { number: number } | null;
};

// The pipeline names a change after the Linear issue in its pull request's title or branch, else `branch:<name>`
// (reviews.py `_own_key`). Super names the worktree's linked issue; a branch like sf/sol-6149-… names one too.
const ISSUE = /(?:^|[/_-])([a-z]{2,5}-\d+)(?=[/_-]|$)/i;

function changeOf(worktree: Worktree | undefined): Change | null {
  if (!worktree?.branch || !worktree.pr) return null;
  const issue = worktree.issue_key || ISSUE.exec(worktree.branch)?.[1];
  return {
    key: issue ? issue.toUpperCase() : `branch:${worktree.branch}`,
    pr: String(worktree.pr.number),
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
          const change = changeOf(await selectedWorktree());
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
