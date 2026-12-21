import {
  View, div, h_flex, v_flex, text, icon, button, icon_button, input, list, markdown, segmented, select, spinner, notify, open, openUrl,
  storage,
} from "sc";
import { loadApprovals, pullKey, type Approvals } from "./approvals";
import { answer, answersIn, loadBrief, loadReviewPages, loadWrites, questionOf, reviewPage, type ReviewPages, type Answer, type Brief, type Question, type Write } from "./brief";
import { briefPage, section, type Child } from "./brief_page";
import { program } from "./programs";
import { Assets } from "./assets_page";
import { Stacks } from "./stacks_page";
import { decide, loadToday, type Group, type Item, type Loaded } from "./today";
import { chatsIn, loadThreads, openThread, refine, resumeThread, startThread, sync, threadOf, type App, type Chat, type Project } from "./threads";

const GROUPS: { key: Group; title: string }[] = [
  { key: "waiting", title: "Waiting on you" },
  { key: "running", title: "Running" },
  { key: "new", title: "New" },
];

const KINDS: Record<string, { label: string; icon: string; color: "info" | "accent" | "warning" | "error" }> = {
  linear: { label: "Linear issue", icon: "issue-opened", color: "info" },
  pull_request: { label: "Review", icon: "pull-request", color: "accent" },
  proposal: { label: "Proposal", icon: "lightbulb-sparkle", color: "warning" },
  signal: { label: "Signal", icon: "bug", color: "error" },
  pipeline_write: { label: "Agent's write", icon: "tool-edit", color: "warning" },
  opportunity: { label: "Opportunity", icon: "target", color: "accent" },
  change: { label: "Your change", icon: "pull-request", color: "info" },
};

// `list()` needs every row, group titles included, to be the same height.
const ROW = 26;
const WIDE = 600;
const ROOMY = 480;
// A write can carry a whole HTML page.
const LONGEST_DETAIL = 20_000;
const WAITING = 600;
const BRIEF_FRESH_MS = 5 * 60_000;
const MISSING_PAGE_MS = 30_000;

type Ask = "approve" | "request_changes" | "refine";

const ASKS: Record<Ask, { label: string; icon: string; placeholder: string; busy: string; done: string; needsNote: boolean }> = {
  approve: { label: "Approve", icon: "check", placeholder: "Add a note (optional)", busy: "Approving", done: "Approved", needsNote: false },
  request_changes: { label: "Request changes", icon: "comment", placeholder: "What should change?", busy: "Sending", done: "Changes requested", needsNote: true },
  refine: { label: "Refine", icon: "wand", placeholder: "What should the agent refine?", busy: "Sending", done: "Sent to the agent", needsNote: true },
};
const DECIDABLE = ["proposal", "pull_request", "pipeline_write"];

type Outcome = { state: "busy" | "done" | "failed"; text: string };
type Row = { header: string; count: number } | { item: Item };
type Page = "today" | "brief" | "assets" | "stacks";
const PAGES: { value: Page; label: string }[] = [
  { value: "today", label: "Today" },
  { value: "brief", label: "Review" },
  { value: "assets", label: "Assets" },
  { value: "stacks", label: "Stacks" },
];
// Four words don't fit side by side in a narrow sidebar.
const TABS_FIT = 360;
type Saved = { loaded: Loaded | null; selected: string | null; page?: Page };

// Shared by every open copy, so two of them can't act on the same item at once.
const views = new Set<Today>();
const stacks = new Stacks(() => { for (const view of views) view.notify(); });
const assets = new Assets(() => { for (const view of views) view.notify(); });
const outcomes = new Map<string, Outcome>();
const briefs = new Map<string, { brief: Brief; at: number }>();
const briefErrors = new Map<string, string>();
const approvals = new Map<string, Approvals>();
let reviewPages: { pages: ReviewPages; at: number } | null = null;

export default class Today extends View {
  loaded: Loaded | null = null;
  rows: Row[] = [];
  selected: string | null = null;
  error = "";
  projects: Project[] = [];
  asking: Ask | null = null;
  /** The item being asked about: Brief can show several at once. */
  askingOn: string | null = null;
  draft = "";

  page: Page = "today";
  chat: Chat | null = null;
  /** The work whose brief shows: the selected chat's, or a thread's just started until another chat is selected. */
  about: string | null = null;
  answers: Record<string, Answer> = {};
  writes: Write[] = [];
  /** The selected worktree's chats, as the core names them. */
  chats: string[] = [];
  approvalsError = "";
  answering: string | null = null;
  answerDraft = "";
  answerProblem = "";
  sending = false;
  whole = new Set<string>();
  settling = 0;

