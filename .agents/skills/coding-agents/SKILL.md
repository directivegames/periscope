---
name: coding-agents
description: Run another coding agent's CLI - OpenAI Codex (codex), Google Antigravity CLI (agy) or Google Gemini CLI (gemini) - from this session - check that it is installed and signed in, then use it non-interactively to write code, review a diff, or generate an image, or keep a live session open with the bundled bridge script to steer it mid-task and approve its commands one by one. Covers when to run it in the main session, in a subagent, in its own worktree or through the bridge, how to capture its output, and the rules that keep two agents from overwriting each other. Use when the user asks to ask, run, use or consult Codex, Antigravity or Gemini, wants a second opinion or a review from another agent or model, wants another agent to implement something, wants an image made with Codex or Gemini, asks to install or update one of these CLIs, or when one fails (missing model, sign-in, eligibility, version mismatch).
---

# Running other coding agents

Codex, Antigravity CLI and Gemini CLI are full coding agents with their own
models, tools and sandboxes. From here you run them as shell commands in
their headless mode, then read what they produce. Each agent's commands are in its own reference:

- [references/codex.md](references/codex.md): OpenAI Codex CLI (`codex`)
- [references/antigravity.md](references/antigravity.md): Google Antigravity CLI
  (`agy`), for personal Google accounts (free, AI Pro, AI Ultra) and Gemini 4
- [references/gemini.md](references/gemini.md): Google Gemini CLI (`gemini`),
  now for Code Assist Standard / Enterprise, Gemini API keys and Vertex

For Google's models, pick by the user's plan: a personal Google account means
`agy`; Code Assist, an API key or Vertex means `gemini`.

Read the reference for the agent you are about to run before running it. Its
flags change between versions, and the reference records what has been checked.

## Before the first run

1. **Is it installed?** Find every copy on PATH and its version (commands are
   in each reference). More than one copy is a problem: one gets updated and
   the other doesn't. Say so if you find two.
2. **Installing or updating is the user's call.** It changes their machine.
   Give the command, and run it only after the user says yes.
3. **Signing in is the user's job.** Each CLI signs in through a browser or an
   API key. Never type, print or copy a key. Check only whether one is set
   (`if ($env:OPENAI_API_KEY) { "set" }`). Ask the user to sign in in their
   own terminal, and carry on when they say it's done.
4. **Smoke test.** One tiny read-only prompt (see each reference) shows that
   the install, the sign-in and the model all work before you start real work.

## Which task, which command

| Task | Codex | Antigravity CLI | Gemini CLI |
|---|---|---|---|
| Ask / explain (read-only) | `codex exec -s read-only` | `agy -p ... --mode plan` | `gemini -p ... --approval-mode plan` |
| Write code | `codex exec -s workspace-write`, best with `--worktree` | `agy -p ... --mode accept-edits` in a worktree you made | `gemini -p ... --approval-mode auto_edit`, best with `-w` |
| Review a change | `codex exec review --uncommitted` / `--base main` / `--commit <sha>` | diff to a file, then `agy -p ... --mode plan` | `git diff ... \| gemini -p "<review brief>" --approval-mode plan` |
| Generate an image | Built-in image tool, ChatGPT sign-in, no key | Built-in `image-generator` subagent, `default` mode with `--sandbox` | Nano Banana extension, needs an API key |
| Final answer as | `-o <file>` | `--output-format json` → `response` | `-o json` → `response` |

Exact commands, flags and caveats are in the references.

## Where to run it: main session, subagent, or its own worktree

**Main session** (you run the command yourself) when:
- the run is short and its result feeds what you do next: one review of a
  small diff, a quick question, one image;
- the user wants to see the other agent's answer itself.

Always capture just the final answer (`codex exec -o <file>`, or the
`response` field of `agy`/`gemini` JSON output) and read that. Don't stream
the whole event log into the conversation.

**Subagent** (the Agent tool) when:
- the run is long or its output is large, and you only need the findings;
- you want several runs in parallel, such as a Codex review and a Gemini
  review of the same diff;
- the run has to retry or iterate (fix the prompt, run again) without
  flooding the main conversation.

Brief the subagent with the exact command from the reference. Tell it to
return the other agent's findings **verbatim, with file:line**, plus its own
note on which ones it checked. A subagent summarising another agent's review
tends to drop or soften findings. Never let the subagent pass an unchecked
"all good" back as a conclusion.

**Its own worktree or session** when the other agent writes a real change
(a feature, a refactor), especially while you or the user keep working in
this checkout. Codex and Gemini CLI can create one
(`codex exec --worktree`, `gemini -w`); for `agy`, or any of them, make one
with `git worktree add` (or the project's own worktree rules). Then review the result like a colleague's
branch.

**A live session through the bridge** when you need to keep talking to it
while it works: redirect a long task, approve its commands and edits one at a
time, or keep one conversation across many turns. `scripts/agent-bridge.ts`
keeps the session open in the background; you send messages and answer
approvals with short commands and watch its events with a monitor. See
[references/bridge.md](references/bridge.md).

**Background:** agent runs often take minutes. Run anything that may take
more than about 2 minutes in the background and wait for the notification.
Don't poll it with sleep.

## Rules for every run

- **One writer per checkout.** Never let another agent write to files you are
  editing, or to the same checkout while another writer runs. Reviewers and
  questions run read-only (`-s read-only`, `--mode plan`,
  `--approval-mode plan`).
- **The brief stands alone.** The other agent sees none of this conversation.
  Name the files, the goal, the constraints and what done looks like. Codex
  and `agy` read `AGENTS.md` by themselves; Gemini CLI reads `GEMINI.md`
  unless configured otherwise (see its reference), so tell it to read
  `AGENTS.md` first.
- **No approval prompts can be answered.** A headless run that stops to ask
  for approval fails or gets rejected. Pick the sandbox and approval mode up
  front, as each reference shows, so the run never needs to ask.
- **Its output is a claim, not a fact.** Check every finding against the
  code before you act on it or repeat it. Check its edits with `git diff` and
  the project's own checks (lint, tests, build), exactly as for your own
  code. Tell the user which findings
  you confirmed, which you rejected and why.
- **Exit 0 isn't success.** `agy` soft-denies actions it may not take and
  still exits 0. Check the JSON `status`/`error`, the stderr notices, and the
  result itself.
- **Never bypass the sandbox** (`--dangerously-bypass-approvals-and-sandbox`,
  `--dangerously-skip-permissions`, `--approval-mode yolo` without `-s`) in
  the user's checkout. Use them only in a throwaway worktree or container, and
  only if the user agreed.
- **It runs on the user's account.** Codex uses their ChatGPT plan or OpenAI
  key, `agy` and `gemini` their Google plan or key, and the code goes to that
  provider. Don't run it in a loop or on every turn unless the user asked.
- **Secrets stay put.** These agents can read any file in the workspace,
  including `.env`. Don't paste secrets into a prompt, and don't ask the
  agent to print environment variables or keys.

## Images for a project

An image meant for a project is not finished when it is generated. Put it
where the project keeps its images and follow its rules for using them (its
`AGENTS.md` or docs say how). Uploading or publishing it anywhere needs the
user's explicit go-ahead.

## When a run fails

Check, in this order:

1. The version and the copy on PATH (two installs, an old background server).
2. Sign-in and eligibility (`codex login status`; for `agy` and `gemini`, the
   smoke test in their reference).
3. The model name: the account may not have it, or this version may not
   know it. List the models (see each reference).
4. Approval or sandbox: the run tried to do something its mode forbids.

Each reference lists the failures already seen with that agent and how they
were fixed.
