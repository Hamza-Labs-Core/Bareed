# Reader rendering checks

All seventeen numbered fixtures are synthetic. Each PNG in [before](before/) and [after](after/) uses the corresponding HTML file in [fixtures](fixtures/). The [Chrome reference](browser.png) shows the first twelve messages, left to right in numeric order, in 600 px viewports with JavaScript and network access disabled. The desktop reader uses its own font metrics and adapts the foreground to the current theme.

Run the headless capture from the repository root in PowerShell.

```powershell
$env:BAREED_RENDER_DIR = 'docs/design/rendering/after'
cargo test --release --locked -j 4 render_reader_fixtures
Remove-Item Env:BAREED_RENDER_DIR
```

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

Fixtures 05, 10, 13, 14, 15, 16 and 17 also run without an output directory. Fixture 13 uses a 1500 x 800 window and fixtures 14 and 16 use 1500 x 1120. The shipping test also resizes to 1100 x 800 and checks that changing sender trust leaves the reading pane unchanged while the menu is closed. The before images use the renderer from `41f3125` with the fixtures at `aea2ef7`. Fixtures 15 and 17 use a 1280 x 800 window. See the [regression evidence](regressions.md) for measurements and review cases.

For the earlier comparison against `4d77869`, run `cargo test --locked -j 4 -- fidelity_ render_reader_fixtures` at `b484f51`. The shipping fixture originally produced an 840px header and a 581px icon group. The hero and footer text were already centered in this example. The career fixture originally produced an 840px column and a 693px group of five icons. Its baseline screenshot shows an underlined link. Separate assertions check the link label, exact target and fallback when Slint rejects generated Markdown.

The native layout accepts simple element and class selectors and a bounded set of declarations. It keeps the desktop variant while shrinking columns to the available width. It evaluates one level of screen, all and min-width rules against a stable 1024px desktop width. It skips print, max-width, range and color-scheme queries. Background sources follow the same permission, count, decode and cache limits as foreground pictures. Paragraphs stack within each cell. Rows support up to twelve content columns. If a row exceeds 32 columns in total, the renderer removes empty gutters before laying out content. It skips empty spacers beyond the first 512 in a message. The reader does not implement a browser cascade, arbitrary positioning or merged cells. Older cached mail can regain table structure from its saved HTML. Styles stripped before storage require the original HTML to be fetched again.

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
