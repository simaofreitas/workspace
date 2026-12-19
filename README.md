# workspace

A local agent workbench. `wb` runs coding agents (Claude Code, Codex, agy) in **threads**: each thread's agent works in its own git worktree, on your machine, with your own sign-in. Everything it does is recorded as numbered events in one SQLite file, so you can close the terminal and pick the thread up again with `wb watch`.

This is milestone 1 of the [build plan](https://claude.ai/artifact/MKmDACb1HbGXXSRwLVprSg): one agent per thread, from the CLI.

## Install

Needs Rust 1.90 or later, git, and Node.js (the Claude Code and Codex adapters run through `npx`).

```sh
git clone git@github.com:simaofreitas/workspace.git
cd workspace
cargo install --path crates/workbench
```

That installs `wb` (and `wb-fake-agent`, a stand-in agent for trying things out) into `~/.cargo/bin`.

Sign in to the agents you'll use the usual way, once: `claude` for Claude Code, `codex login` for Codex. Don't set `ANTHROPIC_API_KEY`; `wb` removes it from the agent's environment anyway, so Claude Code bills your plan rather than the API.

## Use

```sh
cd ~/code/solea                      # any git repository
wb start "Fix the sort order on the route problems list"
```

`wb` fetches the repository's default branch (usually `origin/main`), cuts a worktree from it on a branch named `wb/<thread>/agent`, starts Claude Code there, and prints its work as it goes. Your own checkout is never touched. To build on what you have locally instead, use `--here` (your checkout's commit) or `--from <branch, tag or sha>`. When it asks permission (to edit a file, run a command), answer inline: `y`, `a` for always, or `n`. When its turn ends:

```sh
wb say thr_k3m9pq2x7c1a "Also add a test for the empty list"
wb stop thr_k3m9pq2x7c1a
```

| Command | What it does |
| --- | --- |
| `wb start "<task>"` | Start a thread in the current repository, from its freshly fetched default branch. `--here` starts from your checkout's commit, `--from <ref>` from any branch, tag or sha. `-a codex` or `-a agy` picks another agent, `--repo <path>` another repository, `--no-repo` a scratch folder, `-d` returns without following |
| `wb threads` | List threads, newest first, with their status and event count |
| `wb watch <thread>` | Follow a thread live from the beginning, or `--after <seq>` |
| `wb say <thread> "<text>"` | Send the agent a message and follow its next turn |
| `wb gate <gate> allow\|always\|deny` | Answer a permission request from another terminal |
| `wb stop <thread>` | Stop the thread's agent |
| `wb daemon` | Run the daemon in the foreground (other commands start it in the background when needed) |

The worktree is yours to inspect, run, commit from or open in Zed: it's under `~/.workbench/worktrees/<thread>/agent`.

## Configure

Optional, in `~/.workbench/config.yaml` (or `$WB_HOME/config.yaml`):

```yaml
default_agent: claude
port: 7317
agents:
  claude: npx -y @agentclientprotocol/claude-agent-acp
  codex: npx -y @zed-industries/codex-acp
  agy: agy acp
  fake: wb-fake-agent        # try wb without signing in to anything
```

Any agent that speaks the [Agent Client Protocol](https://agentclientprotocol.com) can be added by its command.

## How it works

- **Daemon.** `wb` talks to a daemon on `127.0.0.1:7317`, which it starts in the background on first use (logs in `~/.workbench/daemon.log`). The daemon owns the agent processes, so they keep running when you close the terminal, but not when the daemon stops: threads left running are marked stopped when it starts again.
- **Agents over ACP.** Each session starts its agent with the [`agent-client-protocol`](https://crates.io/crates/agent-client-protocol) crate, in the session's worktree. Streamed text, tool calls and plans become events; permission requests become gates a person answers.
- **Events.** Each thread's events are numbered from 1 with no gaps. `GET /threads/{id}/feed?after=n` streams them as server-sent events, backlog first, so a client that reconnects misses nothing. The desktop app will use the same API.
- **Local only.** Nothing leaves the machine except what the agents themselves send to their providers.

Code: `crates/workbench/src`: `schema.rs` (records), `store.rs` (SQLite), `daemon.rs` (state), `runner.rs` (one ACP session), `api.rs` (HTTP), `client.rs` and `bin/wb.rs` (CLI), `bin/fake_agent.rs`.

## Develop

```sh
cargo test                 # unit tests, plus a thread run end to end against wb-fake-agent
cargo clippy --all-targets
```

## Next

Milestone 2: several agents per thread with roles from config, artifacts passed between them, and blind reviewers, ending with a real `solea-code-reviewer` benchmark replay. Then the GPUI app, the pipeline over MCP, GitHub through `gh`, and dev VMs as targets.
