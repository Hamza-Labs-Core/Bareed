# Reader rendering checks

The 23 fixtures include synthetic messages and adapted open-source email templates. Each PNG in [after](after/) is the reader showing the corresponding HTML file in [fixtures](fixtures/). Captures of earlier renderers are in the history of this folder, not in the tree. The [Chrome reference](browser.png) shows the first twelve messages, left to right in numeric order, in 600 px viewports with JavaScript and network access disabled. The desktop reader uses its own font metrics and adapts the foreground to the current theme.

Run the headless capture from the repository root in PowerShell.

```powershell
$env:BAREED_RENDER_DIR = 'C:\temp\bareed-render'
$env:BAREED_RENDER_WIDTH = '1328'   # a reading pane of 680 px, the width of the browser references
cargo test --release --locked -j 4 render_reader_fixtures
Remove-Item Env:BAREED_RENDER_DIR, Env:BAREED_RENDER_WIDTH
```

The directory receives every fixture and every corpus page, and the pages of the seventh and eighth reviews in the dark theme as well. The fixtures in [after](after/) are copied from it. The pairs in [side](side/) put the reader's pane beside the browser's screenshot of the same page.

The test opens a fresh temporary RocksDB data directory per message, passes both sanitized copies through the mailbox view, resolves local images only, and snapshots the Slint software window. It never launches the installed app or opens the default profile.

| Fixtures | What to check |
| --- | --- |
| 01, 02 | Nested newsletter, heading size, center alignment, inherited background and padding |
| 03, 04 | Word paragraphs and Gmail quote nesting without conditional comments or CSS text |
| 05, 10 | Prices aligned on the right and three timetable columns |
| 06 | Readable button that retains its HTTPS link |
| 07 | 800 × 400 embedded artwork displayed at 120 × 60 |
| 08, 09 | Class styles and foreground contrast against both explicit and theme backgrounds |
| 11, 12 | Blocked tracking image, inert CSS, tinted notice and untinted footer |
| 13 | Centered 600px shipping offer, desktop navigation, repeating panel background and fixed-width icon cells |
| 14 | Centered 520px career newsletter, Safe Links button, heading, rounded image and cards, compact icons and badges |
| 15 | One background across a nested two-row table, aligned columns with a 20px gutter and a multi-paragraph cell |
| 16 | Nested painted frames, half-width feature beside a sibling, hidden content and a start-aligned button in a centered table |
| 17 | Bordered band, an inset card in a column, and a child backdrop after an earlier paragraph |

Without an output directory the test runs fixtures 05, 10, 13, 16, 17 and 23 and the corpus page `review-09-borders` in a 1500 x 1400 window. With one it saves every fixture and every page of the [corpus](corpus/SOURCES.md). It no longer probes pixels for expected positions: positions are held to the browser by the gate below. It checks that Slint paints each uniquely coloured box inside the rectangle the layout gave it, and that no page reaches past the pane. See the [regression evidence](regressions.md) for measurements and review cases.

## Layout and the browser gate

The reader does not embed a web engine. `src/pictures/mail` sanitizes the message, builds a box tree with computed styles, and lays it out in Rust the way a browser would at the width of the reading pane. Slint receives a flat list of positioned boxes, runs of text and pictures and paints them. It takes no layout decisions, so the geometry that is tested is the geometry on screen.

The subset is the one HTML mail uses: block flow with collapsing margins, automatic table layout with pixel and percentage columns, spans and spacing, lines of text with pictures and inline blocks, floated and `align`ed tables that sit side by side, and `width`, `max-width`, `min-width`, `height`, padding, borders, radius and backgrounds on any box. It follows the HTML attributes mail still relies on (`align`, `valign`, `bgcolor`, `cellpadding`, `cellspacing`, `width`, `height`, `<center>`, `<font>`). Simple element and class selectors are applied. One level of `screen`, `all` and `min-width` media rules is evaluated against a fixed 1024 pixel desktop width, so the desktop variant of a responsive template is kept. Hybrid templates still respond to the pane, because their columns are sized by `max-width`. A fixed-width message wider than the pane is shown smaller and whole. The engine has no positioning, floats around text, flexbox, grid or merged rows.

