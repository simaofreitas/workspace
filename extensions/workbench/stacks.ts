// My stacks of pull requests: read from GitHub and the local checkout, and changed only through `gh stack`.
import type { Exec } from "./pipeline";
import { read, type Run, type Worktree } from "./threads";

export type Action = "restack" | "submit" | "sync";

export type Branch = {
  name: string;
  /** What its pull request merges into. */
  base: string;
  number: number;
  title: string;
  url: string;
  draft: boolean;
  review: "approved" | "changes" | "needed" | "none";
  conflicts: boolean;
  /** Why it needs a restack, or null. */
  restack: string | null;
  /** Commits only this computer has, leaving out the trunk's. */
  ahead: number;
  /** Commits on GitHub that the local branch never had, so a push would delete them. -1 when they aren't fetched yet. */
  missing: number;
  worktree: Worktree | null;
};

/** `branches` go from the one nearest the trunk up. `number` is the stack's on GitHub, or null when only the bases chain. */
export type Stack = {
  id: string;
  repo: string;
  trunk: string;
  number: number | null;
  forked: boolean;
  branches: Branch[];
  project: { id: string; workspaceId: string; path: string } | null;
};

export type App = { run: Run; exec: Exec };

type Step = { program: string; args: string[] };
/** What an action would do to one stack. With a `problem` it can't run. */
export type Plan = {
  stack: Stack;
  action: Action;
  problem: string | null;
  cwd: string;
  steps: Step[];
  /** Sets up tracking first, because `gh stack` doesn't know this stack here. */
  setup: boolean;
};
export type Result = { ok: boolean; said: string; output: string };

const PULLS = `query($q:String!){search(query:$q,type:ISSUE,first:100){nodes{... on PullRequest{
  number title url isDraft headRefName headRefOid baseRefName isCrossRepository mergeable reviewDecision
  repository{nameWithOwner defaultBranchRef{name}}
  latestOpinionatedReviews(first:20){nodes{state}}}}}}`;

type Pull = {
  number: number; title: string; url: string; isDraft: boolean; headRefName: string; headRefOid: string; baseRefName: string;
  isCrossRepository: boolean; mergeable: string; reviewDecision: string | null;
  repository: { nameWithOwner: string; defaultBranchRef: { name: string } };
  latestOpinionatedReviews: { nodes: { state: string }[] };
};

// One line for each `branch base commit-on-GitHub`: whether the branch is here, the two counts, and whether it contains its base.
// The reflog tells commits a rebase replaced from commits this computer never had.
const LOCAL = `while [ $# -ge 3 ]; do
  b=refs/heads/$1; base=$2; oid=$3; name=$1; shift 3
  git rev-parse -q --verify "$b" >/dev/null || { printf '%s\\tno\\t0\\t0\\t?\\t0\\n' "$name"; continue; }
  if git cat-file -e "$oid^{commit}" 2>/dev/null; then
    ahead=$(git rev-list --count "$oid..$b")
    own=$(git rev-list --count "$oid..$b" "^refs/remotes/origin/$TRUNK")
    missing=$({ echo "$oid"; echo "^$b"; git reflog show --format='^%H' "$b"; } | git rev-list --count --ignore-missing --stdin)
  else ahead=0; own=0; missing=-1; fi
  git rev-parse -q --verify "refs/heads/$base" >/dev/null && [ "$base" != "$TRUNK" ] && ref=refs/heads/$base || ref=refs/remotes/origin/$base
  git merge-base --is-ancestor "$ref" "$b" 2>/dev/null && on=yes || on=no
  printf '%s\\tyes\\t%s\\t%s\\t%s\\t%s\\n' "$name" "$ahead" "$missing" "$on" "$own"
done`;

type Local = { here: boolean; ahead: number; own: number; missing: number; onBase: boolean };