  drawn = "";
  inFlight: Promise<void> | null = null;
  again = false;
  asked = false;
  quiet = 0;
  saving = 0;

  async init(props: { page?: Page } | null) {
    views.add(this);
    const [saved] = await Promise.all([
      storage.get("today").catch(() => null) as Promise<Saved | null>,
      loadThreads().then(() => this.readProjects()),
      stacks.restore(),
    ]);
    if (saved?.loaded) this.show(saved.loaded);
    this.selected = saved?.selected ?? null;
    this.page = props?.page ?? saved?.page ?? "today";
    if (this.page === "stacks") stacks.refresh();

    this.on("issues", () => this.schedule());
    this.on("agents", () => this.schedule());
    this.on("worktrees", () => { this.readProjects(); });
    // The core's own changes raise no app event, so the tick that updates ages also reads again.
    this.setInterval(() => {
      this.notify();
      this.refresh();
      if (this.page === "stacks") stacks.refresh();
    }, 60_000);
    // Super has no event for another chat being selected.
    this.setInterval(() => { if (this.page !== "today") this.readProjects(); }, 3_000);

    const first = this.refresh();
    if (!this.loaded) await first;
  }

  close() {
    views.delete(this);
    if (this.saving) this.save();
  }

  async readProjects() {
    try {
      const { projects, dropped, chat } = await sync((c, a) => this.run(c, a));
      this.follow(chat);
      for (const id of dropped) outcomes.delete(id);
      if (!dropped.length && JSON.stringify(projects) === JSON.stringify(this.projects)) return;
      this.projects = projects;
      this.notify();
    } catch (e) {
      console.log(`workbench: ${e}`);
    }
  }

  follow(chat: Chat | null) {
    const moved = chat?.key !== this.chat?.key;
    if (!moved && chat?.ref === this.chat?.ref) return;
    this.chat = chat;
    if (this.page === "stacks") this.notify();
    if (moved) {
      this.chats = [];
      if (this.page === "brief") {
        this.stopAsking();
        this.readWrites();
      }
    }
    this.showWork(chat?.ref ?? null);
  }

  showWork(ref: string | null) {
    if (ref === this.about) return;
    this.about = ref;
    this.stopAnswering();
    this.notify();
    if (this.page === "brief" || this.page === "assets") this.readBrief();
  }

  turnTo(page: Page) {
    this.page = page;
    this.stopAnswering();
    this.stopAsking();
    this.saveSoon();
    this.notify();
    if (page !== "today") this.readProjects();
    if (page === "stacks") stacks.refresh();
    else this.readBrief();
  }

  /** The work whose brief is on screen: the selected chat's, or in Today the selected item's. */
  showing(): string | null {
    if (this.page === "stacks") return null;
    if (this.page === "brief" || this.page === "assets") return this.about;
    const row = this.rows[this.selectedIndex()];
    return row && "item" in row && row.item.kind !== "pipeline_write" && !this.loaded?.sample ? row.item.id : null;
  }

  /** What agents asked to change, and which of them work in the selected worktree. */
  async readWrites() {
    const path = this.page === "brief" ? this.chat?.worktree.path : undefined;
    try {
      const [writes, chats] = await Promise.all([loadWrites((u, o) => this.fetch(u, o)), path ? chatsIn((c, a) => this.run(c, a), path) : []]);
      this.writes = writes;
      this.answers = answersIn(writes);
      if (path === this.chat?.worktree.path) this.chats = chats;
    } catch (e) {
      console.log(`workbench: writes: ${e}`);
    }
    this.notify();
  }

  async readApprovals({ pull_requests = [] }: Brief) {
    try {
      for (const [key, found] of await loadApprovals(program, pull_requests)) approvals.set(key, found);
      this.approvalsError = "";
    } catch (e) {
      this.approvalsError = e instanceof Error ? e.message : String(e);
      console.log(`workbench: approvals: ${e}`);
    }
    this.notify();
  }

