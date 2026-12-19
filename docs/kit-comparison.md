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
| State icons and state buttons | `StatusIcon`, `StatusButton` (`ui/status.slint`) | `StateIcon`, `StateButton` |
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

The table above is the measured result of this run. Every pair that is not identical is accounted for here.

No pair is expected to differ: the parts are the same Slint source with only the names of the globals changed, and both builds use the same renderer, fonts, fixture and window size.
