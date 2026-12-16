# Newsletter rendering regressions

These local fixtures run in a temporary profile with local images. They model the reported layouts. They do not contain original mailbox data. Run the [snapshot command](README.md) to capture every fixture and corpus page, or run the checks without writing PNGs.

```powershell
cargo test --release --locked -j 4 -- pictures::mail:: render_reader_fixtures review_picture_menu_click review_rtl_and_background neon_junk_and_backdrop_pixels neon3_interim_pixels
```

## Twenty-eighth review

Both reviewers said FIX on `34155e9`, whose run 49845593308 was green on all three systems, with two cases of lines too close to hold their letters left and two small things. Nothing under `website/` and nothing in `src/provider/oauth.rs` differs from `main`.

| Finding | What was wrong | Change | Test |
|---|---|---|---|
| 1. The link itself in such lines | Text that lies over a link was held by where its letters are drawn. The words of the link were still held by the room of their lines, which is none or four high: an ordinary box after the link is drawn over the lower half of its letters and only meets that room | The words of a link in such lines are taken as high as their letters are drawn, the same way across | `twenty_eighth_1_a_link_in_lines_too_close_to_hold_it_is_under_the_box_after_it`: lines of none and of four, a painted box and a rule after each, and lines that hold the link |
| 2. Words that join a run in such lines | Space that does not break is no word, so it marked nothing, and it opened the run with the look of its box. Words after it in a box whose own lines would hold them joined that run and were set in its lines, over the link before | Words are held as a pull when the run they join is in such lines, as when their own box is | `twenty_eighth_2_words_that_join_a_run_in_lines_too_close_cover_the_link_before_them`, with the same words and no such space |
| 3. What `known_size` is | The note said the style says both sides. The width and the height of the tag count too, where the style does not say otherwise | The note and the comment say so | None |
| 3. The end tag of a picture | `</img>` was read as a picture, style and all | It is passed over, as the end tag of a rule is | `twenty_eighth_3_the_end_tag_of_a_picture_is_no_picture` |

## Twenty-seventh review

Both reviewers said FIX on `9ed0305`, whose run 49836746970 was green on all three systems, with three findings left. Nothing under `website/` and nothing in `src/provider/oauth.rs` differs from `main`.

| Finding | What was wrong | Change | Test |
|---|---|---|---|
| 1. A rule that paints | `<hr>` makes a painted box and did not tell the links before it, as a picture and every other element do. Pulled over a link, or moved over one by the margin of the box before it, it left the link unmarked, and neither the widths tried nor the pane looked | The rule tells them when it paints. Its end tag, which closes nothing, is passed over before a style is made for it | `twenty_seventh_1_a_rule_that_is_pulled_or_moved_over_a_link_covers_it`: pulled, moved, and the same rule with nothing pulled |
| 2. A size the picture may still change | A width as a share with a width in the tag was taken for known, and so was a pulled picture whose tag says both sides while its style leaves one to the picture. The layout puts the picture's own size in the place of what the tag says once it has come | One `known_size` for both: the width and the height the picture ends up with are both pixels above nothing, from its style or from the `width` and `height` of its tag where the style does not say otherwise. With both said the layout asks the picture nothing, whatever `max-width` or `min-width` then do, for those are measured against the room and not the picture. A picture in a pulled box, or after a pull, that is not of known size keeps every link marked | `twenty_seventh_2_a_picture_whose_style_leaves_a_side_to_it_is_of_unknown_room`: a share with a width of ten in the tag, a pulled picture with `height:auto`, the same after a pull not its own, and one with both sides said that stays cleared. The control of `twenty_sixth_4` now says both in its style |
| 3. Letters in a line that does not hold them | With `line-height:0px` the letters of a box are drawn around a line of no height, half of them over the line before, and no margin says so. Nothing was marked, and the box of such text has no height to be held against a link | Text shown in lines under four fifths of its size is taken as a pull: from there on, what paints is held against the links before it. Such text is held by where its letters are drawn and not by the room of its lines. Text of no size, as a spacer and a hidden opening line have it, shows nothing and is passed over before this | `twenty_seventh_3_letters_in_lines_too_close_to_hold_them_cover_the_link_before_them`: a line of no height, a line that holds the letters, and spacers of no size |

### Limits that are known and stay

- A picture whose style leaves a side to it, as `height:auto` or a width that is a share does, is of unknown room whatever its tag says. In a message with a pull anywhere before it, the links before it stay marked.
- A line height set small on a cell and handed down to larger text in it counts as a pull, and costs the message the five layouts.

## Twenty-sixth review

Both reviewers said FIX on `1fadce6`, the merge of `main` at v0.6.39, whose run 49821709056 was green on all three systems. Nothing under `website/` and nothing in `src/provider/oauth.rs` differs from `main`.

| Finding | What was wrong | Change | Test |
|---|---|---|---|
| 1. A box moved by the margin of the one before it | Only a box with a margin below nothing of its own, and what is in it, was held against a link. The margin under a box pulls the next box, and the margin beside a box in a line pulls the next in the line: the box that lands on the link has no such margin. With a spacer that paints nothing the link was not even marked | The parser remembers the first margin below nothing of the page, of any size. Every element that opens after it is `shifted`, and so is every box open at that moment, for the margin above a first child is its parent's. What a shifted thing paints marks the links before it, and the layout holds it against them. A pulled box is still taken to lie over what it is within 24 of. A shifted one stands next to its neighbours as it would without the pull, so it lies over a link only where it is drawn more than 1 into the room of the link's words | `twenty_sixth_1_a_box_moved_by_the_margin_of_the_one_before_it_covers_the_link`: the three shapes, each with the same boxes and no pull, and a painted box that only meets a link after a pull that reaches nothing |
| 2. Small pulls that add up | A margin counted from 3 down, one element at a time. Seven boxes one in another, or ten one after another, each under that, move a box a line up | The same change: no pull is too small to be remembered, and the layout adds them up as it lays out. The threshold now only says which box is taken to lie over what it is near | `twenty_sixth_2_small_pulls_that_add_up_cover_the_link`: four shapes |
| 3. A picture above the link in its own cell | A picture of unknown height kept the marks only for a link in another cell, or another box beside it. With the link under the picture in the same cell and a higher cell beside them, the row does not grow when the picture comes: the link moves down in it and the pulled box after the table does not | A cell with such a picture and a link in it keeps the marks when the table has another cell, and so does a floated box or a box in a line that has something beside it | `twenty_sixth_3_a_picture_above_the_link_in_its_own_cell_keeps_it_marked_beside_a_higher_cell`: two cells, two boxes in a line, two floats, and the two cells with a picture of known room |
| 4. A picture as wide as its room | A height in pixels and a width as a share was taken for a known room. A table, a float and a box in a line ask the picture how wide it would be, and that is its own width once it has come | A width as a share is known only with the width also said in the tag | `twenty_sixth_4_a_picture_as_wide_as_its_room_is_of_unknown_room_in_a_table`, with the same picture and its width in its tag |
| 5. A stored message that comes again with a link only the layout finds | The merge of v0.6.39 made `link_mismatch_changed` read links as written, because it called a function this branch builds for tests only. The logo of a sender is decided by the whole picture policy, which also lays the page out and holds links nobody read: such a change left the old logo and badge beside the warning | It reads a link as the policy does, as the page shows it and as written, and says the judging changed when one copy has links nobody read and the other has not. Each copy is laid out once, and only when the two differ | `twenty_sixth_5_a_link_the_layout_finds_and_links_nobody_read_change_the_judging` in `src/pictures.rs`; `round26_5_a_link_only_the_layout_finds_and_links_nobody_read_bump_the_stamp` in `src/bimi.rs`, through the store |
| 6. The provider's flag named before the link | The rules both callers share read a link as written and then came to the flag of the provider. A link only the layout finds was looked for after them, so a flagged message with such a link was held for the flag and the link was not named | `suspicion_reason` is told whether to read links as the page shows them. The banner asks so, in the place of the link among the rules. A list, which asks for every row, still reads as written | `twenty_sixth_6_a_link_the_layout_finds_is_named_before_what_the_provider_said` |
| 7. A page laid out again took the tip of a badge | The tip of the badge of a verified sender has no owner as the links of a message know owners. A message laid out again under a resting pointer, or with the keyboard on a link, took the tip for the link | Neither takes a tip while a badge has it or is about to show it. The pointer takes it when it moves and the keyboard when it is moved to a link. The menu of a message is now among what `modal-open` counts as open | `twenty_sixth_7_a_page_laid_out_again_leaves_the_tip_of_a_badge` in `src/workspace.rs`, for the keyboard's link. The pointer's is the same test in `repoint()` and is not driven by a test |
| 8. A preformatted link after space | The run took the look of the space before its first words, so a link that says it is not underlined was not one the reader follows as a whole | The run takes the look of its first words | `twenty_sixth_8_a_preformatted_link_after_space_has_the_look_of_the_link` |

### Limits that are known and stay

- Every link before something painted after a pull is laid out at the five widths to be cleared. A message with one small margin below nothing costs that.
- What is painted after a pull is held against a link by its own box. Words that run on from the line of a link into the next line have a box around both lines, and may keep a link beside them marked.
- A pull across the line that lands on a link only at a width that was not tried is found by the pane at its own width, which warns and decides nothing of pictures.

## Twenty-fifth review

Both reviewers said FIX on `dfa0013`, whose run 49801269247 was green on all three systems.

### The merge of `main` at v0.6.38

`origin/main` (`0afe4ef`) was merged in, with four files to settle. Nothing under `website/` differs from `main`, and no scope is asked of a provider that `main` does not ask.

| File | What is kept |
|------|--------------|
| `bareed-desktop.po` (Arabic) | Both sets of messages |
| `src/main.rs` | Both settings, `show_contact_photos` and `adapt_mail`, loaded and saved |
| `src/pictures.rs` | `main`'s `suspicion_reason` and its test of the reader's own mail (`own_sender` and the role of the folder), with this branch's `links_unchecked`, `deceptive`, `early_block` and `keep_room`. `suspicion_reason` is also asked for every row of a list, so it reads a link as it is written, which costs no layout. The page a message is read in is judged after it by what it shows as well (`deceptive`), which finds all that the first finds: a link that deceives only by how the page is laid out blocks the pictures of the open message and is warned of there, and does not by itself mark the row in the list |
| `src/ui/desktop.slint` | Both of what a change of form puts away: the menu of the message, and the focus of the recipients. An open menu of the message now counts as lying over the maximize button |

### Findings

| Finding | What was wrong | Change | Test |
|---------|----------------|--------|------|
| P1-1 a covered run that is painted plain | A link with words in two runs, the first drawn as a link and the second painted plain: the plain run gave no stretch of linked words and was passed over, covered or not, and the first run cleared the link | A run that has words of a link and gives no stretch of them covers every link in it when something lies over its letters, and clears none when nothing does. And an anchor that only names a place (`<a name>`) no longer ends the button it stands in | `twenty_fifth_1_*`, both shapes, in the trial and on the page at the pane's width |
| P1-2 pictures of unknown height that were passed over | In a box that says how high it is, or how high at least, which takes the picture's growth into itself and moves the link in it; in rows that are in no table, as in a table laid out as a block; with a height of nothing written | Such a box with a link and a picture of unknown room in it keeps the marks. Whatever holds rows is a table for this, and so is the page. A height or a width of nothing is not a known one | `twenty_fifth_2_*`: `height`, `min-height`, a block table with a cell of two rows, `height:0px`; and a box of set height with no picture, which is cleared |
| P2 the surface behind a dimmed link, over lines | It was one box around all the words of the link: around a link that goes over the end of a line, or stands among words that run the other way, that box holds other words | One box for each line the link is on, and for each stretch of it on a line (`linked_marks`). What a screen reader is told of the link is still one box | `twenty_fifth_3_*`: a link over three lines, and one in two stretches from right to left |
| P3 pictures laid side by side one way on a page shown smaller | The copies keep their size while the box does not, and the picture was still taken to hide the surface where it would at full size | On a page shown smaller such a picture is not taken to hide the surface | none of its own |
| P3 space before a preformatted link | The run was begun by the space, as no link | The first words of the run say what link it is | `twenty_fifth_5_*` |

### The run of `ba13e8b`

Run 49809314909 built the program and did not build its tests, on Ubuntu and macOS: `missing field enrichment_pending in initializer of BannerState`, five times. **A fault of the merge.** `main` gave `BannerState` that field, and five places that make one in tests of this branch, four fixtures in `src/pictures.rs` and one in the window tests of `src/workspace.rs`, did not have it. They were in no conflict, so the merge did not show them. Each now says `enrichment_pending: false`, as `main`'s own fixtures do. No test ran in that run, so nothing of round 25 is measured by it.

### The run of `fc5dfd3`

Run 49811000215 built the tests and ran them on Ubuntu: 1390 passed and one failed.

| Test | Measured | Cause | Change |
|---|---|---|---|
| `fourteenth_08_a_message_too_long_to_read_is_held_only_for_links_and_only_from_a_stranger`, `src/pictures.rs:7522` | `(Block(LinkDomainMismatch), Some(Unchecked))` where `(Allow, None)` was expected | **Wrong test expectation.** The test called a message the reader's own because its folder has the role `sent`. `main` at v0.6.38 made that rule stricter, and the merge keeps it: mail is the reader's own only when the reader wrote it (`own_sender`) and the server or the provider, not the folder's name, says the folder is Sent, Drafts or Outbox. The fixture said neither, so the policy held its unread links, as it should for a stranger's message in a folder merely called Sent. | No code changed. The fixture now says `own_sender: true` and `RoleSource::Provider` and is allowed; two cases are added, one with the role taken from the name and one from another sender, and both must be held. |

### The run of `d918f63`

Run 49813955941 was green on Ubuntu and macOS and failed one test on Windows, of 1409. It was a test of this branch, not the lock on a folder that the update test sometimes meets there.

| Test | Measured | Cause | Change |
|---|---|---|---|
| `twenty_fifth_3_the_surface_behind_a_dimmed_link_follows_its_lines`, `src/pictures/mail.rs:5295` | `a surface 226.3125x24 at 128.32031,28 is out of its run 324x72 at 28,28`: the surface of the first line ends at 354.6, the run at 352 | **A fault of the code.** A link that goes over the end of a line has, as its last character on that line, the space the line is broken at. That space hangs past the end of the line and is given its width all the same, and the surface took it in. With the font of Windows the line is nearly full, so the surface went 2.6 out of the run; with those of the other two it stayed inside by chance. | `Map::linked_marks` in `select.rs` leaves out white space that has no word after it on its line. The test is as it was. |

### The merge of `main` at v0.6.39

`origin/main` at `7087dd5` (v0.6.39, the verified logos of senders) was merged into `862c6fe` with a normal merge. Four files were in conflict, and both sides are kept in each. Nothing under `website/` differs from `main`, and no sign-in scope is added.

| File | What met | What is kept |
|---|---|---|
| `src/main.rs` | The settings read when a profile opens: this branch's `adapt_mail`, `main`'s `show_logos` and `bimi_use_doh`, in the same three places | All three, in the order `ask_pictures, adapt_mail, show_logos, bimi_use_doh` where they are read, handed over and taken |
| `src/pictures.rs` | What `LinkMismatch` derives | `main`'s line, which adds `Eq`. The calls of `reprobe_bimi_message` and this branch's `links_unchecked`, `deceptive_link`, `early_block` and `keep_room` merged with no conflict |
| `src/ui/widgets.slint` | `Tips`: this branch's `owner` and `lead`, `main`'s `badge-kind` and its three ways to take a tip away | Both properties and all of `main`'s functions. `dismiss()` clears the message, the lead, the owner and the kind of badge |
| `src/ui/desktop.slint`, what follows a change | `main` clears `kb-nav` in each, gives the focus back when help closes, and adds `notices-open`. This branch closes the menu of a message when the mode or the form changes | `main`'s lines, with the menu of a message closed in `mode` and `form`, and no focus taken from that menu when the menu of categories closes |
| `src/ui/desktop.slint`, the keys | This branch's keys for the links and the menu of a message; `main` clears `kb-nav` when the focus leaves and on Escape | This branch's keys, with `kb-nav` cleared in both places |
| `src/ui/desktop.slint`, the pane of a message | This branch calls it `reading` and moves it with the message; `main` calls it `readerscroll` and takes away the tip of a badge when it moves | One pane named `readerscroll`, as `main`'s header of a message asks for by name, with everything of both in it: one `changed content-y` that first gives back the room kept and then sees to the tip. The fourteen places of this branch that said `reading` say `readerscroll` |