  async readReviewPages(brief: Brief) {
    // A pull request opened since the last read isn't in the list yet.
    const fresh = reviewPages && reviewPage(reviewPages.pages, brief) ? BRIEF_FRESH_MS : MISSING_PAGE_MS;
    if (reviewPages && Date.now() - reviewPages.at < fresh) return;
    try {
      reviewPages = { pages: await loadReviewPages((u, o) => this.fetch(u, o)), at: Date.now() };
      for (const view of views) view.notify();
    } catch (e) {
      console.log(`workbench: review pages: ${e}`);
    }
  }

  /** What waits for the person on the selected chat's work: what its agents and their own answers ask for, and the work itself. */
  waiting(brief: Brief | null | undefined): Item[] {
    if (this.loaded?.sample) return [];
    const refs = [this.about, brief?.ref, ...(brief?.proposals ?? []).map((p) => p.ref)];
    const pulls = (brief?.pull_requests ?? []).map((pr) => `${pr.repo.split("/").pop()}#${pr.number}`);
    const questions = (brief?.open_questions ?? []).map((q) => q.id);
    return (this.loaded?.today.items ?? []).filter((item) => {
      if (item.group !== "waiting") return false;
      if (item.kind === "pull_request") return refs.includes(item.id) || item.source.split(", ").some((pull) => pulls.includes(pull));
      if (item.kind !== "pipeline_write") return refs.includes(item.id);
      const write = this.writes.find((w) => `write:${w.id}` === item.id);
      return !!write && (this.chats.includes(write.asked_by ?? "") || questions.includes(questionOf(write) ?? ""));
    });
  }

  async readBrief(again = false) {
    if (this.page === "brief") this.readWrites();
    const ref = this.showing();
    if (!ref) return;
    const kept = briefs.get(ref);
    try {
      if (again || !kept || Date.now() - kept.at > BRIEF_FRESH_MS) {
        briefs.set(ref, { brief: await loadBrief((u, o) => this.fetch(u, o), ref), at: Date.now() });
      }
      const { brief } = briefs.get(ref)!;
      if (this.page !== "brief" && brief.open_questions?.length) await this.readWrites();
      if (brief.review) this.readReviewPages(brief);
      if (this.page === "assets") assets.load(ref, brief, again);
      if (briefs.get(ref) !== kept || brief.pull_requests?.some((pr) => !approvals.has(pullKey(pr)))) this.readApprovals(brief);
      briefErrors.delete(ref);
    } catch (e) {
      briefErrors.set(ref, e instanceof Error ? e.message : String(e));
      console.log(`workbench: brief for ${ref}: ${e}`);
    }
    this.notify();
  }

  /** Arrowing down the list passes many items; only the one it stops on is read. */
  readBriefSoon() {
    if (this.settling) this.clearTimeout(this.settling);
    this.settling = this.setTimeout(() => { this.settling = 0; this.readBrief(); }, 250);
  }

  stopAnswering() {
    this.answering = null;
    this.answerDraft = "";
    this.answerProblem = "";
  }

  async sendAnswer(question: Question) {
    const said = this.answerDraft.trim();
    if (!said || this.sending) return;
    this.sending = true;
    this.answerProblem = "";
    this.notify();
    try {
      this.answers = { ...this.answers, [question.id]: await answer((u, o) => this.fetch(u, o), question, said) };
      if (this.answering === question.id) this.stopAnswering();
      this.refresh();
    } catch (e) {
      this.answerProblem = `Not sent: ${e instanceof Error ? e.message : e}`;
    }
    this.sending = false;
    this.notify();
  }

  schedule() {
    if (this.quiet) this.clearTimeout(this.quiet);
    this.quiet = this.setTimeout(() => { this.quiet = 0; this.readProjects(); this.refresh(); }, 250);
  }

  /** A refresh the user asked for shows the spinner; background ones stay quiet. */
  ask(): Promise<void> {
    this.asked = true;
    this.notify();
    return Promise.all([this.refresh(), this.page === "stacks" ? stacks.refresh(true) : this.readBrief(true)]).then(() => {}).finally(() => { this.asked = false; this.notify(); });
  }

  /** One read at a time; a request during a read runs once more after it. */
  refresh(): Promise<void> {
    if (this.inFlight) {
      this.again = true;
      return this.inFlight;
    }
    this.inFlight = this.read().finally(() => { this.inFlight = null; this.notify(); });
    return this.inFlight;
  }

  async read() {
    do {
      this.again = false;
      try {
        this.show(await loadToday((url) => this.fetch(url)));
        this.error = "";
      } catch (e) {
        this.error = e instanceof Error ? e.message : String(e);
        console.log(`workbench: ${this.error}`);
      }
    } while (this.again);
    this.readBrief();
  }

