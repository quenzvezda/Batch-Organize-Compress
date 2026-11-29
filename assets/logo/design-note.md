# Batch Mover — design note

## Recommendation: "Align" (direction A)

Two identical file cards. One is squared and sits behind; the other is still crooked, sitting in front of it in amber. The squared card is the tidy set; the crooked one is the file still being sorted. A constant 4-unit gap separates them, so neither card is hidden or damaged: *nothing is lost*. Two shapes in total.

Why this one:
- **It carries the product line.** It reads as "a batch" (more than one card, stacked) and as "being put in order" (one card isn't aligned yet). The accent marks that card, so the colour has a job.
- **It survives 16 px.** At the 24 px taskbar size it is still two cards and a gap. At 16 px it is a light card and an amber card, with the gap still open.
- **It is quiet.** Flat, two rectangles, one module (4 units) for radius, gap and minimum thickness. No gears, arrows, sparkles, letters or photo symbols.

## Colours

| Role | Hex | Contrast |
|---|---|---|
| Neutral on light (soft charcoal) | `#2E3135` | 11.8 : 1 on `#F3F3F3` |
| Neutral on dark (mist) | `#E6E8EB` | 13.3 : 1 on `#202020` |
| Accent (amber) | `#CF7016` | 3.2 : 1 on the light taskbar `#F3F3F3`, 4.6 : 1 on the dark taskbar `#202020` |

I chose amber over teal. It means "in progress", which matches the crooked card, and it clears 3 : 1 on both taskbar colours. A deep teal (`#0F766E`) drops to about 3 : 1 on a dark taskbar. A mid teal (`#138A80`) would also work on both taskbars if you prefer a calmer, more technical feel. Only the accent would change.

## Construction rules

- **Grid:** 48 × 48 units with 4 units of padding, so the live area is 4–44.
- **One module of 4 units:** corner radius 4, gap 4, minimum thickness 4.
- **Cards:** both are 20 × 26 units (about 3 : 4), radius 4.
  - Squared card: x 22–42, y 4–30. Its edges sit on even grid lines, so they are crisp at 24 and 48 px.
  - Crooked card: centred at (18, 29.5), tilted by a 1 : 4 grid slope (−14.04°).
- **Gap:** the crooked card, grown by 4 units (radius 8), cuts the squared card. Cut edges stay sharp; every outer corner keeps radius 4. In the SVGs the cut is a mask, so the gap is truly transparent in every version.
- **App icon:** Windows shows one `.ico` on both light and dark taskbars. A charcoal-only mark disappears on a dark taskbar (1.25 : 1) and the light version disappears on a light one (1.1 : 1). The icon therefore puts the mark at 85% on a charcoal tile (inset 2, radius 10), with a mist card and an amber card on it.
  - On a light taskbar it reads as a solid tile. On a dark taskbar the tile recedes and the mark looks like its dark-background version.
  - The 16, 24, 32 and 48 px frames are pixel-fitted: the squared card snaps to whole pixels.
  - At 16 px the mark is 90% so the gap stays at least about 1.3 px.
- **Wordmark:** "Batch Mover" is constructed from stems, rings and arcs on a cap-height grid, not set in a font, so there is no font licence to clear.
  - Medium weight: stems are 13% of cap height, x-height is 72%, and round letters overshoot by 1.5%.
  - In the lockup, the cap height is 18 units against the 40-unit mark, the text is centred on the mark, and the gap after the mark is 10 units.
  - If you'd rather use a typeface, a geometric sans under the SIL Open Font License, outlined, would also fit. I did not download any font.

## What I rejected, and why

All candidates were sketched and checked at 16, 24, 32 and 48 px on light and dark. The sketch sheets stayed with the original design hand-off and are not in this repository.

| Sketch | Verdict |
|---|---|
| A3 three upright cards, the first one leaning | Reads as the familiar "books on a shelf / library" glyph, and as a bar chart. |
| A4 three wide slabs, the top one tilted | Collapses into a hamburger menu at 16 and 24 px. This was the explicit check, and it failed. |
| A2 / T three cards in a stepped stack | The back cards turn into thin concentric hooks that read as an RSS / Wi‑Fi glyph at 16 px. Too much detail. |
| S crooked card peeking from under the squared one | The meaning sits on the thinnest part; at 16 px the accent is a sliver. |
| PR crooked card tilted toward the squared one | Leaves a sharp spike on the squared card: fragile. |
| B1 folder with a card going in | The generic "folder with document" icon. |
| B2 folder whose tab is the crooked card | Reads only as a folder. It says nothing about "batch" or "order". |
| B3 steps into a folder, F/FR folder + crooked card (hybrid) | B3 falls apart into three blobs. The hybrid works at 24 px, but the tab cue is lost at 16 px and the folder adds a shape without adding meaning. |
| C1 / C2 box with cards rising | At 24 px these read as a printer or an inbox tray, both on your reject list. |
| C3 crooked card in a box, squared card outside | Two unrelated groups at small size. Direction C is better kept for a secondary illustration (for example an empty-state or onboarding graphic), not the icon. |

Look-alike check for the chosen mark:
- **Copy/duplicate glyph:** the closest risk. Two upright cards offset diagonally would *be* that glyph. The tilt and the cut gap are what keep it apart, and the tilt stays visible at 16 px (about 2 px of lean over the card).
- **Hamburger, inbox, printer:** no.

## Files

- **Mark (SVG):**
  - [mark/batch-mover-mark-mono.svg](mark/batch-mover-mark-mono.svg)
  - [mark/batch-mover-mark-colour.svg](mark/batch-mover-mark-colour.svg)
  - [mark/batch-mover-mark-dark.svg](mark/batch-mover-mark-dark.svg)
  - [mark/batch-mover-mark-mono-reversed.svg](mark/batch-mover-mark-mono-reversed.svg)
- **Lockup (SVG, text as outlines):**
  - [lockup/batch-mover-lockup.svg](lockup/batch-mover-lockup.svg)
  - [lockup/batch-mover-lockup-dark.svg](lockup/batch-mover-lockup-dark.svg)
  - [lockup/batch-mover-lockup-mono.svg](lockup/batch-mover-lockup-mono.svg)
- **App icon:**
  - [icon/batch-mover.ico](icon/batch-mover.ico): 16, 24, 32 and 48 px as 32-bit bitmaps, 256 px as PNG.
  - [icon/batch-mover-app-icon.svg](icon/batch-mover-app-icon.svg)
  - The frames as PNGs in [icon/png/](icon/png/)
- **Preview:** `preview.html` and `preview/` are generated, not committed: run the two scripts below to recreate them.
- **Source:** [src/](src/). `geom.py` holds the geometry that every output is built from; `python build.py` and then `python build_preview.py` regenerate everything.

**Optional extra icon sizes.** At 125% and 150% display scaling, Windows asks for 20, 30, 36, 40 and 64 px frames and scales the nearest one if they are missing. The brief asked for 16, 24, 32, 48 and 256 only, but adding those five sizes is one line in `build.py` (`SIZES`).
