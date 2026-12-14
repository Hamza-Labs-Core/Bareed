# Newsletter rendering regressions

These synthetic fixtures run in a temporary profile with local images. They model the reported layouts. They do not contain original mailbox data. Run the [snapshot command](README.md) to capture all fourteen messages, or run the checks without writing PNGs.

```powershell
cargo test --release --locked -j 4 -- pictures::mail:: render_reader_fixtures review_picture_menu_click review_rtl_and_background
```

## Spacing and image geometry

The baseline at `77f8e11` uses the renderer from `efe60bf`. Both captures use the expanded HTML and the same assets. The first version of the fixture baked black corners into the icon pixels and drew solid cells for badges. The expanded fixture uses transparent icons and two separate inline badge images. The pixel check samples the unpainted corners and gap.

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

[Shipping before](before/13-shipping.png) / [after](after/13-shipping.png) and [career before](before/14-weekly.png) / [after](after/14-weekly.png)

## Review reproductions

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
