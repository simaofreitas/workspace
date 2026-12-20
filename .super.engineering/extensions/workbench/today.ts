// The only module that talks to the workbench core.
import sample from "./fixtures/today";

export type Group = "waiting" | "running" | "new";

/**
 * `id` is the core's origin reference, such as `linear:SOL-5640`; `detail` is markdown; `branch` is what a new
 * worktree for the item is named after, when the item has one.
 */
export type Item = {
  id: string;
  group: Group;
  kind: string;
  title: string;
  source: string;
  url: string | null;
  updated_at: string;
  detail: string;
  branch?: string;
};

export type Today = { generated_at: string; items: Item[] };
export type Loaded = { today: Today; sample: boolean };

export type Decision = "approve" | "request_changes";

type Options = { method?: string; headers?: Record<string, string>; body?: string };
type Fetch = (url: string, options?: Options) => Promise<{ status: number; body: string }>;

// The daemon's default port; extensions can't read WB_PORT or ~/.workbench/config.yaml.
const CORE = "http://127.0.0.1:7317";
const GROUPS: Group[] = ["waiting", "running", "new"];

/** A 404 means this core has no Today endpoint yet, so the sample stands in. Any other failure throws. */
export async function loadToday(fetch: Fetch): Promise<Loaded> {
  const { status, body } = await fetch(`${CORE}/today`);
  if (status === 404) return { today: parse(sample), sample: true };
  if (status !== 200) throw new Error(`the core answered ${status}`);
  return { today: parse(JSON.parse(body)), sample: false };
}

/** Sends the person's decision to the core, which writes it to the pipeline and keeps a record. */
export async function decide(fetch: Fetch, item: Item, decision: Decision, note: string): Promise<void> {
  const { status, body } = await fetch(`${CORE}/today/decisions`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ item: item.id, decision, note }),
  });
  if (status === 404) throw new Error("Not sent: the core can't record decisions yet");
  if (status !== 200) throw new Error(`Not done: ${reason(body) ?? `the core answered ${status}`}`);
}

function reason(body: string): string | undefined {
  try {
    return JSON.parse(body).error;
  } catch {
    return undefined;
  }
}

function parse(value: any): Today {
  if (!Array.isArray(value?.items)) throw new Error("the core's Today has no items");
  for (const item of value.items) {
    const texts = [item?.id, item?.kind, item?.title, item?.source, item?.updated_at, item?.detail];
    if (!texts.every((t) => typeof t === "string") || !GROUPS.includes(item.group)) {
      throw new Error(`the core sent an item this version can't show: ${item?.id ?? "no id"}`);
    }
  }
  return value;
}
