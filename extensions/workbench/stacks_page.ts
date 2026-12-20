// The Stacks page, shared by every open copy of the sidebar.
import { app as host, button, div, h_flex, icon, icon_button, notify, openUrl, spinner, storage, text, v_flex } from "sc";
import { program } from "./programs";
import { loadStacks, makeWorktree, plan, run, type Action, type App, type Branch, type Plan, type Result, type Stack } from "./stacks";
import { read, select, type Worktree } from "./threads";

const FRESH_MS = 2 * 60_000;
const ROW = 26;

const ACTIONS: Record<Action, { label: string; icon: string; busy: string; tip: string; does: string }> = {
  restack: { label: "Restack", icon: "layers", busy: "Restacking", tip: "Restack: rebase each branch onto the one below, on this computer only", does: "Rebases the branches on this computer. Nothing is pushed." },
  submit: { label: "Submit", icon: "repo-push", busy: "Submitting", tip: "Submit: force-push every branch and update its pull request", does: "Force-pushes every branch, sets each pull request's base, and links them as a stack on GitHub, which turns off auto-merge." },
  sync: { label: "Sync", icon: "arrows-left-right", busy: "Syncing", tip: "Sync: fetch, rebase on the trunk and force-push", does: "Fetches, rebases every branch on the latest trunk, and force-pushes them." },
};

const REVIEWS: Record<Branch["review"], { icon: string; color: "success" | "error" | "muted" | "faint"; label: string }> = {
  approved: { icon: "check", color: "success", label: "Approved" },
  changes: { icon: "comment", color: "error", label: "Changes requested" },
  needed: { icon: "eye", color: "muted", label: "Waiting for a review" },
  none: { icon: "eye", color: "faint", label: "No review yet" },
};

type Job = { action: Action; state: "checking" | "asking" | "running" | "done"; plans: Plan[]; results: Map<string, Result>; error: string };
type Opening = { stack: Stack; branch: Branch; busy: boolean; error: string };

export class Stacks {
  stacks: Stack[] | null = null;
  error = "";
  job: Job | null = null;
  opening: Opening | null = null;
  /** The worktree that every stack was asked for in. Another one shows only its own again. */
  private everyIn: string | null = null;
  private at = 0;
  private reading: Promise<void> | null = null;
  private app: App = { run: (c, a) => host.run(c, a), exec: program };

  constructor(private changed: () => void) {}

  async restore() {
    this.stacks ??= await storage.get("stacks").catch(() => null);
  }

  refresh(again = false): Promise<void> {
    if (this.reading) return this.reading;
    if (!again && Date.now() - this.at < FRESH_MS) return Promise.resolve();
    this.reading = (async () => {
      try {
        this.stacks = await loadStacks(this.app);
        this.at = Date.now();
        this.error = "";
        storage.set("stacks", this.stacks).catch((e) => console.log(`workbench: ${e}`));
      } catch (e) {
        this.error = said(e);
        console.log(`workbench: stacks: ${this.error}`);
      }
      this.reading = null;
      this.changed();
    })();
    return this.reading;
  }

  get busy() {
    return this.job?.state === "checking" || this.job?.state === "running" || !!this.opening?.busy;
  }

  /** From the Command Palette: Sync takes every stack, the others the selected chat's. */
  async command(action: Action) {
    await this.refresh();
    const stacks = this.stacks ?? [];
    if (action === "sync") return stacks.length ? this.begin(action, stacks) : notify("No stacks to sync", this.error);
    const selected = (await read(this.app.run)).worktrees.find((w) => w.selected);
    const stack = stacks.find((s) => has(s, selected));
    if (stack) return this.begin(action, [stack]);
    await notify(`Nothing to ${action}`, "The selected chat isn't on a branch of one of your stacks");
  }

  async begin(action: Action, stacks: Stack[]) {
    if (this.busy) return;
    const job: Job = { action, state: "checking", plans: [], results: new Map(), error: "" };
    this.job = job;
    this.opening = null;
    this.changed();
    job.plans = await this.check(action, stacks);
    const ready = job.plans.filter((p) => !p.problem);
    job.state = "asking";
    // A restack stays on this computer. Everything that pushes, or sets up tracking, asks first.
    if (action === "restack" && ready.length && !ready.some((p) => p.setup)) return this.go();
    this.changed();
  }

  private async check(action: Action, stacks: Stack[]): Promise<Plan[]> {
    const plans: Plan[] = [];
    for (const stack of stacks) {
      plans.push(await plan(this.app, stack, action).catch((e) => ({ stack, action, problem: said(e), cwd: "", steps: [], setup: false })));
    }
    return plans;
  }

