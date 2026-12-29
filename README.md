# workspace

A local agent workbench. `wb` runs coding agents (Claude Code, Codex, agy) in **threads**: one piece of work, moving through stages, with one or more agents on it. Each agent works in its own git worktree, on your machine, with your own sign-in. Agents hand work to each other as **artifacts** (a plan, findings, a review) through a small MCP server the workbench gives each of them. Everything is recorded as numbered events in one SQLite file, so you can close the terminal and pick a thread up again with `wb watch`. When it's done, `wb ship` opens the pull request, as part of a stack when the thread was built on another.

This is milestone 2 of the [build plan](https://claude.ai/artifact/MKmDACb1HbGXXSRwLVprSg): several agents per thread, artifacts, gates, and stacked pull requests.

## Install

Needs Rust 1.90 or later, git, and Node.js (the Claude Code and Codex adapters run through `npx`). To ship pull requests, the GitHub CLI signed in (`gh auth login`), and for stacks its extension: `gh extension install github/gh-stack`.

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

`wb` fetches the repository's default branch (usually `origin/main`), makes the thread's branch `wb/<thread>` from it, cuts a worktree for the agent, starts Claude Code there, and prints its work as it goes. Your own checkout is never touched. When it asks permission (to edit a file, run a command), answer inline: `y`, `a` for always, or `n`. When its turn ends, talk to it or finish:

```sh
wb say thr_k3m9pq2x7c1a "Also add a test for the empty list"
wb stop thr_k3m9pq2x7c1a             # done: its work is committed to wb/thr_k3m9pq2x7c1a
wb ship thr_k3m9pq2x7c1a             # push it and open a draft pull request
```

### Several agents on one thread

```sh
wb start -t feature "Let office staff bulk-reschedule a technician's visits"
```

The built-in `feature` type runs four stages: a **planner** publishes a plan, an **implementer** builds it with tests, a **reviewer** on Codex reviews the branch against the plan, and then you **approve**. Each stage's agents start from the thread branch as the stage before left it, and what they commit is merged back. Use `-a codex` to put a different agent in the `default` roles, and define your own types in the config.

### Work from the product pipeline

Sign in once, then start a thread from an issue, a pull request, or a link to a change, Opportunity, Proposal or Signal:

```sh
wb pipeline login                    # opens the pipeline's Google sign-in; allow "Solea workbench"
wb start --work SOL-5640             # the brief says what to do; add a task to say more
wb start --work SOL-5640 "Start with the API, leave the web app for later"
```

The daemon reads the work's brief from the pipeline's MCP server (`get_work_brief`) as you: the issue, its Opportunity with the customers' own words, the Proposal's pitch, designs, open questions and decisions, and the pull requests already open. It keeps the brief on the thread as a `brief` artifact, puts it ahead of the task in every agent's prompt, names the thread after the issue, and watches the issue (`linear:SOL-5640`). If the pipeline can't be read, the thread starts anyway and its feed says why.

`wb pipeline brief SOL-5640` prints a brief as the agents get it (`--json` for the raw result); `wb pipeline brief` alone lists your open issues. `wb pipeline status` and `wb pipeline logout` do what they say; logging out forgets the sign-in on this machine, and disconnecting it on the pipeline's Tokens page ends it there.

`GET /today` on the daemon is what waits on you, read live from the pipeline as you: changes waiting on your review and Proposals in artifact review (Waiting on you), your started issues and any issue a thread is on (Running), your unstarted issues and Signals that need a human (New). The pipeline's own Today, the list its console shows, adds what those miss, such as a new Opportunity or your own change to merge, and what you marked done there leaves this one too. It only reads. A source it can't read is named in `problems` and the rest still show.

`/console/api/<path>` on the daemon makes the pipeline console's own page calls (`/api/<path>`) as you, and `/console/picture` brings people's pictures, which is how the `workbench` extension runs the console's real web app in Super: Today and the selected branch's review in the sidebar, and the whole console in a tab. `extensions/workbench/install.sh` builds it from product-pipeline's `origin/main` (or `PIPELINE`, a checkout's files as they are). The pipeline takes the daemon's sign-in on its `/api` calls, with each one's own role and page checks. Pick up there has a super.engineering row first: it makes a new worktree in the repo's project (on the pull request's branch for a PR) and starts a Claude chat in it on `/solea:pick-up <work> --here`, which is why the extension asks for `app.write`, `agents` and `exec` (the project's setup scripts).

Agents never hold the pipeline sign-in. The `workbench` MCP server gives them `pipeline_read`, which runs the pipeline's read-only tools as you, and `pipeline_write`, which runs nothing: the write waits in Today under Waiting on you until you approve or deny it (`POST /today/decisions` with `write:<id>`), and every write is kept in `GET /pipeline/writes`. An agent outside the workbench, such as one in Super, can use the same tools with `wb mcp --url http://127.0.0.1:7317 --session super:<chat>`.

The sign-in is OAuth with PKCE against the pipeline's own server: the workbench registers itself, catches the browser's redirect on a loopback port, and keeps the tokens in `~/.workbench/pipeline.json`, readable only by you. Only the daemon refreshes them (each refresh token works once), and agents never see them.

### Stacks

Start a thread from another thread's branch, or from your own branch, and its pull request stacks on that one's:

```sh
wb start "Add the bulk reschedule API"                               # thr_a, from origin/main
wb start --from wb/thr_a "Use the bulk reschedule API in the web app"   # thr_b, on top of thr_a
wb ship thr_a                        # draft PR against main
wb ship thr_b                        # stacked on thr_a's PR, with gh stack link
```

`--here` starts from your checkout instead, and ships stacked on your current branch.

| Command | What it does |
| --- | --- |
| `wb start "<task>"` | Start a thread in the current repository, from its freshly fetched default branch. `--work <item>` picks up an issue, pull request or pipeline link with its brief. `-t <type>` picks a thread type (`task` by default, `feature`, or your own); `-a <agent>` the agent for `default` roles; `--here` or `--from <ref>` another base; `--repo <path>` another repository; `--no-repo` a scratch folder; `-d` returns without following |
| `wb threads` | List threads, newest first |
| `wb thread <thread>` | Show its stages, sessions, worktrees, artifacts and pull request |
| `wb watch <thread>` | Follow a thread live from the beginning, or `--after <seq>` |
| `wb say <thread> "<text>"` | Message the running agent, or `--to <role>` one of several |
| `wb gate <gate> <answer>` | Answer from another terminal: `allow`, `always` or `deny` a permission; `approve` or `reject` a stage |
| `wb artifacts <thread> [id]` | List a thread's artifacts, or read one |
| `wb ship <thread>` | Commit what's left, push the thread branch and open a draft pull request, stacked if the thread started on another branch; `--ready` for ready for review |
| `wb stop <thread>` | Stop the thread's agents and the stages after them |
| `wb pipeline login` | Sign in to the product pipeline in the browser (`--no-browser` prints the address); also `status`, `logout`, and `brief [item]` |
| `wb daemon` | Run the daemon in the foreground (other commands start it in the background when needed) |
| `wb daemon install` | macOS: start the daemon when you log in, and again if it stops (a launchd agent); `wb daemon uninstall` undoes it |

Worktrees live under `~/.workbench/worktrees/<thread>/<stage>-<role>`: inspect them, run them, or open them in Zed.

## Desktop app (early)

![A review thread waiting for approval](docs/app-review.png)

`crates/workbench-app` is the GPUI app, built on [GPUI Kit](https://gpui-kit.com). It talks to the same daemon as `wb`, so the two can be used side by side:

```sh
cargo install --path crates/workbench-app     # installs wb-app beside wb
wb-app                                         # or wb-app thr_k3m9pq2x7c1a to open on a thread
```

Threads waiting on you, running and done are on the left. The selected thread is in the middle: its stages, each agent with its worktree, the questions waiting for you with their buttons, and the conversation with a box to message the agent. Its live events are on the right. Ship and Stop do what `wb ship` and `wb stop` do. It starts the daemon through `wb` if it isn't running.

![A task thread asking permission](docs/app-task.png)

### The brief

![A thread started from SOL-5640, with its brief beside the conversation](docs/app-brief.png)

A thread started with `--work` shows its brief between the conversation and the events: the issue with its state, priority and cycle; the problem with its customer and Signal counts; the three newest things customers said; the pitch; designs; open questions, with the blocking ones marked; decisions; and pull requests already open. Links open in the browser. When the daemon isn't signed in to the pipeline, the title bar offers **Sign in to the pipeline**, which runs the same sign-in as `wb pipeline login`.

### Skins and app settings

![The four built-in skins: Workbench, Harbor, Plum and Graphite light](docs/app-skins.png)

The app's look comes from the `app:` section of the same `config.yaml`. The app watches the file and `~/.workbench/themes/`, so a change shows up within a second, without a restart. If a change has a mistake, the app keeps its current look and shows the error in the title bar. Clicking the skin name in the title bar cycles through the skins for the current run, without saving.

```yaml
app:
  skin: plum                 # workbench (default), harbor, plum, graphite, or a file in ~/.workbench/themes/
  mode: system               # dark (default), light, or system to follow the OS
  density: comfortable       # compact, comfortable or spacious; harbor defaults to compact, plum to spacious
  font:
    family: Inter
    size: 14                 # base size; everything else scales from it
    mono_family: JetBrains Mono
    mono_size: 12
  radius: 8                  # corner radius in pixels
  colors:                    # any theme-file color key, laid over the skin
    primary.background: "#ff5c8a"
    warning.background: "#f2b266"   # also "waiting on you"
  layout:
    sidebar_width: 260
    events: true             # the live events column on the right
    events_width: 380
    brief: true              # the brief panel, for threads started from pipeline work
    brief_width: 340
  # dark_theme: Harbor Dark  # exact theme names, to mix skins
  # light_theme: Graphite Light
```

| Skin | Feel |
| --- | --- |
| `workbench` | The original look: neutral greys and warm status colors |
| `harbor` | Editor style, like Zed's One theme: cool blue-grey, dense, small corners |
| `plum` | Chat style, like T3 Chat: plum with a pink accent, roomy, rounded |
| `graphite` | Studio style, like Conductor: near-black or paper white, monochrome, calm |

A skin is a GPUI Kit theme file ([schema](https://github.com/longbridge/gpui-kit/raw/refs/heads/main/.theme-schema.json)): a JSON theme set holding a dark and a light theme. To make your own, copy one from `crates/workbench-app/themes/` to `~/.workbench/themes/<name>.json`, change the colors, and set `skin: <name>`. Status colors come from `success`, `warning`, `danger`, `info` and `base.magenta` / `base.cyan`.

Not there yet: starting a thread from the app (use `wb start`), picking which agent a message goes to, previews of artifacts and dev servers, the pipeline's work list, Today and Inbox, answering the brief's open questions from the app, and `solea://` links. GPUI needs Rust 1.100 or later; `rust-toolchain.toml` pins it, so rustup installs it on the first build; on Linux also `libxkbcommon-x11-dev`, `libwayland-dev` and a Vulkan driver.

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
threads:
  review:                    # wb start -t review "Review the bulk reschedule branch"
    stages:
      - name: review
        parallel: true       # at the same time
        blind: true          # neither sees the other's findings
        roles:
          first: { agent: claude, publishes: findings, prompt: Review this branch for bugs. Don't change files. }
          second: { agent: codex, publishes: findings, prompt: Review this branch for bugs. Don't change files. }
      - name: merge
        roles:
          checker: { agent: claude, publishes: review, prompt: Merge the findings into one review, dropping duplicates and false positives. }
      - name: approve
        gate: true
```

A role is an agent name (`implementer: claude`) or a map: `agent`, `prompt` (its instructions, put before the task), `publishes` (the artifact kind it's asked to publish), and `auto_allow` (answer its permission requests with "allow once" without asking, for roles you trust alone in their worktree). A stage can be `parallel`, `blind`, `interactive` (the agents stay open for `wb say` until stopped, like `task`), or a `gate`. `default` as an agent means the thread's agent: `default_agent`, or `-a`. Your types are added to the built-in `task` and `feature`, or replace them by name.

```yaml
pipeline:
  url: https://productpipeline.solea.ai     # the default
  brief_on_start: true                      # read the brief for threads started with --work
```

Any agent that speaks the [Agent Client Protocol](https://agentclientprotocol.com) can be added by its command.

## How it works

- **Daemon.** `wb` talks to a daemon on `127.0.0.1:7317`, which it starts in the background on first use (logs in `~/.workbench/daemon.log`). `wb daemon install` instead has launchd run it at login and restart it if it stops: the agent is `~/Library/LaunchAgents/ai.solea.workbench.daemon.plist`, runs the `wb` that installed it with that shell's `PATH` and `WB_HOME`, and logs to the same file. Run by launchd, a daemon that finds the port taken waits for it rather than exiting. The daemon owns the agent processes, so they keep running when you close the terminal, but not when the daemon stops: threads left running are marked stopped when it starts again.
- **Agents over ACP.** Each session starts its agent with the [`agent-client-protocol`](https://crates.io/crates/agent-client-protocol) crate, in its worktree, with `ANTHROPIC_API_KEY` removed so Claude Code uses your plan. Streamed text, tool calls and plans become events; permission requests become questions you answer.
- **Stages and branches.** A thread has a branch, `wb/<thread>`. Each stage's agents get worktrees cut from it on their own branches; when the stage ends, what they left uncommitted is committed and their branches are merged into the thread branch, so the next stage starts from it. A conflict between parallel agents fails the stage.
- **Artifacts over MCP.** Each agent gets an MCP server called `workbench` (`wb mcp`, started by the agent) with `publish_artifact`, `list_artifacts` and `read_artifact`. Blind roles can't read each other's until a later stage. The next stage's prompt lists what it can read.
- **Events.** Each thread's events are numbered from 1 with no gaps. `GET /threads/{id}/feed?after=n` streams them as server-sent events, backlog first, so a client that reconnects misses nothing. The desktop app will use the same API.
- **Shipping.** `wb ship` pushes the thread branch and runs `gh pr create --draft`, or, when the thread started on a branch other than the default, `gh stack link --base <trunk> <below> <branch>`, which links the two pull requests as a stack.
- **The pipeline over MCP.** The daemon calls the product pipeline's MCP server at `<url>/mcp` (stateless JSON-RPC) with its own OAuth tokens, refreshing them a minute before they run out or when a call is refused. `GET /pipeline` says whether it is signed in; `GET /pipeline/brief?item=` reads a brief. The brief is kept on the thread as it was read, so the agents and the app see the same thing.
- **Decisions.** `POST /today/decisions` with an `item`, a `decision` (`approve` or `request_changes`) and a `note` moves a Proposal that is in Artifact review or Prototyping: to Aligned, which sends it to the betting table, or back to Drafting. The press is the approval; nothing asks again. Every write to the pipeline goes through one function that keeps it in SQLite before it goes out, and `GET /pipeline/writes` lists them. Pull requests can't be decided yet: the pipeline has no tool for it.
- **Local only.** Nothing leaves the machine except what the agents send to their providers, what `wb ship` pushes to GitHub, the daemon's reads from the product pipeline, and the decisions you send it.

Code: `crates/workbench/src`: `schema.rs` (records), `store.rs` (SQLite), `config.rs` (agents and thread types), `daemon.rs` (state, gates, artifacts, shipping), `engine.rs` (stages), `runner.rs` (one ACP session), `mcp.rs` (the agents' MCP server), `pipeline.rs` (sign-in to and briefs from the product pipeline), `worktree.rs` (git), `api.rs` (HTTP), `client.rs` and `bin/wb.rs` (CLI), `bin/fake_agent.rs`.

## Develop

```sh
cargo test                 # unit tests, plus threads run end to end against wb-fake-agent, a fake gh and a stand-in pipeline
cargo clippy --all-targets
```

## Next

Gate 1 on your machine: a `solea-code-reviewer` replay of one benchmark PR as a thread, with two blind reviewers and a checker. Then milestone 3, the GPUI app, followed by the pipeline over MCP, GitHub updates through `gh`, and dev VMs as targets.
