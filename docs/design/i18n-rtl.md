# Multilingual Content, Arabic Localization, and RTL UI for Bareed

Design document · Audit of `origin/main` (`0cb66c2`) · Slint `1.19.1`

## 1. Goals & Scope

Bareed is a single-binary Rust + Slint (`1.19.1`) Outlook replacement. This design defines full multilingual content support (Arabic, Hebrew, Persian, Urdu, CJK, emoji, and mixed-direction text) and first-class Arabic localization with full Right-to-Left (RTL) UI mirroring.

- **Phase 1 (implemented on this branch):**
  - Every user-visible string in Slint (`@tr(...)`) and Rust (`i18n::tr*`) translatable through one shared `.po` catalog compiled into the binary.
  - Complete, natural Modern Standard Arabic (MSA) translation matching Outlook's Arabic UI terminology.
  - Full RTL layout mirroring of the desktop shell, panes, lists, dialogs, popovers, calendar views, and directional glyphs/icons when the UI language is RTL.
  - Correct text shaping, bidi layout, per-paragraph directionality, and bidi isolation for multilingual content across mail reading, list rows, compose, print, notifications, and calendar.
  - Vendored open-licensed Arabic font (`Noto Sans Arabic`, SIL OFL 1.1) registered in `fontique` so Arabic/Persian/Urdu render crisply on every OS including minimal Linux installs.
  - Arabic-aware search normalization (tashkeel/diacritics, tatweel, alef/ya/ta-marbuta/Persian variants, Arabic-Indic and Extended Arabic-Indic digits) in both query parsing and RocksDB search indexing.
  - Localized dates, month names, weekday names, and relative times.
  - OS language detection by default, plus `--lang <code|system>` / `BAREED_LANG` override (no Settings layout shift in Phase 1).
- **Phase 2 (follow-up, pending decisions in §10):**
  - In-app Language preference control in Settings (placed so existing Settings coordinates never move).
  - Locale-specific first day of week / work week overrides (e.g., Sunday–Thursday work week) and optional secondary Hijri (Umm al-Qura) date display in calendar cells.
  - Additional RTL/LTR locales (Hebrew, Persian, Urdu, French, German, Spanish, etc.) by dropping one `.po` file per locale.

---

## 2. Current State Audit

An audit of `origin/main` (`0cb66c2`) identified the following gaps:

| Area | Current state in Bareed | Gap |
| --- | --- | --- |
| **Slint compilation** | `src/main.rs` embeds `src/ui/desktop.slint` via `slint::slint!`. `slint-macros-1.19.1` does not enable `i-slint-compiler/bundle-translations`. | Cannot bundle `.po` translations with `slint::slint!`; must switch to `slint-build` in `build.rs` + `slint::include_modules!()`. |
| **UI strings** | ~160 user-visible strings hardcoded in English inside `src/ui/desktop.slint`; ~300+ strings hardcoded across `src/workspace.rs`, `src/main.rs`, `src/calendar.rs`, `src/print.rs`, `src/reminders.rs`, `src/shortcuts.rs`, `src/categories.rs`, `src/search.rs`, `src/attachments.rs`, `src/compose.rs`, `src/update.rs`, `src/tray.rs`, `src/unix.rs`. | Zero translation layer; English literals are also conflated with internal command IDs (`root.cmd(action)`, `root.mode == "Mail"`, `root.search-scope == "This folder"`). |
| **Layout & alignment** | All `HorizontalLayout` containers flow LTR; `Label` / `Text` / `LineEdit` / `TextEdit` / `StyledText` default to left alignment; selection bars (`x: 0`), padding (`padding-left` vs `padding-right`), calendar columns (`x: col * cw`), reminder toast (`x: parent.width - self.width - 16px`), and categorize popover (`x: 612px`) assume LTR. | No RTL mirroring anywhere. |
| **Fonts** | No bundled fonts; relies exclusively on OS system fonts via `fontique` (`SystemUi`, `SansSerif`). | Windows/macOS ship Arabic fonts, but minimal Linux / CI (`ubuntu-24.04`) can lack Arabic glyphs or fall back inconsistently. |
| **HTML sanitization & compose** | `src/provider/mime.rs::clean` (`ammonia`) strips `dir` and `<bdi>` (`generic_attributes` empty). `src/compose.rs::Editor::html` outputs raw inline HTML with no `dir="auto"` container. | Incoming RTL HTML mail loses explicit direction hints; outgoing Arabic mail has no `dir="auto"` for external clients. |
| **Reading pane bidi** | `BodyBlock` renders `StyledText` or `Text` with default left alignment across the entire body. | Arabic paragraphs inside an English UI (or mixed Arabic/English emails) flush left instead of right. |
| **Search & indexing** | `src/store.rs::tokens` and `matches` call `.to_lowercase()` only; `src/search.rs` accepts ASCII digits only for dates and folds with `.to_lowercase()`. | Searching `احمد` misses `أحمد` or `أَحْمَد`; searching `مدرسه` misses `مدرسة`; searching `على` misses `علي`; Arabic-Indic digits `٢٠٢٦` fail to match `2026`. |
| **Dates & calendar** | `chrono` `.format("%B %Y")`, `.format("%A, %B %-d, %Y")`, hardcoded `["Mon","Tue",...]`, `["M","T","W",...]`, `["Jan","Feb",...]`, Monday-first ISO weeks. | English-only month/weekday names and headers. |
| **Print HTML** | `src/print.rs` hardcodes `<html lang="en">`, physical `text-align: left`, `border-left`, `padding-left`, English headers (`From:`, `Sent:`, `Attachments:`), and no `dir="auto"` on content. | Printed Arabic mail and Arabic UI printouts render LTR with English labels. |
| **Settings test constraint** | `src/tests.rs` (native Windows UI test) clicks fixed coordinates `(25, bottom - 24)` for Settings and `(272, 362)` for `Settings → Appearance → Dark`. | Adding or shifting controls above `Appearance → Dark` in English breaks the native test. |

