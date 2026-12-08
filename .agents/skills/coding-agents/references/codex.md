# OpenAI Codex CLI (`codex`)

Checked against Codex CLI 0.174.0 on Windows, signed in with ChatGPT
(December 2026). Flags change between versions: when a flag here fails, read
`codex <command> --help` and fix this file.

Codex reads `AGENTS.md` by itself, so it follows the project's rules without
being told.

## Check and install

```powershell
Get-Command codex -All | ForEach-Object { $_.Source }   # every copy on PATH
codex --version
codex login status                                      # "Logged in using ChatGPT" or an API key
codex app-server daemon version                         # cliVersion and appServerVersion must match
codex doctor                                            # install, config, auth and runtime health
```

Install, only after the user says yes. Use one method and remove the other.
Two copies drift apart and cause the version mismatch below.

```powershell
# Windows: the official installer (also updates an existing install)
powershell -ExecutionPolicy ByPass -c "irm https://chatgpt.com/codex/install.ps1 | iex"
```

```bash
# Any OS with Node: the npm package
npm install -g @openai/codex
```

Update with `codex update` (or the same installer), then
`codex app-server daemon update`. That command restarts the background server
and interrupts any Codex task running in it, so say so first.

Sign-in is the user's: they run `codex login` (ChatGPT, through a browser) in
their own terminal. A ChatGPT sign-in bills their ChatGPT plan; an
`OPENAI_API_KEY` bills their OpenAI API account.

## Headless basics

`codex exec "<prompt>"` runs one task and exits. Flags used below:

| Flag | Meaning |
|---|---|
| `-s read-only` / `-s workspace-write` | Sandbox for the commands Codex runs. Never `danger-full-access` in the user's checkout. |
| `-c approval_policy="never"` | Don't stop to ask. `exec` can't answer approval prompts and rejects them, which can break the run part-way. |
| `-o <file>` | Write Codex's final message to a file. Read that file, not the console. |
| `--json` | Print every event as JSON Lines, for parsing tool calls and file changes. |
| `--ephemeral` | Don't save the session. Use it for one-off questions and reviews. |
| `-C <dir>` | Working root. `--add-dir <dir>` makes another folder writable. |
| `--worktree` | Run in a new managed Git worktree instead of this checkout. |
| `-m <model>` | Model, e.g. `gpt-6.2-sol`. Without it, the `model` in `~/.codex/config.toml` is used. |
| `-c model_reasoning_effort="low"` | Effort: low, medium, high, xhigh, max. |
| `--skip-git-repo-check` | Needed outside a Git repository. |
| `-i <file>` | Attach an image to the prompt. |

Piped stdin is appended to the prompt as a `<stdin>` block. The prompt can
also be `-` to read all of it from stdin, which avoids quoting trouble with
long briefs:

```powershell
Get-Content brief.md -Raw | codex exec -s read-only -c approval_policy="never" --ephemeral -o answer.md -
```

Smoke test (cheap, read-only):

```powershell
codex exec -s read-only -c approval_policy="never" --ephemeral -c model_reasoning_effort="low" "Reply with only: ok"
```

## Coding

In a worktree, so it can't collide with you or the user:

```powershell
codex exec --worktree -s workspace-write -c approval_policy="never" -o codex-result.md "<self-contained brief>"
```

In this checkout, only when nobody else is editing it:

```powershell
codex exec -s workspace-write -c approval_policy="never" -o codex-result.md "<brief>"
```

The brief names the files, the goal, the constraints and what done looks like,
and says which of the project's checks (lint, tests) to run before finishing.
Afterwards read `codex-result.md`, look at `git diff` (or the worktree's
branch), and run the checks yourself. Don't trust its summary of what passed.

Follow-ups go to the same session, which keeps Codex's context:

```powershell
codex exec resume --last -o codex-result.md "Also handle the empty-list case"
codex exec resume <session-id> "..."   # the id is printed at the top of each run
```

## Code review

`codex exec review` is the scriptable form of `codex review`. It takes `-o`,
`--json` and `--ephemeral`; plain `codex review` doesn't.

```powershell
codex exec review --uncommitted --ephemeral -o codex-review.md        # staged, unstaged and untracked
codex exec review --base main --ephemeral -o codex-review.md          # this branch against main
codex exec review --commit <sha> --ephemeral -o codex-review.md       # one commit
codex exec review --ephemeral -o codex-review.md "Review the changes on this branch against main, focusing on input validation on the server"
```