  show(loaded: Loaded) {
    const drawn = JSON.stringify(loaded);
    if (drawn === this.drawn) return;
    this.drawn = drawn;
    this.loaded = loaded;
    this.rows = GROUPS.flatMap(({ key, title }): Row[] => {
      const items = loaded.today.items.filter((item) => item.group === key);
      return items.length ? [{ header: title, count: items.length }, ...items.map((item) => ({ item }))] : [];
    });
    this.saveSoon();
  }

  select(index: number) {
    const from = this.selectedIndex();
    // Arrow keys stop on group titles too: carry on the way they were going, or turn back at the top.
    const step = index < from ? -1 : 1;
    const row = [this.rows[index], this.rows[index + step], this.rows[index - step]].find((r) => r && "item" in r);
    if (!row || "header" in row) return;
    if (row.item.id !== this.selected) {
      this.stopAsking();
      this.stopAnswering();
    }
    this.selected = row.item.id;
    this.saveSoon();
    this.readBriefSoon();
  }

  stopAsking() {
    this.asking = null;
    this.askingOn = null;
    this.draft = "";
  }

  /** One action at a time per item. Resolves to whether it worked; `fn` may return a warning to show instead of `done`. */
  async act(item: Item, busy: string, done: string, fn: () => Promise<string | void>): Promise<boolean> {
    if (outcomes.get(item.id)?.state === "busy") return false;
    const say = (state: Outcome["state"], text: string) => {
      outcomes.set(item.id, { state, text });
      for (const view of views) view.notify();
    };
    say("busy", busy);
    try {
      const warning = await fn();
      say(warning ? "failed" : "done", warning || done);
      return true;
    } catch (e) {
      const why = e instanceof Error ? e.message : String(e);
      console.log(`workbench: ${item.id}: ${why}`);
      say("failed", why);
      return false;
    }
  }

  app: App = { run: (c, a) => this.run(c, a), exec: (p, a, o) => this.exec(p, a, o) };

  async start(item: Item, project: Project) {
    const sample = !!this.loaded?.sample;
    const started = await this.act(item, `Starting in ${project.name}`, `Started in ${project.name}`, () =>
      startThread(this.app, item, sample, project));
    if (!started || sample || this.selected !== item.id) return;
    this.showWork(item.id);
    this.turnTo("brief");
  }

  resume(item: Item) {
    const sample = !!this.loaded?.sample;
    return this.act(item, "Sending the brief", "Started", () => resumeThread(this.app, item, sample));
  }

  async openThread(item: Item) {
    try {
      await openThread((c, a) => this.run(c, a), item);
    } catch (e) {
      outcomes.set(item.id, { state: "failed", text: e instanceof Error ? e.message : String(e) });
      this.notify();
    }
  }

  async submit(item: Item) {
    const ask = this.asking;
    const note = this.draft.trim();
    if (!ask || (ASKS[ask].needsNote && !note)) return;
    const sample = !!this.loaded?.sample;
    const worked = await this.act(item, ASKS[ask].busy, ASKS[ask].done, async () => {
      if (ask === "refine") return refine(this.app, item, sample, note);
      if (sample) throw new Error("Not sent: this is sample data");
      return decide((url, options) => this.fetch(url, options), item, ask, note);
    });
    // A failed note stays in the box, to send again.
    if (worked && (this.askingOn ?? this.selected) === item.id) this.stopAsking();
    if (worked && ask !== "refine") this.refresh();
    this.notify();
  }

  selectedIndex() {
    return this.rows.findIndex((row) => "item" in row && row.item.id === this.selected);
  }

  saveSoon() {
    if (this.saving) this.clearTimeout(this.saving);
    this.saving = this.setTimeout(() => this.save(), 400);
  }

  save() {
    this.saving = 0;
    const saved: Saved = { loaded: this.loaded, selected: this.selected, page: this.page };
    storage.set("today", saved).catch((e) => console.log(`workbench: ${e}`));
  }

