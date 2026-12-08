---
name: html-visualization
description: Present complex findings as one self-contained HTML page of diagrams, tables and charts instead of a long Markdown file. Use when a report, review, audit, investigation, plan, comparison or explainer has structure that prose hides - parts that connect, layers, call or data flow, a sequence across processes, states, before/after, many items compared on several attributes, numbers to rank, a timeline - or when the user asks for a visual, diagram, graph, chart, HTML report or explainer. Covers when HTML beats Markdown, picking a visual form for each point, the starter template (light/dark tokens, SVG vocabulary, tables, bars), drawing inline SVG that stays legible, headings and captions, where the file goes, and checking it in a browser. Not for files agents read (AGENTS.md, SKILL.md, rules) or a short answer.
---

# HTML visualization

A reader understands a structure faster from a picture than from paragraphs. When the content has shape,
write one HTML page where each point is a figure, a table or a chart. Use prose only for what the
picture cannot show: the result, and why it matters.

## HTML or Markdown

| Write HTML when the content is | Keep Markdown when it is |
| --- | --- |
| Components and how they connect | A file an agent reads (`AGENTS.md`, `SKILL.md`, `.cursor/rules`) |
| A flow or a sequence across processes | A short answer (a few paragraphs) |
| States and transitions | Steps the reader copies commands from |
| Many items × several attributes | A changelog or a commit message |
| Numbers to compare or rank | |
| Before / after, option A / B | |

Both is fine: a short Markdown file that agents read can link the HTML page that people read.

## Steps

1. List the entities, the relations between them and the numbers before you draw. Take every name
   from the code (package, file, class, command) and every number from a command, test or measurement.
   Never draw placeholder or invented data.
2. Write the title, then the context list (see Context list), so a reader who stops there knows what
   the page is about and the main result.
3. Order the sections (see Section order). Pick one form per section with
   [references/forms.md](references/forms.md). A section has a heading, one sentence, the figure and a
   caption.
4. Copy [assets/template.html](assets/template.html) and replace its example sections. Use its tokens
   and classes; draw SVG by [references/svg.md](references/svg.md).
5. Check the page in a browser (see Check) and fix what is wrong.
6. Give the reader the path and open it (`start <file>` on Windows, `open <file>` on macOS, or the
   agent's browser tool).

## Context list

Under the title, a `ul.context` of three to six bullets gives a reader who knows nothing yet the
context:

- What the thing is, in everyday words: "A material instance is a copy of a material that changes only
  a few values, such as colour or roughness."
- Why it matters, or when to use it, with a concrete example.
- The main result or rule the rest of the page shows.

One idea per bullet, one or two short sentences each, in plain language (see Plain language). Keep
class names, paths and the branch out of the bullets: put them in the `p.scope` line under the list.

## Section order

Go from what a reader needs first to what only some readers need:

1. Summary: the context list.
2. Background: the parts and how they relate, at a high level.
3. How to use it: the steps and rules a user follows, in the UI, in code, over an API.
4. How it works: implementation details, such as file formats, load order, internals and performance.
5. Sources.

Skip a group the topic does not have. The nav lists the sections in the same order.

## Plain language

Write every part of the page for a reader who is new to the topic: the context list, section intros,
diagram labels, table cells, cards and captions.

- Short sentences, one idea each. Common words: "use", "change", "keep", not "instantiate", "mutate",
  "retain".
- Say what the reader sees or does: "Every open instance gets the new value, unless it changed that
  value itself."
- Explain a term in the sentence where it first appears: "A value the instance has set for itself is
  called an override."
- Leave out jargon the reader does not need: "on/off setting", not "boolean"; "one draw call for all of
  them", not "batched".
- Describe a code idea in words first, then give the code name for the reader who needs it: "The editor
  updates every open instance. In code: `syncInstancesOf(parent)`."
- Diagram labels say what happens ("read the M_Rock file"), not which function runs
  ("loadJsonObject(M_Rock)"). Keep a function name only for a call the reader makes.
- Code samples stay real code.

## Headings and captions

Write them like labels in a technical manual: plain, literal, specific.

- A heading names what the figure shows, with the real names: "Startup sequence", "Draw calls per
  pass", "Auth, retry and timeout by layer".
- No questions ("Where does the time go?"), no "X: Y" taglines, no drama or wordplay ("The problem",
  "The hidden cost", "Two engines, one frame"), no "1 ·" numbering.
- A caption is one or two ordinary sentences that state a fact from the figure: "`Store.read()` has no
  timeout. A slow disk blocks the gateway." No bold lead-in, no "Figure 2 shows".
- Table headers are short noun phrases with units: "p95 ms", "calls with no timeout".
- No stat tiles or big-number cards. Put a number in the context list, a table or a chart, next to what it
  measures.

## Rules

- Use inline CSS and inline SVG only: no CDN, no web fonts, no chart or diagram library (Mermaid, D3,
  Chart.js). The page must open offline. A short inline script is fine for the theme switch, a filter
  or a toggle; the page must read without it.
- Take colours from the template tokens. Never write a hex value in the body or in an SVG
  `fill`/`stroke`. One hue means one thing on the whole page (red is always the problem), and a legend
  names every hue a figure uses.
- Every colour is a token that the dark block redefines, so a figure that reads in light reads in dark.
- Put at most three short paragraphs between two figures. More text means a missing table or figure.
  Move raw data, logs and long lists into `<details>`.
- Every `<svg>` has `role="img"` and an `aria-label` that states what it shows. Text is real `<text>`,
  never a picture of text.
- Under a figure or in the Sources section, name the files, commands or runs the data came from, and
  the branch and commit when it describes code.
- Wide SVG goes in a `<div class="wide">` inside its figure (the SVG scrolls; the legend and caption
  stay put), tables in `.scroll`; the page itself never scrolls sideways.

## Where it goes

- A page kept with the repo goes next to its topic, in `docs/<area>/` (in a monorepo, the owning
  package's `docs/<area>/`), kebab-case, for example `docs/rendering/drawing-pipelines.html`. Follow the
  repo's own docs layout when it has one. When a Markdown file covers the same topic, link them both
  ways instead of repeating it.
- A one-off answer goes in the agent's scratch or temp folder and is not committed. Give the full path.
- Avoid raster images (screenshots, renders) in the page. When one is needed, keep it a separate file
  under `docs/**` (tracked by Git LFS when the repo uses it) and link it; never embed a large base64
  image.

## Check

Open the page at desktop width and at 375 px, in light and in dark (the template's theme button
switches). Fix:

- Text that crosses a box edge, overlaps another label or an arrow.
- An arrow that does not touch both shapes, or crosses a box.
- A figure with no caption, or a hue with no legend entry.
- A page that scrolls sideways at 375 px.
- Leftover example content from the template.

With a browser tool, take a screenshot; without one, say the page was not checked visually.
