// How an agent reaches the product pipeline: only through the workbench core, which holds its writes for approval.

import { CORE } from "./core";

export type Exec = (
  program: string,
  args?: string[],
  options?: { cwd?: string },
) => Promise<{ code: number | null; stdout: string; stderr: string }>;

const MCP = ".mcp.json";
const SETTINGS = ".claude/settings.local.json";

// Super sets the chat's id in each agent's environment, and Claude fills it in here.
const SERVER = {
  command: "wb",
  args: ["mcp", "--url", CORE, "--session", "super:${SUPER_ENGINEERING_TERMINAL_ID}"],
};
const DIRECT = "mcp__solea-pipeline";

// The exclude list keeps both files out of the agent's commits in repositories that don't ignore them.
const WRITE = `set -e
mkdir -p .claude
printf '%s\\n' "$1" > ${MCP}
printf '%s\\n' "$2" > ${SETTINGS}
exclude=$(git rev-parse --path-format=absolute --git-path info/exclude)
mkdir -p "$(dirname "$exclude")"
for file in ${MCP} ${SETTINGS}; do
  grep -qxF "/$file" "$exclude" 2>/dev/null || printf '/%s\\n' "$file" >> "$exclude"
done`;

/**
 * Gives Claude in this worktree the workbench MCP server and takes away its own pipeline connection. Both live in
 * files because Super can't pass a chat its servers, and `claude mcp add` would reach every checkout of the repository.
 * Claude reads them when it starts, which Super does again for each message to an idle chat.
 */
export async function routeThroughCore(exec: Exec, worktree: string): Promise<void> {
  const [mcp, settings] = await Promise.all([readJson(exec, worktree, MCP), readJson(exec, worktree, SETTINGS)]);
  const before = JSON.stringify([mcp, settings]);
  mcp.mcpServers = { ...mcp.mcpServers, workbench: SERVER };
  settings.enabledMcpjsonServers = including(settings.enabledMcpjsonServers, "workbench");
  settings.permissions = { ...settings.permissions, deny: including(settings.permissions?.deny, DIRECT) };
  if (JSON.stringify([mcp, settings]) === before) return;

  const args = ["-c", WRITE, "sh", JSON.stringify(mcp, null, 2), JSON.stringify(settings, null, 2)];
  const { code, stderr } = await exec("/bin/sh", args, { cwd: worktree });
  if (code !== 0) throw new Error(`Couldn't set up the agent's pipeline access: ${stderr.trim()}`);
}

async function readJson(exec: Exec, cwd: string, file: string): Promise<any> {
  const { code, stdout } = await exec("/bin/cat", [file], { cwd });
  if (code !== 0) return {};
  try {
    return JSON.parse(stdout);
  } catch {
    throw new Error(`${file} in the agent's worktree isn't valid JSON, so its pipeline access can't be set up`);
  }
}

function including(list: string[] | undefined, value: string): string[] {
  return list?.includes(value) ? list : [...(list ?? []), value];
}