Every page of the [corpus](corpus/SOURCES.md) and every fixture has a reference in [corpus/reference](corpus/reference/): the rectangle of each picture and each painted box, and every line of every run of text with its size and colour, captured once from headless Edge at 680 CSS pixels. The gate lays the same page out with the same fonts and fails when an edge is more than 4 pixels, or 2 percent of the box's size, away from the browser's, when a run breaks into a different number of lines, when a size or a colour differs, or when either side shows something the other does not. [What the gate checks](corpus/SOURCES.md#what-the-gate-checks) has the rules. It runs in the ordinary test suite and needs no browser.

```powershell
cargo test --release --locked -j 4 the_layout_matches_the_browser -- --nocapture
```

A message leaves the layout for ordinary rich text when it nests more than 96 elements, holds more than 4,096 boxes or 512 runs of text and pictures, or when its reader copy is over 512 KB. Sources of pictures, backgrounds and CSS `url()` values are data for the picture policy: the layout names them and loads nothing.

## Reader storage regression

Run this test to compare the 0.6.21 storage policy with the current one.

```powershell
cargo test --release --locked -j 4 reader_corpus_encrypted_mail_bytes -- --show-output
```

The test measures the encrypted Mail values in two disposable RocksDB stores. It includes the new cache after first open. It excludes indexes, logs, free space, and compaction overhead. The historical measurements below use the first twelve fixtures. The current test includes all fourteen. The test adds a 35-row plain table, a 70-row table beyond the layout budget, a width-only wrapper, and an inline span whose style produces no separate run.

| Corpus | 0.6.21 bytes | Updated bytes |
| --- | ---: | ---: |
| 12 visual fixtures | 21,428 | 21,428 |
| All 16 messages | 55,524 | 42,792 |

The four additional messages account for the 12,732-byte reduction. The visual fixtures retain their reader copies because the rendered text uses their formatting or they carry image sources. Savings depend on the mix of mail and apply to newly processed bodies. No migration rewrites existing mail.

## Responsive corpus

[Offline Edge captures](browser/) show fixtures 18 to 23 at 680 CSS pixels wide. JavaScript and networking were disabled. Images are local test patterns. The desktop captures include the surrounding application.

| Fixture | Source and adaptations |
| --- | --- |
| 18 | [Cerberus responsive](https://github.com/TedGoas/Cerberus/blob/af3cec9dd12fbbea0c6e9a1b0bf82a0479726957/cerberus-responsive.html) through the first call to action. Replaced external images and destination, removed the web font. [MIT license](licenses/Cerberus-LICENSE) |
| 19 | [Foundation newsletter](https://github.com/foundation/foundation-emails/blob/7a37ae4cad4f97068f8257ba92a67a261080e3c5/templates/newsletter.html) compiled with Inky 1.5.0 and inlined Foundation for Emails 2.5.1 CSS. Replaced the placeholder with a sized data URI. [MIT license](licenses/Foundation-LICENSE) |
| 20 | [MJML starter](https://github.com/mjmlio/mjml/blob/b1483fabafd3414f4d2f2bae7e4cca14a251396e/README.md) expanded with a heading, image and button, generated by MJML 4.16.1 with remote fonts disabled. [MIT license](licenses/MJML-LICENSE) |
| 21 | Original Mailchimp-style responsive receipt with a 600px order summary and a non-MSO button. |
| 22 | Original Stripo-style dark newsletter with a nested card and a table button. |
| 23 | Synthetic ruler for the painted banner height and border insets. |

All generated HTML is checked in. The regression suite requires no Node tooling, network or browser.
