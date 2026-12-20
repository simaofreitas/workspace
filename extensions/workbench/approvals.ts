// Who has approved a pull request, read from GitHub because the pipeline's brief doesn't say.
import type { Exec } from "./pipeline";
import { graphql } from "./programs";

export type Approvals = {
  /** GitHub won't merge it without one more approval. */
  needed: boolean;
  /** Each reviewer's last word. `old` when there are commits after it. */
  given: { who: string; approved: boolean; old: boolean }[];
  asked: string[];
};

type Pull = { repo: string; number: number };

export function pullKey({ repo, number }: Pull): string {
  return `${repo}#${number}`;
}

const FIELDS = `headRefOid reviewDecision
  latestOpinionatedReviews(first:20){nodes{state author{login} commit{oid}}}
  reviewRequests(first:20){nodes{requestedReviewer{... on User{login} ... on Bot{login} ... on Mannequin{login} ... on Team{name}}}}`;

export async function loadApprovals(exec: Exec, pulls: Pull[]): Promise<Map<string, Approvals>> {
  if (!pulls.length) return new Map();
  const asks = pulls.map(({ repo, number }, i) => {
    const [owner, name] = repo.split("/");
    return `p${i}:repository(owner:${JSON.stringify(owner)},name:${JSON.stringify(name)}){pullRequest(number:${Number(number)}){${FIELDS}}}`;
  });
  const data = await graphql(exec, `{${asks.join(" ")}}`);
  return new Map(pulls.flatMap((pull, i): [string, Approvals][] => {
    const found = data[`p${i}`]?.pullRequest;
    if (!found) return [];
    return [[pullKey(pull), {
      needed: found.reviewDecision === "REVIEW_REQUIRED",
      given: found.latestOpinionatedReviews.nodes
        .filter((r: any) => r.state === "APPROVED" || r.state === "CHANGES_REQUESTED")
        .map((r: any) => ({ who: r.author?.login ?? "Someone", approved: r.state === "APPROVED", old: !!r.commit && r.commit.oid !== found.headRefOid })),
      asked: found.reviewRequests.nodes.map((r: any) => r.requestedReviewer?.login ?? r.requestedReviewer?.name).filter(Boolean),
    }]];
  }));
}