export async function loadStacks(app: App): Promise<Stack[]> {
  const found = await graphql(app.exec, PULLS, { q: "is:pr is:open author:@me archived:false" });
  const chains = chainsOf((found.search?.nodes ?? []).filter((p: Pull) => p.number && !p.isCrossRepository));
  if (!chains.length) return [];

  const { worktrees } = await read(app.run);
  const [behind, numbers, projects] = await Promise.all([
    behindBase(app.exec, chains),
    Promise.all(chains.map((chain) => stackNumber(app.exec, chain.pulls[0]))),
    projectsByRepo(app.exec, worktrees),
  ]);
  return Promise.all(chains.map(async ({ pulls, forked }, i) => {
    const repo = pulls[0].repository.nameWithOwner;
    const trunk = pulls[0].baseRefName;
    const main = projects.get(repo.toLowerCase());
    const local = main ? await localState(app.exec, main.path, trunk, pulls.map((p) => [p.headRefName, p.baseRefName, p.headRefOid])) : null;
    return {
      id: `${repo}#${pulls[0].number}`,
      repo,
      trunk,
      number: numbers[i],
      forked,
      project: main ? { id: main.project_id, workspaceId: main.workspaceId, path: main.path } : null,
      branches: pulls.map((pull): Branch => {
        const here = local?.get(pull.headRefName);
        return {
          name: pull.headRefName,
          base: pull.baseRefName,
          number: pull.number,
          title: pull.title,
          url: pull.url,
          draft: pull.isDraft,
          review: reviewOf(pull),
          conflicts: pull.mergeable === "CONFLICTING",
          restack: restackOf(pull, trunk, behind.get(pull.url) ?? 0, here, local?.get(pull.baseRefName)),
          ahead: here?.own ?? 0,
          missing: here?.missing ?? 0,
          worktree: worktrees.find((w) => w.project_id === main?.project_id && w.branch === pull.headRefName) ?? null,
        };
      }),
    };
  }));
}

/** Pull requests chained by their bases. One on its own counts only when its base isn't the repository's default branch. */
function chainsOf(pulls: Pull[]): { pulls: Pull[]; forked: boolean }[] {
  const at = (p: Pull, branch: string) => `${p.repository.nameWithOwner}:${branch}`;
  const heads = new Set(pulls.map((p) => at(p, p.headRefName)));
  const chains = [];
  for (const root of pulls.filter((p) => !heads.has(at(p, p.baseRefName)))) {
    const chain: Pull[] = [];
    let forked = false;
    const walk = (pull: Pull) => {
      chain.push(pull);
      const above = pulls.filter((p) => at(p, p.baseRefName) === at(pull, pull.headRefName));
      if (above.length > 1) forked = true;
      above.forEach(walk);
    };
    walk(root);
    if (chain.length > 1 || root.baseRefName !== root.repository.defaultBranchRef.name) chains.push({ pulls: chain, forked });
  }
  return chains;
}

function reviewOf(pull: Pull): Branch["review"] {
  // GitHub only decides where a review is required, which is rarely so for a base other than the default branch.
  const given = pull.latestOpinionatedReviews.nodes.map((r) => r.state);
  if (pull.reviewDecision === "CHANGES_REQUESTED" || given.includes("CHANGES_REQUESTED")) return "changes";
  if (pull.reviewDecision === "REVIEW_REQUIRED") return "needed";
  return pull.reviewDecision === "APPROVED" || given.includes("APPROVED") ? "approved" : "none";
}

function restackOf(pull: Pull, trunk: string, behind: number, local?: Local, base?: Local): string | null {
  const moved = `Needs a restack: ${pull.baseRefName} has changed under it`;
  const current = (branch?: Local) => !!branch?.here && branch.missing === 0;
  const stacked = pull.baseRefName !== trunk;
  // Commits that aren't pushed yet, a restack's included, make GitHub's answer out of date.
  if (local && current(local) && (!stacked || current(base))) {
    if (local.onBase && local.ahead > 0) return null;
    if (!local.onBase && stacked) return moved;
  }
  if (pull.mergeable === "CONFLICTING") return `Needs a restack: it conflicts with ${pull.baseRefName}`;
  // Every branch falls behind a busy trunk, so that alone isn't worth a warning.
  return stacked && behind > 0 ? moved : null;
}

async function graphql(exec: Exec, query: string, variables: Record<string, string> = {}): Promise<any> {
  const args = Object.entries(variables).flatMap(([name, value]) => ["-f", `${name}=${value}`]);
  return JSON.parse(await output(exec, "gh", ["api", "graphql", "-f", `query=${query}`, ...args])).data;
}

async function output(exec: Exec, program: string, args: string[], cwd?: string): Promise<string> {
  const { code, stdout, stderr } = await exec(program, args, cwd ? { cwd } : {});
  if (code !== 0) throw new Error(stderr.trim() || `${program} failed`);
  return stdout;
}

/** How many commits each stacked branch's base has gained since, by pull request URL. */
async function behindBase(exec: Exec, chains: { pulls: Pull[] }[]): Promise<Map<string, number>> {
  const pulls = chains.flatMap((chain) => chain.pulls);
  const fields = pulls.map((p, i) => {
    const [owner, name] = p.repository.nameWithOwner.split("/");
    return `p${i}:repository(owner:${JSON.stringify(owner)},name:${JSON.stringify(name)}){ref(qualifiedName:${JSON.stringify(`refs/heads/${p.baseRefName}`)}){compare(headRef:${JSON.stringify(p.headRefName)}){behindBy}}}`;
  });
  const data = await graphql(exec, `{${fields.join(" ")}}`);
  return new Map(pulls.map((p, i) => [p.url, data[`p${i}`]?.ref?.compare?.behindBy ?? 0]));
}