---

## 3. Verified Slint 1.19.1 Capabilities

Inspected directly in the pinned `1.19.1` crate sources (`slint-1.19.1`, `i-slint-core-1.19.1`, `i-slint-compiler-1.19.1`, `i-slint-renderer-software-1.19.1`, `i-slint-common-1.19.1`):

1. **Bundled `@tr()` translations:**
   - `slint-build = "=1.19.1"` (which enables `bundle-translations` by default) supports `CompilerConfiguration::new().with_edition((1, 19)).with_bundled_translations("assets/translations").with_default_translation_context(DefaultTranslationContext::None)`.
   - `TranslationsBuilder::load_translations` reads `assets/translations/<lang>/LC_MESSAGES/bareed-desktop.po` (matching `CARGO_PKG_NAME`) at compile time and embeds static lookup tables in the generated Rust module (`_SLINT_BUNDLED_TRANSLATIONS`). Language `""` is always index 0 (original English strings).
   - `slint::select_bundled_translation(lang)` switches the active language at runtime (must be called after creating the `Desktop` component, or again on any re-instantiation; `""` restores English).
   - `i-slint-compiler/translations.rs::plural_rule_parser` supports full ternary, logical (`&&`, `||`), comparison, and modulo (`%`) expressions — including Arabic's 6-form CLDR/gettext plural rule:
     `nplurals=6; plural=n==0 ? 0 : n==1 ? 1 : n==2 ? 2 : n%100>=3 && n%100<=10 ? 3 : n%100>=11 && n%100<=99 ? 4 : 5;`
   - Setting `DefaultTranslationContext::None` omits component-name `msgctxt` prefixes, allowing a **single `.po` catalog per language** to serve both Slint `@tr(...)` and Rust `i18n::tr(...)`.

2. **Text shaping & complex scripts in `renderer-software`:**
   - Bareed enables `slint` features `std` + `renderer-software`. In `i-slint-renderer-software-1.19.1`, `std` enables `systemfonts`, which enables `i-slint-core/shared-parley`, `i-slint-core/shared-swash`, and `i-slint-common/shared-fontique`.
   - Parley (`0.9`) performs full OpenType shaping (Arabic contextual joining, Lam-Alef ligatures, tashkeel mark attachment, Persian/Urdu forms, Hebrew, CJK, and color emoji via `VectorGlyphPixels::Color`).

