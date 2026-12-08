# Live sessions: `scripts/agent-bridge.ts`

The bridge keeps one session with another agent open, so you can send it
messages while it works, answer its approval requests one by one, interrupt
it, and resume it later. It speaks:

- **Codex** through its app-server protocol (`codex app-server`);
- **Antigravity CLI** (`agy acp`) and **Gemini CLI** (`gemini --acp`) through
  the Agent Client Protocol (ACP).

Tested end to end with Codex 0.174.0 on Windows: prompt, a message added to
a running turn, an approval request denied, interrupt, stop, and resume in a
new bridge. Tested with `agy` 1.5.25 on Windows (a Google AI Pro account):
prompt, a message queued behind a running turn, a read-only session that
refused an edit, an approval request for a shell command denied, interrupt,
stop, and resume. Gemini CLI was tested only as far as its refusal of a
personal Google account (the bridge reports it and exits).

Use it when a back-and-forth matters: a long task you may need to redirect,
a task whose commands and edits you want to approve one at a time, or a
conversation that spans many turns. For one question or one review, the plain
headless commands in each agent's reference are simpler.

## Where the script is

`scripts/agent-bridge.ts` in this skill's folder. Installed in a project,
that is `.agents/skills/coding-agents/scripts/agent-bridge.ts`; installed for
the user (`npx skills add -g`), `~/.agents/skills/coding-agents/scripts/agent-bridge.ts`.
The commands below call it `$BRIDGE`. It needs Node 22.18 or newer, which
runs `.ts` files directly, and nothing else: no npm install.

## Start

Run `start` in the background (the Bash tool's `run_in_background`). It runs
until you stop it.

```bash
node "$BRIDGE" start \
  --agent codex --dir <session folder> --cwd <folder the agent works in> \
  --sandbox read-only --auto ask
```

| Option | Meaning |
|---|---|
| `--agent codex\|agy\|gemini` | Which agent. |
| `--dir <folder>` | The session folder for this bridge's files. Use a scratch folder outside the project, one per session. |
| `--cwd <folder>` | Where the agent works. A worktree for anything that writes. |
| `--sandbox read-only` (default) / `workspace-write` | Codex: its sandbox. Gemini: `--approval-mode plan` / `default`. `agy`: always `--sandbox`. A read-only session switches `agy` to its `plan` mode (the bridge exits if it can't); a workspace-write session stays in `default`, where `agy` edits workspace files **without asking** and asks only for shell commands. Either way the bridge refuses edit, delete and move requests in a read-only session. |
| `--auto ask` (default) / `decline` / `accept` | What happens to an approval request: wait for you, refuse it, or allow it. `accept` only in a worktree, and only if the user agreed. |
| `--model`, `--effort` | Codex: model and effort. `agy`: model through ACP's `session/set_model` (a warning if refused). Gemini: `-m`. |
| `--resume <session id>` | Continue an earlier session (the id is on the `ready` line). |
| `--debug` | Log every JSON-RPC message to `protocol.log`. |

Then watch the events with a monitor, filtered to the lines you act on:

```bash
tail -n +1 -f <session folder>/events.log | grep --line-buffered -E " (ready|approval|turn-done|queued|denied|stopped|error|warning) "
```

## Talk to it

```bash
node "$BRIDGE" send --dir <folder> "<message>"
node "$BRIDGE" send --dir <folder> --file brief.md
node "$BRIDGE" approve --dir <folder> 3
node "$BRIDGE" deny --dir <folder> 3
node "$BRIDGE" interrupt --dir <folder>
node "$BRIDGE" status --dir <folder>
node "$BRIDGE" stop --dir <folder>
```

- `send` while no turn runs starts a turn. While a turn runs, Codex takes the
  message into that turn (`steered`); ACP agents can't, so the bridge runs it
  after the current turn (`queued`).
- Long briefs go in a file (`--file`), which avoids shell quoting.
- Every command except `start` and `status` fails if no bridge is running in
  that folder.

## Files in the session folder

| File | Contents |
|---|---|
| `events.log` | One line per event: `starting`, `ready session <id>`, `turn-started <n>`, `tool <what>`, `steered`, `queued`, `approval #<n> <what> -> approve\|deny <n>`, `approved`, `denied`, `image <path>`, `turn-done <n> <status> -> <answer file> \| <start of answer>`, `warning`, `error`, `stopped <reason>`. |
| `turn-<n>.md` | The agent's full answer for turn n. Read it; the event line shows only the start. |
| `state.json` | pid, agent, session id, turn number, busy. `status` prints it. |
| `inbox.ndjson` | Commands from `send`, `approve` and the rest. Don't write it by hand. |
| `protocol.log` | Raw protocol traffic, with `--debug`. |

## Rules

- **Approvals are decisions.** Read what the request does (the command, the
  file) before `approve`. Deny anything outside the task. If the user asked
  to approve things themselves, show them the request and wait.
- **Stop it when done.** A bridge left running keeps an agent process alive
  on the user's account.
- **The bridge doesn't settle eligibility.** If an agent refuses the account
  in its normal mode (for example `agy -p` saying the account isn't eligible
  in this location), don't use the bridge to get around it.
- **Check the work**, as with any agent: read `turn-<n>.md`, the diff, and
  run the project's checks.

## When it breaks

- `stopped start failed: ...`: the agent refused the session (sign-in,
  eligibility, an unknown model). The message is the agent's own.
- `stopped agent exited ...`: the agent process ended. The end of its stderr
  is in the line; `--debug` shows the full traffic.
- A Codex method fails after an update: the app-server protocol is
  experimental. Regenerate its schema
  (`codex app-server generate-json-schema --out <dir>`) and fix the
  `codexAdapter` in the script.
