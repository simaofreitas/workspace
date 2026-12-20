// Today, and the person's decisions on it.
import { ask, CoreError, type Fetch } from "./core";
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

const GROUPS: Group[] = ["waiting", "running", "new"];

/** A 404 means this core has no Today endpoint yet, so the sample stands in. Any other failure throws. */
export async function loadToday(fetch: Fetch): Promise<Loaded> {
  try {
    return { today: parse(await ask(fetch, "/today")), sample: false };
  } catch (e) {
    if (e instanceof CoreError && e.status === 404) return { today: parse(sample), sample: true };
    throw e;
  }
}

/** Sends the person's decision to the core, which writes it to the pipeline and keeps a record. */
export async function decide(fetch: Fetch, item: Item, decision: Decision, note: string): Promise<void> {
  try {
    await ask(fetch, "/today/decisions", { item: item.id, decision, note });
  } catch (e) {
    throw new Error(`Not done: ${e instanceof Error ? e.message : e}`);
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
