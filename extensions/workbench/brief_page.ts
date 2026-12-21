import { badge, button, div, h_flex, icon, icon_button, input, markdown, openUrl, spinner, text, v_flex } from "sc";
import { pullKey, type Approvals } from "./approvals";
import type { Answer, Brief, Finding, Question, Signal } from "./brief";

export type Child = ReturnType<typeof div> | null | false | undefined | "";

const QUOTES = 3;
const PITCH = 600;

export type BriefPage = {
  brief: Brief;
  /** The title already shows above the page. */
  titled: boolean;
  /** What waits for the person's approval, shown first. */
  waiting: Child[];
  approvals: Map<string, Approvals>;
  /** The review's page in the pipeline, where its questions are answered. */
  reviewUrl: string | null;
  /** Why the approvals couldn't be read. */
  unread: string;
  answers: Record<string, Answer>;
  /** The question being answered, and the text so far. */
  answering: string | null;
  draft: string;
  sending: boolean;
  problem: string;
  whole: Set<string>;
  start(question: Question): void;
  type(text: string): void;
  send(question: Question): void;
  cancel(): void;
  toggle(id: string): void;
};

export function briefPage(page: BriefPage) {
  const { brief } = page;
  const sections = [
    ...review(page),
    problem(brief),
    customers(brief),
    ...(brief.proposals ?? []).map((proposal, i) => {
      const id = proposal.ref ?? `proposal:${i}`;
      const body = proposal.body?.trim() ?? "";
      const cut = body.length > PITCH && !page.whole.has(id);
      return section("Proposal", [
        h_flex().gap(6).min_w(0).children([
          link(`pitch:${id}`, proposal.name, proposal.url),
          proposal.status && badge(proposal.status).flex_shrink_0(),
        ]),
        body && markdown(cut ? `${body.slice(0, PITCH).trimEnd()}…` : body),
        body.length > PITCH &&
          h_flex().child(button(cut ? "Show all" : "Show less").id(`whole:${id}`).variant("ghost").on_click(() => page.toggle(id))),
      ]);
    }),
    some(brief.designs) && section("Designs", brief.designs!.map((d, i) => link(`design:${i}`, d.title || "Design", d.url))),
    some(brief.open_questions) && section("Open questions", brief.open_questions!.map((q) => question(page, q))),
    some(brief.decisions) && section("Decided", brief.decisions!.map((d, i) =>
      v_flex().gap(2).children([link(`decision:${i}`, d.decision, d.url), d.why && quiet(d.why)]))),
    some(brief.pull_requests) && section("Open pull requests", [...brief.pull_requests!.map((pr) => v_flex().gap(4).children([
      h_flex().flex_wrap().gap(6).min_w(0).children([
        link(`pr:${pr.repo}#${pr.number}`, `${pr.repo}#${pr.number}`, pr.url),
        pr.draft && badge("Draft"),
        some(pr.failing_checks) && badge(`${pr.failing_checks!.length} failing`).color("error"),
        pr.conflicts && badge("Conflicts").color("error"),
        pr.behind_main && badge("Behind main"),
        some(pr.unresolved) && badge(`${pr.unresolved!.length} unresolved`).color("warning"),
        pr.author && text(pr.author).flex_shrink_0().text_size(11).text_color("faint"),
      ]),
      ...approvalsOf(page.approvals.get(pullKey(pr))),
    ])), page.unread && text(`Can't read who approved them: ${page.unread}`).text_size(11).text_color("warning").line_clamp(3)]),
  ].filter(Boolean) as Child[];
  return v_flex().id(`brief:${brief.ref ?? ""}`).flex_1().min_h(0).overflow_y_scroll().px(12).pt(4).pb(16).gap(16).children([
    ...page.waiting,
    !page.titled && heading(brief),
    ...sections,
    !brief.review && !brief.opportunity && !brief.signal && !some(brief.proposals) &&
      quiet("No Opportunity or Proposal is linked to this, so the pipeline has no problem, quotes or pitch for it."),
    brief.note && quiet(brief.note),
  ]);
}