  async go() {
    const job = this.job;
    if (!job || job.state !== "asking") return;
    job.state = "running";
    this.changed();
    for (const asked of job.plans.filter((p) => !p.problem)) {
      // Things may have moved while the question was open.
      const [now] = await this.check(job.action, [asked.stack]);
      const result = now.problem
        ? { ok: false, said: now.problem, output: "" }
        : await run(this.app, now).catch((e) => ({ ok: false, said: said(e), output: "" }));
      job.results.set(asked.stack.id, result);
      this.changed();
    }
    job.state = "done";
    this.changed();
    // A read that began before the action finished would show how things were.
    await this.reading;
    await this.refresh(true);
  }

  async open(stack: Stack, branch: Branch): Promise<void> {
    if (this.busy) return;
    // The list may be older than the worktree, or than its removal.
    branch.worktree = (await read(this.app.run)).worktrees.find((w) => w.project_id === stack.project?.id && w.branch === branch.name) ?? null;
    if (branch.worktree) return this.show(branch.worktree);
    this.job = null;
    this.opening = { stack, branch, busy: false, error: "" };
    this.changed();
  }

  private async show(worktree: Worktree) {
    await select(this.app.run, worktree).catch((e) => notify("Couldn't open the worktree", said(e)));
  }

  async make() {
    const opening = this.opening;
    if (!opening || opening.busy) return;
    opening.busy = true;
    opening.error = "";
    this.changed();
    try {
      const made = await makeWorktree(this.app, opening.stack, opening.branch);
      opening.branch.worktree = made;
      this.opening = null;
      await this.show(made);
      this.refresh(true);
    } catch (e) {
      opening.busy = false;
      opening.error = said(e);
    }
    this.changed();
  }

  /** The selected worktree's stack, or every stack when it isn't on one. */
  draw(selected: Worktree | null) {
    const { stacks } = this;
    if (!stacks) {
      return v_flex().flex_1().items_center().justify_center().p(20).child(
        this.error ? text(`Can't read your stacks: ${this.error}`).text_size(12).text_color("warning").text_center() : spinner());
    }
    const own = stacks.find((stack) => has(stack, selected));
    const every = !own || this.everyIn === selected?.path;
    return v_flex().flex_1().min_h(0).w_full().children([
      stacks.length
        ? v_flex().id("stacks").flex_1().min_h(0).overflow_y_scroll().pb(8).children([
            !own && quiet("This chat's branch isn't in a stack. All your stacks:").px(12).pt(6),
            ...(every ? stacks : [own]).map((stack) => this.stack(stack, selected)),
            own && stacks.length > 1 && h_flex().px(12).pt(8).child(
              button(every ? "Show only this chat's stack" : `Show all ${stacks.length} stacks`).id("every").variant("ghost")
                .on_click(() => { this.everyIn = every ? null : selected!.path; this.changed(); })),
          ])
        : v_flex().flex_1().items_center().justify_center().child(text("No open stacks").text_size(12).text_color("muted")),
      this.error && text("Couldn't refresh. Showing the last stacks.").flex_shrink_0().px(12).py(6).text_size(11).text_color("warning").truncate().tooltip(this.error),
      this.opening ? this.asksToOpen(this.opening) : this.job && this.panel(this.job),
    ]);
  }

  private stack(stack: Stack, selected: Worktree | null) {
    const { branches } = stack;
    const act = (action: Action) =>
      icon_button(ACTIONS[action].icon).id(`${action}:${stack.id}`).variant("ghost").disabled(this.busy)
        .tooltip(ACTIONS[action].tip).on_click(() => { this.begin(action, [stack]); });
    return v_flex().id(`stack:${stack.id}`).w_full().pt(6).children([
      h_flex().w_full().pl(12).pr(8).gap(4).children([
        text(`${stack.repo.split("/")[1]} · ${stack.trunk}`).flex_1().min_w(0).truncate().text_size(11).font_medium().text_color("muted")
          .tooltip(`${branches.length} branches on ${stack.trunk}\n${branches[0].title}`),
        !stack.number && icon("unlink").w(12).h(12).flex_shrink_0().text_color("faint")
          .tooltip("Not a stack on GitHub yet, only chained by base. Submit or Sync links it"),
        act("restack"), act("submit"), act("sync"),
      ]),
      ...branches.map((branch) => this.branch(stack, branch, selected)),
    ]);
  }

