## The Bareed theme is opt-in; the kit's defaults are unchanged

Bareed's look is a theme of its own in the kit, `BareedTheme`, read only by the Bareed-model parts listed below. Only Bareed uses them. `Tokens` and every part the other five apps use (`TitleBar`, `IconButton`, `StateIcon`, the tooltips) have exactly their v0.3.0 values, so Nosos, Jadawel, Shara2e7, Rosoom and Wathaeq look as they did. The kit's CI job `unchanged since v0.3.0` draws the kit gallery at v0.3.0 and at the new commit and fails on one changed pixel (artifact `kit-unchanged`).

## What comes from the kit

Bareed takes these from Maktab-Kit (`@maktab_kit/kit.slint`) and no longer has a copy of its own:

| Part | In the kit | Name in Bareed's `.slint` |
|---|---|---|
| Colours, direction helpers, radius, sizes, typeface | `BareedTheme` (`ui/bareed.slint`) | `Colors` and `Dir`, both import aliases of `BareedTheme` |
| Title bar: icon, title, slot for the app's controls, drag area | `PlainTitleBar` (`ui/caption.slint`) | `PlainTitleBar` |
| Minimize, maximize and close buttons, and the maximize bounds Snap Layouts reads | `WindowButtons` (`ui/caption.slint`) | inside `PlainTitleBar` |
| Icon buttons of the ribbon and the title bar | `Action` (`ui/action.slint`) | `Action` |
| Tooltips: the store and the bubble | `Tips`, `TipBubble` (`ui/action.slint`) | `Tips`, `Tooltip` |
| Text and modal helpers | `Label`, `Modal` (`ui/action.slint`) | `Label`, `Modal` |
| Menus | `DropMenu`, `MenuRow` (`ui/menu.slint`) | `RibbonMenu`, `MenuRow` |
| State icons and state buttons | `StatusIcon`, `StatusButton` (`ui/status.slint`) | `StateIcon`, `StateButton` (components that inherit the kit's) |
| The 87 icons | `Icons` (`ui/image-icons.slint`, `ui/icons/svg/`) | `Icons.<name>` |
| The Alexandria typeface file | `ui/fonts/Alexandria-UI.ttf` | registered from the kit's folder |

Still in Bareed, because they are about mail and not about chrome: the ribbon's table of commands (`Toolbar`), the sender badge (`VerifiedBadge`), the information bars of a message (`InfoBar`, `InfoLink`), the authentication pill and the mail canvas.

Windows 11 Snap Layouts stays in `src/snap.rs`. It reads the place of the maximize button from `maximize-bounds`, which the kit's title bar now reports, and tells the button when it is hovered or pressed through `maximize-hovered` and `maximize-pressed`.

## Why the kit as it was could not draw Bareed

The kit's own parts (0.3.0, and still its defaults) are a different design, so using them would have changed Bareed:

- `IconButton` drew icons as `Path` elements on a 20-unit grid. Bareed's icons are SVG images on a 24-unit grid, 18px in a 32px button, tinted with `colorize`. The outlines are different drawings.
- `Tooltip` was a child of each button and placed itself beside it. Bareed has one bubble for the window, fed by the `Tips` store, which also carries link hosts and badge owners that the mail reader depends on.
- `TitleBar` had a fixed composition (suite switcher, command field, title-bar icons) at 40px. Bareed's is 38px with its own controls (sync, sync state, update, search) between the title and the window buttons.
- `Tokens` holds the suite's palette, not Bareed's, a 40px title bar, and starts dark and right-to-left.
- The kit had no menu, no state icon and no image icons at all.

The kit now has Bareed's parts, moved over unchanged, next to its older ones, and Bareed's values as the theme `BareedTheme`. The older parts and `Tokens` are untouched: they stay as the other apps use them.

## Differences

The table at the top of this report is what this run measured. The comparison allows no changed pixel: the job fails unless all 24 pairs (six screens, in English and Arabic, light and dark) are identical, so a report from a passing run shows 24 of 24 at 0%. The side without the kit is the commit the pull request is based on.

Nothing in the kit or in Bareed's use of it had to be explained away. The parts are the same Slint source under other names, and both builds use the same renderer, fonts, fixture and window size.

### When the comparison runs

The comparison is for a change that moves Bareed onto the kit, so it needs a base that does not use the kit yet. The workflow's first job, `base`, reads only the base's `Cargo.toml`. If the base already depends on Maktab-Kit, as main has since #17, there is nothing to compare against: the job puts up a notice saying so, the render and compare jobs are skipped, and the run passes without building anything. Against a base without the kit it draws and compares all 24 pairs as described above.

### What a screenshot proves

The harness checks what it is about to draw, so a pair cannot match by both being empty: the reading pane has the expected subject and the list has messages; the More menu lists its commands and every row is made and has a size; and the tooltip is put up by the maximize button itself, after the pointer has rested on it for the button's real 500ms wait, with the expected words, and is on screen.

### What the earlier runs found

Those runs compared 18 pairs; Arabic light was added after them.

- **Run 50537548941 drew nothing.** The fixture's store keeps its key in the system keyring and the runner had none. The render jobs now unlock one, as the Desktop workflow does.
- **Run 50538885811: 16 of 18 pairs at 0%, two at 3.2636%** (64,120 of 1,964,700 pixels each): `mail-en-light` and `titlebar-tooltip-en-light`, which are two captures of the same window, the first one the harness makes. The difference was the typeface of every text in that window and nothing else. The cause was in the harness, not in the kit:
  - The harness made its first window and only then registered Alexandria, the way the app does at start-up (`i18n::register_bundled_fonts`).
  - Without the kit, that first window had already settled on the runner's fallback sans, so it was drawn in the fallback face.
  - With the kit, `ui/bareed.slint` imports the font file, so Slint registers Alexandria when the window is made, and the same window was drawn in Alexandria.
  - Every later window, on both sides, was made after the registration and matched.
  - The app itself registers the font before it makes its window, so users never saw the fallback face. The harness now does the same: it registers the fonts before the first window (`kit_shots.rs`).
- **Desktop run 50538885711** failed one test of 1,826, `rules_icon_controls_have_names_and_tips_in_english_and_arabic`, on all three systems. It counts elements whose type is named `StateIcon`; importing the kit's `StatusIcon` under that name left the type named `StatusIcon`. `StateIcon` and `StateButton` are now components of Bareed that inherit the kit's, as `Tooltip` already was, so the names the tests and accessibility tools see are the ones Bareed always had. That changes no pixel.
