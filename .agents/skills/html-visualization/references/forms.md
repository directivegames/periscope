# Visual forms

Name what a section shows, then the shape of its data. The shape picks the form. Classes are
from [../assets/template.html](../assets/template.html).

| Section shows | Data shape | Form | Built from |
| --- | --- | --- | --- |
| Components and calls | Nodes and directed edges | Box-and-arrow diagram, layers left to right or top to bottom | SVG `.box-*`, `.a-*` |
| Order of events across processes | Messages between actors over time | Sequence diagram | SVG `.life`, `.act`, `.a-*` |
| Stages of a pipeline | Ordered steps, each with detail | Pipeline cards | `.flow` > `.stage` |
| States | States and transitions | State diagram | SVG `.box-*`, curved `.a` paths |
| A change, or two options | Two versions of one structure | Two figures side by side, same layout | `.pair` with `.tag` |
| Properties per item | Items × attributes, yes/no/partial | Matrix | `table.matrix`, `.dot.*` |
| Sizes, times or counts per item | Items with one number | Ranked table with bars, largest first | `table.matrix`, `.num`, `.bar` |
| Events by date | Dated events | Timeline: a horizontal axis with ticks, or a table ordered by date | SVG or `table.matrix` |
| Code layout | A file tree with roles | Tree in `<pre>`, one comment per line | `<pre>` |
| Findings by severity | Groups of short points | Cards, coloured by severity | `.cards` > `.card.good/.bad/.warn` |

## Guidelines

- Show one point per figure. Split a diagram that shows two.
- Keep a diagram under about 12 boxes. Group the rest into a dashed region (`.box-dash`) with a
  label, and draw the inside in its own figure.
- In a before/after pair, keep every unchanged box in the same place, so only the difference moves.
  Colour only what changed.
- Sort tables by what the reader cares about (worst first, largest first), not by name.
- Use bars on one baseline, not pie charts. Scale every bar to the largest value
  (`--v: <value / max × 100>%`) and print the number beside it.
- Use a table for exact values and a chart for a pattern. When the reader needs both, put the number in a
  `.num` cell beside the bar.

## Snippets

Pipeline cards (they wrap to one column on a phone):

```html
<div class="flow">
  <div class="stage"><div class="when">Compile</div><h3>tsc</h3>Emits <code>dist/</code>.</div>
  <div class="stage"><div class="when">Bundle</div><h3>tsup</h3>Inlines workspace code.</div>
  <div class="stage"><div class="when">Test</div><h3>QUnit</h3>Runs <code>test/**</code>.</div>
  <div class="stage"><div class="when">Publish</div><h3>npm</h3>Tags by channel.</div>
</div>
```

Before/after pair:

```html
<div class="pair">
  <figure><span class="tag bad">Before</span><svg viewBox="0 0 480 300" role="img" aria-label="…">…</svg></figure>
  <figure><span class="tag good">After</span><svg viewBox="0 0 480 300" role="img" aria-label="…">…</svg></figure>
</div>
```

Findings as cards:

```html
<div class="cards">
  <div class="card bad"><h3>Blocking</h3><ul><li>…</li></ul></div>
  <div class="card warn"><h3>Should fix</h3><ul><li>…</li></ul></div>
  <div class="card good"><h3>Fine</h3><ul><li>…</li></ul></div>
</div>
```

State diagram: boxes for states, a curved path per transition, the event on the arrow:

```html
<svg viewBox="0 0 960 200" role="img" aria-label="Idle to Loading on load(), Loading to Ready on success or Failed on error, Failed back to Loading on retry">
  <rect class="box" x="20" y="70" width="140" height="56" rx="28"/>
  <text class="t" x="90" y="103" text-anchor="middle">Idle</text>
  <rect class="box-accent" x="280" y="70" width="140" height="56" rx="28"/>
  <text class="t" x="350" y="103" text-anchor="middle">Loading</text>
  <rect class="box-good" x="560" y="20" width="140" height="56" rx="28"/>
  <text class="t" x="630" y="53" text-anchor="middle">Ready</text>
  <rect class="box-bad" x="560" y="124" width="140" height="56" rx="28"/>
  <text class="t" x="630" y="157" text-anchor="middle">Failed</text>
  <line class="a" x1="164" y1="98" x2="276" y2="98"/>
  <text class="al" x="220" y="90" text-anchor="middle">load()</text>
  <path class="a-good" d="M424,88 C490,88 490,48 556,48"/>
  <path class="a-bad" d="M424,108 C490,108 490,152 556,152"/>
  <path class="a-dash" d="M560,170 C460,200 380,170 360,130"/>
  <text class="al" x="460" y="194" text-anchor="middle">retry</text>
</svg>
```

Layers, sequences, matrices and ranked bars: copy the matching section of the template.