  render() {
    const row = this.rows[this.selectedIndex()];
    const item = row && "item" in row ? row.item : null;
    const wide = this.context.placement !== "sidebar" && this.context.width >= WIDE;
    return v_flex().size_full().children([
      this.header(),
      this.page === "stacks"
        ? stacks.draw(this.chat?.worktree ?? null)
        : this.page === "assets"
        ? assets.draw(this.about, this.about ? (briefs.get(this.about)?.brief ?? (briefErrors.has(this.about) ? null : undefined)) : null, this.context.width)
        : this.page === "brief"
        ? this.brief()
        : this.rows.length === 0
        ? this.empty()
        : (wide ? div().flex_row() : v_flex()).flex_1().min_h(0).w_full().children([
            div().flex_1().min_w(0).min_h(0).child(this.list()),
            item && this.detail(item, wide),
          ]),
      this.note(),
    ]);
  }

  header() {
    return h_flex().flex_shrink_0().px(12).py(6).gap(6).children([
      (this.context.width > 0 && this.context.width < TABS_FIT ? select(PAGES) : segmented(PAGES)).id("page").value(this.page)
        .on_change(({ value }) => this.turnTo(value as Page)),
      div().flex_1(),
      this.asked && spinner(),
      icon_button("refresh").id("refresh").variant("ghost").tooltip("Refresh").on_click(() => { this.ask(); }),
    ]);
  }

  list() {
    return list("today")
      .size_full()
      .selected(this.selectedIndex())
      .on_select(({ index }) => this.select(index))
      .on_activate(({ index }) => {
        const row = this.rows[index];
        if (row && "item" in row && row.item.url) openUrl(row.item.url);
      })
      .children(this.rows.map((row) => ("item" in row ? this.row(row.item) : this.title(row.header, row.count))));
  }

  title(title: string, count: number) {
    return h_flex().id(`group:${title}`).h(ROW).w_full().px(12).gap(6).children([
      text(title).text_size(11).font_medium().text_color("muted"),
      text(count).text_size(11).text_color("faint").tabular(),
    ]);
  }

  /** One line, with the source and age in columns. */
  row(item: Item) {
    const roomy = this.context.width >= ROOMY;
    const title = item.title.replace(/^(Review|Decide): /, "");
    return h_flex().id(item.id).h(ROW).w_full().px(12).gap(8).children([
      kindIcon(item),
      text(title).flex_1().min_w(0).truncate().text_size(12.5).tooltip(`${item.title}\n${item.source}`),
      text(roomy ? item.source : shortSource(item)).w(roomy ? 130 : 62).flex_shrink_0().truncate().text_size(11).text_color("muted"),
      text(ageOf(item.updated_at)).w(24).flex_shrink_0().text_right().text_size(11).text_color("faint").tabular(),
    ]);
  }

  origin(item: Item) {
    return h_flex().gap(6).min_w(0).children([
      kindIcon(item),
      text(`${kindOf(item).label} · ${item.source}`).min_w(0).truncate().text_size(11).text_color("muted"),
    ]);
  }

  detail(item: Item, wide: boolean) {
    const { url } = item;
    const brief = this.showing() ? briefs.get(item.id)?.brief : null;
    const failed = briefErrors.get(item.id);
    return v_flex()
      .when(wide, (el) => el.w("55%").h_full().border_l(1))
      .when(!wide, (el) => el.w_full().h("55%").border_t(1))
      .flex_shrink_0().min_h(0).border_color("separator").children([
        h_flex().flex_shrink_0().items_start().gap(4).pl(12).pr(8).pt(8).pb(6).children([
          v_flex().flex_1().min_w(0).gap(4).children([
            text(item.title).text_size(13).font_semibold().line_clamp(3),
            this.origin(item),
          ]),
          url && icon_button("external-link").id("open").variant("ghost").tooltip("Open in browser").on_click(() => openUrl(url)),
          icon_button("close").id("close").variant("ghost").tooltip("Close")
            .on_click(() => { this.selected = null; this.stopAsking(); this.saveSoon(); }),
        ]),
        this.actions(item),
        // Today's own summary stands in until the brief is read. Keyed by item, so each opens scrolled to its top.
        brief
          ? this.drawBrief(brief, true)
          : v_flex().id(`detail:${item.id}`).flex_1().min_h(0).overflow_y_scroll().px(12).pb(12).gap(8).children([
              markdown(shown(item.detail)),
              this.showing() && (failed
                ? text(`Can't read the review: ${failed}`).text_size(11).text_color("warning")
                : h_flex().gap(6).children([spinner(), text("Reading the review").text_size(11).text_color("faint")])),
            ]),
      ]);
  }