One fault that was in no conflict: `main` added `link_mismatch_changed`, which the store asks when a message is stored again, and it called `first_link_mismatch`, which on this branch is built only for tests. It now reads a link as `suspicion_reason` does on this branch, as written and with no layout, so the two agree and the store lays nothing out.

### Limits that are known and stay

- A link that has words in a run painted plain is never cleared by that run: only what lies over it is known, not which of its words are the link's.
- A box with a set height, a link and a picture of unknown height in it keeps the marks of a message that has a painted pulled box after it, wherever in the box the two are.
- Pictures laid side by side one way are not made smaller with a page shown smaller.

## Twenty-fourth review

Both reviewers said FIX on `ac7e709`, whose run 49792626375 was green on all three systems. `origin/main` at v0.6.37 was merged in first: the one conflict was in `src/ui/desktop.slint`, where this branch has the canvas of a message and `main` the bounds of the maximize button at the same place, and both are kept. Nothing under `website/` differs from `main`.

| Finding | What was wrong | Change | Test |
|---------|----------------|--------|------|
| P1-1 stretches given to the links of a run in order | Inside one run the stretches of linked words were given to the run's links one by one when there were as many of each. A link broken over two lines is two stretches, two links side by side one, a link of a mark that takes no room none: the count came out even with each stretch one link off, and the covered end of a link was held against another | No order and no count. A stretch is held against every link of its run that leads where it leads; covered words that lead where no link of the run leads, against every link to that address, or every link. A character that takes no room or only turns the text (`shows`) is no word: a link of nothing else is in no run, and starts none | `twenty_fourth_1_a_stretch_is_held_*`, both shapes, in the trial and on the page at the pane's width (`covered_at`); `twenty_fourth_1_marks_that_take_no_room_are_not_words` |
| P1-2 pictures of unknown height that were passed over | One in the line before the link; one in a cell of two rows beside the link's row, or anywhere else in the link's table; one in the link itself before its words | A picture in a line stands beside what is next to it. Every cell of a table stands beside every other, in whatever row. A picture that is the first link, or at its start, counts as after it | `twenty_fourth_2_*`, the three, and one of known room that is cleared |
| P2 the surface behind a dimmed link | It was behind the whole run: black behind the black words around the link. And it was painted over a picture that hides the sweep | It is behind the words of the link and no others, one for each link of a run, and there is none where a picture hides the surface | `twenty_fourth_3_*` |
| P2 a preformatted run that began in a link | It was that link all through, whatever followed | Words of another link, or of none, make it no link, as in other runs. Such a run has no link to follow at all: preformatted text is painted plain | `twenty_fourth_4_*` |
| P3 a picture at its own size on a page shown smaller | It kept its size | It is drawn at the share the page is shown at (`backdrop-scale`) | `twenty_third_10_a_page_shown_smaller_*` |
| P3 how wide a page is | The room a short run has over its letters counted, and could make a page that fits be shown a little smaller | A run reaches as far as its letters (`fit`) | none of its own |
| P3 a figure | Black on `#ff6600` was given as 7.3 to 1 | 7.15 | |

### Limits that are known and stay

- A run with several links to one address shares what lies over any of them.
- A link of unknown-height picture at the head of a message keeps the marks of a message that has a painted pulled box after it: it is the first link, and its own room is not known.
- A picture laid side by side behind a box is not made smaller with a page shown smaller.

## Twenty-third review

Both reviewers said FIX on `ac228f3`, whose run 49765621459 was green on all three systems.

### Links that something lies over

| Finding | What was wrong | Change | Test |
|---------|----------------|--------|------|
| P1-1 words given to links by counting | The words of links in sentences were given to the links of their address in the order written, when there were as many stretches of words as links. A link with no words drawn, two links side by side drawn as one stretch, or one link drawn as two stretches made the count come out with each stretch one link off: what lay over the words of one link was held against another, and the covered link was cleared. Leaving a link that is whole in its own run out of the count, in `ac228f3`, opened the same way on a page with such a link | Nothing is counted by address. Every run keeps the links that have words in it, each by its own number, in the order written (`Leaf::spans`). A run that draws one stretch for each of its links, each leading where its link leads, gives each stretch to that link. A run that does not gives what lies over any of its linked words to all of its links. Covered words that lead where no link of their run leads are held against every link to that address, and against every link when there is none. A link with no words drawn is never cleared. A run of two links to one address is no longer taken for the first of them | `twenty_third_1_words_are_held_against_their_own_link_and_no_other`, the three shapes; `twenty_third_1_a_run_knows_the_links_that_have_words_in_it`; `twenty_first_p3_a_link_is_cleared_for_itself_*` holds as written |
| P1-2 a picture one pixel wide of unknown height | Where a link is judged, a picture that says one pixel one way and nothing the other was taken for one of no size | A picture is of no size there only when it says one pixel or less both ways (`speck`). **What was not found as reported:** the page gives such a picture no place, come or not (`pixel`, `Picture::Absent`), so it does not push anything down when it has loaded, and `eighth_10_*` holds that. The page is left so, and the link check no longer leans on it | `twenty_third_2_*`: one pixel wide, and one pixel both ways, which is cleared |
| P1-2 a picture of unknown height beside the link | A picture before the first link was taken to move the link as far as the pulled box. In another cell of the link's row it does not: the row grows, the link stays at its top, and the box after the table comes down | A picture of unknown room keeps the marks as well when it is anywhere before the last painted pulled box and a link stands beside it: in another cell of its row, or next to the floated or inline box it is in | `twenty_third_2_*`: the picture in the cell before the link's, and the same with its room known, which is cleared |
| P2-2 the bound on meetings | 100,000 was few enough to take a long newsletter for a message made to be slow | 400,000 again. The fixture has sixty links to a paragraph, 480 links and 900 boxes, inside what the parser reads and over the bound | `twenty_second_p3_a_message_of_very_many_*`, and in it 150 links and 700 boxes, which are judged link by link |

### The dark theme

| Finding | What was wrong | Change | Test |
|---------|----------------|--------|------|
| P2-2 a colour between the ends of a sweep | A colour read on both ends was taken to be read between them. `#606060` in large letters is 3.35 to 1 on black and 5.85 on yellow, and is lost where the sweep is as light as it is. And a sweep can be darker in its middle than at both ends | A colour is held against nine colours of the sweep, its ends and seven between, and is not one whose lightness is between the darkest and the lightest of them (`sweep`, `legible_between`). Where no colour is read so, the words get the darker end behind them, as before | `twenty_third_4_*`, the rule and the page |
| P2-1 a short run at the end of its line | A short run has a pixel or two of room over its letters. Set to the right, or from right to left, that room reached past the line: 301.97 in a cell of 300. The run was then not inside the picture behind its box, and its words were coloured for the surface under the picture | The room of such a run is before its letters, which are set to the right of it and stand where they stood (`finish`; the selection and the gate place its letters so too). Whether a picture hides the surface is asked of the room the letters take | `twenty_third_5_*`, set to the right and in Arabic from right to left; `twenty_second_i_*` asks half a pixel again |
| P3 the part of a picture under the words | Whether a picture lets the surface show was asked of the whole picture | Where the picture is painted once, at its size, whole in the box or stretched over it, it is asked of the part under the words | `twenty_third_8_*`: a picture painted in one half, words on each half |
| P3 words on a surface with a picture behind it | They were not counted as on a surface of the author's, so a dimmed link of junk mail over a picture that had not come, or that showed the surface, was the pane's dimmed colour | They are on the surface unless the picture hides it | `twenty_third_8_*` |
| P3 a dimmed link on a sweep | It had the colour for the darker end and nothing behind it | It gets the darker end behind it, painted for junk mail only (`junk-veil`), in the message's own colours and in the adapted page | `twenty_third_10_a_dimmed_link_on_a_sweep_*` |
| P3 where the words of a button begin | Not held by a test | | `twenty_third_9_the_words_of_a_button_*`: 13 regular, 14 regular, 13 at weight 600, 13 at weight 500 |

### Layout

| Finding | What was wrong | Change | Test |
|---------|----------------|--------|------|
| P2-1 a row's colour over a cell in two rows | The second row painted its colour after the cell that stands in both, over its lower half | Every row of a table paints before any cell | `twenty_second_i_*`, with a colour on the second row, both directions |
| P3 a column held by two cells | A wider cell that came to lie over a held column set how long it is held, also to less | The longest holds | `twenty_third_10_a_column_is_held_for_the_longest_*` |
| P3 `right bottom/cover` and `0` | In the short way of writing, the word against a stroke was read as neither where nor how large, and a nought without a unit as nothing | What is before the stroke is where, what is after it how large, written against the words or apart from them. A nought is a place | `twenty_second_h_*`: `0 100%`, and three sizes after a stroke |
| P3 a page shown smaller | The pixels a picture behind a box is moved by were not made smaller with the page | They are (`shrunk`) | `twenty_third_10_a_page_shown_smaller_*` |
| P3 margins between boxes with no words | Asked for beside `twenty_second_g_*`, whose boxes have words since `ac228f3` | | `twenty_third_9_margins_that_meet_between_boxes_that_hold_no_words` |

### An expectation that was wrong

`twenty_second_e_*` held that on a sweep from `#1877f2` to `#ff6600` words need no surface of their own. Black is read at both ends, 4.96 and 7.15 to 1, and a quarter of the way along, on `#5273b6`, at 4.49 to 1. Read all the way, that sweep does need one. The case of two strong colours is now a sweep from `#1565c0` to `#c2410c`, which white is read on all the way, and `twenty_third_4_*` holds the first sweep to the rule.

### Limits that are known and stay

- A picture that covers its box, or is laid side by side, is asked as a whole whether it lets the surface show: which part of it is under the words is not worked out.
- A picture behind a box that is drawn at its own size is not made smaller with a page that is shown smaller. Only where it stands is.
- A run that does not draw one stretch for each of its links shares what lies over any of them. A link broken over two lines inside a sentence with other links is such a run.
- A floated or inline box with a picture of unknown height, and a link next to it, keeps the marks of a message that has a painted pulled box after them, whether or not the link is on the picture's line.

## Twenty-second review

Both reviewers said FIX on `a29bc4c`, whose run 49744037738 was green on all three systems. Both agreed that every changed expectation of round 21 was a wrong expectation. Each finding below has a test that fails on `a29bc4c`.

### Links that something lies over

| Finding | What was wrong | Change | Test |
|---------|----------------|--------|------|
| P1-A a covered piece of a link drawn in two runs | A link with words in a run of its own was known by that run. Its other words, in a run shared with words that are no link, were then given only to links not yet known, and so to none: a cover over them cleared the link. Of two links to one address, the first with a covered loose piece and the second loose and uncovered, only the second stayed marked | Loose words are given to their links one by one only when no link of that address has a run of its own as well and there are as many links as stretches. Otherwise every link of the address is covered if any of those words is, but for a link all of whose words are in its own run: it has no words elsewhere. Covered words that are no known link mark every link | `twenty_second_a_*`, both shapes |
| P2-B a picture of unknown room before a pulled box | A picture that does not say its height took no room in the trial, so a box pulled up past it was far from the link; loaded, it pushed the box onto the link | The marks stay when a picture that is not pulled, is no pixel, and does not say its height in pixels and its width in pixels or as a share stands, in the order written, between the first link and the last painted pulled box (`unsettled`) | `twenty_second_b_*`: no size, a width with `height:auto`, inside a box; and two that are cleared |
| P3 a message of very many links and covers | Links were held against covers without bound, at five widths | More than 100,000 meetings on a page: every link drawn is taken as covered | `twenty_second_p3_a_message_of_very_many_*` |

### The dark theme

| Finding | What was wrong | Change | Test |
|---------|----------------|--------|------|
| P1-C words over a picture that shows the surface | Once the picture behind a box had come, its words were the author's again, whatever the picture left to be seen: black words on a white hero turned dark, under a picture of nothing | The words are the author's only where the picture is painted under all of them and nothing shows through it: it covers or is stretched over the box, or is laid side by side both ways, or stands where the words are, and no point of a grid of 48 by 48 over it is see-through. Otherwise the words are read against the surface | `twenty_second_c_*`, before and after the picture comes; `view_tests::twenty_second_p3_the_surface_around_*` in the window |
| P1-D words on a colour that is kept | A strong colour stays as it is, and its words stayed with it: white on orange, 2.94 to 1 | Words are made readable on every solid surface that is known, changed or kept (`ink_adapted`). White on orange is black. By a decision made after the review, the words of a button on a colour that is kept are held to 3 to 1 and not 4.5, as a mail program shows them: a run that is one link all through, in letters of weight 600 or more or of size 14 or more. White on `#1877f2`, 4.23 to 1, so stays white on a button and is black as ordinary words. The light theme and the sender's own colours are untouched | `twenty_second_d_*`, orange, blue and grey, a cell with a link and a band with words |
| P2-E words on a sweep of colours | They were read against the colour half way, and the ends were painted each for itself | A colour that is read on both painted ends is read all the way between them: the author's, then one read on either end, then white, then black. Where there is none, the words get the darker end behind them as a surface of their own, in the adapted page only | `twenty_second_e_*` |
| P2-F the dimmed links of junk mail | They were the pane's dimmed colour on any surface | On a surface the author painted, the dimmed colour is made readable there, 4.5 to 1, for the light theme, the dark theme with the sender's colours, and the adapted page. On the pane it is the pane's | `twenty_second_d_*` |
| P3 the first frame, and the room of letters | The count of white pixels left out every box with a picture behind it, and every run of words | A box is left out only where its picture covers it. The room of a run is counted: its white counts when more than two fifths of it is white, which is a white surface and not white letters | `white_in_page`, used by the tests of rounds 20 and 21 and by `twenty_second_p3_the_surface_around_*` |
| P3 the bar about colours | It asked the first four rows whether they were adapted | It asks the first twelve. A message is one row today, so this is room to spare and not a rule: see the limits | none of its own |
| P3 the surface behind an item | Each item was held against every box of the page's colour | The surfaces are kept in the order painted and looked through backwards from the item, at most 2,000,000 looks for a page. After that an item is painted against what its style says | none of its own |

### Layout

| Finding | What was wrong | Change | Test |
|---------|----------------|--------|------|
| P2-G margins that meet | They were joined two at a time: 20, 15 below nothing and 10 came to 15 | The largest that pushes and the deepest that pulls are both carried until the box is placed (`Gap`) | `twenty_second_g_*`: 5, 10, and 34 for three that push |
| P2-H where a picture behind a box sits | One of three places. `right center`, `center bottom`, `50% 100%`, `bottom` and `right` were the top left corner | Each way is kept for itself, as a share of the room left over or as pixels. A picture drawn once, or whole inside its box, is put exactly there. One that covers its box or is repeated one way is put at the start, the middle or the end, whichever is nearest | `twenty_second_h_*` in `mail.rs` for what is read, twenty-one positions written both ways; `view_tests::twenty_second_h_*` for the pixels of twelve |
| P2-I a cell in two rows | `rowspan` was not read: the cell of the second row was drawn under the tall cell | The columns a tall cell stands in are held in the rows under it, in measuring and in placing, and the rows share what the tall cell needs in height | `twenty_second_i_*`, left to right and right to left |
| P3 narrow panes and Arabic | The review and the notice were measured at 900 only | `twenty_second_p3_the_review_and_the_notice_*`: 360, 480 and 560 with the foot in one column, and both from right to left | the same |

### The run of `54c7ea1`

Run 49755946416 failed on every system before any Rust was compiled: `desktop.slint` did not compile. Slint asks for parentheses wherever `&&` and `||` stand in one condition, and two of the new conditions had none (`a || b && c`, lines 386 and 410). **A fault of the code**: the parentheses are written. No test ran, so nothing of round 22 was measured by that run.

### The run of `9ef84e2`

