# Google Gemini CLI (`gemini`)

Checked against Gemini CLI 0.72.0's own `--help` and Google's docs (December
2026). Not tested end to end: no machine here has a Gemini CLI sign-in. Lines
marked *unverified* come from docs only. Test them and fix this file when you
can.

## Gemini CLI or Antigravity CLI?

Since 18 June 2026, Google's free and Google AI Pro / Ultra plans run in
**Antigravity CLI** (`agy`, see [antigravity.md](antigravity.md)). Gemini CLI
is now maintained for:

- Gemini Code Assist Standard / Enterprise (Google Cloud);
- a Gemini API key (`GEMINI_API_KEY`, usage-based billing);
- Vertex AI.

Its README also says it is "not optimized for Gemini 4+". If the user has a
personal Google account, use `agy`. Ask which plan they have when it's unclear.

Gemini CLI reads `GEMINI.md`, not `AGENTS.md`. Either start every brief with
"Read AGENTS.md first", or set `"context": { "fileName": ["AGENTS.md", "GEMINI.md"] }`
in `~/.gemini/settings.json` (*unverified*).

## Check and install

```powershell
Get-Command gemini -All | ForEach-Object { $_.Source }
gemini --version
npx -y @google/gemini-cli --help        # read the flags without installing
```

Install, only after the user says yes (needs Node 20 or newer):

```bash
npm install -g @google/gemini-cli       # @preview and @nightly tags also exist
```

macOS and Linux can also use `brew install gemini-cli`. Update with
`npm install -g @google/gemini-cli@latest`.

Sign-in is the user's. They run `gemini` once in their own terminal and pick
Google sign-in, or set `GEMINI_API_KEY` in their environment, or set up Vertex
(`GOOGLE_GENAI_USE_VERTEXAI=true`, `GOOGLE_CLOUD_PROJECT`,
`GOOGLE_CLOUD_LOCATION`). Headless runs reuse the cached sign-in. Settings
live in `~/.gemini/settings.json` and the project's `.gemini/settings.json`;
API keys can go in `~/.gemini/.env`.

## Headless basics

`gemini -p "<prompt>"` runs one prompt and exits. A bare `gemini "<prompt>"`
opens the interactive UI, so always use `-p` from a script.

| Flag | Meaning |
|---|---|
| `--approval-mode plan` | Read-only. Use it for questions and reviews. |
| `--approval-mode auto_edit` | Auto-approves file edits, not other tools. |
| `--approval-mode yolo` | Auto-approves everything. Only in a worktree with `-s`, and only if the user agreed. `-y`/`--yolo` is the old spelling. |
| `-s` / `--sandbox` | Run tools in a sandbox (Docker, Podman or the OS sandbox, set by `tools.sandbox`). |
| `-o json` | One JSON object: `response` (the answer), `stats`, and `error` on failure. `-o stream-json` streams events. |
| `-w` / `--worktree [name]` | Start in a new Git worktree. |
| `-m <model>` | Model; `--list-models` lists them. `auto` is the default. |
| `--include-directories <dir>` | Add folders to the workspace. |
| `-r latest` / `-r <index>` | Resume an earlier session; `--list-sessions` lists them. |
| `--skip-trust` | Trust this folder for this run only. |

Piped stdin is put in front of the `-p` text:

```powershell
git diff main...HEAD | gemini -p "Review the diff above." --approval-mode plan -o json
```

Exit codes: `0` success, `1` error or API failure, `42` bad input, `53` turn
limit reached.

Reading the answer from PowerShell:

```powershell
$r = gemini -p "..." --approval-mode plan -o json | Out-String | ConvertFrom-Json
$r.response
```

Smoke test:

```powershell
gemini -p "Reply with only: ok" --approval-mode plan -o json
```

## Coding

```powershell
gemini -w gemini-<task> -p "Read AGENTS.md first. <self-contained brief>" --approval-mode auto_edit -o json
```

With `auto_edit`, shell commands still need approval, which a headless run
can't give. Either ask only for edits and run the checks yourself, or add `-s`
and use `--approval-mode yolo` in the worktree if the user agreed. Then review
the diff and run the project's checks, as with any agent's change.

## Code review

There is no built-in review command. Two ways:

1. **Pipe the diff in** (works headless):

   ```powershell
   git diff main...HEAD | gemini -p "Read AGENTS.md. Review the diff above for bugs, security problems and broken project rules. List findings as file:line, severity, problem, fix." --approval-mode plan -o json
   ```

   Use `git diff` (unstaged), `git diff --cached` (staged), or
   `git show <sha>` (one commit). Untracked files aren't in `git diff`; add
   them with `git add -N <file>` first, or name them in the prompt.

2. **The code-review extension**:
   `gemini extensions install https://github.com/gemini-cli-extensions/code-review`
   adds `/code-review` (changes on the current branch) and `/pr-code-review`
   (needs the GitHub MCP server). Whether `gemini -p "/code-review"` runs
   headless is *unverified*.

## Image generation

Gemini CLI can't make images by itself. The **Nano Banana extension** adds it:

```bash
gemini extensions install https://github.com/gemini-cli-extensions/nanobanana
```

- It needs its own key, `NANOBANANA_API_KEY` (a Gemini API key). The user
  sets it; it doesn't use the Google sign-in.
- Commands: `/generate`, `/edit`, `/restore`, `/icon`, `/pattern`, `/story`,
  `/diagram`, and `/nanobanana` for plain-language requests. Flags include
  `--count=N`, `--styles="..."`, `--sizes="..."`.
- Model: `gemini-3.1-flash-image-preview` by default; change it with
  `NANOBANANA_MODEL`.
- Output goes to `./nanobanana-output/` in the current folder, named after the
  prompt.
- Headless use (`gemini -p "/generate ..."`, or a plain prompt that makes the
  model call its `generate_image` tool) is *unverified*.

## Known problems

- **"This client is no longer supported for Gemini Code Assist for
  individuals. To continue using Gemini, please migrate to the Antigravity
  suite of products"**: seen on 0.72.0 when a personal Google sign-in is
  cached. That plan moved to Antigravity CLI. Use `agy`, or sign Gemini CLI in
  with an API key, Vertex or Code Assist Standard / Enterprise instead.
- **A headless run hangs or stops part-way**: it hit an approval it can't get.
  Pick an approval mode that covers the task, or narrow the task.
- **It ignores repo rules**: it didn't read `AGENTS.md`; see the top of this
  file.