  /** In the Brief, the item's thread is the chat it shows beside, so only the decisions are left. */
  actions(item: Item, inBrief = false) {
    const thread = threadOf(item);
    // A write is already an agent's work: there is nothing to start or refine, only to send or not.
    const write = item.kind === "pipeline_write";
    const outcome = outcomes.get(item.id);
    const busy = outcome?.state === "busy";
    const ask = (key: Ask) =>
      icon_button(ASKS[key].icon).id(inBrief ? `ask:${key}:${item.id}` : `ask:${key}`).tooltip(ASKS[key].label).disabled(busy)
        .on_click(() => { this.asking = key; this.askingOn = item.id; this.draft = ""; });
    return v_flex().flex_shrink_0().gap(6).when(!inBrief, (el) => el.px(12).pb(8)).children([
      this.asking && (this.askingOn ?? this.selected) === item.id ? this.composer(item, this.asking, busy) : h_flex().flex_wrap().gap(6).children([
        ...(DECIDABLE.includes(item.kind)
          ? [
              ask("approve").variant("primary"),
              ask("request_changes"),
              !write && ask("refine").disabled(busy || !thread?.agent)
                .tooltip(thread?.agent ? "Refine: send the agent a note" : "Refine: start a thread first, it messages that agent"),
            ]
          : []),
        !inBrief && thread && !thread.agent && icon_button("send").id("resume").disabled(busy)
          .tooltip("Send the brief: the worktree is ready, but its agent hasn't had it").on_click(() => { this.resume(item); }),
        write || inBrief ? null : thread
          ? icon_button("arrow-up-right").id("thread").tooltip("Open thread").on_click(() => { this.openThread(item); })
          : icon_button("play").id("start").disabled(busy || this.projects.length === 0)
              .tooltip("Start thread: plan this with an agent in a new worktree")
              .menu([
                { header: "New worktree in" },
                ...this.projects.map((project) => ({ label: project.name, on_click: () => { this.start(item, project); } })),
              ]),
      ]),
      outcome && h_flex().gap(6).min_w(0).children([
        busy && spinner(),
        text(outcome.text).min_w(0).line_clamp(3).text_size(11).tooltip(outcome.text)
          .text_color(outcome.state === "failed" ? "warning" : "muted"),
      ]),
    ]);
  }

  composer(item: Item, ask: Ask, busy: boolean) {
    const { label, placeholder, needsNote } = ASKS[ask];
    return v_flex().gap(6).children([
      input(`note:${item.id}:${ask}`).lines(4).value(this.draft).placeholder(placeholder)
        .on_change(({ value }) => { this.draft = value; })
        .on_submit(({ value }) => { this.draft = value; return this.submit(item); }),
      h_flex().gap(6).justify_end().children([
        button("Cancel").id("cancel").variant("ghost").disabled(busy).on_click(() => this.stopAsking()),
        button(label).id("submit").variant("primary").disabled(busy || (needsNote && !this.draft.trim()))
          .on_click(() => this.submit(item)),
      ]),
    ]);
  }

  brief() {
    const brief = this.about ? briefs.get(this.about)?.brief : null;
    const waiting = this.waitingSection(brief);
    if (!brief) {
      if (waiting.length) return v_flex().id("waiting-only").flex_1().min_h(0).overflow_y_scroll().px(12).pt(4).pb(16).gap(16).children(waiting);
      if (!this.about) return blank("book", "No review for this chat", "It isn't a Workbench thread, and its worktree has no linked issue or pull request");
      const failed = briefErrors.get(this.about);
      if (failed) return blank("circle-alert", "Can't read the review", failed);
      return v_flex().flex_1().items_center().justify_center().child(spinner());
    }
    return this.drawBrief(brief, false, waiting);
  }

  waitingSection(brief: Brief | null | undefined): Child[] {
    const items = this.waiting(brief);
    return items.length === 0 ? [] : [section("Waiting on you", items.map((item) => {
      const id = `waiting:${item.id}`;
      const cut = item.detail.length > WAITING && !this.whole.has(id);
      return v_flex().id(id).gap(6).p(8).rounded(6).bg("surface").children([
        h_flex().gap(6).min_w(0).children([kindIcon(item), text(item.title).flex_1().min_w(0).text_size(12.5).line_clamp(2)]),
        markdown(cut ? `${item.detail.slice(0, WAITING).trimEnd()}…` : shown(item.detail)),
        item.detail.length > WAITING && h_flex().child(button(cut ? "Show all" : "Show less").id(`whole:${id}`).variant("ghost")
          .on_click(() => { if (!this.whole.delete(id)) this.whole.add(id); })),
        this.actions(item, true),
      ]);
    }))];
  }