Run 49758099549 compiled and failed with five tests, the same five on every system (Ubuntu: 1243 passed). Every other test of round 22 passed as written, the window tests of positions and of the surface around a picture among them.

| Test | Measured | Cause | What was done |
|------|----------|-------|---------------|
| `twenty_first_p3_a_link_is_cleared_for_itself_*`, "a link alone and a link in a sentence" | `(true, true)` where `(false, true)` was asked | **A fault of the code.** The new rule for P1-A marked every link of an address as soon as one of them had a run of its own, so an honest first link alone was marked with the covered second | A link all of whose words are in its own run has none elsewhere, and is left out of those the loose words are given to. The link in two runs of P1-A is not such a link, and stays marked |
| `twenty_second_p3_a_message_of_very_many_*` | the page was not read | **Wrong test fixture.** 700 links are more runs than the parser reads (512), and it gives nothing back | 350 links and 400 covers, inside what the parser reads, and the bound is 100,000 meetings so that such a page is over it. A page the parser reads has at most some 512 by 1024 |
| `twenty_second_g_*` | the page was not laid out | **Wrong test fixture.** Its boxes held nothing but a space, and a page with no words and no picture is not laid out | The boxes have a word each. Their heights are still written |
| `twenty_second_d_*` | the message was not laid out | **Wrong test fixture.** The last message of the test was one paragraph with a link, which has no page in the copy the pane keeps | That message is laid out as written. The buttons were not reached by the run |
| `twenty_second_i_*`, right to left | "Example Shop Ltd" is 129 wide at 172.97 in a cell that ends at 300: 1.97 past it (1.51 on Windows) | **Wrong test expectation.** Every measure of the cells themselves held, left to right and right to left. The words of a short run are given a pixel or two of room over what they need, and from right to left that room falls past the edge of the cell. It is not of this round, and is not looked into further here | The words are asked to be in their cell to within 3 |

### Limits that are known and stay

- `letter-spacing` on a span in the middle of a run of other text is not drawn (round 21).
- A picture behind a box that covers it, or is repeated one way, is put at the start, the middle or the end. A share between those, or pixels, moves only a picture drawn once or whole inside its box.
- The short way of writing a background reads words and shares for the place. Pixels there are not read, since they may be a size.
- A position of three or four words (`right 10px bottom 5px`) is read by its named sides only.
- Whether a picture lets the surface show is looked at in a grid of 48 by 48 points. A hole smaller than the grid may be missed.
- Words on a picture that covers them are the author's, and nothing is measured against the picture itself.
- The bar about colours reads the first twelve rows of the pane. A conversation shown as more rows than that would need the count made in Rust.
- A link inside rich text on a sweep of colours that needs a surface of its own gets one behind the whole run.
- A picture whose room the message does not say, standing between a link and a pulled box, keeps every marked link marked. Such a message is warned of only if a marked link shows one site and leads to another.
- The dimmed colour of a junk link over a picture is the pane's, as before.
- A cell in several rows shares the height it needs evenly between them.
- The copy of a message that the pane keeps has no margin below nothing: the sanitizer writes such a margin as none. Margins that pull are laid out only when the message itself is read, which is what the link check does, so `twenty_second_g_*` lays out the page as written. A cover pulled over a link by a margin is therefore judged, and warned of, and not drawn.

## Twenty-first review

Both reviewers said FIX on `593ac33`. Its CI run, 49729438224, failed on every system: 1215 tests passed and 9 failed on Ubuntu. All six failures of round 19 were gone. The nine were all tests of round 20:

| Test | Why it failed | Change |
|------|---------------|--------|
| eight of `mail::twentieth::*` | `row_at` set up the test platform every time it was called, and the second call in a test panicked: "platform already initialized". No assertion of these tests was reached | The platform is set up once for a thread (`ready()`). **What these tests assert has still never run** |
| `view_tests::twentieth_08_*` | The dark newsletter had 4550 white pixels: the letters of its white heading | The count leaves out the places where the page draws letters or a picture. The adapted light newsletter had passed: no white pixel on its first dark frame |

What changed in this round, and the test that fails without it:

| # | Finding | Change | Test |
|---|---------|--------|------|
| P1-1 | A pulled picture that says only its width, or only its height, was laid out with no room, covered nothing, and cleared the link it would cover once loaded | Fail closed: when a pulled picture does not say both, no link is cleared (`uncover`) | `mail::twenty_first::twenty_first_01_*`: width only, height only, neither, a width in the style, and the picture inside a pulled box |
| P1-2 | A message most of whose text stood on dark surfaces was left alone whole, white foot and all | The rule for a whole message is gone. Each surface is decided for itself: dark or strongly coloured ones stay, light ones turn. The bar comes whenever something turned | `twenty_first_02_*` with `mail::MIXED`, artwork blocked and loaded |
| P1-3 | Text was held against `adapted(bg)` where the page paints `adapted_page(bg)`; a middling grey was made lighter | The painted surface is found once for an item (`painted` in `paint`) and both the box and the text on it use it. A text on the page's own colour is on the page unless a box of that colour holds it. `adapted` never returns a lighter colour than it was given. `legible` lightens the ink, and where no lighter ink reaches the contrast it takes black or white, whichever is read better: one of them always reaches 4.5 to 1 | `twenty_first_03_*`: `#777` under black as page and as card, `#5c5c5c` under white, and the rule over twelve surfaces and six inks |
| P2-4 | The shape tests of round 19 passed when nothing covered the link | `assert!(over)` before `assert!(known)`, with where every box is in the message | `fifteenth_08`. **Not run: a fixture that does not cover its link will fail here and is then the next thing to mend** |
| P2-5 | Covers were looked for at five widths only | The pane looks again at the page it laid out (`covered_here`): a link the parser marked and the five widths cleared, with something painted over it within 2 px on this page, is read as a covered link; a mismatch goes with the page (`covered-shown`, `covered-target`) and a bar says "Something in this message covers part of a link. The link shows … but opens …" | `twenty_first_05_*`: a link at the right edge and a cover 712 px from the left, which meet only near 800 |
| P2-6 | The games fixture was not composed like the newsletter | `mail::REPLAY`: a tall green hero with artwork from the top, a logo in the middle, a line by name, a title of three lines in capitals at 56 px, copy set in, an inset button, and a foot of logo and words. Measured | `twenty_first_06_*` |
| P2-7 | A picture that covers or fits its box ignored its position | The scaled picture is aligned by `place` both ways | `view_tests::twenty_first_07_*`: artwork green, red and blue from the top down, and the pixels of the window |
| P2-8 | The bar about colours changed its height and its button's width with its words | `InfoBar` takes the other message and the other caption and keeps room for the longer of each | `view_tests::twenty_first_08_*`: English and Arabic, four widths, every frame |
| P2-9 | Room kept over one message stayed over the next in a conversation | `held-room` is cleared whenever another record is shown | `view_tests::twenty_first_09_*` |
| P2-10 | "Show original colors" was not offered on junk, and only the first page was asked | The bar is there for junk too, and asks the first four rows of the message | `twenty_first_08_*` (junk) |
| P3 | The quirks mark could be written by a sender's rule for an element named `quirks` | The key is `!quirks`, and only rules named by letters and digits are stored | `twentieth_02` |
| P3 | `<!DOCTYPE html PUBLIC>` was read as standard | A doctype that says `public` or `system` and quotes nothing, one whose quote does not close, and one with anything else after its name, is quirks | `twentieth_02` |
| P3 | `readable()` was worked out at every paint | Kept by colour, surface and contrast, for a thread | none |
| P3 | Off and On in Appearance said only "Off" and "On" | Each has a name that says what it does and says whether it is chosen | none |
| P3 | A notice closer to a social network's | `mail::NOTICE`: logo, paragraphs 20 px apart, blue links in the sentences, a foot in one column | `twenty_first_p3_*` |

Limits, said plainly:

- Nothing was run here. The geometry in `twenty_first_05`, `_06`, `_p3` and the pixel test of `_07` is reckoned by hand, on top of round 20's tests that have never run either. Several are likely to need their numbers mended.
- P2-5: the bar warns; it does not block pictures that have loaded, and it does not take the cover away. The link is read with no sender's own domain excused. It looks at the wide or narrow page the pane is showing, each time that page is laid out.
- P1-1 marks more than before: any pulled picture without both sizes keeps every link before it marked. Only a link that also shows one site and leads to another is warned of.
- P1-2: a light button on a dark message turns dark with the rest. Strong colours stay.
- P2-8: the test does not prove that one of its widths is on the boundary where the button goes under the words.
- P2-8: the window never gets narrow enough for a bar with one button to put it under its words, so the boundary is tested where a bar can be given any width, on the probe (below).

Done after the first push of this round (`cfa996d`):

| Finding | Change | Test |
|---------|--------|------|
| `uncover` told links apart by their address | A covered link is cleared, or kept, for itself (`covered`, by its place among the anchors). A run that is one link says which link it is. Words of a link inside a sentence are matched in order among the links of their address; when there are not as many of the one as of the other, all links of that address are taken as covered if any is. The pane's own look at its width does the same | `twenty_first_p3_a_link_is_cleared_for_itself_*`: two links to one address, the second covered, in three shapes |
| The order a screen reader goes through the buttons of a bar | Checked on the window, where there is a tree of elements: `warning_bar_holds`, which `fourteenth_09` and `fifteenth_04` run in both languages and themes and at four widths. The probe of `sixteenth_05` has no tree to look in | `view_tests::fourteenth_09_*`, `fifteenth_04_*` |
| The colour bar on its boundary, and the keys | The width where the button goes under the words is reckoned from the measured widths of the two captions. On it, half a pixel over and under, and further off, both states are one size; without the room kept they differ, which the test also asks. Tab and Enter take the button, and Space and Enter still do after the bar turned and after its button moved. Not tested: Tab away and Shift+Tab back | `tests::toolbar::twenty_first_08_*`, English and Arabic |
| A message opened in the dark theme | The newsletter is opened while the theme is dark: no white surface on its first frame, and the bar is there | `view_tests::twenty_first_p3_a_message_opened_in_the_dark_theme_*` |

The run of `cfa996d`, 49733156923, failed with two tests on every system and a third on Windows. Every other test of rounds 20 and 21 passed as written, the hand-reckoned geometry too.

| Test | Why it failed | What was done |
|------|---------------|---------------|
| `mail::shown::fifteenth_08_*`, "a long paragraph" | **The fixture `assert!(over)` exposed.** Its cover was an inline box pulled up 80 px at the end of a paragraph some 290 px high: it was drawn at 286 and the link at 11. The shape had passed since round 19 with nothing over the link | The fixture: a block cover pulled up 290 px, as the cells' shapes pull theirs. Every shape is now tried before any is complained of, so one run says all that are wrong |
| `mail::twentieth::twentieth_03_*` | **Wrong test expectation.** By the standard the paragraph is centred, and the test asked that the run be told as centred text (`align == 1`). A run that fits on one line is a word on a centred line: it has `align` 0 and stands in the middle. Measured: `align` 0 | The test asks where the words are: in the middle of a column from 182 to 718 |
| `mail::tests::the_largest_newsletter_*` (Windows only, since round 19) | **A fault of the code.** A copy over the limit is refused only after it was read for crowded tags, and reading 1.5 MB took 57 ms on Windows where the test allows 50. Round 19 brought it and nobody had looked at the Windows log | What each byte does to each state of a tag is worked out once and looked up (`crowded_starts`): the same reckoning, without a branch for every state of every byte. Not measured here |

The run of `7f7955a`, 49739380761, failed with one test on every system: `fifteenth_08` again, now naming six shapes at once. The other two failures of the run before were gone, the Windows one among them: reading a long copy for crowded tags is under its 50 ms there.

The six shapes had one cause in the code and three wrong fixtures. None of them was a covered link passed over: in each the pane drew the cover where the layout said, away from the link.

| Shape | Measured (Ubuntu / Windows / macOS) | Cause | What was done |
|-------|--------------------------------------|-------|---------------|
| a long paragraph | cover at y 311 / 271 / 251, link at y 11 | **A fault of the code.** A block's margin below nothing was dropped: margins that meet were joined by taking the larger, so a pull upwards counted as none. | Margins are joined as CSS says: the larger of two that push, the deeper of two that pull, the sum of one of each. The fixture's cover is now 400 high and pulled up 400, since the paragraph ends a line or three higher or lower by the machine's font. |
| two cells side by side | cover at y 331 on all three | The same fault. | The code fix alone: the cover pulled up 330 is drawn at y 1 to 27, over the link at 11 to 31. |
| four cells side by side | cover at y 331 on all three | The same fault. | The same. |
| lines one pixel high | cover at y 411 on all three | The same fault, and a **wrong test expectation**: twenty `<br>` in a span of `line-height:1px` are twenty lines of 20, since a line is never lower than the strut of the cell it is in. The layout was right, and 400 is what a browser gives. | The twenty lines are now twenty boxes one pixel high, and the cover is pulled up 40 over them. |
| letters one pixel wide | cover from x 302 / 257 / 240, link ends at 280 / 245 / 225 | **Wrong test expectation.** A hundred letters at one pixel are 82 / 72 / 76 wide, more than the 60 the cover is pulled back. | Forty letters, some 30 wide. |
| letters over each other | page scaled to 0.72 / 0.82 / 0.86, cover on the second line | **Wrong test expectation, and a limit of the layout it showed.** The sixty letters were drawn 10 to 12 apart and not 6 nearer: the space between letters is that of the run, and a span in the middle of a run does not change it. Unbroken, they were wider than the page. | Six letters in a box of their own, which is a run of its own. The limit stays and is written here: `letter-spacing` on a span inside a run of other text is not drawn. Parting a run there is not safe to do unseen, since a run that does not fit its line is set as lines of its own. |

"a picture with only a height" and "a box no wider than its max-width" covered their links as written.


## Twentieth review — Outlook parity

The reader put two newsletters beside new Outlook, one from a social network and one from a games shop, and said Bareed was still bad beside it. Their screenshots were looked at and are not in the repository; the two fixtures, `mail::SOCIAL` and `mail::GAMES`, are written for this round and carry made-up names only. The build the reader compared was the released one, with the renderer of `main`; some of what they saw was already different on this branch, and is said so below.

The CI run of round 19, 49723826680 on `53caf1c`, failed on every system: 1208 tests passed and 6 failed on Ubuntu. The run of round 18, 49720965386, failed too. The six are taken up at the end.

| # | What the reader saw | Change | Test |
|---|---------------------|--------|------|
| 1 | The preheader was drawn as a first line of the message | Text meant for the list of messages and not for the page is left out, and takes no room: tiny text (2 px or less) in the colour of what is behind it, or either of those with `mso-hide:all`; a box clipped to no width (`max-width:0` with `overflow:hidden`) beside the box clipped to no height that was already left out. `display:none`, `visibility:hidden` and `opacity:0` were left out before | `mail::twentieth::twentieth_01_*` |
| 2 | Text of a table was centred and bold where Outlook had it left and plain | The doctype is read (`css::mode`: none or an old one is quirks, a transitional one with a system identifier is limited quirks, the rest is not). In a quirks document a table starts its text over: size, weight, slant, line height, wrapping and alignment do not come in from outside it, and `<b>` or `<i>` open around it are closed at it and opened again after. `clean()` writes that into the stored copy as `data-reader="quirks:1"`, only for a whole document with a table | `twentieth_02_*`, `twentieth_03_*` |
| 3, 4 | The column was not 600 wide in the middle, and paddings were off | Mostly the old renderer. The tests pin it down here: a column of 600 is 600 wide and centred at 900 and at 1200, and the padding of a cell is between its edge and its words | `twentieth_04_*` |
| 5 | Two columns stood one under the other | Columns keep the widths they say. They stack only when the message has a rule for narrow panes and the pane is that narrow: rules under `@media (max-width: N)`, N from 240 to 1024, are kept apart (`@N/…` in the stored style) and take hold in a pane no wider than N. The page is parsed again for at most the two widest such widths, never fetches a picture the wide page does not, and every link of a narrow page is judged like those of the wide one | `twentieth_05_*` (two tests) |
| 6 | A hero had no picture behind it, or no colour while pictures were blocked | `background-size` (cover, contain, stretched), `background-position` (centre, top, start) and `linear-gradient` (first and last stop, the nearest of four directions) are read; the colour of a box is under its picture, and is what shows while the picture is not there | `twentieth_06_*` |
| 7 | Headings and fonts | `text-transform`, weight, size and letter spacing were read before; the test pins them. Helvetica, Times and Courier are found by the names the system has for them (Arial, Liberation Sans, Arimo and so on) instead of falling to the default face | `twentieth_07_*` |
| 8 | In the dark theme the message was a white sheet | A message made for a white page is turned dark: light surfaces go dark (the page, tables, cells, boxes), and the page behind a column of fixed width is the pane's own; text is made readable on what is now behind it (4.5 to 1, or 3 to 1 for large text); pictures and dark or strongly coloured surfaces stay. A message most of whose text already stands on dark surfaces is left alone. Both sets of colours are in every item, so the first frame is right and nothing is white first. A compact bar with a side icon says "Colors were adapted to the dark theme." and offers "Show original colors" for this message; Appearance has "Adapt message colors in the dark theme", on by default | `twentieth_08_*` in `mail::twentieth`, and `view_tests::twentieth_08_*`, which counts the white pixels of the page in the window |