  private branch(stack: Stack, branch: Branch, selected: Worktree | null) {
    const review = REVIEWS[branch.review];
    const here = has(stack, selected) && branch.name === selected?.branch;
    const mark = (name: string, color: "success" | "error" | "muted" | "faint" | "warning", tip: string) =>
      icon(name).w(12).h(12).flex_shrink_0().text_color(color).tooltip(tip);
    return h_flex().w_full().h(ROW).pl(12).pr(8).gap(4).when(here, (row) => row.bg("selected")).children([
      h_flex().id(`branch:${branch.url}`).flex_1().min_w(0).h(ROW).gap(6).cursor_pointer().on_click(() => { this.open(stack, branch); }).children([
        mark(branch.draft ? "pull-request-draft" : "pull-request", branch.draft ? "muted" : "success", branch.draft ? "Draft" : "Open"),
        text(`#${branch.number}`).flex_shrink_0().text_size(11).text_color("muted").tabular(),
        text(branch.name).flex_1().min_w(0).truncate().text_size(12.5)
          .tooltip(`${branch.title}\n${branch.name}\n${branch.worktree ? "Click to switch to its worktree" : "Click to open it in a new worktree"}`),
        branch.missing !== 0 && mark("git-pull", "warning", branch.missing < 0
          ? "GitHub has newer commits than this computer"
          : `This computer is missing ${branch.missing} of GitHub's commits${branch.ahead ? `, and has ${branch.ahead} of its own` : ""}`),
        branch.ahead > 0 && text(`↑${branch.ahead}`).flex_shrink_0().text_size(11).text_color("faint").tabular()
          .tooltip(`${branch.ahead} not pushed`),
        branch.restack && mark("layers", "warning", branch.restack),
        mark(review.icon, review.color, review.label),
        branch.worktree && mark("git-worktree", "faint", "Has a worktree"),
      ]),
      icon_button("external-link").id(`link:${branch.url}`).variant("ghost").tooltip(`Open #${branch.number} on GitHub`).on_click(() => openUrl(branch.url)),
    ]);
  }

  private asksToOpen({ stack, branch, busy, error }: Opening) {
    return panel([
      text(`Open ${branch.name}?`).text_size(12.5).font_semibold().line_clamp(2),
      quiet(`It has no worktree yet. This makes one in ${stack.repo.split("/")[1]} and runs the project's setup scripts, such as creating its database.`),
      error && text(error).text_size(11).text_color("warning").line_clamp(6),
      h_flex().gap(6).justify_end().children([
        busy && spinner(),
        button("Cancel").id("cancel-open").variant("ghost").disabled(busy).on_click(() => { this.opening = null; this.changed(); }),
        button("Open worktree").id("make").variant("primary").disabled(busy).on_click(() => { this.make(); }),
      ]),
    ]);
  }

  private panel(job: Job) {
    const { label, busy, does } = ACTIONS[job.action];
    const close = () => { this.job = null; this.changed(); };
    const ready = job.plans.filter((p) => !p.problem);
    const name = (p: Plan) => p.stack.branches.map((b) => `#${b.number}`).join(" → ");
    if (job.state === "checking") return panel([h_flex().gap(6).children([spinner(), quiet(`Checking if it's safe to ${job.action}`)])]);
    return panel([
      h_flex().gap(6).children([
        text(job.state === "asking" ? `${label}${ready.length ? "?" : ": can't run"}` : job.state === "running" ? busy : label)
          .flex_1().text_size(12.5).font_semibold(),
        job.state === "running" && spinner(),
        job.state === "done" && icon_button("close").id("close-job").variant("ghost").tooltip("Close").on_click(close),
      ]),
      job.state === "asking" && ready.length > 0 && quiet(does),
      ...job.plans.map((p) => {
        const result = job.results.get(p.stack.id);
        return v_flex().w_full().gap(4).children([
          text(name(p)).text_size(11).font_medium().tabular().tooltip(p.stack.branches.map((b) => b.name).join("\n")),
          p.problem
            ? text(p.problem).text_size(11).text_color("warning")
            : job.state === "asking" && p.stack.branches.some((b) => b.ahead > 0) && job.action !== "restack" &&
              quiet(`Not pushed yet: ${p.stack.branches.filter((b) => b.ahead > 0).map((b) => `${b.ahead} on #${b.number}`).join(", ")}`),
          !p.problem && job.state === "asking" && p.setup && quiet("gh stack doesn't know this stack here yet, so this sets that up first."),
          result && text(result.said).text_size(11).text_color(result.ok ? "success" : "warning"),
          result?.output && div().w_full().p(6).rounded(4).bg("surface").child(text(result.output).font_mono().text_size(10.5).text_color("muted")),
        ]);
      }),
      job.state === "asking" && h_flex().gap(6).justify_end().children([
        button(ready.length ? "Cancel" : "Close").id("cancel-job").variant("ghost").on_click(close),
        ready.length > 0 && button(ready.length > 1 ? `${label} ${ready.length} stacks` : label).id("go").variant("primary").on_click(() => { this.go(); }),
      ]),
    ]);
  }
}

function has(stack: Stack, worktree: Worktree | null | undefined): boolean {
  return !!worktree && stack.project?.id === worktree.project_id && stack.branches.some((b) => b.name === worktree.branch);
}

function panel(children: unknown[]) {
  return v_flex().id("stack-panel").w_full().flex_shrink_0().max_h("60%").overflow_y_scroll().px(12).py(8).gap(8)
    .border_t(1).border_color("separator").children(children as ReturnType<typeof div>[]);
}

function quiet(said: string) {
  return text(said).text_size(11).text_color("muted");
}

function said(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}