A custom prompt can't be combined with `--uncommitted`, `--base` or
`--commit` (Codex 0.174 rejects it: "cannot be used with '[PROMPT]'"). Use a
preset flag, or a prompt alone that says what to review and what to focus on.
Reviews are read-only. Check every finding against the code before you report
it or act on it.

## Image generation

Codex has a built-in image tool (`image_generation` in `codex features list`).
It runs on the ChatGPT sign-in and needs no API key. Codex saves each image
under `~/.codex/generated_images/<session>/`. To get it somewhere useful, name
the file in the prompt and allow writes:

```powershell
cd <output folder>
codex exec --skip-git-repo-check -s workspace-write -c approval_policy="never" -o result.md "Use your image generation tool to create one image: <subject, style, framing, aspect ratio>. Save it in the current folder as <name>.png, then reply with the file path."
```

Then look at the image yourself before showing it. To edit an image, attach it
with `-i <file>` and describe only the change. Codex's own guidance for its
image tool is in `~/.codex/skills/.system/imagegen/SKILL.md`.

For images meant for a project, see "Images for a project" in
[../SKILL.md](../SKILL.md).

## Live control: the app-server protocol

Codex doesn't speak ACP itself. Its equivalent is the app-server protocol:
JSON-RPC, one message per line, on the stdio of `codex app-server` (the same
protocol the desktop app and the background server use). It is marked
experimental, so method names can change; regenerate the schema for the
installed version with
`codex app-server generate-json-schema --out <dir>` and check there.

Checked on 0.174.0. A script ran this sequence and got the steered answer:

1. `initialize` `{ clientInfo: { name, version } }`, then the `initialized`
   notification.
2. `thread/start` `{ cwd, sandbox: "read-only", approvalPolicy: "on-request", ephemeral: true }`
   → `result.thread.id`.
3. `turn/start` `{ threadId, effort: "low", input: [{ type: "text", text }] }`
   → `result.turn.id`.
4. While it runs, `turn/steer` `{ threadId, expectedTurnId, input: [...] }`
   adds to the turn in progress. `turn/interrupt` `{ threadId, turnId }`
   stops it.
5. The answer streams as `item/agentMessage/delta` notifications;
   `turn/completed` ends the turn.

Approvals arrive as requests from the server
(`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`,
`item/permissions/requestApproval`). Answer each with
`{ decision: "accept" | "decline" | ... }`, so the client decides every
command and edit one by one. Other useful requests: `thread/resume`,
`review/start`, `model/list`.

A shell command can't keep stdin open between tool calls. Use
`scripts/agent-bridge.ts` ([bridge.md](bridge.md)), which holds the session
open in the background and implements this sequence.

Zed's `@zed-industries/codex-acp` package (npm) wraps Codex in ACP, if a
tool only speaks ACP. Not tested here.

## Models

The models your account can use are cached in `~/.codex/models_cache.json`
(the `slug` fields, with `visibility` `list` or `hide`). The default comes from
`model = "..."` in `~/.codex/config.toml`; `-m` overrides it for one run. In
the interactive TUI, `/model` switches.

## Known problems

- **A model the account has is missing.** The CLI connects to a background
  server (`app-server daemon`) that was started by an older Codex and kept
  running after the update. That server asks OpenAI for models as the old
  version, so newer models aren't offered. `codex app-server daemon version`
  shows two different numbers. Fix: `codex app-server daemon update`.
- **"Disconnected from this task. Any running work continues."** The TUI
  closed, but the work runs on in the background server.
  `codex resume <id>` reconnects; `codex agents` lists and stops tasks.
- **Approval rejected part-way.** The run hit an approval prompt. Rerun with
  `-c approval_policy="never"` and a sandbox that allows what the task needs.
- **Garbled characters in PowerShell 5.1** (`鈥?` for dashes or quotes). It's
  only the console encoding. The `-o` file is correct UTF-8; read that.
- **"configured to ask a human for approval"** warning at the start of `exec`:
  harmless when you pass `-c approval_policy="never"`.
- **Unrecognised config settings** warnings: harmless; `--strict-config` turns
  them into errors.