function approvalsOf(found: Approvals | undefined): Child[] {
  if (!found) return [];
  const line = (name: string, color: "success" | "error" | "warning" | "muted", said: string) =>
    h_flex().pl(8).gap(6).min_w(0).children([
      icon(name).w(12).h(12).flex_shrink_0().text_color(color),
      text(said).min_w(0).truncate().text_size(11).text_color("muted").tooltip(said),
    ]);
  const { given, asked, needed } = found;
  return [
    ...given.map(({ who, approved, old }) => approved
      ? line("check", old ? "warning" : "success", `${who} approved${old ? ", before the newest commits" : ""}`)
      : line("comment", "error", `${who} asked for changes${old ? ", before the newest commits" : ""}`)),
    some(asked) && line("eye", "muted", `Waiting for ${asked.join(", ")}`),
    needed ? line("eye", "warning", "Needs an approval to merge") : !given.length && !asked.length && line("eye", "muted", "No review yet"),
  ];
}

function heading({ issue, item, proposals, signal, picked_up_by }: Brief) {
  const title = issue
    ? [issue.identifier, issue.title].filter(Boolean).join(" · ")
    : proposals?.[0]?.name ?? signal?.summary ?? item?.value ?? "Review";
  return v_flex().gap(6).children([
    link("heading", title, issue?.url).font_semibold(),
    issue && h_flex().flex_wrap().gap(6).children([
      issue.state && badge(issue.state),
      issue.priority && badge(issue.priority),
    ]),
    picked_up_by?.email && text(`Picked up by ${picked_up_by.email}`).text_size(11).text_color("warning"),
  ]);
}

function review({ brief: { review }, whole, toggle, reviewUrl }: BriefPage): Child[] {
  if (!review) return [];
  const steps = (review.checklist ?? []).filter((step) => !step.done);
  return [
    section("Review", [
      review.verdict && markdown(`**${review.verdict}**`),
      h_flex().flex_wrap().gap(6).children([
        review.risk_level && badge(`${review.risk_level} risk`).color(SEVERITY[review.risk_level] ?? "info"),
        review.stale && badge("Before the newest commits").color("warning"),
      ]),
      review.summary && markdown(review.summary),
      reviewUrl && link("review-page", "Open the review", reviewUrl),
    ]),
    some(review.findings) && section("Findings", review.findings!.map((f, i) => finding(f, `finding:${i}`, whole, toggle))),
    some(review.questions) && section("The reviewer asks", [
      ...review.questions!.map((q) => markdown(`- ${q}`)),
      reviewUrl ? link("review-answer", "Answer on the review page", reviewUrl) : quiet("Answer these on the change's review page in the pipeline."),
    ]),
    !!steps.length && section("Still to check", steps.map((step) =>
      v_flex().gap(2).children([markdown(`- ${step.item}`), step.note && v_flex().pl(12).child(quiet(step.note))]))),
  ];
}

const SEVERITY: Record<string, "error" | "warning" | "info"> = { Critical: "error", High: "error", Medium: "warning", Low: "info" };

function finding(f: Finding, id: string, whole: Set<string>, toggle: (id: string) => void) {
  const open = whole.has(id);
  const where = f.file ? `${f.file}${f.line ? `:${f.line}` : ""}` : "";
  return v_flex().gap(4).children([
    h_flex().id(id).items_start().gap(6).cursor_pointer().on_click(() => toggle(id)).children([
      icon(open ? "chevron-down" : "chevron-right").flex_shrink_0().w(12).h(12).mt(3).text_color("faint"),
      v_flex().flex_1().min_w(0).child(markdown(f.title)),
      f.severity && badge(f.severity).color(SEVERITY[f.severity] ?? "info").flex_shrink_0(),
    ]),
    where && text(where).pl(18).text_size(11).font_mono().text_color("faint").truncate().tooltip(where),
    open && v_flex().pl(18).gap(6).children([f.detail && markdown(f.detail), f.fix && markdown(`**Fix:** ${f.fix}`)]),
  ]);
}

