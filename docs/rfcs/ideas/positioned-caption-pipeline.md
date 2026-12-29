---
stage: idea
---

# Positioned Caption Pipeline (CEA-708 / EIA-608 Preservation)

## Lived Snag

Broadcast captioners put deliberate craft into placing captions out of the way of game boards, contestant scores, and lower-third graphics (using CEA-708 `DefineWindow` 75×210 anchor grids and EIA-608 PAC rows/indents). Almost every consumer DVR and transcoding stack strips those coordinates into bottom-center `SRT`, obscuring the exact on-screen information viewers are trying to read.

## Core Conceptual Split

Separate **canonical caption geometry extraction** (preserving exact CEA-708 windows, anchor IDs, pen styles, and EIA-608 row/column coordinates in the internal event model) from **renderer-specific projection** (positioned WebVTT `line:`/`position:`/`align:`, `ASS/SSA`, or native overlay rendering).

## Rough Direction

Once the corpus collector records real multi-week CEA-708 and EIA-608 positioning traces across different shows and captioning houses, specify a lossless intermediate caption representation and deterministic renderers that respect captioner placement on web and TV players.

## Open Questions for a Future Stage 1 Proposal

- How consistently do real US OTA broadcasts populate CEA-708 `DefineWindow` coordinates vs. relying on transcoded EIA-608 PAC rows?
- Which target format (`WebVTT` with positioning cues, `ASS/SSA`, or a custom web overlay) preserves placement most faithfully across Apple TV, Android/Google TV, and desktop browsers?
- How should caption style overrides (font size, background opacity) balance user accessibility preferences with captioner avoidance zones?
