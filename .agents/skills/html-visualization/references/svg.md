# Drawing inline SVG

Hand-placed SVG needs no library, but nothing lays it out for you. Plan the coordinates before writing
tags, and look at the result.

## Canvas

- `viewBox="0 0 960 H"` for a full-width figure, `0 0 480 H` for each half of a `.pair`. Pick `H`
  from the content; leave 20 units of margin on every side.
- Wrap an SVG wider than a phone in `<div class="wide">` inside its `<figure>`, with the legend and
  caption after the div: under 760 px it keeps a 720 px minimum width and scrolls inside the figure.
- The SVG scales with the page, so its font sizes are in viewBox units. At 960 wide they render
  close to CSS pixels on a desktop.

## Boxes and text

- A node is a `<rect class="box-…" rx="8">` and one or two `<text>` lines centred with
  `text-anchor="middle"`: the title (`.t`, 14) and a detail line (`.s`, 12; add `.m` for a path or a
  code name). Use `rx` = half the height for a state.
- Size the box to its longest line: about 8 units per character for `.t`, 7 for `.s .m`, plus 24.
  A 170 × 64 box fits about 18 title characters. Shorten the label before you shrink the font.
- With a 64-high box at `y`, put the title baseline at `y + 28` and the detail at `y + 48`. With one
  line, `y + h / 2 + 5`.
- Line up boxes on a grid: the same `y` along a row, the same `x` down a column, equal gaps (80 is a
  good gap for a labelled arrow).
- Group with a `.box-dash` rectangle 16 units outside its members, and a `.lab` label (upper case,
  short) in its top-left corner.

## Arrows

- Draw arrows after boxes so they sit on top. Start and end 4 units outside the box edges, so the
  head touches the edge without hiding under it.
- Straight `<line>` when the boxes line up; a cubic `<path d="M x1,y1 C mx,y1 mx,y2 x2,y2">` with
  `mx` halfway between when they do not. Leave a box from its side, not its corner.
- Arrow classes carry meaning: `.a` a normal call, `.a-acc` the path the section is about, `.a-bad`
  the broken or slow one, `.a-good` the fixed or fast one, `.a-dash` a return value, an async event or
  something optional. Say this in the legend when a figure uses more than one.
- Arrow labels use `.al`: its stroke in the card colour clears a gap behind the text, so a label can
  sit on a line. Put it above a horizontal arrow (`y - 8`), beside a vertical one.
- Never let an arrow cross a box. Move a box, route around it, or split the figure.

## Sequence diagrams

- One column per actor, 200 to 240 units apart. Actor title at the top, a `.life` line down.
- Time runs down: one message per 34 to 40 units. An `.act` bar on a lifeline shows that actor busy.
- Calls are solid arrows ending 4 units short of the target's lifeline or bar; replies are `.a-dash`
  pointing back. Label every arrow with what happens, in plain words ("read the M_Rock file"); use the
  real call name only for a call the reader makes ("loadMaterial(MI_Rock_Red)").
- A self-call is a small `path` out and back (`M x,y h40 v22 h-36`) with its label to the right.

## Checking the drawing

Open the page and zoom in on each figure. Fix every label that crosses an edge or another label, every
arrow head that floats or hides, and every hue that is not in the legend. Then switch to dark and look
again: a colour that was not a token shows up there.