3. **Bidi in `Text`, `StyledText`, `TextInput`, `LineEdit`, `TextEdit`:**
   - Parley runs the Unicode Bidirectional Algorithm (UAX #9) per `\n`-delimited paragraph inside `sharedparley/shaping.rs`. Visual glyph reordering for mixed RTL/LTR runs works automatically.
   - **Critical Slint 1.19.1 limitation verified in `i-slint-core-1.19.1/textlayout/sharedparley/layout.rs:75-83`:**
     ```rust
     TextHorizontalAlignment::Start | TextHorizontalAlignment::Left => parley::Alignment::Left,
     TextHorizontalAlignment::End   | TextHorizontalAlignment::Right => parley::Alignment::Right,
     ```
     `TextHorizontalAlignment::Start` does **not** auto-flip to right for RTL paragraphs, and all paragraphs in a single `Text` or `StyledText` element share one `horizontal-alignment` property.
   - All five text elements (`Text`, `StyledText`, `TextInput`, `LineEdit`, `TextEdit`) expose `in property <TextHorizontalAlignment> horizontal-alignment`.
   - **Consequence for Bareed:** Every UI text widget must explicitly bind `horizontal-alignment: root.rtl ? right : left` (via shared helper/global `Colors.rtl` or `I18n.rtl`), and multi-paragraph content (`BodyBlock` in reading pane / preview) must carry a per-block `rtl: bool` flag so RTL and LTR paragraphs align independently.

4. **Layout mirroring:**
   - Slint 1.19.1 has **no** global `Window` layout-direction flag that automatically mirrors `HorizontalLayout`.
   - However, Slint 1.19.1 ships **two stable native primitives** verified in `builtin_elements.rs`:
     1. **`FlexboxLayout`** (backed by Taffy): supports runtime-dynamic `flex-direction: root.rtl ? row-reverse : row;` with `flex-wrap: no-wrap;`. Important default difference: `HorizontalLayout` defaults `alignment: stretch`, whereas `FlexboxLayout` defaults `alignment: start` and `flex-wrap: wrap`. Any single-row `FlexboxLayout` replacing a stretching `HorizontalLayout` must explicitly specify `flex-wrap: no-wrap; alignment: stretch;`. `FlexboxLayout` reverses both static children and `for`-generated children (tabs, toolbars, category chips, calendar column headers) in a single two-line property change without reordering child declarations.
     2. **`HorizontalLayout` cell `layout-order: int`**: controls visual order while preserving keyboard focus order, useful where exact `HorizontalLayout` sizing semantics must stay untouched.

5. **Font registration:**
   - `slint` feature `unstable-fontique-012` (already pinned to `=1.19.1`, alongside existing `unstable-winit-030`) exposes `slint::fontique_012::shared_collection()`.
   - Calling `collection.register_fonts(...)` + `collection.append_fallbacks(FallbackKey::new(Script::Arabic, None), ...)` + `collection.append_generic_families(...)` before window creation makes our bundled Arabic font available to every `Text`, `StyledText`, `TextInput`, `LineEdit`, `TextEdit`, and headless test renderer on Windows, macOS, and Linux.

---

## 4. Translation Architecture (Single Source of Truth)

### 4.1 One `.po` file for Slint + Rust

```text
assets/translations/
  ar/
    LC_MESSAGES/
      bareed-desktop.po  # Single source of truth for Slint @tr() AND Rust i18n::tr()
```

- **`build.rs`:**
  1. Compiles `src/ui/desktop.slint` via `slint-build` with `.with_edition((1, 19))`, `.with_bundled_translations("assets/translations")`, `.with_default_translation_context(DefaultTranslationContext::None)`.
  2. Parses the same `assets/translations/<lang>/LC_MESSAGES/bareed-desktop.po` file (emitting `cargo:rerun-if-changed`) and generates `$OUT_DIR/i18n_catalog.rs` containing static lookup functions for Rust-side translations (`lookup_ar(msgid)` and `lookup_ar_plural(msgid, plural_index)`).
- **`src/i18n.rs`:**
  - `Lang` enum (`En`, `Ar`, extensible without breaking callers), `current_lang()`, `set_lang(Lang)`, `is_rtl()`.
  - `tr(msgid: &'static str) -> &'static str` — returns English verbatim when `Lang::En` (zero allocation, byte-identical output), or the compiled Arabic string when `Lang::Ar`.
  - `tr1(msgid, a)`, `tr2(msgid, a, b)`, `tr_fmt(msgid, &[&dyn Display])` — formats `{}` / `{0}` / `{1}` placeholders (allowing translators to reorder arguments naturally in Arabic).
  - `tr_n(singular, plural, n)` — selects the exact plural form using the language's CLDR/gettext plural rule (6 forms for Arabic: 0, 1, 2, 3–10, 11–99, 100+).
  - `apply_to_ui(ui: &Desktop)` — calls `slint::select_bundled_translation(lang.slint_code())` (`""` for English, `"ar"` for Arabic) and sets `ui.set_rtl(lang.is_rtl())`.
- **Internal IDs vs Display Labels (critical architectural rule):**
  - Currently `desktop.slint` passes visible labels back into Rust commands (e.g., `root.cmd("Reply")`, `root.mode == "Mail"`, `root.search-scope == "This folder"`, `root.submit(action)`).
  - We **decouple internal IDs from displayed labels**:
    - `Nav` keeps an internal `id` (or uses index) alongside translated `name`; `root.mode` stays canonical English (`"Mail"`, `"Calendar"`, `"People"`, `"Tasks"`, `"Rules"`, `"Accounts"`, `"Settings"`), while displayed headings and rail tooltips are translated.
    - Toolbar `tools` and `form-actions` become `struct ToolItem { id: string, label: string }` (or translate on display while dispatching canonical `id` to `root.cmd(id)` / `root.submit(id)`). Keeping canonical command IDs avoids breaking shortcuts, tests, and concurrent `t3/icon-toolbars` work!
    - `ComboBox` choices for search scope and date filter map cleanly between localized labels and canonical filter tokens.
    - Built-in folder roles (`inbox`, `starred`, `sent`, `drafts`, `archive`, `trash`, `junk`, `snoozed`) display localized names (`البريد الوارد`, `المميزة بنجمة`, `العناصر المرسلة`, `المسودات`, `الأرشيف`, `العناصر المحذوفة`, `البريد العشوائي`, `المؤجلة`) while preserving provider/store folder IDs untouched; custom user folders display their exact name with bidi isolation.

### 4.2 Translation Style (Natural Outlook MSA)

Arabic translations follow Microsoft Outlook's established Modern Standard Arabic terminology rather than literal machine translation:

| English | Arabic (Outlook MSA) |
| --- | --- |
| Inbox | البريد الوارد |
| Focused / Other | مركز / أخرى |
| Drafts | المسودات |
| Sent / Sent Items | العناصر المرسلة |
| Deleted Items / Trash | العناصر المحذوفة |
| Junk Email | البريد العشوائي |
| Archive | الأرشيف |
| Starred / Flagged | المميزة بنجمة / بعلامة |
| Compose / New message | رسالة جديدة |
| Reply / Reply all / Forward | رد / رد على الكل / إعادة توجيه |
| Mark read / Mark unread | تعيين كمقروء / تعيين كغير مقروء |
| Categorize | تصنيف |
| Snooze | تأجيل |
| Schedule send | جدولة الإرسال |
| Automatic replies | الردود التلقائية |
| Signature | التوقيع |
| Threads / List | محادثات / قائمة |
| Calendar / People / Tasks / Rules / Accounts / Settings | التقويم / الأشخاص / المهام / القواعد / الحسابات / الإعدادات |
| Day / Work week / Week / Month / Agenda | يوم / أسبوع العمل / أسبوع / شهر / جدول الأعمال |

---

## 5. RTL Layout Mirroring & Merge Safety

### 5.1 Global RTL state in Slint

Expose `in-out property <bool> rtl;` on `Desktop` and mirror it into `global Colors` (or a dedicated `global Dir { in-out property <bool> rtl; out property <TextHorizontalAlignment> start: rtl ? right : left; out property <TextHorizontalAlignment> end: rtl ? left : right; }`). Using `Dir.rtl`, `Dir.start`, and `Dir.end`:

- `Label` defaults to `horizontal-alignment: Dir.start;` (still overridable by `horizontal-alignment: center` or `Dir.end`).
- `Section` title & note inherit `Dir.start`.
- All `LineEdit`, `TextEdit`, and compose `TextInput` bind `horizontal-alignment: Dir.start` (except technical LTR-only fields like `url` `https://`, which stay `left`).

### 5.2 Mirroring Rules by Layout Type

1. **Multi-pane shell (`HorizontalLayout` + `layout-order`) & inner horizontal rows (`FlexboxLayout`):**
   - Outer 4-pane workspace shell and Calendar 3-pane workspace use `HorizontalLayout` with dynamic `layout-order: Dir.rtl ? ... : ...` on each pane. (Slint 1.19.1's `binding_analysis` panics when a conditional `FlexboxLayout` is nested directly inside an outer `FlexboxLayout`; using `HorizontalLayout` + `layout-order` avoids that compiler bug and preserves exact LTR pane coordinates for existing tests including Settings `(272, 362)`.)
   - Inner horizontal flow containers (title bar, toolbars, filter bars, tabs, list rows, chips, attachments, Settings rows, dialog action bars, shortcut help rows, reminder rows) use `FlexboxLayout { flex-direction: Dir.row; flex-wrap: no-wrap; alignment: stretch; }` (with `cross-axis-alignment: center` where vertically centered, matching `HorizontalLayout`).
   - In RTL (`Dir.rtl == true`), `row-reverse` mirrors:
     - **Title bar:** Logo + Bareed + Sync + status move to the right; search box stays centered; window chrome controls (`minimize`, `maximize`, `close`) move to the left with Close at the outermost top-left corner.
     - **Main 4-pane workspace:** Rail → Folders sidebar → Message list → Reading pane mirrors to Reading pane (left) ← Message list ← Folders sidebar ← Rail (rightmost).
     - **Calendar 3-pane workspace:** Mini-month/Calendars (rightmost) ← Main grid (center) ← Day agenda/details (leftmost).
     - **Toolbars, filter bars, tabs, list row headers, chips, attachments, Settings rows, dialog action bars, shortcut help rows, reminder rows:** all mirror naturally.
2. **Explicit `x` / physical-side geometry:**
   - Selected row accent bar: `x: Dir.rtl ? parent.width - self.width : 0px;`.
   - Row indentation (`r.child`): swap `padding-left` / `padding-right` when `Dir.rtl`.
   - Calendar month & mini-month grids: column index becomes `Dir.rtl ? (6 - Math.mod(i, 7)) : Math.mod(i, 7)` (and weekday header strip uses `row-reverse`). Multi-day bars (`cal-bars`) and all-day bars (`cal-allday`) compute `x` from the mirrored right-to-left column span `(total_cols - col - span) * cw`, swap `border-top-left-radius` / `border-top-right-radius`, and place the start-accent bar on the right edge (`x: parent.width - 3px`) when `Dir.rtl`.
   - Day/Work-week/Week time grid: hour gutter moves to the right (`x: Dir.rtl ? parent.width - 54px : 0px;`), `slots` shifts to `x: Dir.rtl ? 0px : 54px;`, day columns mirror `(cols - 1 - ci) * cw`, timed event blocks and "now" dot mirror horizontally.
   - Agenda card accent bar (`x: Dir.rtl ? parent.width - 12px : 8px;`) and padding swap.
   - Categorize popover: anchor near reading pane / calendar edge symmetrically in RTL (`x: Dir.rtl ? ... : ...`).
   - Reminders overlay toast: anchor bottom-left in RTL (`x: Dir.rtl ? 16px : parent.width - self.width - 16px;`).
   - Resize hit-areas: stay physical (East is always right edge, West is always left edge).

### 5.3 Directional Icons & Glyphs

| Icon / Glyph | Mirrors in RTL? | Treatment |
| --- | --- | --- |
| `sent.svg` (paper plane) | **Yes** | Dedicated `icons/sent-rtl.svg` selected when `Dir.rtl` (works identically on software renderer). |
| Navigation chevrons `‹` / `›` (Previous / Next period, month, year) | **Yes** | Swap glyph in RTL (`Dir.rtl ? "›" : "‹"` for Previous, `Dir.rtl ? "‹" : "›"` for Next) so Previous points right and Next points left. |
| Collapsed thread indicator `▸` | **Yes** | `Dir.rtl ? "◂" : "▸"` (expanded `▾` unchanged). |
| *Future `t3/icon-toolbars` icons: Reply, Reply All, Forward, Back, Forward, Undo, Redo, Indent/Outdent* | **Yes** | Add `-rtl.svg` variants (or `mirror-rtl: bool` prop on `Action`) when merging `t3/icon-toolbars`. |
| `compose.svg` (`+`), `mail.svg`, `inbox.svg`, `archive.svg`, `trash.svg`, `starred.svg`, `calendar.svg`, `people.svg`, `settings.svg`, `tasks.svg` (✓), `close.svg`, `minimize.svg`, `maximize.svg`, `attach.svg`, `rules.svg`, `drafts.svg`, `accounts.svg`, `↻`, Bareed logo | **No** | Never mirror checkmarks, `+`, `×`, envelopes, calendars, clock/refresh arrows, or brand logo. |

### 5.4 Merge-Safety With Concurrent `t3/icon-toolbars`

Another builder is converting toolbars to icon buttons with tooltips on `t3/icon-toolbars`:
- Wrap existing `desktop.slint` strings in `@tr(...)` **in place** without restructuring toolbar component trees or renaming `Action` properties.
- Keep `Action` backwards-compatible (`text`, `icon`, `hint`, `primary`, `selected`, `round`, `checkable`, `checked`, `preserve-focus`).
- Use `FlexboxLayout` with minimal diff on toolbar containers so toolbar button diffs on `t3/icon-toolbars` merge cleanly with zero line-ordering conflicts.

---

## 6. Multilingual Content, Bidi & Formatting

1. **Paragraph-level direction detection (`src/bidi.rs`):**
   - Implement UAX #9 rules P2/P3 (`first_strong_dir(text: &str) -> Dir`): scan Unicode scalar values skipping isolate sequences (`FSI`/`LRI`/`RLI`..`PDI`), return `Rtl` if the first strong character has bidi class `R` or `AL` (Arabic, Hebrew, Syriac, Thaana, N'Ko, etc.), `Ltr` if `L`, else `Neutral` (falls back to UI direction).
   - Provide `has_rtl(text: &str) -> bool` and `is_rtl_paragraph(text: &str, fallback_rtl: bool) -> bool`.
2. **Bidi isolation for interpolated UI strings (`src/bidi.rs`):**
   - `isolate_auto(s)` wraps `s` in `\u{2068}` (FSI) + `s` + `\u{2069}` (PDI).
   - `isolate_ltr(s)` wraps `s` in `\u{2066}` (LRI) + `s` + `\u{2069}` (PDI) — used for email addresses (`<user@domain.com>`), URLs, phone numbers, and keyboard shortcuts (`Ctrl+R`) inside RTL contexts.
   - **English byte-identity invariant:** When the UI is LTR (`!is_rtl()`) and all interpolated values contain no RTL characters (`!has_rtl(...)`), formatting helpers omit isolate control characters so existing English tests remain byte-identical. Whenever either the UI is RTL or any embedded value contains RTL characters (e.g., an Arabic sender name `"أحمد <ahmed@example.com>"` displayed in English UI, or an English name `"Alice"` in Arabic UI), isolates are applied automatically.
3. **Reading pane (`BodyBlock` & `src/rich.rs` & `src/pictures.rs`):**
   - Add `rtl: bool` to `BodyBlock`.
   - For both plain-text bodies and rich HTML/markdown bodies, split into `BodyBlock` chunks whenever consecutive paragraphs change base direction (respecting explicit HTML `dir="rtl"` / `dir="ltr"` attributes when present, or `first_strong_dir` when absent/`dir="auto"`).
   - Bind `horizontal-alignment: block.rtl ? right : left` on each `StyledText` / `Text` block.
   - In `src/provider/mime.rs::clean` (`ammonia`): allow `<bdi>` tag and `dir` attribute restricted strictly to `"ltr" | "rtl" | "auto"` (case-insensitive, normalized lowercase) in `attribute_filter`.
4. **Compose (`src/compose.rs`):**
   - Wrap outgoing HTML body in `<div dir="auto">...</div>` (and per-paragraph `<p dir="auto">` / `<div dir="auto">` for blocks when paragraphs are separated) so every external mail client renders Arabic, Hebrew, Persian, Urdu, and mixed-direction emails with correct alignment.
   - Compose `TextInput` aligns according to body direction (falls back to UI direction when empty).
5. **Print (`src/print.rs`):**
   - Emit `<html lang="{lang}" dir="{dir}">` matching the active UI language (`en`/`ltr` or `ar`/`rtl`).
   - Convert `PRINT_CSS` physical rules (`text-align: left`, `border-left`, `padding-left`, `margin-left`) to CSS logical properties (`text-align: start`, `border-inline-start`, `padding-inline-start`, `margin-inline-start`) and include `"Noto Sans Arabic", "Tahoma", "Arial"` in the font fallback list.
   - Add `dir="auto"` on `<h1 class="doc-title">`, header `<td>` values, `.body-content`, `.body-plain`, and calendar event titles/locations.
   - Localize all print chrome strings (`Bareed Print View`, `From:`, `Sent:`, `To:`, `Cc:`, `Bcc:`, `Subject:`, `Attachments:`, `Message X of Y`, calendar headers).
6. **Notifications & Reminders (`src/reminders.rs`, `src/tray.rs`, `src/unix.rs`, `src/main.rs`):**
   - Localize notification titles, relative times, and tray menu items (`Open Bareed`, `Exit` / `Quit Bareed`) via `i18n::tr*`.
   - Apply bidi isolation when composing `"Reminder: {subject}"` and `"{when} · {location}"`.

---

## 7. Fonts & Licensing

- **Problem:** Bareed's `renderer-software` uses `fontique` + `parley` + `swash`. Windows (`Segoe UI`, `Arial`, `Tahoma`) and macOS (`SF Arabic`, `Geeza Pro`) include Arabic fonts, but minimal Linux distributions and headless CI runners may not.
- **Asset:** Vendor **Noto Sans Arabic** variable font (`NotoSansArabic-Variable.ttf`, `wght` 100–900, `wdth` 62.5–100) from Google Fonts / `notofonts/arabic` under the **SIL Open Font License 1.1**:
  - Path: `assets/fonts/NotoSansArabic-Variable.ttf` (~845 KB — single variable TrueType file covering Regular, Medium, SemiBold, and Bold weights used across `desktop.slint`).
  - License: `assets/fonts/OFL.txt` committed alongside the font, and copied as `OFL-NotoSansArabic.txt` into every packaged installer (`windows-x64`, `macos-arm64` `Bareed.app/Contents/Resources/`, `linux-x64`) by `xtask` and verified by `xtask test-setup`.
  - Note: a vendored font is a static asset, not a third-party executable binary; it is embedded via `include_bytes!` inside `src/i18n.rs`.
- **Registration & fallback:**
  - Enable `unstable-fontique-012` on `slint` in `Cargo.toml`.
  - At startup (and via `std::sync::Once` in headless tests), register `NotoSansArabic-Variable.ttf` into `slint::fontique_012::shared_collection()` and append its `FamilyId` to:
    - `FallbackKey::new(Script::Arabic, None)` (guarantees Arabic, Persian, and Urdu glyphs always resolve on every OS even in English UI), and
    - `GenericFamily::SansSerif` / `GenericFamily::SystemUi` (fallback tail after native Latin fonts).
  - On `Desktop` in `desktop.slint`: set `default-font-family: root.rtl ? "Noto Sans Arabic" : "";`. In English mode, `default-font-family` stays `""` (native OS font, zero visual drift); in Arabic mode, Arabic text uses `Noto Sans Arabic` cleanly across all weights and falls back to OS fonts for Latin/CJK/emoji.
  - **Superseded (v0.6.46):** the interface typeface is now **Alexandria** in both languages. `Alexandria-UI.ttf` (since the move to Maktab-Kit it is the kit's `ui/fonts/Alexandria-UI.ttf`; SIL OFL 1.1, vertical metrics widened so Arabic dots and marks are not clipped; see `Alexandria-UI-NOTE.md`) is registered at startup and `Desktop` sets `default-font-family: "Alexandria";`. Noto Sans Arabic stays registered as the Arabic-script fallback. Mail bodies keep their own font handling.

---

## 8. Arabic-Aware Search & Normalization

Implemented in `src/search.rs` (shared by `src/store.rs` indexing & matching, plus query parsing):

1. **Normalization function `search::normalize(text: &str) -> String`:**
   - **Unicode case folding** (preserving existing Latin/Unicode case-insensitivity via `unicode_casefold` / `.to_lowercase()`).
   - **Strip Arabic diacritics (tashkeel) & Qur'anic annotation marks:** `U+0610..=U+061A`, `U+064B..=U+065F`, `U+0670` (superscript alef), `U+06D6..=U+06ED`.
   - **Strip Arabic tatweel / kashida:** `U+0640` (`ـ`), so `مـــرحبا` matches `مرحبا`.
   - **Fold Arabic / Persian / Urdu letter variants:**
     - Alef forms `أ` (`U+0623`), `إ` (`U+0625`), `آ` (`U+0622`), `ٱ` (`U+0671`) → `ا` (`U+0627`).
     - Alef Maksura `ى` (`U+0649`) & Farsi Yeh `ی` (`U+06CC`) & Yeh Barree `ے` (`U+06D2`) → `ي` (`U+064A`).
     - Ta Marbuta `ة` (`U+0629`) → `ه` (`U+0647`).
     - Waw with hamza `ؤ` (`U+0624`) → `و` (`U+0648`); Yeh with hamza `ئ` (`U+0626`) → `ي` (`U+064A`).
     - Keheh `ک` (`U+06A9`) → Kaf `ك` (`U+0643`).
   - **Normalize digits:**
     - Arabic-Indic `٠..٩` (`U+0660..=U+0669`) → ASCII `0..9`.
     - Extended Arabic-Indic / Persian `۰..۹` (`U+06F0..=U+06F9`) → ASCII `0..9`.
   - **Non-Arabic text:** Latin, CJK, Cyrillic, Hebrew, and emoji pass through with standard lowercasing unchanged (all existing search tests stay green).
2. **Search query parsing (`src/search.rs`):**
   - Normalize digits in `before:` / `after:` dates (so `after:٢٠٢٦-٠١-٠١` parses identically to `after:2026-01-01`) and in calendar year-jump input.
   - Normalize free-text words, `from:`, `to:`, and `subject:` terms with `search::normalize`.
   - Normalize query error messages via `i18n::tr_fmt`.
3. **Store index (`src/store.rs`):**
   - `Store::tokens` hashes 3-char windows of `search::normalize(text)` into a versioned `"search2"` posting namespace (separate from v1 `"search"` postings so mixed ASCII+Arabic messages such as `"Report أحمد"` are never skipped during migration).
   - `Store::unlist_inner` deletes both `"search2"` keys and legacy v1 `"search"` keys, and the background `search-index-v2` migration sweeps any remaining orphaned v1 `"search"` keys before marking `settings/search-index-v2` complete.
   - `Store::matches` compares normalized `title`, `sender`, `address`, and `to` against normalized filter terms; `category:` applies `search::normalize_category` (Unicode case-fold + Arabic normalization) symmetrically to both query and stored category names.

---

## 9. Dates, Numbers & Calendar

- **Month & weekday names (`src/i18n.rs`):**
  - Provide locale-aware helpers `format_month_year`, `format_long_date`, `format_short_date`, `format_weekday_short`, `format_date_time`, `month_short_names()`, `weekday_short_names()`, `weekday_narrow_names()`.
  - English output matches existing `chrono` strings byte-for-byte (`"December 2026"`, `"Mon"`, `"Jan"`, `"Saturday, December 12, 2026"`).
  - Arabic uses standard Gregorian month names (`يناير، فبراير، مارس، أبريل، مايو، يونيو، يوليو، أغسطس، سبتمبر، أكتوبر، نوفمبر، ديسمبر`) and weekday names (`الاثنين، الثلاثاء، الأربعاء، الخميس، الجمعة، السبت، الأحد`).
- **Numerals:** Use Western Arabic digits (`0–9`) for UI dates, times, and counters (standard in Outlook Arabic and modern Arabic desktop software), while accepting Arabic-Indic digits (`٠–٩` / `۰–۹`) in search and year input.
- **First day of week & Hijri calendar:**
  - First day of the week follows the active UI language (`i18n::first_weekday()`): **Sunday–Saturday** week and **Sunday–Thursday** work week in Arabic (`Fri–Sat` weekend); **Monday–Sunday** week and **Monday–Friday** work week in English (`Sat–Sun` weekend). Calendar grid headers, mini-month, range titles, arrow stepping, and print output all follow this consistently.
  - Under RTL, calendar `LeftArrow` / `RightArrow` keys are swapped (`Right` = previous day, `Left` = next day) to match visual direction, and `shortcuts::help()` reflects the RTL arrow mapping.
  - Optional **Umm al-Qura Hijri calendar** (`src/hijri.rs`): pure-Rust KACST/ICU Umm al-Qura month-length table covering 1318–1500 AH (1900–2077 CE), off by default (`settings/hijri`), toggled in Settings → Language, displayed alongside Gregorian day numbers in Month cells and Day/Week column headers.

---

## 10. UI Language Selection (Implemented — Option A)

- **Precedence:** `--lang <en|ar|system>` > `BAREED_LANG` > persisted `settings/language` > OS UI language:
  - Windows: `GetUserDefaultUILanguage()` (primary language ID `0x01` = Arabic) with fallback to `LANG`/`LC_ALL`.
  - macOS: `objc2_foundation::NSLocale::preferredLanguages()` (no subprocess spawn) with fallback to `LANG`/`LC_ALL`.
  - Linux: `LC_ALL` → `LC_MESSAGES` → `LANG`.
- **Settings UI (Option A):** A **Language** section sits at the bottom of Settings (below `Updates`, preserving all existing Settings positions including the native Windows test click targets `(25, bottom-24)` and `(272, 362)`). It provides `Follow system` / `English` / `العربية` (persisted off the UI thread to `settings/language`) with **live switching** (re-applies Slint bundled translations, `Dir.rtl`, shortcut help, category presets, folder/view headers, and calendar week layout without restarting) plus the **Hijri dates (Umm al-Qura)** `Off` / `On` toggle (`settings/hijri`).

---

## 11. Verification & Test Plan

1. **Translation coverage test:**
   - Scans `src/ui/desktop.slint` for every `@tr(...)` call AND `src/**/*.rs` for every `i18n::tr*` call, parses `assets/translations/ar/LC_MESSAGES/bareed-desktop.po`, and asserts:
     - Every key exists in `bareed-desktop.po` with a non-empty Arabic translation (including all 6 plural forms for plural entries).
     - Placeholder parity (`{}`, `{0}`, `{1}`) between `msgid` and `msgstr`.
     - No untranslated user-visible string literals remain in `desktop.slint` (checked via allowlist of technical/icon/command strings).
2. **Headless RTL layout tests (`i-slint-backend-testing`):**
   - Instantiate `Desktop` in English (`rtl = false`) and Arabic (`rtl = true`), verify `slint::select_bundled_translation("ar")` translates UI strings, and assert mirrored geometry (e.g., rail on right edge vs left edge, reading pane on left vs right, window controls on left vs right, calendar columns mirrored, selection bar on right edge).
3. **Bidi tests (`src/bidi.rs`):**
   - First-strong direction detection for Arabic, Hebrew, Persian, Urdu, Latin, CJK, emoji, and neutral-leading strings (`"Re: مرحبا"` -> RTL, `"[Urgent] السلام عليكم"` -> LTR vs stripped prefix).
   - Mixed Arabic/English subjects and `"أحمد <ahmed@example.com>"` formatting with proper FSI/LRI/PDI isolation; English pure-ASCII output byte-identical.
   - Per-paragraph `BodyBlock` splitting for mixed Arabic + English emails and incoming HTML `dir="rtl"` / `dir="ltr"` / `dir="auto"`.
   - Outgoing compose HTML includes `dir="auto"` and `print.rs` outputs `lang="ar" dir="rtl"` + `dir="auto"` on content.
4. **Search normalization tests (`src/search.rs`, `src/search_tests.rs`):**
   - Diacritics/tashkeel (`مَرْحَبًا` matches `مرحبا`), tatweel (`تـقـريـر` matches `تقرير`), alef variants (`أحمد`, `إبراهيم`, `آمن` match `احمد`, `ابراهيم`, `امن`), ya/alef-maksura (`علي`/`على`), ta-marbuta (`مدرسة`/`مدرسه`), Persian `ک`/`ی`, Arabic-Indic & Persian digits (`٢٠٢٦` / `۲۰۲۶` match `2026`), and date filters with Arabic-Indic digits.
5. **Visual verification:**
   - Light-theme screenshots of the main window in **English (LTR)** (`docs/design/i18n-en-light.png`), **Arabic (RTL)** (`docs/design/i18n-ar-rtl-light.png`), and the **Settings Language section** (`docs/design/i18n-settings-language-light.png`) using a disposable `--data-dir` profile.
