# Artwork

Illustrations for the status panel and the system tray. All fourteen images were drawn with Codex's built-in image tool (`image_gen`, called through the img-gen skill's `codex-image.mjs`), then the background was cut out and the canvas unified. The assets are PNG, not vector; to change them, regenerate instead of editing pixels by hand here.

| File | Size | Used for |
| --- | --- | --- |
| `tray-ok.png`, `tray-warn.png`, `tray-down.png`, `tray-unknown.png` | 64×64 | System tray icons. `src/tray.rs` embeds them with `include_bytes!`, and at startup they are written into the runtime directory and handed to Qt |
| `mood-ok.png`, `mood-warn.png`, `mood-down.png`, `mood-unknown.png` | 192×144 | The figure in the status panel title area. `build.rs` embeds them in the Qt resources; in QML they are `qrc:/qt/qml/pinshuo/ui/art/mood-<level>.png` (`qml/StatusPanelView.qml`) |
| `glyph-frontend.png`, `glyph-gateway.png`, `glyph-pinyin.png`, `glyph-speech.png`, `glyph-backends.png` | 64×64 | One each for the frontend, Gateway, pinyin, speech and other backends in the panel's chain, drawn before the name (18 px; 36 px at 2× scale) |
| `glyph-settings.png` | 64×64 | The gear on the "打开设置…" (Open settings) button (16 px) |

The level in each file name is the `Level` in `overview.rs`: `ok` normal, `warn` degraded, `down` unavailable, `unknown` unknown.

## Design

- The protagonist is Pinshuo's speech bubble: an orange (`#F97316`) oval bubble with a small tail at the lower left, outlined in deep teal (`#134E4A`), with the same shape and colors as `icons/pinshuo.svg`.
- **Tray**: inside the bubble are three cream (`#FFF7ED`) sound-wave bars, and a round status badge sits over the lower right corner. The four levels are told apart by the **shape** of the badge, not only by color: check mark (normal, green `#3FB950`), exclamation mark (degraded, yellow `#E3B341`), cross (unavailable, red `#F85149`), question mark (unknown, grey `#8B949E`). The badge colors match `levelColors` in `StatusPanelView.qml`, and the tests in `tray.rs` check this. The tray icon is only 22 to 44 px, so it uses heavy outlines and large color blocks, and has no face.
- **Small illustrations in the panel body**: only orange, teal and cream, **no status colors**. They divide the work with the status dots and status words: the illustration says "which link this is", while color and text say "how it is". The illustration of an unavailable link is faded to 75%, and unknown to 50%, but the status does not depend on it (without the illustrations the panel loses no information). Backend cards (in the engine's own color) get no illustration.
- **Panel**: the same bubble grows expressions in four moods. Normal is smiling, with the sound waves as arcs; degraded is uneasy, sweating, with uneven waves; unavailable is asleep and gentle, eyes closed, with a plaster on its forehead and the waves lying flat as two short dashes (soft, not blaming); unknown has wide eyes looking to one side, paler in color, with a question mark floating beside it. Each mood carries a small status-colored mark (green sparkle, yellow sweat drop, red plaster, grey question mark). Beneath the figure sits a pale disc in the status color, and the panel title background is a pale tint of the status color, so the status is expressed three ways at once: figure, color and text. The status words and accessible names do not change.

## How they were generated

Three generations, each a natural-language prompt, canvas 1024×1024, on a pure magenta (`#FF00FF`) background (Codex does not output transparent backgrounds, so the images are drawn on a solid color and then cut out). Codex gives a different image each time and cannot reproduce one from a seed; the prompts below give the direction and do not guarantee the same image.

Tray (four icons in a 2×2 grid):

> A sheet of four flat vector app status icons for a desktop system tray, arranged in a 2 by 2 grid ... on a perfectly flat solid magenta (#FF00FF) background. All four icons share one base: a speech bubble shaped as a wide rounded ellipse with a small tail at its lower left, filled warm orange (#F97316), with a bold uniform deep teal (#134E4A) outline. Inside the bubble sit three cream (#FFF7ED) vertical rounded bars of different heights, like a sound wave. Each icon has a round status badge overlapping the bubble's lower right corner ... top left: green (#3FB950) badge with a check mark; top right: amber (#E3B341) badge with an exclamation mark; bottom left: red (#F85149) badge with a cross; bottom right: gray (#8B949E) badge with a question mark. Style: flat colors, thick simple shapes, no gradients, no 3D, no glow, no text or letters, simple enough to stay readable when shrunk to 22 pixels.

Panel (one figure in four expressions, 2×2):

> A character sheet of one friendly mascot shown in four expressions ... The mascot is a speech bubble creature: a wide rounded ellipse body with a small tail at its lower left, filled warm orange (#F97316), with a bold uniform deep teal (#134E4A) outline ... Flat vector sticker style ... top left, normal: smiling ... a tiny green sparkle; top right, degraded: uneasy, one eyebrow raised, a small wobbly mouth, the bars uneven, an amber sweat drop; bottom left, unavailable: asleep and gentle, eyes closed as two calm flat lines, a small sad-but-soft mouth, the tail drooping a little, the three bars lying flat as short dashes, a small red plaster patch on the body; bottom right, unknown: looking sideways with curious wide eyes, the body a paler washed orange, a gray question mark floating beside it.

On the first generation the "unavailable" cell looked angry (the red cracks read as veins), so it was regenerated with the "asleep with a plaster" version; the better of the two attempts was kept.

Small illustrations (six icons in a 3×2 grid):

> A sheet of six small flat vector sticker icons for a software status panel, arranged in a grid of 3 columns and 2 rows ... on a perfectly flat solid magenta (#FF00FF) background. All six share one style: chunky simple shapes, a bold uniform deep teal (#134E4A) outline, flat fills only in warm orange (#F97316), teal (#0F766E) and cream (#FFF7ED), ... no green, yellow, red or gray fills. Each icon must stay readable when shrunk to 18 pixels ... 1 a computer keyboard with a small orange speech bubble above it; 2 a stone archway with two arrows passing through; 3 two jigsaw puzzle pieces joining, one orange and one teal; 4 a microphone with three sound wave arcs; 5 a stack of two shipping crates; 6 a gear with a round hole.

## Post-processing

1. Compute alpha from the proportion of magenta, and remove the magenta that bled into the edges (edge pixel = foreground color mixed with magenta).
2. Split the 2×2 grid, and crop each cell to the bounding box of its opaque pixels.
3. Small illustrations: each sheet was generated twice, and for each icon the one that is clearest at 18 px was picked (the keyboard and microphone from the second pass; the archway, puzzle, crates and gear from the first). Each is scaled so its longest side is 60 px and placed on a transparent 64×64 canvas.
4. Tray: scaled to 62 px wide and placed on a transparent 64×64 canvas. Panel: the four are scaled by the same factor and placed on the same 192×144 canvas, so the title area does not jump when the mood changes.
5. Metadata is stripped, and the PNGs are compressed at the highest setting.

Checks: the small illustrations were shrunk to 18 px on the panel's paper color (`#F2F0EA`) and card color (`#FFFDF8`), and all six are recognizable; the tray icons were shrunk to 22 px and 44 px and viewed on light (`#EFF0F1`) and dark (`#232629`) tray backgrounds, the four levels can be told apart, and there is no magenta fringe.

## Copyright

The assets were generated by Codex's image tool from the prompts above and contain no third-party material. For the repository license, see `LICENSE` and `NOTICE` in the root directory.
