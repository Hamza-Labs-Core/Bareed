# Newsletter rendering regressions

These local fixtures run in a temporary profile with local images. They model the reported layouts. They do not contain original mailbox data. Run the [snapshot command](README.md) to capture all 23 messages, or run the checks without writing PNGs.

```powershell
cargo test --release --locked -j 4 -- pictures::mail:: render_reader_fixtures review_picture_menu_click review_rtl_and_background neon_junk_and_backdrop_pixels neon3_interim_pixels
```

## Fifth review of `055ab6d`

Test commit `37481a8` ran the new reproductions and the previous round through the sanitized reader. The baseline reported `17 passed; 26 failed`. The release build produced zero Rust warnings. An initial full suite run missed the unrelated unread-count cancellation deadline (256.35ms against 250ms). The unchanged suite passed all 963 tests with `RUST_TEST_THREADS=4` and `cargo test --release --locked -j 4 -- --include-ignored`. The two checks in item 18 already passed after moving them to the final row model. The remaining results below show the failing assertions and verified values. Colors use RGBA hexadecimal. For the new corpus compare the [baseline](before/), [updated captures](after/) and [offline browser references](browser/). See [template provenance and licenses](README.md#responsive-corpus).

```powershell
cargo test --locked -j 4 -- fifth:: fourth:: render_reader_fixtures --nocapture
```

| Item | Check | Baseline | Corrected |
| --- | --- | --- | --- |
| 1 | `non_mso` | `["After"]` | `["Show me the button!", "After"]` |
| 2 | `table_paper` | `(#00000000, 0, 40)` | `(#111111ff, 24, 16)` |
| 2 | `rounded_paper` | `#00000000` | `#142d54ff` |
| 3 | `invoice` | `[1]` | `[1, 2]` |
| 3 | `nested_pair` | `[1, 1]` | `[1, 2]` |
| 4 | `transparent` | `255` | `0` |
| 4 | `transparent_border` | `(255, 48, 2)` | `(0, 0, 2)` |
| 5 | `fixed_card` | `[120, 120, 120]` | `[0, 0, 0]` |
| 6 | `inner_margin` | `[(16, 20), (16, 20)]` | `[(0, 36), (0, 36)]` |
| 6 | `margin_chain` | `(20, 20)` | `(10, 20)` |
| 7 | `pending` | `[(1, 1.0, 1.0, 1.0), (1, 1.0, 1.0, 1.0), (2, 0.5, 300.0, 200.0)]` | `[(2, 0.5, 300.0, 200.0), (2, 0.5, 300.0, 200.0), (2, 0.5, 300.0, 200.0)]` |
| 8 | `deep_border` | `[(0, 0, 2)]` | `[(2, 6, 2)]` |
| 9 | `card_button` | `(8, 32, 40, 40)` | `(8, 8, 16, 16)` |
| 9 | `deep_button` | `(26, 26, 32, 32)` | `(6, 6, 12, 12)` |
| 10 | `table_button` | `(false, 1, 32, 44, 0, #0050e0ff)` | `(true, 1, 12, 24, 6, #0050e0ff)` |
| 10 | `outline` | `(0, 0, 0, 32)` | `(2, 12, 24, 8)` |
| 11 | `block_gap` | `[70, 40, 26]` | `[40, 20, 20]` |
| 12 | `auto` | `[(0, 0, 0), (0, 0, 0), (0, 0, 0)]` | `[(1, 20, 20), (1, 0, 0), (1, 0, 0)]` |
| 12 | `border_reset` | `[2, 2]` | `[0, 0]` |
| 13 | `badges` | `(0, 0, 0, 2, 4)` | `(2, 8, 16, 2, 0)` |
| 15 | `vertical` | `1` | `0` |
| 16 | `heading` | `[""]` | `["", "Headline"]` |
| 16 | `zero` | `["Hidden gap text", "Desktop"]` | `["Desktop"]` |
| 17 | `solid` | `48` | `0` |
| 19 | `hybrid` | `1` | `2` |
| 14 | Painted banner height, band and cell insets | `(60, 24, 24)` | `(100, 26, 26)` |

### Visual comparison

The 680px offline Edge references cover the same local templates and images. Browser and Slint font metrics, list spacing, header weights and the background beyond the message column differ. The comparison turned up additional issues in generated mail.

- Inky uses table headers for structural layout. The normal-weight paragraph test returned `700` and now returns `400`.
- MJML's button produced `(false, 1)` and a 550px blue bar. The corrected button is compact and centered at x=876-1015.
- Cerberus initially painted a compact action at x=667-864. The release capture places it at x=847-1044, centered at x=945.5.
- The nested selection in fixture 16 was only 19px high. Its own 60px height is now preserved inside the 120px panel.

The receipt keeps the item and price in two columns inside a centered 600px card. The dark newsletter preserves a 24px margin of dark table color around the lighter card. The geometry fixture verifies the visible heights and offsets separately from the model checks.

## Fourth review of `41f3125`

The baseline at `aea2ef7` adds only tests, a synthetic HTML fixture and baseline images. Run the following with the capture directory set to exercise the layout and pixel checks.

```powershell
cargo test --locked -j 4 -- fourth:: render_reader_fixtures --nocapture
```

The baseline reported `0 passed; 18 failed`. After the fixes all 103 focused tests pass. The release build produced zero Rust warnings. The full release suite passed all 936 tests, including ignored tests. The previous sixteen PNGs are byte-identical to their baseline captures. Compare [fixture 17 before](before/17-surfaces.png) with [fixture 17 after](after/17-surfaces.png).

| Case | Observed failure | Verified after |
| --- | --- | --- |
| A1 inner card | `expected 16px inset, card (686, 311, 945, 337)` | The colored paragraph spans x=702-929, leaving 16px inside each edge of its 260px column. |
| A2 paired cards | `[1, 1, 1]` | `[1, 2]` for the heading and the two cards on one line. |
| A2 inner frame | `(true, 12, 2)` | `(false, 0, 2)`. The inner frame owns the inset. The outer row has two columns. |
| A2 inside a band | `(1, 2, 1)` | One band with one line and two cells. |
| B contrasting paper | `Color { red: 0, green: 0, blue: 0, alpha: 0 }` | Opaque white survives against navy even with a white outer band. |
| C rounded band | Border width `0`, transparent stroke, `corner [0, 80, 224]` | 2px #002a73 stroke and 14px radius. The corner outside the curve is white. |
| D painted wrapper | Both variants gave `(false, Color { red: 0, green: 0, blue: 0, alpha: 0 }, 0)` | The table and div variants keep the #142d54 frame and its 24px inset. |
| E direction changes | `[2, 0]` | `[1, 1]` for both centered wrappers. |
| F inherited padding | `[(36, 48, 36, 48), (28, 28, 28, 28), (28, 40, 28, 40)]` | The button and wrapper inset pairs are `[(12, 24, 24, 24), (8, 8, 20, 20), (4, 8, 24, 32)]`. |
| F placement | `1` | The button is left-aligned by its parent (0), with its own caption centered. |
| G filtered image | White head with `28, 32, 14, 0` | Both states retain #ddeeff, 24px and 32px insets, 14px radius and one white paragraph. The resolved backdrop is 48px wide. |
| H1 frame margins | `(0, 0)` | 40px and 20px before the frames. |
| H2 column margins | `[(30, 0, 30, 0), (10, 10, 10, 10)]` | `[(30, 0, 0, 0), (10, 10, 0, 0)]`. The margin belongs to each enclosing column. |
| H3 parent and child | `(40, 40)` | Both adjoining margins collapse to 20px. |
| H4 filtered images | `[6, 40]` | The remaining visible neighbours have gaps of 40px and 20px. |
| I preheader | `["", "Desktop"]` | Only `["Desktop"]` remains. |
| J parent and child | `(0, 0)` and `later div backdrop (1280, 800, 0, 0)` | The parent has a 2px border and 12px radius. A separate 10px image strip paints after the paragraph. |
| J later row | `(80, 0)` | The second row keeps 80px height and its 48px test image. |

The box tree distinguishes the outer band, the column that fixes the row identity, and a nested group of runs with its own paint surface. The presentation remains bounded. Additional arbitrary nesting and merged cells are outside the supported CSS subset. Margins collapse between visible runs after filtering. The picture worker and sender policy continue to control image resolution.

## Third review of `62ed178`

The earlier sixteen-image comparison is available at `41f3125`. Run the snapshot command at `62fa808` for the first baseline. Its nine layout tests and one fixture test reported `0 passed; 10 failed`. The additional tests at `e05d854` ran against the same renderer and reported `0 passed; 9 failed` for `neon3_`. All 86 focused checks now pass, including three additional edge cases and the full-window interim comparison. The release build had zero warnings. The full run with ignored tests enabled reported `919 passed; 0 failed; 0 ignored`. All sixteen release PNGs matched their focused captures byte for byte.

[See the nested frames before](before/16-frames.png) and [after](after/16-frames.png). Measurements below use the Windows software renderer.

### How the reader handles boxes

The worker builds a tree of styled blocks, tables, rows, cells and inline boxes as it reads the sanitized HTML. Leaves refer to text runs and picture slots. The tree keeps the outer frame and the column surface separate, so a heading, button or avatar cannot supply the dimensions of its parent. A traversal assigns the edges of wrappers to the perimeter of each row. It records the owning box with each run, then the reader builds Slint rows from the visible runs after picture filtering. Picture decoding and permission checks stay on the existing worker path.

The reader preserves a cell with explicit height even when its only content is hidden. A width alone or padding alone does not retain a hidden-only cell. An intentionally empty gutter still keeps its width. In fixture 16 the visible empty band measures 520 by 28 pixels. The padding-only cell below it paints nothing.

### Claude findings and overlapping Neon cases

| Case | Quoted failing value | Passing result |
| --- | --- | --- |
| F1 / Neon F2 | `[(600, 0, 0), (600, 2, 2)]` and `button at 636 instead of 796` | Both bands stay centered, with line placement left for LTR and right for RTL. The fixture button starts at x=796. |
| F2 / Neon F6b | `(20, 20, 10, 10, 20, 0)` | `(0, 0, 0, 0, 20, 20)`. Internal padding and margins are zero. Both columns have equal top insets. |
| F3 | `(300, 0, 0)` and no trim pixels | `(300, 120, 30)`. The brown panel spans y=299-418, the scalloped edge y=299-308 and the inset title starts at x=850, y=329. |
| F4 | `[(5, 10), (5, 10), (0, 30)]` and `46` between adjacent blocks | Two authored 30px paddings yield 60px. Two adjacent 20px margins yield 20px. |
| T1 / Neon F9 | `unframed inset` with `left: 20` | The painted line cell has 20px top padding and the unframed band inset is zero. |
| N1 | `excess spacers discarded the layout` | 520 empty spacers retain the first 512 and the following text. |
| N2 | `framed column (796, 521, 1315, 720) and sibling (796, 721, 1315, 739)` | The two columns span x=796-1055 and x=1056-1315, both y=521-720. The image stops at the first column boundary. |
| R2 | `["Desktop"]` and `hidden-only cell bounds (1500, 1120, 0, 0)` | The sized cell paints its background. The hidden content contributes no text. |

### Additional Neon findings

| Case | Quoted failing value | Passing result |
| --- | --- | --- |
| F1 | `(0, 0, 0, 0, 14, 0)` while blocked, then `(32, 24, 32, 24, 14, 2)` | Interim, blocked and loaded geometry all read `(32, 24, 32, 24, 14, 0)`. The whole window remains pixel-identical on resolving the 1x1 tracker from local bytes. |
| F3a / F3b | `[(600, 2), (600, 0), (600, 0)]` | The RTL wrapper, fixed nested table and unsized nested table all retain `(600, 1)`. |
| F4 | `[["", "Desktop"], ["", "Desktop"]]` | The second, width-only cell is omitted even with a nested hidden descendant. |
| F5a | Backdrop width `0` | The column retains the 48px test backdrop across both paragraphs. |
| F5b | Repeat mode `3` | The inner background shorthand resets to mode `0` (repeat). |
| F6a | `(3, false, 0, 1)` | `(1, true, 20, 3)` for a single framed body with a 20px inset and three lines of content. |
| F6c | `(24, 40, 0)` | The outer cell has 24px and 32px insets. Its single button keeps its own 4px and 8px padding. |
| F7 | `513 columns` | Over-budget rows discard empty gutters and retain the content within the 32-column limit. |
| F8 | `(48, 24)` | The parent has zero fixed width and radius. Only the avatar has a 24px radius. |

Additional checks caught a one-sided margin of `26` instead of 20, missing stacked-column insets `(0, 0, 0, 0, 0, 20, 20, 20)` and `2` rows when both siblings contained nested tables. All three now pass. Removing the inherited image width also exposed `banner corner #ef9844, expected #f4e6c9`. Clipping now uses the actual image bounds. See [the career fixture](after/14-weekly.png).

The native reader remains a bounded email renderer. The Slint presentation supports a band containing framed columns and their stacked runs. It does not implement arbitrary browser nesting, merged cells or general CSS layout.

## Earlier nested layouts and CSS precedence

The historical comparison at `62ed178` used the `56f2aa1` renderer as its baseline. The two test-only commits are `7621abd` and `b1be424`. The baseline runs reported `0 passed; 11 failed` for `rereview_` and `0 passed; 9 failed` for `neon_`. The fixture pixel test also failed separately. The same checks pass in the focused suite of 67 tests. The release build had zero warnings. The full run with ignored tests enabled reported `900 passed; 0 failed; 0 ignored`. All fifteen release PNGs matched the focused captures byte for byte. All coordinates below are physical pixels on the Windows headless software renderer.

The earlier capture pairs remain available in the `62ed178` commit. The third review above supersedes the earlier nested-padding and hidden-only-cell expectations.

| Review case | Observed before | Passing assertion or measurement |
| --- | --- | --- |
| C1 box edges | `[24, 24]` for bottom margins and `[20, 20]` for top padding counted as margins | Bottom margins are `[0, 24]`. A single 20px inset encloses the two paragraphs. |
| C1 declaration order and nesting | `[(5, 0), (15, 0), (60, 0)]` | Margin and padding pairs are `[(5, 10), (5, 10), (0, 30)]`. |
| C2 margin resets | `[20, 20]` | Both zero and zero-auto shorthands reset top margins to `[0, 0]`. |
| C3 nested spacer | `1` spurious spacer | Zero extra spacers, one 300px minimum height. A genuine spacer receives no backdrop. |
| C4 nested backdrop | `2` boxes and `nested trim Some(229)..Some(316)` | One box. The trim occupies y=209-218 on the 150px panel in fixture 15. |
| C5 budgets | `100 gutter rows fell back to plain text` and `13` rows for seven icons | 100 rows render. All seven items and six gutters share one row. A separate 512-spacer limit bounds empty markup. |
| C6 multi-run columns | `2` rows and `column starts Some(453) vs Some(526)` | One row with two columns. In fixture 15 both run from y=375 to 455 with 20px between them. |
| C7 class precedence | `[Some(16711680), Some(255)]` for reversed class lists. Named colors gave white `Some(16777215)`. | Both lists yield blue `Some(255)` at 20px even with another rule for the first class later in the sheet. |
| C8 trusted pictures | Already approved | The closed reader remains unchanged. More offers the sender command for trusted mail. |
| R1 placement | `[(600, 0), (600, 0), (400, 2)]` | `[(600, 1), (600, 1), (400, 0)]`. The heading and columns in fixture 15 share x=686. |
| R2 hidden child | `["", "Desktop"]` | Only `["Desktop"]` remains. |
| R3 padding | `[(28, 0, 0), (0, 24, 32), (0, 4, 8)]` and `padding background 13681` | Margin, top and left padding are `[(0, 8, 0), (0, 0, 0), (0, 4, 8)]`. More than 25,000 pixels of the padded cell retain its background. |
| R4 width cascade | `["End"]` | `["A", "B", "End"]` after stylesheet and inline width overrides. |
| R5 malformed CSS | `["Paren", "Quote", "End"]` | Only `["End"]` remains after recovering a later display declaration. |
| R6 picture cascade | `["cid:mobile", "cid:inline"]` | `["cid:desktop", "cid:important"]` for the media override and important class rule. |
| R7 row direction | `("SKU", 0, 0)` | `("Arabic", 2, 2)` for the first displayed cell and the two right-aligned boxes. |
| R8 backdrop and repeat | `backdrop 0` and repeat mode `3` | The backdrop remains visible below an opaque banner. Explicit repeat selects mode `0`. |
| R9 Junk | `junk paragraph ink 0` | The non-link paragraph retains its authored ink in Junk. Link activation remains disabled. |

A visual check of the intermediate implementation exposed another regression. The assertion `card corner at y=574 is #0050e0, expected white` also failed at y=712. Both corner probes now show white outside the rounded blue cards.

## Earlier spacing and image geometry

The following historical measurements compare `77f8e11` (renderer from `efe60bf`) with `56f2aa1`. The original pair of captures is available at `56f2aa1` under this same directory. The first version of the fixture baked black corners into the icon pixels and drew solid cells for badges. The expanded fixture uses transparent icons and two separate inline badge images. The pixel check samples the unpainted corners and gap.

| Check | Baseline assertion or observation | New measurement |
| --- | --- | --- |
| Shipping artwork | `13-shipping image height 72, expected 144` | 600 x 144 |
| Cell padding and spacer | `social row with cellpadding and 24px spacer measured 24, expected >=60` | 64px |
| Career artwork | `14-weekly image height 55, expected 152` | 460 x 152 |
| Cards | `expected >=12px card gap, got [(380, 567)]` | 16px between rows 574-687 and 704-817 |
| Pill padding | `expected 24px pill inset, got cards [(380, 567)], pills [(380, 406), (474, 500)]` | 24px on both cards |
| Badges | `expected two separate 108x36 badges with a gap, got [(592, 663)]` | Two 108 x 36 images in one row with a 12px gap. Width alone preserves the 2:1 aspect ratio. |
| Line height | `expected 32px leading, got [(218, 227), (237, 237), (240, 249)]` | First ink at y=225 and y=257. The check includes antialiased glyph edges. |
| Cell spacing | `icon group with cellspacing measured 120, expected 160` | 160px with white visible between the icons |
| Heading | `missing heading margin, heading [(302, 323), (380, 567)], banner [(325, 379)]` | 18px clear between heading ink and artwork |

## Earlier review reproductions

The first set of tests landed at `4597dba`, the second at `acfa3d0`. The middle column quotes failing values from the respective baseline runs. Where main already supplied a fix, the row records that result instead. The last column describes the passing checks.

| Case | Baseline | Passing result |
| --- | --- | --- |
| C1 table border | `[(1, false), (1, true)]` | `[(0, false), (0, false)]` for the paragraph and link |
| C2 height and backdrop | `600` and `each paragraph gets a separate background box` with 2 boxes | 300px total and one container holding two runs |
| C3 background attribute | `None` | `Some(1193046)` preserves #123456 |
| C4 import before rule | `None` | `Some("display:none")` after either import or charset. Imports are skipped without a fetch. |
| C5 media | `["End"]` | `["Light logo", "Desktop", "Normal", "End"]` on the desktop |
| C6 HTML comments | `None` | `Some("display:none")` |
| C7 forwarded parts | `{"logo", "bg"}` | Only `{"logo"}` survives outgoing sanitization |
| C8 failed background | `review_failed_background_has_retry ... ok` after the picture-policy merge at `636c65f` | One compact message-level Retry notice. The UI test checks a 28-52px height change. |
| C9 RTL | `(0, "First")` | `(2, "Second")` with a 400px table aligned right |
| N1 full-width columns | `05-receipt: [(false, 0.7), (true, 0.5), (true, 0.5)]` | All receipt rows retain 70/30 shares. The three-column fixture keeps equal shares and a header wider than 580px. Both run by default. |
| N2 box ownership | `5` blocks, `2` buttons, inherited backdrop/repeat/radius `(1, 3, 9)` | One block, one button, opaque child `(0, 0, 0)` |
| N3 row geometry | `(180, 1, false)` | `(600, 1, false)` for both the constrained sidebar and right-aligned button |
| N4 text vs placement | `(1, 1, 2)` | `(0, 1, 1)` for start-aligned text in two centered rows |
| N5 inherited color | `None` | `Some(7880992)` preserves #784120 |
| N6 cascade | `["End"]` | `["Desktop", "End"]` for !important, !IMPORTANT and ! important |
| N7 RTL pixels | `(0, "First")` as in C9 | Physical positions mirror in the rendered window |
| N8 list weight | `**- Buy milk**` | `- **Buy milk**` with additional checks for partly bold content and literal asterisks in destinations |
| N9 uppercase CID | `""` | `"CID:panel"` retained and referenced for inline and element rules |
| N10 rule expansion | `reader copy 509620 for 20019 input bytes` | Less than twice the input size, final image present in layout, exact 384-byte rule accepted |
| N11 quoted parentheses | `["Hidden", "Visible"]` | `["Visible"]` |
| More menu | Coordinate-based test recorded `""` instead of `"Block pictures"` | The UI test opens More, verifies the trusted-sender caption, activates the bound menu command and checks dispatch and closure. It also verifies absence for an untrusted sender. It does not simulate a physical mouse click. |

The reader stores a bounded desktop stylesheet before the active theme and pane size are available. It uses a 1024px reference for min-width queries. Color-scheme and range queries remain unsupported. The tests cover the default desktop case. They do not establish theme switching or full browser CSS support.