function problem({ opportunity, signal }: Brief) {
  if (opportunity) {
    return section("Problem", [
      link("problem", opportunity.name, opportunity.url),
      opportunity.summary && quiet(opportunity.summary),
      h_flex().flex_wrap().gap(6).children([
        !!opportunity.customers && badge(count(opportunity.customers, "customer")),
        !!opportunity.evidence && badge(count(opportunity.evidence, "Signal")),
      ]),
    ]);
  }
  return signal && section("Problem", [link("problem", signal.summary || "Signal", signal.url), signal.details && quiet(signal.details)]);
}

function customers({ signal, signals = [] }: Brief) {
  const said = [...(signal ? [signal] : []), ...signals].filter((s) => s.quote || s.summary);
  if (!said.length) return null;
  return section("What customers said", [
    ...said.slice(0, QUOTES).map(quote),
    said.length > QUOTES && text(`and ${said.length - QUOTES} more`).text_size(11).text_color("faint"),
  ]);
}

function quote(signal: Signal, i: number) {
  const role = signal.speaker_role && signal.speaker_role !== "Unknown" ? signal.speaker_role : "";
  const who = [role, signal.company].filter(Boolean).join(" at ");
  const from = [who, signal.source].filter(Boolean).join(" · ");
  return v_flex().pl(8).gap(2).border_l(2).border_color("border").children([
    text(`“${(signal.quote || signal.summary || "").trim()}”`).text_size(12.5),
    from && (signal.source_link
      ? link(`quote:${i}`, from, signal.source_link).text_size(11)
      : text(from).text_size(11).text_color("faint")),
  ]);
}

function question(page: BriefPage, q: Question) {
  const sent = page.answers[q.id];
  const waiting = sent && (sent.state === "pending" || sent.state === "sent");
  const closed = waiting || sent?.state === "done";
  const open = page.answering === q.id;
  return v_flex().id(`question:${q.id}`).gap(4).children([
    h_flex().items_start().gap(6).children([
      text(q.question).flex_1().min_w(0).text_size(12.5),
      q.blocking && badge("Blocking").color("warning").flex_shrink_0(),
      page.brief.can_answer_questions !== false && !closed && !open &&
        icon_button("edit").id(`answer:${q.id}`).variant("ghost").tooltip("Answer").on_click(() => page.start(q)),
    ]),
    q.context && quiet(q.context),
    q.options && quiet(`Options: ${q.options}`),
    sent && text(`“${sent.text}”`).text_size(12).text_color("muted"),
    waiting && text("Waiting for your approval").text_size(11).text_color("warning"),
    sent?.state === "done" && text("Answered").text_size(11).text_color("success"),
    (sent?.state === "denied" || sent?.state === "failed") && text(sent.said || "Not sent").text_size(11).text_color("warning"),
    open && v_flex().gap(6).children([
      input(`answer-text:${q.id}`).lines(4).value(page.draft).placeholder("Your answer")
        .on_change(({ value }) => page.type(value)).on_submit(({ value }) => { page.type(value); page.send(q); }),
      page.problem && text(page.problem).text_size(11).text_color("warning"),
      h_flex().gap(6).justify_end().children([
        page.sending && spinner(),
        button("Cancel").id("answer-cancel").variant("ghost").disabled(page.sending).on_click(() => page.cancel()),
        button("Send for approval").id("answer-send").variant("primary").disabled(page.sending || !page.draft.trim())
          .on_click(() => page.send(q)),
      ]),
    ]),
  ]);
}

export function section(title: string, body: Child[]) {
  return v_flex().gap(6).children([text(title).text_size(11).font_medium().text_color("muted"), ...body]);
}

function link(id: string, label: string, url: string | null | undefined) {
  const line = div().id(`link:${id}`).min_w(0).text_size(12.5).child(text(label));
  if (!url || !/^https?:\/\//.test(url)) return line;
  return line.text_color("accent").cursor_pointer().hover((s) => s.underline()).tooltip(url).on_click(() => openUrl(url));
}

function quiet(said: string) {
  return text(said.trim()).text_size(12).text_color("muted");
}

function count(n: number, what: string) {
  return `${n} ${what}${n === 1 ? "" : "s"}`;
}

function some(list: unknown[] | undefined): boolean {
  return !!list?.length;
}
