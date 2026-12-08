# Google Antigravity CLI (`agy`)

Checked against `agy` 1.5.20's own `--help` and Google's docs at
antigravity.google/docs (December 2026), then run with 1.5.25 on Windows 11
with a Google AI Pro account: the smoke test, an image request, and ACP
through the bridge. Lines marked *unverified* come from docs only. Test them
and fix this file when you can.

## What it is

Antigravity CLI is Google's terminal agent for personal Google accounts (free,
Google AI Plus, Pro and Ultra) and Google Cloud, and the one built for Gemini 4
models. It runs the same agent as the Antigravity desktop app. For Code Assist
Standard / Enterprise, a Gemini API key or Vertex, see
[gemini.md](gemini.md).

It reads `AGENTS.md` and `GEMINI.md` in the workspace, and skills from
`.agents/skills/`, so it follows the project's rules and sees its skills.

Its model list also includes Claude models (`claude-opus-5-5-*`,
`claude-sonnet-5-5-*`). For a second opinion, pick a Gemini model with
`--model`, or you are only asking a Claude model again.

## Check and install

```powershell
Get-Command agy -All | ForEach-Object { $_.Source }
agy --version
agy models          # lists the models, which needs a working sign-in
```

`agy --help` prints to stderr; in PowerShell 5.1 that shows up as a red
`NativeCommandError` around normal help text. That is harmless.

Install, only after the user says yes:

```powershell
winget install Google.AntigravityCLI                       # Windows
irm https://antigravity.google/cli/install.ps1 | iex       # Windows, official script
```

```bash
curl -fsSL https://antigravity.google/cli/install.sh | bash   # macOS, Linux
```

There is no npm package. Update with `agy update` (or `winget upgrade` for a
winget install).

Sign-in is the user's. They run `agy` once in their own terminal and pick
Google sign-in or a Google Cloud project. Credentials go in the OS keyring
(Windows Credential Manager). A Gemini API key works only with
`"modelProvider": "gemini"` in `~/.gemini/antigravity-cli/settings.json` plus
`GEMINI_API_KEY` in the real environment. `.env` files and `GOOGLE_API_KEY`
are ignored. Without a cached sign-in, a headless run exits with an
"authentication required" error instead of hanging.

## Headless basics

`agy -p "<prompt>"` (`--print`, `--prompt`) runs one turn and prints the result.

| Flag | Meaning |
|---|---|
| `--mode plan` | Read-only. Use it for questions and reviews. |
| `--mode accept-edits` | Auto-approves file edits. |
| `--mode auto` | Lets the agent act on its own inside the terminal sandbox. Headless runs default to it where available. On Windows it needs Windows 11 24H2 with the August 2026 update or later; otherwise `agy` warns and runs in `default` mode. |
| `--sandbox` | Restrict terminal commands. Off by default. |
| `--dangerously-skip-permissions` | Approves everything. Never in the user's checkout. |
| `--output-format json` | One JSON object: `status` (`SUCCESS`, `ERROR`, ...), `response`, `error`, `conversation_id`, `num_turns`, `usage`. |
| `--output-format stream-json` | NDJSON events (`init`, `step_update`, `result`). |
| `--json-schema <json or file>` | Force the final answer into a schema; it arrives in `structured_output`. |
| `--print-timeout 15m` | Give up after a while. The default `0s` waits forever. |
| `--model <slug>` / `--effort <level>` | Model from `agy models` (e.g. `gemini-4-neon-high`), effort low to max. An unknown model fails; it doesn't fall back. |
| `--add-dir <dir>` | Add another folder to the workspace (repeatable). |
| `-c` / `--continue`, `-r <id>` | Continue the last conversation, or one by id. |
| `--settings '<json>'` | Settings for this run only, never saved. |

In headless mode, an action that needs approval it can't get is
**soft-denied**: the run carries on, exits 0, and prints a notice on stderr.
So exit 0 doesn't mean the task was done. Check `status`, the stderr notices,
and the result itself.

Plain-text stdin is not documented. Put the material in the prompt, write it
to a file in the workspace and point the prompt at it, or use
`--input-format stream-json` (needs `--output-format stream-json`).

Reading the answer from PowerShell:

```powershell
$r = agy -p "..." --mode plan --output-format json 2>$null | Out-String | ConvertFrom-Json
if ($r.status -ne "SUCCESS") { $r.error } else { $r.response }
```