What stays as it was: `Authorship::signed_domain()` is the only gate of trust; nothing is fetched before the picture policy decides, and a narrow page or a gradient adds no fetch; `clean()` runs where it ran; no bidi override reaches a label; the work on deceptive links is untouched but for judging the narrow pages too.

Limits, said plainly:

- Nothing was run here. Every line of this round is unproven until CI says so, and the tests' numbers (where a column begins, how many pixels are white) were reckoned by hand.
- "Each assertion fails on the current code" was reasoned, not seen. On this branch before the round, items 3, 4 and 7 mostly held already: those tests pin behaviour and would have failed only on `main`'s renderer. Items 1, 2, 5, 6 and 8 are new behaviour.
- New Outlook shows mail in a browser's standards mode whatever the doctype says. The quirks reset is what a browser does with the message as a document of its own, and is kept to whole documents with a table for that reason. Limited quirks is told apart and changes nothing: its line-height rule is not modelled.
- `mso-hide:all` alone hides nothing, as in a browser. Text in the colour of its background is left out only when it is also tiny; otherwise the older rule stands and unseen text is made readable.
- A block hidden for wide panes by clipping stays hidden in a narrow one: `overflow:visible` and `max-height:none` are not read.
- Only `max-width` and `max-device-width` rules are read, and only the two widest widths of a message are kept.
- A gradient keeps two colours and one of four directions. `background-position` knows centre, top and start. `background-repeat` is not new: a picture behind a box is not tiled.
- The bar about colours comes when a surface or text changed, not for a border alone. The dark test asks that no pixel of the page is nearly white (every channel at 240 or more); a white logo inside a picture would fail it, and the fixture has none.
- The window was not looked at. Whether the page is pleasant in the dark theme is for the reader to say.

The six failures of round 19, and what was done:

| Test | Why it failed | Change |
|------|---------------|--------|
| `mail::shown::fifteenth_08_*` ("a border paints") | The fixture wrote a border as an author does (`40px solid #ffffff`); the parser reads the stored form | The fixture writes it as the stored copy does. A fault of the test |
| `tests::toolbar::sixteenth_05_*` | The inline probe has no tree of elements to look through | The lookup is gone; the labels are still held to the hints |
| `view_tests::eighteenth_07_*`, `nineteenth_23_a_bar_that_shrinks_*` | In Arabic at 1200 the warning is one line with its link and without, so nothing grew | Each language takes the widest window in which the named link makes the bar taller, from 1200 down to 870; none is a failure that says so |
| `view_tests::nineteenth_22_*` | The words have no line height of their own and are runs of the second kind; the test asked for the first | The test takes both. A fault of the test |
| `view_tests::nineteenth_23_the_foot_*` | A real fault: at the foot of a message the pane cannot stay scrolled past its end, so when a bar shrank it came back by itself and the pane then made up for the bar a second time; the row moved 14 px | The pane remembers how far it was scrolled before what stands above the message changed, and makes up from there |

## Nineteenth review

Both reviewers said FIX on `dcf8fba`. The CI run of round 17, 49718635898, had failed with three tests on every system; the run of round 18, 49720965386, was still running when this round was written. What changed, and the test that fails without it:

| # | Finding | Change | Test |
|---|---------|--------|------|
| 0a | The probe test found no buttons: the inline probe is compiled without the names of its elements | The buttons are found by their accessible role. The order they are gone through and the order they are placed in are checked apart, and the words drawn on each are looked for on the window | `tests::toolbar::sixteenth_05_*` |
| 0b | At the top of a message the row did not move with a bar that grew | It did: the fixture's page was wider than the narrow pane (a 360 px picture), was shown smaller there, and every row moved up in its page. The fixture is now narrower than any pane. The test holds the top of the page to the bar on every frame, and the row to its place in the page | `view_tests::seventeenth_05_the_top_*` |
| 0c | Far down the message a row jumped 261 px when the window narrowed | The same cause: the page was shown at about three quarters of its size. That jump was real for such a page, and nothing kept the reader's place across a new width. `resize()` now finds the run at the top of the pane again and scrolls by as far as that point of it moved, in the same update; the pane also stops at its new foot. `held` says apart where the page is, where the row is in it, how far the pane is scrolled and what room is kept | `view_tests::nineteenth_0c_*` (a page that is shown smaller); `seventeenth_05_what_is_read_*` (one that is not) |
| 1a | A crowded closing tag was made text, and what followed a style or a script was lost | A crowded tag is cut down to its name, opening or closing: `</style a b …>` becomes `</style>` | `pictures::tests::eighteenth_02_*`: style, script, title and textarea, each with the paragraphs and the link after it |
| 1b–1d | The reckoning of reach was an estimate, and a cover could be placed where it undercounted or overcounted | The estimate is gone. The parser marks every link that anything painted in a pulled box could lie over (`Style::drawn_out`, inherited). `mail::uncover` then lays the page out as the pane does, at 320, 480, 680, 900 and 1200, and a link stays marked only if something painted in a pulled box, painted after the link's words, is drawn over those words or within 24 px of them at one of the widths | `mail::shown::fifteenth_08_*`: every shape of rounds 15 to 18, and for a long paragraph, two and four cells side by side, lines one pixel high, letters one pixel wide and letters over each other, a picture with only a height and a box with a `max-width`: wherever the pane draws the cover over the link, the link is known as covered |
| 2.1 | `bank-example.co.uk-x.io` also read `bank-example.co` | A front that another front continues with a country's ending is dropped | `fifteenth_08` |
| 2.2 | A crowded tag made text put thousands of letters before the message | Cut down to its name it leaves nothing. `picture_html` measures the message after that, so a message over the limit only by such a tag is laid out | `eighteenth_02` (what is stored is under 400 letters and its links are read); `view_tests::nineteenth_22_*`, a short message and one over the limit, English and Arabic |
| 2.3 | A bar that shrank by more than the pane was scrolled moved the rows by the rest | The rest is kept as room over the message (`held-room`, inside the message's own layout), and is given back as the reader scrolls into it or a bar grows again | `view_tests::nineteenth_23_*` (two tests: shrink first, and the foot of the message), English and Arabic, every frame |
| P3 | `mail.ru` and `web.de` were never read as fronts; a comment said nothing changes | `FRONT_BRANDS` names them. The comment on `uncrowded` says what does change | `fifteenth_08` |

Limits, said plainly:

- Nothing was run here. Every scroll test of rounds 17 to 19 is unproven until CI says so.
- **Covers are looked for at five widths, not at the reader's.** A cover that lies over a link only at a width between two of them, and further than 24 px from the link at both, is not found. The 24 px also means a painted, pulled box right beside or right under a link marks it though it covers nothing.
- The link's place is the box around all its words: a link that wraps over two lines is taken to fill both. The cover is not held against the letters of the host alone.
- The tests of 1b to 1d say: where the pane draws the cover over the link, the link is marked. They do not say the engine draws those shapes as a browser does.
- `uncover` runs where the message is parsed for the pane, once for a message, and only when something painted stands in a pulled box. It then lays the page out five times with one shaping.
- **Known false positive.** A painted pulled box that is drawn over or beside `shop.net-a-porter.com` reads `shop.net`. One drawn elsewhere does not.
- **Still open.** A cover that ends in the middle of a part with no hyphen in it.
- 2.2: a tag that began inside a crowded tag goes with it. After four rounds of cutting, whatever is still crowded is made text.
- 2.3: the room kept is not given back when the reader scrolls up, only when they scroll down or a bar grows; it goes when another message opens.

## Eighteenth review

Both reviewers said FIX on `d24f949`. Its CI run, 49718635898, was still running when this round began; nothing of it was known. What changed, and the test that fails without it:

| # | Finding | Change | Test |
|---|---------|--------|------|
| P1 | A pulled box that paints nothing itself hid a link by what was in it | A pulled box that paints nothing is kept open (`Flow::pulls`) with where it stood and how far it is pulled. It lies over what it reaches as soon as anything in it paints: a box with a background, a backdrop or a border, a picture, or letters. It is forgotten when it closes. `paints()` counts borders | `mail::shown::fifteenth_08_*`: the four shapes of the review and a painted box three elements deep; an empty wrapper, one with only space, and one with a transparent box stay quiet |
| 1 | `crowded_tag` took a quote after any `=` for the start of a value | The count goes through the states of a tag as the HTML standard names them, and a name is counted where the attribute-name state is entered. It does not reckon what the reader of tags is in (comment, script, title): every `<` before a letter is counted as a start, in one pass from the end of the copy | `pictures::tests::sixteenth_02_*`: `=` first, `x=y="`, `x= = "`, a tag after `<script><!--</script>`, after `<title><x a="</title>`, inside a comment, and on an end tag |
| 2 | Nothing bounded the attributes of a tag before the cleaner, the style reader and the layout read it | `clean()` first makes every crowded tag text (`uncrowded`: its `<` becomes `&lt;`), so `document_dir`, the class reader and `ammonia` see none. What `ammonia` stores keeps only a short list of attributes on any tag, so the layout and `mail::anchors` read bounded tags. `has_anchor` keeps its own check | `pictures::tests::eighteenth_02_*`: six messages of 100,000 attributes and no link are cleaned, keep their words, store no tag of more than 32 attributes, and are read for links, in bounded time |
| 3 | Any box with a declared size counted as 40 letters | Room is reckoned in pixels: a letter 4, a picture or inline box its declared width, a picture with only a height 160. A box with only a height takes no width | `fifteenth_08`: four pictures of one pixel before a cover pulled 44 |
| 4 | Brands on a bare country ending were dropped | A front of two parts on a country ending counts unless its first part is a word sites put before their name (`FRONT_WORDS`: shop, store, en, us, www and the like) | `fifteenth_08`: `paypal.de`, `amazon.de`, `du.ae`, `absher.sa` before `.x.io` warn under a cover and not without; `shop.us.example.com` stays quiet |
| 5a | A hyphen cut read `secure.info` out of `secure.info-center.com` | Cuts at a hyphen do not count where they leave `info`, `biz`, `int` or `mil` | `fifteenth_08` |
| 5b | A pull upwards reached any link, however far above | How far down the page has come is reckoned too: 14 for each line that held something or was asked for, and the declared height of a block. A link on a line above is reached when the pull upwards is as high as what lies between. The last sixteen links that said anything are each held against the cover, so a second link between the first and the cover hides nothing | `fifteenth_08`: an unrelated painted box three paragraphs on with `margin-top:-10px` reaches nothing; a cover pulled 40 up over a decoy link two lines down marks both, pulled 10 only the decoy; a pull of 20 does not reach over a paragraph and one of 60 does |
| 6 | The resize test at the top looked at the distance on the fourth frame only | The row is as far under the bar on every frame, and the bar and the row are on every frame where they were on the first. Back at 1200 they are exactly where they began | `view_tests::seventeenth_05_the_top_*` |
| 7 | A pane scrolled only into the heading let a growing bar move the rows | The pane scrolls by what changed above the message whenever it is scrolled at all, and never past its top | `view_tests::eighteenth_07_*`, English and Arabic, every frame |
| P3 | `padded` was reached by its pull upwards whatever came since; the probe's first button was English | `padded` is also run with a pull sideways only. The probe's first button is given its words from the catalog, and the test says they are translated | `fifteenth_08`; `tests::sixteenth_05_*` |

Limits, said plainly:

- Nothing was run here, and the run of round 17 had not ended. The scroll tests of both rounds are unproven until CI says so.
- **Reach is an estimate, not a measurement.** A letter counts 4 px wide and a line 14 px high, both under what is drawn, so the estimate errs towards reaching. Wrapped lines of one paragraph count as one line. A cover placed by a pull far to the side on another line than the link is taken to reach it only if it is near (120 letters, one line).
- **Known false positive.** `shop.net-a-porter.com` under a painted pulled box that really reaches it reads `shop.net`, and is warned of. So does any honest name with a hyphen after `com`, `net`, `org`, `edu`, `gov` or a country ending, with a part before it.
- **Still open.** A cover that ends in the middle of a part with no hyphen in it.
- Item 4: `FRONT_WORDS` is a list. A brand whose name is one of those words on a bare country ending (`go.jp` style) is not read as a front.
- Item 2: a crowded tag shows as its source text; the message opens, and is long. `document_dir` called on its own, outside `clean()`, is not guarded; only tests call it so. The cleaner runs where messages are fetched and, for a reply, on a copy already stored; whether every such call is off the UI thread was read, not measured.
- Item 1: a tag inside a comment or a script that would be crowded if it were a tag is made text too. Nothing shown changes by that.
- Item 7: when a bar above shrinks by more than the pane is scrolled, the pane stops at its top and the rows move by the rest.

## Seventeenth review

Both reviewers said FIX on `1f4cc85`. Its CI run, 49715863288, failed with two tests on each system: the `Version 1.2.3.4` case of item 1, and `sixteenth_09`, whose narrow page (420) moved the link by only 60, less than its own width, so the test could not tell the two places apart. The narrow page is now 300. What changed, and the test that fails without it:

| # | Finding | Change | Test |
|---|---------|--------|------|
| 1 | A test took `1.2.3.4` in link text for no name, and it is an address | The honest case is `Version 1.2.3`. An address of numbers that is not where the link leads is still warned of, and the test says so | `mail::shown::fifteenth_08_*` |
| 2a | A front that ends in a part which is also a newer ending (`console.aws`, `docs.dev`, `view.email`) was read as a name, and honest mail was warned of | A front counts only if it ends as a reader expects a site to end (`site_ending`): com, net, org, edu, gov, mil, int, info, biz, or a two-letter country ending with at least two parts before it (`bank.co.uk`, `www.bank.io`). `shop.us` and the like, a country ending with one part before it, are dropped | `fifteenth_08`: every name of the review, under a pulled box that paints and under one that does not |
| 2b | A transparent spacer with a negative margin counted as a cover | A pulled box counts only if it paints: a background colour or picture of its own, or it is a picture | `fifteenth_08`: the same names under a transparent spacer are not marked at all |
| 3 | Empty boxes between a link and its cover counted 40 letters each, and four of them put the link out of reach | Only letters that are shown count (not space), and a box counts only if it declares a width or height. The last link is reached whatever came since when the pull is upwards, or when the pull sideways is at least 4 px for each letter since | `fifteenth_08`: the review's example with 4 and with 40 empty boxes, a pull upwards past 60 words, a pull of 1200 px sideways past them, and one of 40 px that does not reach |
| 4 | A cover that ends inside a part of the name left a name nobody read | Under a pulled box the first part of the registrable domain is also cut at each hyphen: `www.bank-example.com-x.io` gives `bank-example.com`, which goes through the same rule as item 2a | `fifteenth_08`: that name is warned of under a cover and not without one; `shop.store-locator.com` and `www.t-mobile.com` are quiet |
| 5 | The scroll tests painted three frames before they looked | `held` paints one frame at a time and holds the row on each, the first too. Far down the message: the window narrows through 1050, 960 and 870 and widens again, one bar is put for another, the bar goes, the bar to retry comes, grows and shrinks with the window, and goes. At the top, separately: the row stays as far under the bar while the bar grows, the room of a bar that went is kept, and the bar to retry stands where the warning stood. Both in English and Arabic | `view_tests::seventeenth_05_*` (two tests) |
| 6 | Finding a link read the whole copy, twice for equal copies, and a tag of very many attributes cost the square of their number | The copy is fed to the tokenizer 64 KiB at a time, and no further than the first link. The picture copy is not read when it equals the other. A tag with more than 512 parts (`crowded_tag`, one pass) is not handed to the tokenizer at all: the copy is taken to have a link, is not read for mismatches, and is told as unchecked, whatever its length | `pictures::tests::sixteenth_02_*`: a tag of 100,000 attribute names in four shapes, a short copy with 513, 200 tags of 511 that are read, and four copies that only look crowded |
| 7 | The Garay digits were already a break | Already covered by `is_strong_rtl` (`bidi.rs`). The range added in round 16 was redundant and is removed | `fifteenth_01` as before |
| 8 | The Arabic check of the buttons accepted any two labels | Each button on the bar is asked what it tells a screen reader, in the order read (down, then from where a line starts), and that is compared with the translated hints. The probe's hints can be set, and are set from the catalog | `warning_bar_holds` (`fourteenth_09`, `fifteenth_04`), `tests::sixteenth_05_*` |

Limits, said plainly:

- **Still open (item 4).** A cover that ends in the middle of a part with no hyphen in it (`www.bank-example.comx.io` under a box over `x.io`) is not read as `bank-example.com`. What a box really covers is still not measured.
- Item 4 can warn of honest mail when a pulled, painted box follows a link whose site's own name has a hyphen after a word that is an old ending, with a part before it: `secure.info-center.com` gives `secure.info`. No such case is in the tests.
- Item 2a drops fronts that end in a bare country ending with one part before them, so `bank.io.evil.example` under a cover is not read as `bank.io`. With `www.` before it, it is.
- Item 3: a letter is taken to be at least 4 px wide. Text set smaller than that between a link and a sideways cover is out of reach of the rule; text under 9 px is already not readable to the check.
- Item 5: nothing was run here. Whether the first frame holds is for CI to say; if it does not, the test names the frame.
- Item 6: `unchecked` is computed once for each judging, not once for a message. The page itself is still parsed by the layout, which has no such limit on attributes.

## Sixteenth review

Both reviewers said FIX on `68be9bf`. Its CI run, 49713768625, was not hung: it ended with two failing tests, both wrong tests (a link that is a whole run is not told as an item of kind 6; two buttons one over the other have no order from left to right). What changed, and the test that fails without it:

| # | Finding | Change | Test |
|---|---------|--------|------|
| 1 | The ends of names read for a link beside a pulled box warned of honest mail | Only fronts are read, cut at or before where the registrable domain begins, from the host taken out of the word, each a name by the usual rules. A pulled box marks the link it is in and the last link within 120 letters, a box counting as 40; never a later link, which is painted over it | `mail::shown::fifteenth_08_*` (`.co.uk`, `.com.sa`, `news.bbc.com`, `info.bank.com`, written-out addresses, a far link, a later link) |
| 2 | `has_anchor` was quadratic, and matched `href` anywhere in the tag | One pass of bytes for `<a`, then one pass of the HTML tokenizer for an `a` start tag with an `href` attribute | `pictures::tests::sixteenth_02_*` (negatives, and 20 MB of anchors that never end, within 20 s) |
| 3 | A bar that came or went after the reader scrolled on moved the page | The window measures what stands above the message in the pane. When that changes while the reader is in the message, the pane scrolls by as much. The fixed give-back in Rust is gone: giving the room back is one such change | `sixteenth_03_*` (failure after scrolling, then a retry that succeeds), and the retry added to `fifteenth_03_*`; English and Arabic |
| 4 | A box over part of a label (`www.bank-example.com-x.io`) is not read | Not fixed: see the limits | none |
| 5 | The narrow-pane test did not require stacking | The bar is given its width by the test, 3 px over and under each of its two thresholds; arrangement, sizes, Tab, Shift+Tab, Enter and Space are checked | `tests::sixteenth_05_*` |
| 6 | The junk and blocked-sender bars told their height once | Both have the `changed height` handler | none of its own |
| 7 | More fonts of signs | `Bookshelf Symbol 7`, `MT Extra`, `MS Reference Specialty` | added to `mail::shown::fifteenth_02_*` |
| 8 | Garay digits | U+10D40–10D49 are read as breaks | none of its own |
| 9 | No test for a resting pointer | A link is brought under a pointer that rests on nothing: its tip is put | `sixteenth_09_a_new_page_under_a_resting_pointer_is_asked_what_is_under_it` |

Limits, said plainly:

- **Known bypass (item 4).** What a pulled box really covers is not measured. The link is read whole, and with the front of each name that belongs to another domain. A box over part of a label is not caught: `www.bank-example.com-x.io` with a box over `-x.io` reads as `www.bank-example.com` on screen and is checked as `bank-example.com-x.io`, which has no front. Catching it needs the glyphs of a link under a later opaque box to be found when the page is laid out, at the width it is shown at.
- **Accepted trade-off.** Text between 1.6 and 2 to 1 against a known surface is taken as readable and parts nothing. At 2 to 1 an honest name in a pale brand colour (`#1bdbdb` on white, 1.72 to 1) would be parted and warned of.
- Item 8: whether Unicode 16 gives the Garay digits class AN or R was not looked up. Their script runs from right to left, so they are a break in either case.
- Item 5: the probe is a window of its own with no translations bundled. Its message and second action are given in Arabic by the test; its first action stays in English.
- Item 2: a copy over 512 KiB that has `<a` in it is tokenized whole, once for each judging, to learn whether it has a link.

## Fifteenth review

Both reviewers said FIX on `fed76cb`. What changed, and the test that fails without it:

| # | Finding | Change | Test |
|---|---------|--------|------|
| 1 | An Arabic-Indic digit between two names lets the second be drawn first | Letters and digits of bidi classes R, AL and AN are all read as breaks when hosts are taken from link text | `pictures::tests::fifteenth_01_*`; the layout test `mail::shown::fourteenth_02_*` now also lays out the digit case |
| 2 | A name in two readable colours was parted, warned of, and had its pictures blocked | A new part starts only where the look on one side could make text vanish: over a picture, under 1.6 to 1 on a known surface, under 9 px or under 0.6 of its neighbour's size, negative letter-spacing, or a font of signs | `mail::shown::fifteenth_02_a_name_in_two_colours_that_can_both_be_read_is_one_name` |
| 3 | A failed download made the page jump under a wrapped warning | The bar that offers to retry stands in a box as high as the room kept; when the reader scrolls past, only what that bar does not fill is given back | `fifteenth_03_a_picture_that_fails_under_a_warning_of_several_lines_moves_nothing` (English and Arabic) |
| 4 | In a narrow pane the words of a bar were squeezed and its buttons cut | `InfoBar.stack`: when the words would have under 150 px beside the buttons, the buttons go under them, in one row or in two; the icon stays beside the words | `fifteenth_04_a_narrow_pane_puts_the_buttons_of_a_bar_under_its_words` (870, 960, 1050 px; English and Arabic) |
| 5 | An anchor left open in a cell took the words of later cells | The markup reading ends the anchors opened in a cell, a caption or a table where that ends | `pictures::tests::fifteenth_05_*` |
| 6 | `repoint()` dropped what was under the pointer | What is under the pointer is always asked again; its tip is put again unless the keyboard has the tip | the inverse case of `twelfth_04_*` still holds; no new test |
| 7 | `<article>` and `<address>` counted as links | A link is an anchor start tag with an `href` | `pictures::tests::fifteenth_07_*` |
| 8 | Symbol fonts; negative margins | The font is part of the look, and a font of signs parts the words. A negative margin does pull a box over the end of a link, so the link is marked `overlapped` and every end of each name in it is read too | `mail::shown::fifteenth_02_*` (fonts), `mail::shown::fifteenth_08_what_a_margin_pulls_over_the_end_of_a_link_is_reckoned_with` |

Limits, said plainly:

- Item 2 uses 1.6 to 1 and not 2 to 1 as the faint threshold. At 2 to 1 the reviewers' own example, `#1bdbdb` on white (1.72 to 1), would still be parted and warned of.
- Item 8: `overlapped` is set when the page is read, not when it is laid out: any box or picture with a margin under -3 px marks the link it is in, the last link that said anything, and the next link to open. It does not measure what is really covered. A marked link whose name has an inner part that is itself a name (`mail.google.com` read as `mail.google`) can be warned of wrongly; this needs a negative margin beside the link.
- Item 6 has no test of its own: nothing a test can observe changes except the hover state, which is private to the canvas.
- Item 4 is tested with the bar that has two buttons. How wide the pane is at each window width is whatever the window gives; the test does not set it.

## Fourteenth review

Both reviewers said FIX on `748bc16`. What changed, and the test that fails without it:

| # | Finding | Change | Test |
|---|---------|--------|------|
| 1 | Text over a background picture of its own colour, or faint on the author's surface, hides the end of a name | Each link has a third set of words, `Anchor.parts`, parted wherever colour, size, letter-spacing or "over a picture" changes, and it is checked too. Text between 1.35 and 1.6 to 1 against a known background is left out of the legible words | `mail::shown::fourteenth_01_words_that_their_look_can_make_vanish_are_read_alone` |
| 2 | A host written after right-to-left text can be drawn before it | Every strongly right-to-left letter is also read as a break between words, in host extraction, so in every reading | `pictures::tests::fourteenth_02_*`, and `mail::shown::fourteenth_02_*`, which lays the link out and checks the line as drawn |
| 3 | The page jumps when a wrapped warning bar goes | The window keeps the measured height of the bar; the room left for it and what the pane gives back are that high | `fourteenth_03_a_warning_of_several_lines_leaves_and_gives_back_the_room_it_took` (English and Arabic) |
| 4 | A new layout gives the keyboard's tip to the pointer | `repoint()` puts the pointer's tip again only if the pointer had it | the inverse case at the end of `twelfth_04_*` |
| 5 | Honest link text over 2 KiB warned | The written reading checks up to the last space and carries the unfinished word | `pictures::tests::fourteenth_05_*` |
| 6 | A nested anchor without a host closed the outer link | The written reading keeps a stack of open anchors | `pictures::tests::fourteenth_06_*` |
| 7 | The page was parsed for every judging | The reader hands over the links of its own layout in `PolicyInput.page` | `pictures::tests::fourteenth_07_*`, `thirteenth_07_the_reader_hands_the_check_the_page_it_laid_out` |
| 8 | The over-long path fired without links, before trust, with a vague bar | Only with `<a` in the copy, after own mail and trusted senders, with its own message | `pictures::tests::fourteenth_08_*`, `fourteenth_08_a_message_too_long_to_check_says_so_on_its_bar` |
| 9 | Tests that set the bar by hand | The bar is made by the store, the verdict and `install_with_banner`, found by its accessible label and measured | `fourteenth_09_the_bar_that_warns_of_a_link_holds_its_words_and_its_buttons_apart` |

Limits, said plainly:

- The layout test for item 2 does not assert which order the line is drawn in. It asserts that the check finds the other site in the order written and in the order drawn, whichever that is.
- The picture worker's thread is not run in tests. `render_judged_fixture` reads the store and judges as the worker does, and installs through the same `install_with_banner`.
- When late headers arrive, the message is judged again without the reader's layout, and is parsed once more for that.
- A copy over 512 KiB has no picture copy, so no such message reaches the picture check from the reader today. Its bar message is tested by setting the reason as the check would. Messages shown as plain text show each link as `text (address)` (`rich::plain`); this was read in the source and not run.
- The contrast of the words on the warning bar is measured from painted pixels, where thin letters never reach their full colour, so the test asks 3 to 1 of the darkest pixel and not 4.5 to 1 of the colour itself.

## Thirteenth review of `0c792d7`: a link is checked by what the page shows of it

Two reviewers read `0c792d7` and both said fix, mostly because the warning for a link that names another site could still be got around. Written without building or running anything on the author's machine: Desktop CI is the only place its tests have run.

The check used to read the markup with a tokenizer of its own, and so saw another message than the reader does. It now asks the page parser what every link shows: its words with hidden text left out and space set as the page sets it, and what each picture in it says. The markup is then read once more as written, which is what the rich text shows when the page is not laid out. Either reading finding a link that names another site is enough. `Authorship::signed_domain()` is still the only thing that lets a sender's own name stand over another address.

| # | Finding | Test | Now |
| --- | --- | --- | --- |
| 1 | An anchor with no address inside a link ended the link for the check and not for the page: the picture in it stood in as another site's name with no warning | `thirteenth_01_an_anchor_that_is_no_link_does_not_end_the_link_it_is_in` | Neither reading lets an anchor that is no link end the link around it, and the page parser gives the link back to the words after it |
| 2 | 2,048 bytes of space or hidden text in a link pushed what followed out of the check | `thirteenth_02_padding_pushes_nothing_of_a_link_out_of_the_check` | What a picture says is checked alone as soon as it is read. Words are read a stretch at a time to the end of the link, with any run of space as one |
| 3 | Hidden text made the markup read as the site the link leads to while the page showed another | `thirteenth_03_a_link_is_checked_by_the_words_the_page_shows_of_it` | The words the page shows are the words checked. Text under 6 px is also left out for a second look |
| 4 | Only the first 256 links were checked | `thirteenth_04_every_link_of_a_long_newsletter_is_checked` | No count of links. The work is bounded by the 512 KiB the reader lays out. A copy longer than that is held as one that may deceive, with no link named |
| P1 | A sender whose pictures the reader blocked was shown only "Pictures from this sender are blocked", whatever its links said | `thirteenth_05_a_sender_whose_pictures_are_blocked_is_still_warned_of`, `thirteenth_05_a_link_that_names_another_site_is_warned_of_though_the_sender_is_blocked` | The block is kept and the bar also says what the link shows and what it opens, in both languages |
| 5 | A link box was called by all the words that lead to its address, so two links to one address took each other's names | `thirteenth_05_two_links_to_one_address_are_each_called_by_their_own_words` | Names are kept by anchor. Runs of text, boxes and painted items carry the anchor they are in |
| 6 | A page laid out again took the pointer's tip away, and the ring's came up in its place | `twelfth_04_a_tip_is_taken_away_by_whose_it_is_and_not_by_what_it_says` | The page asks again what is under a pointer that has not moved. The test does what was put off and draws a frame before it looks |
| 7 | Nothing failed without the line that hands the picture copy to the check | `thirteenth_07_the_copy_with_the_pictures_reaches_the_check_from_the_reader` | A message whose plain copy has no picture is warned of by its picture copy |
| 8 | Tests leaned on what the fix added | `twelfth_04`, `eleventh_01`, `twelfth_09`, `eleventh_04` | Whose a tip is, is read from where it is on screen. The host's width is measured against shorter hosts. The right button is tried with the keyboard on another link. The outline is measured in both themes and both directions |

Not covered: the block of a sender's pictures is set on the policy in the window test, as the worker sets it from the store, and is not driven through the store. No test shows the 6 px rule on its own.

## Twelfth review of `a6aff47`: what a picture says is checked, and a tip belongs to whoever put it up

Two reviewers read `a6aff47` and both said fix. Nine items came out of it. Written, like the three rounds before, without building or running anything on the author's machine: Desktop CI is the only place its tests have run.

| # | Finding | Test | Now |
| --- | --- | --- | --- |
| 1 | The words that stand in for a blocked linked picture were not checked against where the link leads: a picture could say `paypal.com` in a link to somewhere else, with no warning. With nothing said, the address was shown cut at its end | `twelfth_01_what_a_picture_in_a_link_says_is_checked_as_the_words_of_the_link`, `twelfth_01_a_blocked_picture_that_names_another_site_than_its_link_is_warned_of`, `twelfth_01_a_picture_that_says_nothing_is_shown_by_the_end_of_the_host_it_leads_to` | What a picture inside a link says is read as words of that link by the mismatch check, so the message is warned of as any other. A picture that says nothing is shown by the host it leads to, cut at its start |
| 2 | The menu of a link that was scrolled above the pane opened above the window | `twelfth_02_the_menu_of_a_link_scrolled_out_of_the_pane_opens_inside_the_window` | The link is brought into the pane first, the menu opens under where it will be, and no menu leaves the window at its top or its bottom |
| 3 | The row of a menu the keys are on was told apart by a fill of about 1.5 to 1 | `eleventh_04_the_item_of_the_menu_the_keys_are_on_is_marked_and_told` | The row has an outline in the accent colour. The test measures 3 to 1 or better against the menu, the fill and the edge of another row |
| 4 | Whose a tip was, was decided by what it said: two links to one address took each other's, and a layout put the ring's tip over the pointer's | `twelfth_04_a_tip_is_taken_away_by_whose_it_is_and_not_by_what_it_says` | A tip has an owner: the pointer, the ring or neither. Each takes away only its own. A layout leaves the pointer's tip; a Tab takes its place |
| 5 | Words of another link to the same address kept a blocked picture from getting its stand-in | `twelfth_05_words_of_another_anchor_to_the_same_address_do_not_stand_for_a_picture` | The parser numbers the anchors. A picture goes without a stand-in only when its own anchor has words |
| 6 | Block pictures, the last row of the More menu, was not found by typing | `twelfth_06_block_pictures_ends_the_more_menu_for_the_keys_and_for_typing`, in English and Arabic | Its caption is among what typing searches. End and Enter reach and take it |
| 7 | The test of a heavy host passed with the old 330 px too | `eleventh_01_the_tip_shows_the_end_of_a_host_of_heavy_letters` | The tip measures the host at the width it asks for, and the test holds the shown host to that width, for a host that asks for more than 330 px too |
| 8 | The stand-in words could be measured in one face and painted in another | `eleventh_10_words_stand_in_for_a_blocked_linked_picture_and_are_a_stop` | A leaf that names no family is painted in the face of the system by name, the one it was measured in |
| 9 | The pointer's tip came back when the menu it opened was closed | `twelfth_09_the_tip_of_the_pointer_does_not_come_back_after_the_menu_it_opened` | Opening the menu with the pointer takes the tip away for good |

## Eleventh review of `6fef9c2`: a menu like the others, a host that keeps its end, and a link that stays the same link

Two reviewers read `6fef9c2` and both said fix, with nothing that stops a reader from reading. Thirteen items came out of it. Like the two rounds before, this one was written without building or running anything on the author's machine, and Desktop CI is the only place its tests have run. Main at `c2f6a2a` (0.6.34) was merged in first, because the menu of a message is now built on the ribbon's menu that main brought.

| # | Finding | Test | Now |
| --- | --- | --- | --- |
| 1 | A host of heavy letters was cut at its end by the tip, which hid whose it is | `eleventh_01_a_host_of_heavy_letters_is_cut_at_its_start_by_how_wide_it_is`, `eleventh_01_the_tip_shows_the_end_of_a_host_of_heavy_letters` | The host is cut at its start by how wide its letters are, to about 300 px, as well as by how many they are. The tip gives the host up to 432 of its 460 px before the address gets any, so the host is never cut at its end. An IPv6 address is whole |
| 2 | Main had moved on | The whole suite | Main `c2f6a2a` is merged. The window is wired for the page, the ribbon menus and the clipboard together |
| 3 | The tip of the link the keyboard is on lay over the menu of that link | `eleventh_03_the_tip_of_a_link_is_not_shown_over_the_menu_of_that_link` | No tip is shown while the menu is, wherever it is put meanwhile. It is back when the menu is gone |
| 4 | The item of the menu the keys were on could not be seen and was not told | `eleventh_04_the_item_of_the_menu_the_keys_are_on_is_marked_and_told` | The menu is the ribbon's menu: it takes the focus, the item the keys are on is painted on another colour and told to a screen reader as the selected item of a list |
| 5 | A menu that was not on screen still took keys | `eleventh_05_a_menu_that_is_not_on_screen_takes_no_key` | Keys are the menu's only while it is on screen: in the mail view, with no form over it. Another view or a form takes the menu away |
| 6 | The tip of the keyboard and the tip of the pointer took each other away | `eleventh_06_the_tip_of_the_keyboard_and_the_tip_of_the_pointer_leave_each_other_alone` | Each takes away only the tip it put up. When the pointer leaves its link, the tip of the link the keyboard is on is shown again |
| 7 | The link the keyboard was on could go out of view when the page was laid out again | `eleventh_07_the_link_the_keyboard_is_on_stays_in_view_when_the_page_is_laid_out_again` | A link that was in view is brought back into view after a new width, after pictures are allowed or blocked and after a picture arrives, counting what the pane was already asked to scroll |
| 8 | With two links to one address, a picture arriving could move the keyboard from one to the other | `eleventh_08_the_link_of_the_keyboard_is_found_again_by_what_it_is_in_the_message`, `eleventh_08_the_keyboard_stays_on_its_link_when_a_picture_becomes_a_link_before_it` | A stop says what of the message it is: the leaf and where its words start, or the picture. The keyboard's link is found again by that, on every layout and in every new copy |
| 9 | Pictures that lead to one address were all told by the name of the first | `eleventh_09_a_picture_that_is_not_shown_is_told_by_its_own_name` | A picture is told by what it says of itself. One that says nothing is told by the words of its link, or else by where it leads |
| 10 | A blocked linked picture that says no size could not be reached with the keyboard | `eleventh_10_words_stand_in_for_a_blocked_linked_picture_and_are_a_stop`, `eleventh_10_a_blocked_linked_picture_that_says_no_size_is_reached_with_the_keyboard` | Its words stand in for it, in the colour of a link: what the picture says, or else where the link leads. They are a stop for Tab, a link for the pointer and a button for a screen reader. Not for a tracking pixel, and not for a picture that says nothing beside words that already are the link |
| 11 | The tests of the room a blocked picture leaves allowed almost anything | `ninth_05_…`, `tenth_06_room_is_decided_for_each_picture` | They hold the gap to what CI measured, 54 px and 32 px, within 4 px |
| 12 | Signs and the later Hangul letters counted as narrow | `eleventh_12_signs_and_the_later_hangul_letters_count_as_wide` | U+2600 to U+27BF, U+A960 to U+A97F and U+D7B0 to U+D7FF count as two |
| 13 | Taking a word was not tested on Arabic with marks beside Latin words | `eleventh_13_a_second_press_takes_an_arabic_word_with_its_marks_beside_latin_ones` | Tested: every word is taken whole with its marks, and none across a change of direction |

What this round does not show: the colour of the marked menu item is compared with the other items and not with a contrast figure, and no screen reader was run. The width of a host is estimated from its letters, not measured, when it is cut; the tip then measures it and gives it room up to 432 px.

## Tenth review of `0d1cf22`: the menu's keys, Tab that goes on, and the host a link leads to

Two reviewers read `0d1cf22` and both said fix. Thirteen items came out of it. Like the ninth round, this one was written without building or running anything on the author's machine, and Desktop CI is the only place its tests have run. The test build of `0d1cf22` did not compile, so no ninth-round test had run before this round either.

| # | Finding | Test | Now |
| --- | --- | --- | --- |
| 1 | The tests did not compile: one used the window without importing `ComponentHandle` | The whole suite | Imported once for the window tests |
| 2 | With the menu of a link open, Enter opened the link behind it | `tenth_02_enter_in_the_menu_of_a_link_takes_the_menu_item_and_never_opens_the_link`, with key events only | While the menu is open every key is the menu's: the arrows and Tab move in it, Enter or Space takes the item, Escape closes it |
| 3 | Tab could go round the links again after every control that passed it on | `ninth_03_the_keyboard_reaches_every_link_and_only_links` | Tab enters the links only while the keys are with the list and the message, not when another control passed the key on. After the last link it goes on and does not come back until the focus has been elsewhere or the reader presses in the message. Shift+Tab comes in at the last link. Enter opens a link only while the keys are with the message, and the ring goes when the focus leaves |
| 4 | Wide letters could push the real host out of the tip, an IPv6 host was cut, and a host was shown as written | `ninth_04_a_link_is_shown_by_the_host_it_leads_to_and_then_its_address`, `ninth_04_the_tip_of_a_long_address_shows_the_host_it_leads_to` | The tip is two texts. First the host, as a browser resolves it: mapped and in ASCII, so full-width and look-alike letters are seen for what they are, and an IPv6 address whole in its brackets. It is its own element, never cut by the address and not turned around by it. Then the address, with its middle left out. Wide letters count double |
| 5 | The ring stayed where the link had been after a resize, and a picture arriving took the keyboard off its link | `tenth_05_the_ring_follows_its_link_and_the_keyboard_stays_on_it` | The ring is placed again from the link's place after every layout, and the link is found again in the new copy of the message |
| 6 | Room was decided for the whole message: a blocked picture got the room of a size learned earlier, and a picture carried in a blocked message got none | `tenth_06_room_is_decided_for_each_picture`, `ninth_05_…` | Room is decided for each picture. One carried in the message (`cid:` or `data:`) always keeps its room. A remote one keeps room, likely or learned, only while remote pictures are expected |
| 7 | A blocked linked picture with no size had no accessible element | `tenth_07_a_link_around_a_picture_that_is_not_shown_is_still_told`, `tenth_07_a_blocked_linked_picture_without_a_size_is_told_to_a_screen_reader` | The link is a button of no size, named as the picture is, or by its address. Not for a tracking pixel. It has no place to put a ring on, so Tab does not stop at it |
| 8 | The keyboard was not shown where a link leads | `tenth_08_the_keyboard_is_shown_where_a_link_leads` | The tip of the pointer is shown beside the ringed link, and goes with the ring |
| 9 | Dim text on the author's dark background was lightened in the light theme too | `ninth_08_text_on_the_authors_own_dark_surface_is_made_readable_too`, `colours_are_the_same_in_both_themes_wherever_the_author_painted` | Only in the dark theme. In the light theme the author's colours are the author's, and the gate is as strict as before: 1.35 to 1 |
| 10 | Words were told apart by a rule written here | `tenth_10_a_second_press_takes_a_word_as_unicode_tells_words_apart`, `ninth_10_…` | Unicode word boundaries (`unicode-segmentation`, which Slint already brought in), then widened to whole clusters |
| 11 | A pane that only grew taller kept painting the selection for its old height | `tenth_11_a_taller_pane_paints_more_of_what_is_selected` | The pane reports its height when it changes |
| 12 | Tests that proved little | `ninth_07_twice_the_links_cost_about_twice_the_work`, `ninth_07_a_character_finds_its_link_among_twenty_thousand_by_halves`, `tenth_02_…` | Lookups are counted, not timed. A laid out message cannot hold 20,000 links, so the search itself is tested at that size. The menu is driven by keys. No browser references were added: capturing them is not allowed in these rounds |
| 13 | The links of a rich run were found again on every paint | `tenth_13_the_links_of_a_run_are_found_once_for_a_width` | Kept for each run and width |

## Ninth review of `7a7bc4a`: clicks without text, links for the keyboard, and room only for pictures that come

Two reviewers read `7a7bc4a` and both said fix. Eighteen items came out of it. This round was written without building or running anything on the author's machine: the tests below were written with their fixes and first ran on Desktop CI. No browser references and no side-by-side pictures were captured for it, so items 2 and 11 are held by engine tests and have no gate page yet.

| # | Finding | Test | Now |
| --- | --- | --- | --- |
| 1 | In a message of pictures only, a linked picture or a linked box could not be clicked: with no text there was no place for the press | `ninth_01_a_message_of_linked_pictures_has_links_and_no_text`, `ninth_01_a_linked_picture_and_an_empty_linked_box_open_on_a_click` | The press is kept apart from the selection: where the button went down and the link under it. Letting go on the same link without a drag opens it, whether or not the message has text |
| 2 | A long address in a sentence under `word-break: break-all` asked for its whole width, widened the table and shrank the message | `ninth_02_a_long_address_in_a_sentence_that_breaks_anywhere_does_not_widen_the_table` | Such a run asks for the room of one letter, as it does in the browser |
| 3 | A link inside a sentence had no accessible element and could not be reached with the keyboard | `ninth_03_each_link_inside_a_sentence_is_told_on_its_own`, `ninth_03_the_keyboard_reaches_every_link_and_only_links` | Each stretch of a link in rich text is a button for a screen reader: its words, where it leads, and opening it as its action, behind the junk gate. Tab and Shift+Tab move through the links of the open message and nothing else in it, with a ring around the link. Enter opens it, the Menu key or Shift+F10 opens the menu with Copy link address, Escape leaves. After the last link Tab goes on to the rest of the window |
| 4 | The tip of a long address hid the host, could span the window and stayed while the page scrolled | `ninth_04_a_long_address_is_shown_by_the_host_it_leads_to`, `ninth_04_the_tip_of_a_long_address_shows_the_host_it_leads_to` | The tip is at most 460 px wide. An address over 64 characters, or one with a name before its host, is shown as the host it leads to and then both ends of the address. A host too long is cut from the left, so its end is always there. The tip goes when the page moves or changes |
| 5 | A blocked picture that says only its width left a hole up to 240 px tall | `ninth_05_a_blocked_picture_of_unknown_height_leaves_no_hole`, `ninth_05_a_blocked_picture_that_says_only_its_width_leaves_no_hole` | The likely room is kept only while the pictures of the message are expected: allowed, or not yet decided. Blocked, the room is given back; allowed again, it returns. The reader's place is kept when it does. What stays between the paragraphs around a blocked picture is their own margins, and for a picture set in a line the empty line it was on: 32 to 54 px, not the 30 the review asked for |
| 6 | A click made every later layout cost twice | `ninth_06_the_pointer_uses_the_page_that_was_laid_out_to_be_painted`, `ninth_06_a_click_in_the_message_lays_nothing_out_again` | The pointer's map is made from the page that was laid out to be painted. A press that selects nothing paints nothing and asks for no map |
| 7 | Naming the links of a paragraph scanned a list for every character | `ninth_07_a_paragraph_of_many_links_is_mapped_in_a_bounded_time` | Links are named through a hash map, and each character finds its link by a binary search of the paragraph's links |
| 8 | Dim text on the author's own dark background was left at as little as 1.35 to 1 | `ninth_08_text_on_the_authors_own_dark_surface_is_made_readable_too` | In the dark theme, on a dark background of the author's, text needs what it needs on the dark pane: 4.5 to 1, or 3 to 1 when large. It keeps its hue. Text over a painted picture is still left alone. The tenth round limited this to the dark theme |
| 9 | A click beside the short last line of a wrapped link opened it | `ninth_09_the_empty_end_of_a_links_last_line_is_not_the_link` | The words of a link are the link, on their lines and no wider. Only a button or a linked picture is a link all over its box |
| 10 | A selection could end between an Arabic letter and the mark written on it | `ninth_10_marks_written_on_a_letter_are_never_parted_from_it`, `ninth_10_a_link_of_arabic_and_latin_words_is_one_link` | A selection ends only where the shaping starts a cluster, and a second press takes the word with its marks |
| 11 | `em` and percent sizes counted as a set size for `<pre>` | `ninth_11_a_relative_size_on_preformatted_text_is_of_its_smaller_default`, `eighth_08_…` | Only a length sets the size. A relative size on `<pre>` is of its 13 px default |
| 12 | Lines of nothing but spaces passed the cap on empty lines in `<pre>` | `ninth_12_lines_of_nothing_but_spaces_are_empty_lines` | They count as empty lines |
| 13 | A linked picture that had not loaded had no accessible element | `seventh_01_a_link_box_and_a_linked_picture_say_what_they_are`, `ninth_03_the_keyboard_reaches_every_link_and_only_links` | The button is there whether or not the pixels are |
| 14 | Marks that turn text around could reach the address a link shows and copies | `ninth_14_marks_that_turn_text_around_never_reach_an_address` | They are left out of every address |
| 15 | A selection could move to other words when pictures arrived | `ninth_15_what_is_selected_stays_on_the_same_words_when_the_page_changes`, `ninth_15_what_is_selected_stays_selected_on_the_same_words_when_pictures_arrive` | The two ends of a selection are places in the text of the message: the leaf, and the characters before. They do not depend on a layout |
| 16 | The highlight stopped after 4,000 lines | `ninth_16_a_long_selection_is_painted_where_it_is_in_view` | The highlight is painted for the view and a view above and below it, and follows the scrolling. What is copied is the whole selection |
| 17 | Two links in one run have one colour | | Not done. Slint's `StyledText` has one `link-color` for the whole run, so a link the author coloured and one they did not cannot differ inside one run |
| 18 | Two tests proved little | `eighth_07_a_message_opened_after_another_was_scrolled_keeps_its_own_place`, `eighth_15_the_room_of_the_picture_bar_is_given_back_out_of_sight` | The first now scrolls up in the new message and requires that nothing moves. The second measures what one notch scrolls and compares three notches with it |

Corrections to the pane's place that are asked for in one update now add up. Before, the second replaced the first.

What is still open: a cluster is the unit of selection, which is a letter with its marks; no word list is used for languages written without spaces.

## Eighth review of `0a5d6bf`: links, one selection and the keys

Two reviewers read `0a5d6bf` and both said fix. Seventeen items came out of it. Each has a test that failed first, except where the table says otherwise. Three corpus pages were added with browser references: `eighth-01-break-all-link`, `eighth-06-link-colour` and `eighth-08-pre-size`.

The largest change is how the reader takes the pointer. Until now every run of text was its own Slint element with its own selection and its own focus, and every link its own click area. Now nothing painted in a message takes the pointer or the keyboard. One area over the page tells Rust where the pointer is, and Rust knows what is there from the shaping that broke the lines: which link, and which character. That gives one selection for the whole message, a click that is told apart from a drag, the address of every link under the pointer, and no text input in the message to hold the keys.

| # | Finding | Test | Failed with | Now |
| --- | --- | --- | --- | --- |
| 1 | A sentence with a link in it, under an inherited `word-break: break-all`, lost the link: the run was painted as plain text | `eighth_01_a_link_inside_a_sentence_that_may_break_anywhere_stays_a_link`, `eighth_01_a_link_in_a_sentence_that_may_break_anywhere_can_still_be_followed`, gate page `eighth-01-break-all-link` | `a sentence with a link in it is rich text, so the link can be followed` | Only a link on its own, or text with no link, is a plain run that breaks anywhere. A sentence with a link in it stays rich text and keeps its link. Such a sentence breaks between words when it wraps |
| 2 | A long address, and a link without an underline, could not be selected or copied, and a drag over one opened it | `eighth_02_a_long_link_is_text_to_select_and_only_a_click_opens_it`, `eighth_02_the_menu_copies_where_a_link_leads_and_the_whole_message` | `copied ""` after a drag along the address | Every link is text like any other. A drag selects and opens nothing. A click, press and release on the same link without moving, opens it. The menu on a link has Copy link address |
| 3 | Nothing showed where a link leads before the click | `eighth_03_hovering_any_link_shows_where_it_leads`, `eighth_03_every_link_says_where_it_leads_under_the_pointer` | the tip was `""` where `"https://shop.example.test/go"` was expected | The address is shown beside the pointer as soon as it is on a link: a box that is a link, a linked picture, the words of a link in a sentence, a long address. It is the address as written, with direction marks left out. Link boxes, linked pictures and link runs carry it as their accessible description |
| 4 | Each run was a text input that kept the focus after a click: the arrow keys, Home, End, Page Up, Page Down and Delete stopped reaching the list, and Tab stopped at every run | `eighth_04_after_a_click_in_the_message_the_keys_still_reach_the_list` | `the key did not reach the shortcuts`: `None` for the Down arrow | No run is an input. A press in the message gives the focus to the shortcuts, so every key reaches the list as before the click, and Tab passes the message |
| 5 | A selection stopped at the end of each run | `eighth_05_a_selection_crosses_runs_and_ctrl_a_takes_the_whole_message`, `eighth_05_one_selection_runs_through_the_whole_message`, `eighth_05_text_read_from_the_right_is_selected_from_the_right` | `"Shipping" is not in what was copied: "Invoice#8421"` | One selection, kept in Rust as two places in the message. It crosses runs, rows and cells. Copied text is in reading order: runs on their own line are lines, cells of a row are set apart by tabs. Ctrl+A after a press in the message selects all of it, Ctrl+C copies, a second press takes a word, Shift and a press stretch the selection. The menu has Select all message text and Copy message text |
| 6 | A link the author coloured the same as the words around it lost that colour, and the gate's exemption for link colours hid it | `eighth_06_a_link_coloured_like_the_words_around_it_keeps_that_colour`, `eighth_06_the_gate_excuses_a_link_colour_only_when_the_browser_used_its_own`, gate page `eighth-06-link-colour` | `left: None right: Some(7829367)`; the gate's notes for the page were `[]` | Whether the link or something inside it set a colour is recorded where the style is computed, and values are no longer compared. The gate excuses the reader's link colour only where the browser drew its own `#0000ee` |
| 7 | The place kept for one message was used for the next: opening a message after scrolling another could scroll it when its pictures arrived | `eighth_07_a_message_opened_after_another_was_scrolled_keeps_its_own_place` | `the place in the last message was kept for the next: 234` | The place is forgotten when another message is shown, the page reports where it is when it is made, and outside a conversation the pane starts the new message at its top. Before, it stayed scrolled where the last message was left |
| 8 | `<pre>` was 13/16 of the size around it even when an ancestor set a size | `eighth_08_preformatted_text_is_smaller_only_when_nobody_set_a_size`, gate page `eighth-08-pre-size` | `left: 13.0 right: 16.0` | The smaller default is used only when no size was set above the `<pre>` |
| 9 | Small grey text was unreadable on the dark pane: 9 px `#777777` at 4.0 to 1 | `eighth_09_small_text_on_the_dark_pane_is_lifted_to_be_read_and_keeps_its_hue` | `#777777: 4.015…` | On the dark pane text needs 4.5 to 1, or 3 to 1 from 24 px (18.66 px bold). A colour short of that keeps its hue and saturation and is made lighter until it is met |
| 10 | A picture that says only its width pushed the text under it down when it arrived | `eighth_10_a_picture_that_says_only_its_width_keeps_a_likely_room_until_it_arrives`, `a_message_opened_again_reserves_the_room_of_its_pictures`, `eighth_07_…` | Written with the fix; the seventh round measured the move | See [pictures of unknown height](#pictures-of-unknown-height) |
| 11 | The cap on empty lines did not hold inside `<pre>` | `eighth_11_a_flood_of_lines_inside_preformatted_text_is_capped_too` | `the message is laid out` (the parser gave up on the message) | At most 24 empty lines follow each other in preformatted text too |
| 12 | Naming a link walked every leaf for every painted item on each layout | `eighth_12_a_link_is_named_from_a_list_made_once` | Written with the fix | The names are made once when the message is shown |
| 13 | A debug assertion on the engine's numbers could stop a debug build on hostile markup | `eighth_13_hostile_tables_lay_out_without_tripping_an_assertion`, and the seventh round's random markup | No input was found that trips it: 1,500 hostile tables and 600 random messages pass | The assertion is gone. The engine counts the numbers it had to repair, and both tests require the count to be zero |
| 14 | A long address painted as plain text had no underline | `eighth_14_a_long_address_is_underlined_on_each_of_its_lines`, `eighth_14_each_line_of_a_long_address_gets_its_own_underline` | `one underline for each line`: 0 instead of 3 | One rule under the ink of each line, from the widths the shaping gave, in the colour of the link |
| 15 | The 30 px where the picture bar had been stayed for as long as the message was open | `eighth_15_the_room_of_the_picture_bar_is_given_back_out_of_sight` | `the empty strip is still kept` | Once the reader has scrolled past it the room is given back, and the pane scrolls by as much in the same update, so nothing in view moves |
| 16 | Shaped text is kept with up to eight shown messages | Measured, see below | | The three newest keep theirs |
| 17 | Background pictures are fetched once pictures are allowed | | | See the note below |

The window tests of items 2, 3, 4, 5, 7 and 15 and the paint test of item 14 were written against the reader as it was and failed there in one run, quoted above. Items 10 and 12 were written with their fix.

Side by side with the browser, both 680 px wide: [the sentence with a link under break-all](side/eighth-break-all-link.png), [the footer links, light and dark](side/eighth-link-colour.png), [preformatted text under a set size](side/eighth-pre-size.png), [the underlined long address](side/eighth-url-underline.png) and [the legal footer on the dark pane](side/eighth-legal-footer.png). In the window: [the address under the pointer, and the menu](side/eighth-hover-and-menu.png) and [one selection across a receipt, and over a long address](side/eighth-selection.png).

### Pictures of unknown height

Nothing is fetched to learn a size before the policy allows the pictures, so a picture that says only its width has no height when the message opens. Three things now keep the text under it still:

- A size learned once is kept for the session, so a message opened again reserves the real room from the first frame. This was already so.
- A picture that says its width and not its height keeps a provisional room while the pictures of the message are expected: half as tall as wide, and never taller than 240 px. A blocked one keeps none (ninth review). When it arrives, what is under it moves by the difference only, and not at all for a picture of that shape. A picture that says neither keeps no room, as before.
- All pictures of a message arrive in one update, and the page is laid out once for all of them.

Sizes are not kept between sessions. The store is encrypted and has no table for them, and a plain file of picture addresses beside it would say which mail had been read. That is left as it is.

### Shaped text in memory

A message is laid out natively only below 512 KB of HTML and 64 KB of text; a 2 MB newsletter is over both and is shown as rich text, with no shaped layout at all. Measured with a counting allocator on a newsletter of 300 runs (49 KB of HTML): 1.8 MB of shaped text, 0.25 MB for the page and 0.5 MB for the pointer map. Eight shown messages could be kept, so the worst case was several times that. Now only the three newest keep their shaped text; an older copy shapes again if it is ever laid out again. The pointer map is kept for one message.

### Background pictures, in plain words

When you allow pictures for a message, Bareed now also downloads pictures the message uses as backgrounds (a `background` attribute, or CSS `background` and `background-image`). Earlier versions never downloaded those. They follow the same rules as other pictures: nothing is downloaded before pictures are allowed, nothing over plain `http`, and nothing for junk. This belongs in the release notes, because a message can now make one more kind of request once its pictures are allowed.

### The gate

| | Pages | Comparisons | Failing | Worst edge |
| --- | --- | --- | --- | --- |
| Seventh round | 59 | 1,809 | 0 | 3.9 px |
| Now | 62 | 1,877 | 0 | 3.9 px |

The three new pages add 34 comparisons. The other 34 are link colours on older pages that were excused before and are now compared, because the browser did not draw them in its default colour.

### What a reader cannot do yet

- A drag does not scroll the pane when it reaches its edge. Select all, or Shift and a press after scrolling, reach text that is out of view.
- A selection is painted as one rectangle a line, at most 4,000 of them. What is copied does not depend on that.
- A sentence with a link in it under `word-break: break-all` breaks between words, not anywhere, when it is longer than a line.
- A size set with a keyword (`font-size: medium`) on an ancestor counts as a set size for `<pre>`: the sanitizer turns keywords into pixels before the layout sees them.
- The address shown under the pointer is cut at the width of the window.
- A run of text has one link colour. Where one sentence holds a link the author coloured and one left alone, both take the authored colour (`eighth-06-link-colour`, the second footer link). Both stay underlined.
- A preformatted line longer than the pane wraps.

## Seventh review of `c2f3505`: selection, a stricter gate and everyday mail

Two reviewers read `c2f3505` and both said fix. Their probes are kept as tests, and nine of the messages one of them wrote are now corpus pages (`seventh-01-gmail` to `seventh-10-legal`) with browser references.

| # | Finding | Test | Failed with | Now |
| --- | --- | --- | --- | --- |
| 1 | A run with an authored line height was a Slint `Text`, which cannot be selected. On a receipt and a quoted reply most text copied nothing | `seventh_01_every_run_of_text_on_a_receipt_and_a_quoted_reply_can_be_copied`, `seventh_01_a_run_with_a_line_height_is_text_the_reader_can_select`, `seventh_01_a_link_box_and_a_linked_picture_say_what_they_are` | The reviewer's probe on `c2f3505`: a drag and Ctrl+C copied `"Invoic"` from the rich header and `""` from the description, Shipping, Total paid and both quoted paragraphs | Every run that is not a link is read-only text: it selects, and Ctrl+C copies. Link boxes and linked pictures are buttons named by the words of the link, or by its address |
| 2 | Percentage columns that reach 100% were scaled by `f32::MAX / 4`. Nested, that became infinite and then not a number, and text vanished | `seventh_02_percentage_columns_that_ask_for_everything_keep_finite_geometry`, `seventh_02_random_markup_always_lays_out_with_finite_geometry` | `a coordinate is not a number`, and on case 196 of the random markup | The scale is bounded, every number that leaves the engine is finite (asserted in debug builds, zeroed otherwise), and 600 random messages lay out finite at three widths |
| 3 | The gate passed what it should not have | `seventh_03_an_edge_eight_pixels_out_fails_a_tolerance_of_four`, `seventh_03_a_word_answers_for_itself_once_and_from_its_own_place`, `seventh_03_what_only_we_show_and_what_we_colour_or_size_differently_fails` | The old gate accepted all three | See [the gate, honestly](#the-gate-honestly) |
| 4 | `<pre>` collapsed to one proportional line | `seventh_04_preformatted_text_keeps_its_lines_its_spaces_and_a_fixed_pitch`, `seventh_04_preformatted_text_is_painted_in_a_fixed_pitch_face_line_by_line` | label `"def send(job): if job.ready: return \"ok\" NAME TIME compile 12s test 4s"` | Seven lines, their spaces, a fixed-pitch face at 13 px, tabs to eight columns. `white-space: pre-wrap` and the `font` shorthand are followed too. A line longer than the pane wraps there |
| 5 | Text over a background picture that is blocked was black on the dark pane. A grey footer's link lost the link colour | `seventh_05_text_over_a_blocked_background_picture_is_judged_against_what_is_painted`, `seventh_05_text_over_a_picture_that_is_not_painted_is_readable_on_the_pane`, `seventh_05_a_link_that_only_inherits_a_colour_keeps_the_link_colour`, `seventh_05_a_footer_link_keeps_the_link_colour_unless_the_link_is_coloured` | `the picture behind the headline is not painted`; link colour `Some(7829367)`, the paragraph's grey | Ink is chosen against what is painted: the picture when it is shown, the fallback colour or the pane when it is not. A link takes the author's colour only when the author coloured the link |
| 6 | `em` and `%` sizes multiplied through nesting without limit | `seventh_06_a_font_size_compounded_through_nesting_stays_in_range` | size `16000.0` three levels deep | The computed size is kept between 1 and 160 px. Below half a pixel the text is hidden, as authors intend |
| 7 | A resize shaped every run again on each half pixel. A flood of `<br>` made a page 1.8 million pixels tall | `seventh_07_a_pane_being_resized_shapes_no_text_again`, `seventh_07_a_slow_layout_rests_between_widths_and_a_quick_one_does_not`, `seventh_07_a_flood_of_line_breaks_does_not_make_an_endless_page` | `1800024 px of empty lines` | Shaped text is kept with the open message and only its lines are broken again. A layout that took more than 4 ms rests for three times its cost, at most 120 ms, and then lays out once for the newest width. At most 24 empty lines follow each other |
| 8 | Allowing pictures moved the text up 45 px when the bar left. A picture that says only its width pushed the text down when it arrived | `seventh_08_allowing_pictures_of_a_declared_size_moves_nothing`, `seventh_08_a_picture_arriving_above_the_reader_leaves_their_place_alone`, `seventh_08_the_readers_place_is_found_again_when_a_picture_arrives_above_it` | The reviewer measured the text below a 360 x 180 picture at screen y 520, then 475 | The bar's room stays while the message is open. When the page above the reader's place changes, the pane scrolls by as much. See [what still moves](#what-still-moves) |
| 9 | A long address under `word-break: break-all` took four lines where the browser takes three | `seventh_09_break_all_fills_each_line_like_the_browser`, `seventh_09_a_long_address_breaks_where_the_layout_broke_it` | `three lines of 22: 88 instead of 66` | `word-break: break-all` is followed by the layout and by the paint: such a run is one plain run that wraps at any character |
| 10 | In a right-to-left list the full stop sat on the wrong side of the number | `seventh_10_a_right_to_left_list_number_carries_its_direction` | markers `["1.", "2.", "1."]` with no direction | The marker of a right-to-left list starts with a right-to-left mark, so it reads `.1` as in the browser |
| 11 | `before/` was the same pictures as `after/` | | | Removed. `after/` is the reader at this commit |
| 12 | Background pictures are fetched | | | See the note below |

The full release suite passed all 949 tests with `cargo test --release --locked -j 2 -- --include-ignored --skip searching_fifty_thousand_messages_stays_bounded`.

Finding 1 and finding 8 are tests of the window. They were written with the fix: the reviewer's own run on `c2f3505` is the failing run quoted for them. The other failing runs are from this branch before each fix.

**Background pictures are now loaded.** A picture named by a `background` attribute or by CSS `background` or `background-image` is fetched and painted under the same policy as an `<img>`: nothing before the policy allows it, never over plain `http`, and never for junk. Earlier versions named such pictures and did not load them. This is a change readers will see, and one for the release notes: a message can now cause one more kind of request once its pictures are allowed.

Side by side with the browser, both 680 px wide: [preformatted code](side/seventh-pre.png), [the long address](side/seventh-url.png), [the right-to-left list](side/seventh-rtl-list.png), [the legal footer, light and dark](side/seventh-legal-footer.png), [the receipt](side/seventh-receipt.png) and [the quoted reply](side/seventh-quoted-reply.png). Pictures allowed while the message is open: [declared size](side/seventh-picture-jump-sized.png) and [scrolled past a picture that says only its width](side/seventh-picture-jump-scrolled.png).

### The gate, honestly

The gate of the sixth round made 645 comparisons over 50 pages and all of them passed. A reviewer showed why that said less than it seemed. It compared left, top, width and height separately, so a box 4 px over and 4 px wider passed with its right edge 8 px out. A run of text passed if its words appeared anywhere inside a larger run. One run could answer for many references. Nothing was said about text or paint that only the reader showed, or about size or colour, and a run was one rectangle however many lines it had.

It now compares edges, every line of every run, sizes, colours, border widths, radius, the paper and the content height, and counts what only one side shows ([the rules](corpus/SOURCES.md#what-the-gate-checks)). The references were captured again with the lines, sizes and colours the browser used.

| | Pages | Comparisons | Failing | Worst edge |
| --- | --- | --- | --- | --- |
| Sixth round's gate, sixth round's engine | 50 | 645 | 0 | 3.9 px |
| Strict gate, first run on this branch | 59 | 1,807 | 79 on 37 pages | 34.1 px |
| Strict gate now | 59 | 1,809 | 0 | 3.9 px |

What the 79 were:

- **Real differences, fixed in the engine.** Preformatted lines (`seventh-08-code`: `line 2: ours 28,98 72x16 browser 28,98 88x16`), the long address, and the default colour of a rule (`<hr>`), which was `#9a9a9a` where the browser draws `#808080`.
- **The reader's own choices, now written down as exemptions.** Most of the 79: text with no authored colour is the reader's ink `#2c2a31` where the browser has black (`#2c2a31, the browser has #000000`), and a link with no authored colour is the reader's link colour. These are counted as equal on purpose, and only these.
- **The comparison itself.** The page's own canvas was matched as if it were a box of the message, and the content height left out a wrapper painted at the top (`fixture-02-invite`: 34.1 px). Both were the gate's bookkeeping, not the layout, and are corrected in the gate.

Coverage, for the pages the review named: `fixture-19-foundation` went from 15 comparisons to 45, `fixture-18-cerberus` from 15 to 36, `fixture-03-word` from 3 to 11, `fixture-05-receipt` from 7 to 22 and `fixture-11-privacy` from 2 to 7. The last three have no painted box in the browser either: what is compared there is every line of text, the paper and the height, and a box the reader painted would now fail. The gate test also fails if fewer than 1,800 comparisons are made, so a reference cannot quietly lose its lines.

The tolerance is unchanged at 4 px or 2 percent. The worst edge anywhere is 3.9 px, on `review-08-inline-images`, where a line of text beside inline pictures is 3.9 px narrower than the browser's.

### What still moves

- A picture that declares only a width has no height until its bytes arrive, and nothing may be fetched to learn it before the policy allows. The first time such a picture loads, what is below it moves down. If the reader has scrolled past it, the pane scrolls by the same amount and their place stays. If the picture is in view, the text below it moves: that is the picture appearing. Opened again in the same session, the room is kept from the first frame.
- The room of the picture bar is kept for the reading in which pictures were allowed. It is not kept when the message is opened again, where no bar was shown.

### What a reader cannot do yet

- A selection does not cross from one run to the next. Slint has no selection across elements, so each run is selected and copied on its own, as before this branch for every element.
- The words of a link that is drawn as a button, and of a long address that breaks anywhere, are a click target and cannot be dragged over. Links inside ordinary text are selectable.
- A long address painted as a plain run is link-coloured and clickable but not underlined: Slint's plain text has no underline.
- A preformatted line longer than the pane wraps. A browser would let it run past the edge and scroll.

## Sixth review of `f384cea`: layout engine and browser gate

Five rounds of fixes to the projection of HTML onto Slint layouts kept trading one template for another, because nothing measured the result against a browser. This round replaces the projection with a layout engine in Rust (see [README](README.md#layout-and-the-browser-gate)) and holds it to [reference boxes](corpus/reference/) captured from headless Edge. The renderer at `f384cea` produced no geometry outside Slint, so it cannot be run through the gate. Its column below is what the reviewers measured in the app. The first-run column is the rewritten engine before any of its browser differences were fixed, which is where every gate case started.

### Gate

Largest distance, in pixels, between an edge of a reference box and the reader's, and the boxes outside the tolerance of 4 pixels or 2 percent.

| Page | First run of the engine | Now |
| --- | ---: | ---: |
| cerberus-hybrid | 2598.0, 55 of 55 failing | 3.0, 0 of 55 |
| cerberus-fluid | 1558.0, 29 of 29 | 1.1, 0 of 29 |
| cerberus-responsive | 2468.0, 55 of 55 | 2.7, 0 of 55 |
| boilerplate-inlined | 21.3, 11 of 11 | 0.9, 0 of 11 |
| mjml-two-column | 18.6, 19 of 19 | 0.6, 0 of 19 |
| mjml-three-column | 18.5, 19 of 19 | 1.0, 0 of 19 |
| mjml-hero | 550.0, 9 of 9 | 0.9, 0 of 9 |
| mjml-social | 32.0, 16 of 16 | 0.7, 0 of 16 |
| mjml-rtl | 18.6, 12 of 12 | 0.6, 0 of 12 |
| foundation-hero | 303.3, 26 of 26 | 1.0, 0 of 26 |
| foundation-sidebar | 21.5, 37 of 37 | 2.0, 0 of 37 |
| foundation-order | 145.6, 30 of 30 | 1.0, 0 of 30 |
| bulletproof-button | 159.0, 9 of 9 | 0.9, 0 of 9 |
| bulletproof-background | 64.2, 6 of 6 | 0.6, 0 of 6 |
| outlook-reply | 291.9, 1 of 19 | 1.7, 0 of 19 |
| arabic-newsletter | 18.7, 12 of 12 | 0.7, 0 of 12 |
| review-01 to review-12 (11 pages) | 2 pages failing, see below | 3.9 at most, 0 of 99 |
| 23 reading-pane fixtures | all failing | 1.7 at most, 0 of 182 |

Part of the first-run distance was the references, not the engine: the first capture ran in quirks mode and in the system's dark colour scheme, and compared the page title as text. The capture now forces standards mode and the light scheme. The rest were browser rules the engine did not have yet, each found by a failing case: alignment from `align` and `<center>` stops at a table while `text-align` passes through; user-agent margins are in `em` of the element's own font size; `<br><br>` makes an empty line; a clipped zero-height preheader still separates margins; a percentage `max-width` picture asks for no minimum width; a spanning cell widens its columns towards their preferred widths first; `line-height: normal` rounds ascent, descent and gap separately; a table's CSS width is its border box.

### Findings

Each finding has a page in the [corpus](corpus/src/) whose reference the gate checks, and a test in `src/pictures/mail/tests.rs` that states the rule in numbers. The engine was written against the corpus before the review pages existed. Nine of the eleven review pages passed on their first run. The two failures are quoted.

| # | Finding, as measured at `f384cea` | Gate page and test | Now |
| --- | --- | --- | --- |
| 1 | Hybrid and MJML columns that wrap a table stack; `max-width:50%` is dropped; 160/360 is forced to 50/50; columns in a `<div>` stack | `review-01-hybrid-columns`, `mjml-*`, `review_01_*` | Side by side at 0, 300; 160 then 360; MJML's `min-width:480px` class rule applies |
| 2 | A child margin counts twice inside a painted parent: 400 x 250 instead of 420 x 210, outer box 87 px too tall; `max-width` treated as border box | `review-02-margins`, `review_02_*` | Margin applied once; `max-width:300px` with 20 px padding is 340 wide |
| 3 | Sibling margins never collapse in a cell, card, column or frame: two `margin:20px 0` paragraphs are 40 apart | `review-03-collapse`, `review_03_*` | 20 apart; the larger of two margins wins |
| 4 | `width` on a picture overrides its cell's percentage (30/70 becomes 50/50); `max-width` ignored (600 x 400 capped at 300 renders 584 x 389) | `review-04-image-widths`, `review_04_*` | 180 x 120 in the 30 percent cell; 300 x 200 |
| 5 | A picture's background and border paint across the 600 px cell | `review-05-image-paint`, `review_05_*` | Painted on the picture's own 220 x 70 box |
| 6 | Bulletproof button in a sized hero ignores `width:200px` and `line-height:40px` and stretches to 111 x 158; Inky button tables are centred | `review-06-buttons`, `bulletproof-button`, `review_06_*` | 202 x 42 in the middle of the hero; the button table stays left |
| 7 | Stepped nested tables are crushed to the innermost width | `review-07-nested-steps`, `review_07_*` | 600, 528, 456, 384, 312, 240 |
| 8 | Inline pictures in one cell stack | `review-08-inline-images`, `mjml-social`, `review_08_*` | One line |
| 9 | Borders vanish: a bordered single-child cell in a column of several runs, a painted bordered `<div>` around a table, a rounded table over a painted cell, MJML's outer `#f6f4ed` wrapper | `review-09-borders`, `review_09_*` | All painted with their widths, strokes and radius |
| 10 | `direction:rtl` on a cell does not reverse hybrid columns; a nested `align=right width=360` table stretches; a `dir=rtl` table without a width moves right in a left-to-right body | `review-10-rtl`, `mjml-rtl`, `arabic-newsletter`, `review_10_*` | Reversed; 360 wide at the right; stays left |
| 11 | The contrast rule recolours brand colours (white on `#2199e8` becomes black) and ignores backdrop pictures | `review_11_*` | An author's colour on an authored surface stands unless its contrast is under 1.35; over a picture it always stands; only text on the reader's own paper follows the theme |
| 12 | `font-weight:normal` headings are bold; `border:0 none` does not reset; `<center>` and body backgrounds are dropped; padding is clamped at 32 px | `review-12-typography`, `review_12_*` | Fixed, 48 px of padding kept |
| 13 | Direction overrides reach rendered text and buttons: a link labelled `invoice`, U+202E, `fdp.exe` displays as `invoiceexe.pdf` | `review_13_*` | U+202A to U+202E and U+2066 to U+2069 are removed from every label, run of text and alternative text before layout |
| 14 | The page jumps when pictures load (a `height=""` picture reserves nothing and the button below moves 570 px); the "Pictures blocked" banner arrives late and pushes the page 45 px | `review_14_*`, `shown::*`, `the_picture_banner_arrives_with_the_message` | See below |

The two review pages that failed on their first run:

```
review-05-image-paint        worst    20.0px  failing   2 of   5
    image 0: ours 240,30 200x50 browser 230,20 220x70
    image 1: ours 280,123 120x40 browser 270,114 140x60
review-08-inline-images      worst     7.0px  failing   1 of   8
    text "alabelbesideitsiconandasecon": ours 84,74 274x16 browser 84,75 281x16
```

The first was the comparison: a browser measures a picture with its border and padding, and the gate compared the content box. The paint was already where the browser has it. The second was the engine: white space that opens a run of text after a picture was dropped, so each run sat one space too far left.

### Found by looking, not by the gate

The gate compares boxes, and a box can be right while the paint inside it is not. Putting the reader's pixels beside the browser's ([Cerberus hybrid](side/cerberus-hybrid.png), [MJML two columns](side/mjml-two-column.png), [bulletproof button](side/bulletproof-button.png): browser left, reader right) showed two-line bold headings in the MJML page with their lines 14 px apart where the browser has 18. The box was 36 px tall in both.

Slint takes a line height as a factor of the face's natural height, and the engine kept the natural height of a family per "bold or not". Arial at weight 900 is Arial Black, a taller face. Once any message had used it, every bold Arial run after it was given Arial Black's factor:

```
a_heavier_face_seen_first_does_not_lend_its_metrics_to_bold_text
bold line-height factor alone 0.870, after a black run 0.709
```

The metrics are now kept per family, exact weight and slant.

### Pictures that arrive later

Nothing may be fetched before the picture policy has decided, so a picture nobody has seen has no known size. What can be known is used:

1. A picture with a declared width and height reserves that room, as before.
2. A picture inside the message (`data:`) says its size in its first bytes. It reserves its room before it is decoded.
3. The size of every picture decoded in this session is remembered by source. A message opened again reserves the room of its pictures from the first frame. A first open of a `height=""` picture still grows when the picture arrives: its height is not knowable without loading it.
4. A picture that failed keeps a small place with its alternative text.

The reader now evaluates the picture policy from the store while it reads the message, and shows the banner in the same turn as the text. The worker still decides again before any request, and is the only one that loads. A banner the worker later withdraws is the remaining case in which the page can move.

### What stayed

- No source is loaded by the layout. `every_source_is_a_leaf_the_picture_policy_decides_about` checks that `<img>`, `background`, CSS `url()` and body backgrounds become leaves for the policy, that plain `http` sources and Outlook's VML are not carried over, and that a page lays out with every picture absent.
- Hostile nesting falls back to rich text before any recursion: 97 nested elements, 20,000 nested blocks and 5,000 nested tables return at the parser (`hostile_nesting_falls_back_without_deep_recursion`). The deepest accepted tree lays out on a test thread's stack.
- A 503 KB newsletter, the largest reader copy accepted, is sanitized to 100 KB and laid out into 802 items in 38 ms in an optimized build (`the_largest_newsletter_the_reader_takes_lays_out_quickly`). A message over 512 KB is not laid out and never was: it shows its rich text.
- Colours on authored surfaces are identical in the light and the dark theme (`colours_are_the_same_in_both_themes_wherever_the_author_painted`).

## Fifth review of `055ab6d`

Test commit `37481a8` ran the new reproductions and the previous round through the sanitized reader. The baseline reported `17 passed; 26 failed`. The release build produced zero Rust warnings. An initial full suite run missed the unrelated unread-count cancellation deadline (256.35ms against 250ms). The unchanged suite passed all 963 tests with `RUST_TEST_THREADS=4` and `cargo test --release --locked -j 4 -- --include-ignored`. The two checks in item 18 already passed after moving them to the final row model. The remaining results below show the failing assertions and verified values. Colors use RGBA hexadecimal. For the new corpus compare the baseline (in this folder's history), [updated captures](after/) and [offline browser references](browser/). See [template provenance and licenses](README.md#responsive-corpus).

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

The baseline reported `0 passed; 18 failed`. After the fixes all 103 focused tests pass. The release build produced zero Rust warnings. The full release suite passed all 936 tests, including ignored tests. The previous sixteen PNGs are byte-identical to their baseline captures. Compare fixture 17 before (in this folder's history) with [fixture 17 after](after/17-surfaces.png).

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

See the nested frames before (in this folder's history) and [after](after/16-frames.png). Measurements below use the Windows software renderer.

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
