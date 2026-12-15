# Mail layout corpus

Every page here is laid out by the reader and compared, box by box, with what a browser does with the same page. The browser's boxes are captured once into [reference](reference/) and committed, so the gate (`cargo test the_layout_matches_the_browser`) needs no browser.

## Where the pages come from

| Page | Source | Licence |
| --- | --- | --- |
| `cerberus-hybrid.html`, `cerberus-fluid.html`, `cerberus-responsive.html` | [TedGoas/Cerberus](https://github.com/TedGoas/Cerberus) at `af3cec9dd12fbbea0c6e9a1b0bf82a0479726957`, the three templates as published | MIT, [Cerberus-LICENSE](../licenses/Cerberus-LICENSE) |
| `boilerplate-inlined.html` | [leemunroe/responsive-html-email-template](https://github.com/leemunroe/responsive-html-email-template) at `60b5b6ddf9600e4b7d7e1ef60e5a3a8f1e56e186`, `email-inlined.html` | MIT, [ResponsiveHtmlEmailTemplate-LICENSE](../licenses/ResponsiveHtmlEmailTemplate-LICENSE) |
| `mjml-two-column.html`, `mjml-three-column.html`, `mjml-hero.html`, `mjml-social.html`, `mjml-rtl.html` | Output of [MJML](https://github.com/mjmlio/mjml) 4.18.0 for the sources in [src](src/), which were written for this corpus | Output of an MIT tool, [MJML-LICENSE](../licenses/MJML-LICENSE). The sources are part of this repository |
| `foundation-hero.html`, `foundation-sidebar.html`, `foundation-order.html` | The `hero`, `sidebar` and `order` templates of [Foundation for Emails](https://github.com/foundation/foundation-emails) 2.4.0, expanded by Inky 1.4.2 and inlined with its own stylesheet by Juice 12 | MIT, [Foundation-LICENSE](../licenses/Foundation-LICENSE) |
| `bulletproof-button.html`, `bulletproof-background.html` | Written for this corpus in the form the Campaign Monitor generators (buttons.cm, backgrounds.cm) emit: a padded or sized link with a VML fallback, and a cell background with a VML fill | Part of this repository |
| `outlook-reply.html` | Written for this corpus in the form of a Word-generated Outlook reply: `MsoNormal` paragraphs, a bordered header block and a quoted message | Part of this repository |
| `arabic-newsletter.html` | Written for this corpus: a right-to-left newsletter with columns, a button and mixed-direction text | Part of this repository |
| `review-01-hybrid-columns.html` to `review-12-typography.html` | Written for this corpus. Each one isolates a rule that a review found broken, so the gate keeps it fixed | Part of this repository |

The reading-pane fixtures in [../fixtures](../fixtures/) are compared the same way. Their references are in [reference/fixtures](reference/fixtures/).

## What was changed

Upstream templates are not edited by hand. [tools/build.mjs](tools/build.mjs) makes two mechanical changes so that no page needs the network:

1. A placeholder image address (`via.placeholder.com`, `placehold.it`) becomes a `data:` PNG of the same width, height and colour.
2. A link or `@import` to Google Fonts is removed.

## Fonts

Both sides of the comparison use the same fonts so that a difference is a difference of layout. [fonts](fonts/) holds Latin subsets of Arimo Regular and Bold from [googlefonts/Arimo](https://github.com/googlefonts/Arimo) at `22e482e2ce0ebb2e6f88ba49d029d60f558d5d67`, under the SIL Open Font License ([Arimo-OFL.txt](fonts/Arimo-OFL.txt)). Arabic text uses the Noto Sans Arabic that the app already ships.

## Rebuilding

```powershell
npm install mjml@4 inky@1.4.2 juice foundation-emails@2.4.0
node docs/design/rendering/corpus/tools/build.mjs           # every page; fetches the pinned upstream files
node docs/design/rendering/corpus/tools/build.mjs --local   # only the pages written here; no network
node docs/design/rendering/corpus/tools/capture.mjs         # references, from headless Edge or Chrome
```

`capture.mjs` opens each page at a 680 pixel viewport in standards mode with the light colour scheme, the gate fonts, and the network unreachable. It writes the rectangle of every picture, every run of text and every painted box. Pass page names to capture only those, and `--shots <dir>` to save screenshots as well.

## What the gate checks

For every page: each picture, each run of text and each painted or bordered box must be within 4 pixels, or 2 percent of the box's size on that axis, of the browser's rectangle. Pictures are matched in document order, text by what it says, boxes by colour and then by the nearest rectangle. A box the browser has and the reader lacks is a failure.