Smoke test:

```powershell
agy -p "Reply with only: ok" --mode plan --output-format json --print-timeout 3m
```

## Coding

`agy` has no worktree flag. Make one with `git worktree add` and run
inside it:

```powershell
Set-Location <worktree>
agy -p "<self-contained brief>" --mode accept-edits --output-format json --print-timeout 30m
```

Shell commands it wants to run (tests, lint) are soft-denied in
`accept-edits`. Run the checks yourself afterwards, or allow specific commands
in the settings (`"permissions": { "allow": ["command(regex:npm run (lint|test))"] }`,
*unverified*). Then review the diff as with any agent's change.

## Code review

No built-in review command. Write the diff to a file in the workspace and ask
for a read-only review:

```powershell
git diff main...HEAD > .agy-review.diff
agy -p "Read AGENTS.md and .agy-review.diff. Review the diff for bugs, security problems and broken project rules. List findings as file:line, severity, problem, fix." --mode plan --output-format json --print-timeout 15m
Remove-Item .agy-review.diff
```

Use `git diff --cached` for staged changes, or `git show <sha>` for one commit.

## Image generation

`agy` hands image requests to a built-in `image-generator` subagent, which
calls `gemini-3.1-flash-image`. Run it in `default` mode with `--sandbox`
and name the file to save:

```powershell
agy -p "Generate one image: <description>. Save it in the current folder as <name>.png, then reply with only the saved path." --sandbox --output-format json --print-timeout 6m
```

In `--mode accept-edits` the subagent's command was soft-denied ("a tool
required the \"command\" permission"), so no image was made. In `default`
mode with `--sandbox` the request reached the model, but on 2026-12-06 it
failed twice with `HTTP 503 UNAVAILABLE: No capacity available for model
gemini-3.1-flash-image`, so no image has been saved this way yet. The run
still exits 0 with `status` `SUCCESS`; check that the file exists. If the
service is busy, use Codex instead.

## ACP mode

`agy acp` runs an Agent Client Protocol server on stdio (JSON-RPC, one
message per line): `initialize`, `session/new`, `session/prompt`, with
`session/update` notifications streaming the answer and
`session/request_permission` requests that the client approves or refuses.
It also supports loading, resuming, listing and forking sessions, and
`session/set_mode` with the modes `default`, `accept-edits` and `plan`. A
new session starts in `default`, where `agy` edited a workspace file
without a permission request; only shell commands asked. Switch to `plan`
for anything read-only. `gemini --acp` speaks the same protocol. Checked on
1.5.25 through the bridge (see [bridge.md](bridge.md)).

A shell command can't keep stdin open between tool calls. Use
`scripts/agent-bridge.ts` ([bridge.md](bridge.md)), which holds an ACP
session open in the background. If `agy -p` says the account isn't eligible, don't route
around it through ACP or any other mode: where the service may be used is
Google's decision. Tell the user instead.

`agy` updates itself: the version can change between two runs on the same day.

## Plugins, MCP, migration from Gemini CLI

- `agy plugin install|list|enable|disable|uninstall`; `agy plugin import gemini`
  converts Gemini CLI extensions into plugins.
- `agy mcp add|remove|list|enable|disable`. The workspace config is
  `.agents/mcp_config.json`.
- Settings: `~/.gemini/antigravity-cli/settings.json`
  (schema `https://antigravity.google/schemas/v1/settings.json`).

## Known problems

- **"Eligibility check failed: Your current account is not eligible for
  Antigravity, because it is not currently available in your location."**
  The account or region isn't served. `agy models` can still work. Nothing to
  fix locally; tell the user, and use Codex or Gemini CLI with an API key.
  It isn't always permanent: the same account here was refused, then
  accepted later the same day.
- **`--mode auto is not available: sandboxing on Windows requires Windows 11
  24H2 or later ...`**: the run carries on in `default` mode. Pick the mode
  you need explicitly on such machines.
- **`HTTP 503 UNAVAILABLE: No capacity available for model ...`** inside an
  answer: Google's side is busy. The run still reports `SUCCESS`. Retry later
  or use another agent.
- **Exit 0 but nothing happened**: a soft-denied action. Check stderr and
  `status`.
- **Quota**: weekly rolling limits that depend on how much the agent does, not
  on the number of prompts. Business / Workspace accounts don't get `auto`
  mode.