async function stackNumber(exec: Exec, pull: Pull): Promise<number | null> {
  const { code, stdout } = await exec("gh", ["api", `repos/${pull.repository.nameWithOwner}/stacks?pull_request=${pull.number}`]);
  // A repository without stacked pull requests answers 404.
  if (code !== 0) return null;
  return JSON.parse(stdout).find((stack: { open: boolean }) => stack.open)?.number ?? null;
}

async function projectsByRepo(exec: Exec, worktrees: Worktree[]): Promise<Map<string, Worktree>> {
  const mains = worktrees.filter((w) => w.is_primary);
  const repos = await Promise.all(mains.map(async (w) => {
    const { stdout } = await exec("git", ["remote", "get-url", "origin"], { cwd: w.path }).catch(() => ({ stdout: "" }));
    return /[:/]([^/:]+\/[^/]+?)(\.git)?\s*$/.exec(stdout)?.[1].toLowerCase();
  }));
  return new Map(mains.flatMap((w, i) => (repos[i] ? [[repos[i], w] as [string, Worktree]] : [])));
}

async function localState(exec: Exec, cwd: string, trunk: string, branches: string[][]): Promise<Map<string, Local>> {
  const lines = await output(exec, "/bin/sh", ["-c", `TRUNK=$1; shift\n${LOCAL}`, "sh", trunk, ...branches.flat()], cwd);
  return new Map(lines.trim().split("\n").map((line) => {
    const [name, here, ahead, missing, onBase, own] = line.split("\t");
    return [name, { here: here === "yes", ahead: Number(ahead), own: Number(own), missing: Number(missing), onBase: onBase === "yes" }];
  }));
}

/**
 * Works out how to run an action, and whether it is safe to. `gh stack` fetches right before it force-pushes, so its own lease
 * never stops it from deleting commits this computer doesn't have; this does.
 */
export async function plan(app: App, stack: Stack, action: Action): Promise<Plan> {
  const stop = (problem: string): Plan => ({ stack, action, problem, cwd: "", steps: [], setup: false });
  const { branches } = stack;
  if (!stack.project) return stop(`${stack.repo} isn't a project in Super`);
  if (stack.forked) return stop("Two branches share a base here, and gh stack only handles a straight line");
  if (branches.length < 2) return stop(`It's stacked on ${stack.trunk}, which isn't one of your pull requests`);

  const { worktrees } = await read(app.run);
  const ours = worktrees.filter((w) => w.project_id === stack.project!.id);
  const open = [...branches].reverse().map((b) => ours.find((w) => w.branch === b.name)).filter((w) => !!w);
  const top = branches[branches.length - 1];
  const place = open[0];
  if (!place) return stop(`None of its branches has a worktree. Click ${top.name} to open one, then try again`);
  const cwd = place.path;

  const names = branches.map((b) => b.name);
  await output(app.exec, "git", ["fetch", "--quiet", "origin", stack.trunk, ...names], cwd);
  const oids = (await output(app.exec, "git", ["rev-parse", ...names.map((n) => `refs/remotes/origin/${n}`)], cwd)).trim().split("\n");
  const local = await localState(app.exec, cwd, stack.trunk, branches.map((b, i) => [b.name, b.base, oids[i]]));
  for (const name of names) {
    const { here, ahead, missing } = local.get(name)!;
    // Restack and Sync bring a branch that is only behind up to date themselves.
    if (!here || missing === 0 || (ahead === 0 && action !== "submit")) continue;
    return stop(`GitHub has ${missing} ${missing === 1 ? "commit" : "commits"} on ${name} that this computer doesn't. Bring them in first, or ${action === "restack" ? "the next push" : "this"} would delete them`);
  }

  if (action !== "submit") {
    // These check out every branch of the stack, one after another, in the one worktree.
    if (place.agent_status === "working") return stop(`An agent is working in ${place.title}. Wait for it to finish`);
    const elsewhere = (await output(app.exec, "git", ["worktree", "list", "--porcelain"], cwd)).split("\n\n")
      .map((entry) => ({ path: /^worktree (.+)$/m.exec(entry)?.[1], branch: /^branch refs\/heads\/(.+)$/m.exec(entry)?.[1] }))
      .find((w) => w.branch && names.includes(w.branch) && w.branch !== place.branch);
    if (elsewhere) return stop(`${elsewhere.branch} is checked out in another worktree (${elsewhere.path}). gh stack needs every branch of the stack free, so remove that worktree or switch it to another branch`);
    const dirty = (await output(app.exec, "git", ["status", "--porcelain", "--untracked-files=no"], cwd)).split("\n").filter(Boolean).length;
    if (dirty) return stop(`${place.title} has ${dirty} uncommitted ${dirty === 1 ? "file" : "files"}. Commit or stash ${dirty === 1 ? "it" : "them"} first`);
  }

  const gh = (...args: string[]): Step => ({ program: "gh", args: ["stack", ...args] });
  const steps: Step[] = [];
  const view = await app.exec("gh", ["stack", "view", "--json"], { cwd });
  const setup = view.code === 2;
  if (view.code === 0) {
    const tracked = JSON.parse(view.stdout).branches.filter((b: any) => !b.isMerged).map((b: any) => b.name);
    if (tracked.join() !== names.join()) return stop(`gh stack knows this stack as ${tracked.join(" → ")} in ${place.title}, not as it is on GitHub`);
  } else if (!setup) {
    return stop(view.stderr.trim() || "gh stack can't read this stack");
  } else if (stack.number) {
    steps.push(gh("checkout", String(branches.find((b) => b.name === place.branch)!.number)));
  } else {
    if (place.branch !== top.name) return stop(`Setting it up needs a worktree on its top branch. Click ${top.name} to open one, then try again`);
    // `init` would make up a missing branch from the trunk, and a later push would put that over the real one.
    for (const name of names) if (!local.get(name)!.here) steps.push({ program: "git", args: ["branch", "--track", name, `origin/${name}`] });
    steps.push(gh("init", "--base", stack.trunk, ...names));
  }
  steps.push({ restack: gh("rebase"), submit: gh("submit", "--auto"), sync: gh("sync") }[action]);
  return { stack, action, problem: null, cwd, steps, setup };
}

