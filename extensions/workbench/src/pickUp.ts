// Pick up in Workbench starts the work in super.engineering itself: a new worktree in the repo's project, with a Claude
// chat there that runs the pick-up prompt. Commands and their requests are the `se` CLI's (`se worktree create`,
// `se chat new`, `se chat send`), by their snake_case names.

import { type PickUpItem, setPickUpHost } from '@pipeline/pickUpLinks';
import { limited } from './host';

type Project = { workspace_id: string; project_id: string };

const LABELS: Record<PickUpItem['kind'], string> = {
  issue: 'Issue',
  pr: 'Pull request',
  change: 'Change',
  opportunity: 'Opportunity',
  proposal: 'Proposal',
  signal: 'Signal',
  finding: 'Security finding',
};

const run = (command: string, args: Record<string, unknown>) => limited(() => sc.app.run(command, args));

setPickUpHost({
  label: 'super.engineering',
  hint: 'A new worktree here, with a Claude chat on it',
  async start({ item, prompt, repo }) {
    const name = repo.split('/').pop() ?? repo;
    const project = await projectNamed(name);
    if (!project) throw new Error(`super.engineering has no ${name} project on this machine to make the worktree in.`);
    // A pull request's worktree is on its branch and named after it; the skill's --here then keeps that checkout.
    const created = await run('create_worktree', {
      request: {
        kind: 'blank',
        ...project,
        ...(item.pr ? { pr: item.pr.number } : { feature_label: item.kind === 'issue' ? item.value : LABELS[item.kind] }),
      },
    });
    const { session } = await run('create_chat_session', {
      request: { worktree_path: created.worktree_path, provider_key: 'claude', activate: true },
    });
    await run('send_chat_message', {
      session_id: session.thread_id,
      request: { content: prompt, hidden_instructions: null },
    });
    // Creating keeps the sidebar where it was; showing the new chat is a nicety, so its failure isn't the pick up's.
    await run('select_worktree_item', {
      request: { ...project, worktree: created.worktree_name, session: session.thread_id, activate: true },
    }).catch((error) => console.warn(`workbench: ${error}`));
  },
});

// The local project with the repo's name, in the workspace on screen first. A remote one can't make a blank worktree.
async function projectNamed(name: string): Promise<Project | null> {
  const { active_workspace_id, workspaces } = await run('list_workspaces', {});
  const ordered = [...(workspaces ?? [])].sort(
    (a, b) => Number(b.id === active_workspace_id) - Number(a.id === active_workspace_id)
  );
  for (const workspace of ordered) {
    for (const section of workspace.sections ?? []) {
      const found = (section.projects ?? []).find(
        (p: { name: string; blank_worktree_creation: string }) =>
          p.name === name && p.blank_worktree_creation === 'available'
      );
      if (found) return { workspace_id: workspace.id, project_id: found.project_id };
    }
  }
  return null;
}