  drawBrief(brief: Brief, titled: boolean, waiting: Child[] = []) {
    return briefPage({
      brief,
      titled,
      waiting,
      approvals,
      reviewUrl: reviewPages && brief.review ? reviewPage(reviewPages.pages, brief) : null,
      unread: this.approvalsError,
      answers: this.answers,
      answering: this.answering,
      draft: this.answerDraft,
      sending: this.sending,
      problem: this.answerProblem,
      whole: this.whole,
      start: (question) => { this.stopAnswering(); this.answering = question.id; },
      type: (said) => { this.answerDraft = said; },
      send: (question) => { this.sendAnswer(question); },
      cancel: () => this.stopAnswering(),
      toggle: (id) => { if (!this.whole.delete(id)) this.whole.add(id); },
    });
  }

  empty() {
    return this.error
      ? blank("circle-alert", "Can't read Today from the workbench core")
      : blank("circle-check", "Nothing for you today");
  }

  note() {
    if (this.page === "stacks") return null;
    if (this.page === "assets") return null;
    if (this.page === "brief") {
      const stale = this.about && briefs.has(this.about) && briefErrors.get(this.about);
      return stale ? this.footer("Couldn't refresh. Showing the last review.", stale) : null;
    }
    const said = this.error
      ? this.rows.length > 0 ? "Couldn't refresh. Showing the last update." : "Is the workbench daemon running?"
      : this.loaded?.sample ? "Sample data: the core has no Today yet" : "";
    return said ? this.footer(said, this.error) : null;
  }

  footer(said: string, error: string) {
    return text(said).flex_shrink_0().px(12).py(6).border_t(1).border_color("separator")
      .text_size(11).text_color(error ? "warning" : "faint").truncate().tooltip(error || said);
  }
}

function kindOf(item: Item) {
  return KINDS[item.kind] ?? { label: item.kind, icon: "circle", color: "info" as const };
}

function kindIcon(item: Item) {
  const { label, icon: name, color } = kindOf(item);
  return icon(name).w(13).h(13).flex_shrink_0().text_color(color).tooltip(label);
}

/** What fits a narrow column: "solea#1382 +1", and nothing where the icon already says it or it is a chat's id. */
function shortSource(item: Item): string {
  if (item.kind === "proposal" || item.source.startsWith("super:")) return "";
  const [first, ...more] = item.source.split(", ");
  return more.length ? `${first} +${more.length}` : first;
}

function blank(name: string, title: string, why = "") {
  return v_flex().flex_1().items_center().justify_center().gap(8).p(20).children([
    icon(name).w(16).h(16).text_color("faint"),
    text(title).text_size(12).text_color("muted").text_center(),
    why && text(why).text_size(11).text_color("faint").text_center(),
  ]);
}

function shown(detail: string): string {
  if (detail.length <= LONGEST_DETAIL) return detail;
  return `**Only the first ${LONGEST_DETAIL} of ${detail.length} characters are shown.**\n\n${detail.slice(0, LONGEST_DETAIL)}`;
}

/** The sidebar's compact age: "6m", "2h", "3d", "2w". */
function ageOf(at: string): string {
  const minutes = Math.max(1, Math.floor((Date.now() - Date.parse(at)) / 60_000));
  if (!Number.isFinite(minutes)) return "";
  if (minutes < 60) return `${minutes}m`;
  if (minutes < 1440) return `${Math.floor(minutes / 60)}h`;
  if (minutes < 10_080) return `${Math.floor(minutes / 1440)}d`;
  return `${Math.floor(minutes / 10_080)}w`;
}

export async function onCommand(id: string) {
  if (id === "brief") {
    for (const view of views) view.turnTo("brief");
    await open("sidebar", { page: "brief" });
    return;
  }
  if (id === "restack" || id === "submit" || id === "sync") {
    for (const view of views) view.turnTo("stacks");
    await open("sidebar", { page: "stacks" });
    await stacks.command(id);
    return;
  }
  if (id !== "refresh") return;
  if (views.size === 0) {
    await open("sidebar");
    return;
  }
  await Promise.all([...views].map((view) => view.ask()));
  const failed = [...views].find((view) => view.error);
  if (failed) await notify("Workbench couldn't refresh", failed.error);
}
