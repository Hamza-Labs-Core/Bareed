# Reader rendering checks

The twelve numbered fixtures are synthetic. Each PNG in [before](before/) and [after](after/) uses the corresponding HTML file in [fixtures](fixtures/). The [Chrome reference](browser.png) shows the same messages, left to right in numeric order, in 600 px viewports with JavaScript and network access disabled. The desktop reader uses its own font metrics and adapts the foreground to the current theme.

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

The native layout supports simple class selectors and a bounded set of declarations. Complex multi-paragraph cells stack in reading order. The reader does not implement the browser cascade, media queries, arbitrary positioning or merged cells. Older cached mail can regain table structure from its saved HTML. Styles stripped before storage require the original HTML to be fetched again.
