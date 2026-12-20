// Calls to the workbench core, the daemon `wb` starts.

type Options = { method?: string; headers?: Record<string, string>; body?: string };
export type Fetch = (url: string, options?: Options) => Promise<{ status: number; body: string }>;

// The daemon's default port; extensions can't read WB_PORT or ~/.workbench/config.yaml.
export const CORE = "http://127.0.0.1:7317";

export class CoreError extends Error {
  constructor(readonly status: number, message: string) {
    super(message);
  }
}

/** GETs a route, or POSTs `body` to it. Throws the core's own reason when it refuses. */
export async function ask(fetch: Fetch, path: string, body?: unknown): Promise<any> {
  const answer = await fetch(
    CORE + path,
    body === undefined
      ? undefined
      : { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) },
  );
  if (answer.status !== 200) throw new CoreError(answer.status, reason(answer.body) ?? `the core answered ${answer.status}`);
  return JSON.parse(answer.body);
}

function reason(body: string): string | undefined {
  try {
    return JSON.parse(body).error;
  } catch {
    return undefined;
  }
}