const LIMIT = { timeoutMs: 600_000 };
const CONFLICT = 3;
// The trunk is usually checked out elsewhere and can't be moved, so the remote's is used instead.
const HARMLESS = /Could not update local|^⚠ Local \S+ has diverged from|Disabled auto-merge/;

export async function run(app: App, { steps, cwd, action }: Plan): Promise<Result> {
  let shown = "";
  const step = async ({ program, args }: Step) => {
    const { code, stdout, stderr } = await app.exec(program, args, { cwd, ...LIMIT });
    const said = [stderr, stdout].map((s) => s.trim()).filter(Boolean).join("\n");
    shown += `$ ${[program, ...args].join(" ")}\n${said}\n\n`;
    return { code, said };
  };
  const end = (ok: boolean, said: string): Result => ({ ok, said, output: shown.trim() });

  for (const next of steps) {
    const { code, said } = await step(next);
    const conflict = /[Cc]onflict detected rebasing (\S+)|Rebasing (\S+) onto \S+ — conflict/.exec(said);
    if (code === CONFLICT) {
      // `sync` undoes a conflict itself; `rebase` stops halfway.
      const undone = action !== "restack" || (await step({ program: "gh", args: ["stack", "rebase", "--abort"] })).code === 0;
      const where = conflict?.[1] ?? conflict?.[2] ?? "a branch";
      return end(false, undone ? `Conflict on ${where}. Every branch is back as it was` : `Conflict on ${where}, and undoing it failed. Look at the output`);
    }
    if (code !== 0) return end(false, code === null ? "It was stopped before it finished. Look at the output" : "It failed. Look at the output");
    if (/Push failed — branches may need force push/.test(said)) {
      return end(false, "Nothing was pushed: Sync doesn't push a restack made earlier. Use Submit for that");
    }
    // It exits as if it had worked after a push or a pull request update that failed, and only warns.
    if (said.split("\n").some((line) => line.startsWith("⚠") && !HARMLESS.test(line))) return end(false, "Not everything worked. Look at the output");
  }
  return end(true, { restack: "Restacked on this computer. Submit pushes it", submit: "Submitted", sync: "Synced" }[action]);
}

/** Makes a worktree on the branch, with the project's setup scripts. */
export async function makeWorktree(app: App, stack: Stack, branch: Branch): Promise<Worktree> {
  if (!stack.project) throw new Error(`${stack.repo} isn't a project in Super`);
  await app.run("create_worktree", {
    request: {
      kind: "blank",
      workspace_id: stack.project.workspaceId,
      project_id: stack.project.id,
      feature_label: branch.title,
      pr: branch.number,
      background: true,
      skip_setup_scripts: false,
    },
  });
  const made = (await read(app.run)).worktrees.find((w) => w.project_id === stack.project!.id && w.branch === branch.name);
  if (!made) throw new Error("Super made the worktree but doesn't list it yet. Look in the sidebar");
  return made;
}
