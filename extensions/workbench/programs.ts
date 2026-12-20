// Running programs outside any one view, so closing the sidebar doesn't stop them halfway.
import { exec } from "sc";
import type { Exec } from "./pipeline";

let running = 0;
const waiting: (() => void)[] = [];

/** Two at a time: Super refuses a fifth request in flight, and the rest of the sidebar needs some too. */
export const program: Exec = async (name, args, options) => {
  if (running >= 2) await new Promise<void>((go) => waiting.push(go));
  else running++;
  try {
    return await exec(name, args, options);
  } finally {
    const next = waiting.shift();
    if (next) next();
    else running--;
  }
};

export async function graphql(exec: Exec, query: string, variables: Record<string, string> = {}): Promise<any> {
  const args = Object.entries(variables).flatMap(([name, value]) => ["-f", `${name}=${value}`]);
  return JSON.parse(await output(exec, "gh", ["api", "graphql", "-f", `query=${query}`, ...args])).data;
}

export async function output(exec: Exec, program: string, args: string[], cwd?: string): Promise<string> {
  const { code, stdout, stderr } = await exec(program, args, cwd ? { cwd } : {});
  if (code !== 0) throw new Error(stderr.trim() || `${program} failed`);
  return stdout;
}
