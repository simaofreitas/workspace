// The pipeline's brief for a piece of work, as the core's GET /pipeline/brief returns it, and answers to its questions.
import { ask, type Fetch } from "./core";

type Text = string | null | undefined;
export type Signal = {
  quote?: Text; summary?: Text; details?: Text; source?: Text; source_link?: Text; speaker_role?: Text; company?: Text; url?: Text;
};
export type Proposal = { ref?: string; name: string; status?: Text; url?: Text; body?: Text };
export type Question = { id: string; question: string; context?: Text; options?: Text; blocking?: boolean };
export type Finding = { title: string; severity?: Text; file?: Text; line?: number | null; detail?: Text; fix?: Text };
/** The reviewer agent's review of a change. */
export type Review = {
  verdict?: Text; summary?: Text; risk_level?: Text; stale?: boolean;
  previews?: { url: string; title?: Text; pr?: Text }[];
  findings?: Finding[]; questions?: string[]; checklist?: { item: string; done?: boolean; note?: Text }[];
};
export type Brief = {
  review?: Review | null;
  ref?: string;
  item?: { kind: string; value: string };
  issue?: { identifier: string; title?: Text; url?: Text; state?: Text; priority?: Text } | null;
  opportunity?: { name: string; summary?: Text; customers?: number; evidence?: number; url?: Text } | null;
  signal?: Signal | null;
  signals?: Signal[];
  proposals?: Proposal[];
  designs?: { title?: Text; url?: Text }[];
  open_questions?: Question[];
  decisions?: { decision: string; why?: Text; url?: Text }[];
  pull_requests?: {
    repo: string; number: number; url?: Text; author?: Text; draft?: boolean;
    failing_checks?: unknown[]; conflicts?: boolean; behind_main?: boolean; unresolved?: unknown[];
  }[];
  picked_up_by?: { email?: Text } | null;
  can_answer_questions?: boolean;
  note?: Text;
};

/** An answer sent for approval, from the core's record of pipeline writes. */
export type Answer = { state: "pending" | "sent" | "done" | "failed" | "denied"; text: string; said: string };

export async function loadBrief(fetch: Fetch, ref: string): Promise<Brief> {
  const brief = await ask(fetch, `/pipeline/brief?item=${encodeURIComponent(ref)}`);
  if (!brief || typeof brief !== "object" || Array.isArray(brief)) throw new Error("the core sent no brief");
  return brief;
}

/** Where each pull request's review page is: its change key by `repo#number`, and the pipeline's address. */
export type ReviewPages = { keys: Map<string, string>; pipeline: string };

export async function loadReviewPages(fetch: Fetch): Promise<ReviewPages> {
  const [{ url }, { changes = [] }] = await Promise.all([
    ask(fetch, "/pipeline"),
    // The tool has no lookup by pull request, and the whole list is quicker than one change's context.
    ask(fetch, "/pipeline/read", { tool: "list_changes", arguments: { limit: 200 } }),
  ]);
  const keys = new Map<string, string>();
  for (const change of changes) for (const pull of change.pull_requests ?? []) keys.set(pull, change.change);
  return { keys, pipeline: url };
}

export function reviewPage({ keys, pipeline }: ReviewPages, brief: Brief): string | null {
  for (const { repo, number } of brief.pull_requests ?? []) {
    const key = keys.get(`${repo.split("/").pop()}#${number}`);
    if (key) return `${pipeline}/reviews/change?key=${encodeURIComponent(key)}`;
  }
  return null;
}

const TOOL = "answer_question";

/** A change to the pipeline that someone asked for. `asked_by` is `super:<chat>` for an agent in Super. */
export type Write = { id: string; tool: string; state: string; asked_by?: string; arguments?: Record<string, any>; answer?: Text };

/** The core's record of them, newest first. */
export function loadWrites(fetch: Fetch): Promise<Write[]> {
  return ask(fetch, "/pipeline/writes");
}

/** The question a write answers, if that is what it does. */
export function questionOf(write: Write): string | undefined {
  return write.tool === TOOL ? write.arguments?.question_id : undefined;
}

/** The newest answer to each question, by question id. */
export function answersIn(writes: Write[]): Record<string, Answer> {
  const answers: Record<string, Answer> = {};
  for (const write of writes) {
    const id = questionOf(write);
    if (id && !answers[id]) answers[id] = answerOf(write);
  }
  return answers;
}

/** Asks for the answer to go out. The core holds it under Waiting on you until it's approved there. */
export async function answer(fetch: Fetch, question: Question, text: string): Promise<Answer> {
  const write = await ask(fetch, "/pipeline/proposed", {
    from: "super:workbench",
    tool: TOOL,
    arguments: { question_id: question.id, question: question.question, answer: text },
    why: "You wrote this answer in the Brief.",
  });
  return answerOf(write);
}

function answerOf(write: any): Answer {
  return { state: write.state, text: write.arguments?.answer ?? "", said: write.answer ?? "" };
}
