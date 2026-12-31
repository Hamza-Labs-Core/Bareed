//! Keyboard shortcuts like Outlook's: the Windows set, and on macOS the
//! Mac Outlook keys where they differ (Slint reports ⌘ as `control` there).
//!
//! `command` is the whole dispatch table: a pure function from a key press
//! and what the window shows to the command it runs, the same names the
//! toolbar buttons send (`Workspace::command`), plus a few the window or
//! `Workspace::shortcut` handles: list movement, search focus and help.
use slint::platform::Key;

/// A key press: the event's text (a character, or one of Slint's `Key`
/// codes) and its modifiers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Press<'a> {
    pub text: &'a str,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}
/// What the window shows when the key is pressed.
#[derive(Clone, Copy, Debug, Default)]
pub struct Context<'a> {
    pub mode: &'a str,
    /// The open dialog's name; empty when none is open.
    pub form: &'a str,
    /// A text field outside a dialog (the search box) has the focus.
    pub typing: bool,
    /// The search box holds a query.
    pub searching: bool,
    /// Several list rows are picked, or their check boxes are on.
    pub selecting: bool,
    /// The shortcuts list is open.
    pub help: bool,
    pub mac: bool,
}
/// The compose dialog's name; its last action sends.
pub const COMPOSE: &str = "New message";

fn is(text: &str, key: Key) -> bool {
    text.chars().eq(std::iter::once(char::from(key)))
}
/// Views with a list of rows to move through.
fn has_list(mode: &str) -> bool {
    !matches!(mode, "Calendar" | "Settings")
}

/// Formatting and editing shortcuts active inside the compose body editor.
/// Maps both Latin letters and Windows Arabic 101 physical-key equivalents so
/// Ctrl+B/I/U/K/L/E/R/Z/Y/S work regardless of active keyboard layout.
pub fn compose_command(p: Press, _mac: bool) -> Option<&'static str> {
    if p.alt && !p.ctrl && !p.shift {
        let k = arabic_key_to_latin(p.text);
        if k == "s" {
            return Some("Send");
        }
        return None;
    }
    if !p.ctrl || p.alt {
        return None;
    }
    if is(p.text, Key::Return) && !p.shift {
        return Some("Send");
    }
    if p.text == " " && !p.shift {
        return Some("Clear");
    }
    let k = arabic_key_to_latin(p.text);
    match (k.as_str(), p.shift) {
        ("b", false) => Some("Bold"),
        ("i", false) => Some("Italic"),
        ("u", false) => Some("Underline"),
        ("k", false) => Some("Link"),
        ("l", true) => Some("Bullets"),
        ("o", true) => Some("Numbers"),
        ("]", false) | (">", true) | (".", true) => Some("Grow font"),
        ("[", false) | ("<", true) | (",", true) => Some("Shrink font"),
        ("l", false) => Some("Align left"),
        ("e", false) => Some("Align center"),
        ("r", false) => Some("Align right"),
        ("j", false) => Some("Justify"),
        ("z", false) => Some("Editor undo"),
        ("y", false) | ("z", true) => Some("Editor redo"),
        ("s", false) => Some("Save draft"),
        ("v", true) => Some("Paste plain"),
        _ => None,
    }
}

/// Maps Windows Arabic 101 key glyphs to their Latin physical key equivalent
/// for Ctrl/Alt compose shortcuts.
pub(crate) fn arabic_key_to_latin(text: &str) -> String {
    match text {
        "لا" | "لآ" => "b".into(),
        "ه" | "÷" => "i".into(),
        "ع" | "‘" => "u".into(),
        "ن" | "،" => "k".into(),
        "م" | "/" => "l".into(),
        "ث" | "ُ" => "e".into(),
        "ق" | "ٌ" => "r".into(),
        "ت" | "ـ" => "j".into(),
        "خ" | "×" => "o".into(),
        "ئ" | "~" => "z".into(),
        "غ" | "إ" => "y".into(),
        "س" | "ٍ" => "s".into(),
        "ر" | "{" => "v".into(),
        "ج" => "[".into(),
        "د" => "]".into(),
        other => other.to_lowercase(),
    }
}

pub fn command(p: Press, c: &Context) -> Option<&'static str> {
    let plain = !p.ctrl && !p.alt;
    let escape = is(p.text, Key::Escape) && plain && !p.shift;
    if c.help {
        return (escape || (is(p.text, Key::F1) && plain)).then_some("Close help");
    }
    // A dialog takes only its own keys: close it, and send from compose.
    if !c.form.is_empty() {
        if escape {
            return Some("Cancel");
        }
        let enter = is(p.text, Key::Return) && p.ctrl && !p.alt && !p.shift;
        return (enter && c.form == COMPOSE).then_some("Send");
    }
    // A selection goes before the search it was made in.
    if escape && c.selecting && !c.typing && c.mode == "Mail" {
        return Some("Clear selection");
    }
    if escape && (c.typing || c.searching) {
        return Some("Clear search");
    }
    // F6 / Shift+F6 (and Ctrl+F6 / Ctrl+Shift+F6) cycle panes even while focus
    // is inside the search box, matching Outlook.
    if is(p.text, Key::F6) && !p.alt {
        return Some(if p.shift { "Previous pane" } else { "Next pane" });
    }
    if c.mode == "Mail" && p.ctrl && !p.alt && (c.typing || c.searching) {
        match (arabic_key_to_latin(p.text).as_str(), p.shift) {
            ("s", false) if c.searching => return Some("Save search"),
            ("s", true) => return Some("Next search scope"),
            _ => {}
        }
    }
    // Typing in the search box keeps every other key for the text.
    if c.typing {
        return None;
    }
    let mail = c.mode == "Mail";
    let calendar = c.mode == "Calendar";
    let only_mail = |name| mail.then_some(name);
    if plain {
        let t = p.text;
        let norm = crate::keyboard_layout::normalize_shortcut_key(t);
        let shiftless = !p.shift;
        return match () {
            _ if is(t, Key::F1) || norm == "?" => Some("Help"),
            _ if is(t, Key::F3) && shiftless => Some("Search"),
            _ if (is(t, Key::F5) || is(t, Key::F9)) && shiftless => Some("Refresh"),
            _ if mail && p.shift && is(t, Key::Delete) => Some("Delete permanently"),
            _ if mail && shiftless && (is(t, Key::LeftArrow) || is(t, Key::RightArrow)) => {
                Some(if is(t, Key::LeftArrow) == crate::i18n::is_rtl() {
                    "Expand conversation"
                } else {
                    "Collapse conversation"
                })
            }
            _ if is(t, Key::Insert) && shiftless => only_mail("Toggle star"),
            _ if (is(t, Key::Delete) || (c.mac && is(t, Key::Backspace))) && shiftless => delete(c.mode),
            // Outlook for Windows archives with Backspace.
            _ if is(t, Key::Backspace) && shiftless => only_mail("Archive"),
            _ if calendar && shiftless && is(t, Key::F2) => Some("Edit"),
            _ if calendar && p.shift && is(t, Key::UpArrow) => Some("Previous event"),
            _ if calendar && p.shift && is(t, Key::DownArrow) => Some("Next event"),
            _ if calendar && shiftless && is(t, Key::LeftArrow) => {
                Some(if crate::i18n::is_rtl() { "Next day" } else { "Previous day" })
            }
            _ if calendar && shiftless && is(t, Key::RightArrow) => {
                Some(if crate::i18n::is_rtl() { "Previous day" } else { "Next day" })
            }
            _ if calendar && shiftless && is(t, Key::UpArrow) => Some("Previous week"),
            _ if calendar && shiftless && is(t, Key::DownArrow) => Some("Next week"),
            _ if calendar && shiftless && is(t, Key::PageUp) => Some("Previous period"),
            _ if calendar && shiftless && is(t, Key::PageDown) => Some("Next period"),
            _ if calendar && shiftless && (is(t, Key::Home) || norm == "t") => Some("Today"),
            _ if calendar && shiftless && norm == "1" => Some("Calendar day"),
            _ if calendar && shiftless && norm == "2" => Some("Calendar work week"),
            _ if calendar && shiftless && norm == "3" => Some("Calendar week"),
            _ if calendar && shiftless && norm == "4" => Some("Calendar month"),
            _ if calendar && shiftless && norm == "5" => Some("Calendar agenda"),
            _ if mail && p.shift && is(t, Key::UpArrow) => Some("Extend selection up"),
            _ if mail && p.shift && is(t, Key::DownArrow) => Some("Extend selection down"),
            _ if !has_list(c.mode) || !shiftless => None,
            _ if is(t, Key::UpArrow) => Some("Previous item"),
            _ if is(t, Key::DownArrow) => Some("Next item"),
            _ if is(t, Key::Home) => Some("First item"),
            _ if is(t, Key::End) => Some("Last item"),
            _ if is(t, Key::PageUp) => Some("Page up"),
            _ if is(t, Key::PageDown) => Some("Page down"),
            _ if is(t, Key::Return) => Some("Open item"),
            _ => None,
        };
    }
    if !p.ctrl {
        return None;
    }
    // Shift may turn a letter upper case; caps lock may too, without shift.
    // Arabic keyboard letters/digits map back to their physical QWERTY key.
    let letter = crate::keyboard_layout::normalize_shortcut_key(p.text);
    // Shifted Arabic 101 keys that produce punctuation rather than letters.
    let letter = match (p.shift, p.text) {
        (true, "÷") => "i".to_owned(),
        (true, "×") => "o".to_owned(),
        (true, ">") => "m".to_owned(),
        (true, "}") => "c".to_owned(),
        _ => letter,
    };
    let (s, a) = (p.shift, p.alt);
    if calendar && a && !s {
        // Outlook's Ctrl+Alt+1..5 calendar views (Ctrl+1..4 stays section switching).
        match letter.as_str() {
            "1" => return Some("Calendar day"),
            "2" => return Some("Calendar work week"),
            "3" => return Some("Calendar week"),
            "4" => return Some("Calendar month"),
            "5" => return Some("Calendar agenda"),
            _ => {}
        }
    }
    if c.mac {
        // Mac Outlook: ⌘J forwards, ⌘T / ⇧⌘T mark read / unread, ⇧⌘M moves,
        // ⇧⌘E archives, ⌥⌘F searches, ⌘K syncs, ⌘⌫ deletes.
        match (letter.as_str(), s, a) {
            ("j", false, false) => return only_mail("Forward"),
            ("t", false, false) => return only_mail("Mark read"),
            ("t", true, false) => return only_mail("Mark unread"),
            ("m", true, false) => return only_mail("Move"),
            ("e", true, false) => return only_mail("Archive"),
            ("f", false, true) => return Some("Search"),
            ("k", false, false) => return Some("Refresh"),
            ("f", _, _) | ("q", _, _) | ("u", _, _) => return None,
            _ if is(p.text, Key::Backspace) && !s && !a => return delete(c.mode),
            _ => {}
        }
    }
    if a {
        if !s && letter == "j" {
            return only_mail("Junk");
        }
        return None;
    }
    if mail && !s {
        if is(p.text, Key::Delete) {
            return Some("Ignore conversation");
        }
        if is(p.text, Key::UpArrow) {
            return Some("Move selection cursor up");
        }
        if is(p.text, Key::DownArrow) {
            return Some("Move selection cursor down");
        }
        if p.text == " " {
            return Some("Toggle row selection");
        }
    }
    if matches!(c.mode, "Mail" | "Drafts") {
        match (letter.as_str(), s) {
            ("+" | "=", _) => return Some("Zoom in"),
            ("-" | "_", _) => return Some("Zoom out"),
            ("0", false) => return Some("Reset zoom"),
            _ => {}
        }
    }
    match (letter.as_str(), s) {
        ("a", false) => only_mail("Select all"),
        ("n", false) => Some(new_item(c.mode)),
        ("r", false) => only_mail("Reply"),
        ("r", true) => only_mail("Reply all"),
        ("f", false) => only_mail("Forward"),
        ("e", false) => Some("Search"),
        ("p", _) if matches!(c.mode, "Mail" | "Drafts" | "Calendar") => Some("Print"),
        ("q", false) => only_mail("Mark read"),
        ("u", false) => only_mail("Mark unread"),
        ("i", true) => Some("Inbox"),
        ("o", true) => Some("Outbox"),
        ("m", true) => Some("Compose"),
        ("a", true) => Some("New event"),
        ("c", true) => Some("New contact"),
        ("k", true) => Some("New task"),
        ("b", true) => Some("Switch account"),
        ("6", false) => Some("Folders"),
        ("y", false) => Some("Go to folder"),
        ("y", true) => only_mail("Copy to"),
        (".", false) => only_mail("Next item"),
        (",", false) => only_mail("Previous item"),
        ("v", true) => only_mail("Move"),
        ("g", true) => only_mail("Toggle star"),
        ("z", false) => only_mail("Undo"),
        ("1", false) => Some("Mail"),
        ("2", false) => Some("Calendar"),
        ("3", false) => Some("People"),
        ("4", false) => Some("Tasks"),
        _ => None,
    }
}
// The presets add familiar single-key mail bindings to the common commands.
// Keep labels with the bindings so F1 always describes the active preset.
fn aliases(scheme: i32) -> &'static [(&'static str, &'static str)] {
    match scheme {
        1 => &[
            ("n", "Compose"),
            ("r", "Reply"),
            ("a", "Reply all"),
            ("f", "Forward"),
            ("e", "Archive"),
            ("/", "Search"),
        ],
        2 => &[
            ("c", "Compose"),
            ("r", "Reply"),
            ("a", "Reply all"),
            ("f", "Forward"),
            ("e", "Archive"),
            ("j", "Next item"),
            ("k", "Previous item"),
            ("s", "Toggle star"),
            ("/", "Search"),
        ],
        3 => &[
            ("m", "Compose"),
            ("r", "Reply"),
            ("a", "Reply all"),
            ("f", "Forward"),
            ("k", "Mark read"),
            ("u", "Mark unread"),
            ("/", "Search"),
        ],
        _ => &[],
    }
}

/// Like [`command`], suppressing list-level `Undo` (`Ctrl+Z`) whenever the
/// reading pane or a popup menu is active instead of the mail list.
pub fn for_scheme(scheme: i32, p: Press, c: &Context, reading_or_menu: bool) -> Option<&'static str> {
    if c.mode == "Mail"
        && !c.help
        && !c.typing
        && c.form.is_empty()
        && !p.ctrl
        && !p.shift
        && !p.alt
        && !reading_or_menu
    {
        let letter = crate::keyboard_layout::normalize_shortcut_key(p.text);
        if let Some((_, cmd)) = aliases(scheme).iter().find(|(k, _)| *k == letter) {
            return Some(*cmd);
        }
    }
    let cmd = command(p, c)?;
    if cmd == "Undo" && reading_or_menu {
        return None;
    }
    Some(cmd)
}
/// The keys that move through the hours of the calendar's day and week views.
pub fn in_grid(p: &Press, c: &Context) -> Option<&'static str> {
    if c.mode != "Calendar" || c.help || c.typing || !c.form.is_empty() || p.ctrl || p.alt || p.shift {
        return None;
    }
    let t = p.text;
    if is(t, Key::UpArrow) {
        Some("Slot up")
    } else if is(t, Key::DownArrow) {
        Some("Slot down")
    } else if is(t, Key::Return) {
        Some("Slot open")
    } else if is(t, Key::Escape) && !c.searching {
        Some("Slot hide")
    } else if is(t, Key::LeftArrow) || is(t, Key::RightArrow) {
        Some(if is(t, Key::LeftArrow) == crate::i18n::is_rtl() {
            "Slot next day"
        } else {
            "Slot previous day"
        })
    } else {
        None
    }
}
/// Whether `command` may run from the keyboard while a draft beside the list
/// has it. The commands that act on the list or its messages may not: whoever
/// writes does not look at what they would delete, move, flag or open.
pub fn fits_a_draft(command: &str) -> bool {
    matches!(
        command,
        "Help" | "Close help" | "Search" | "Refresh" | "Zoom in" | "Zoom out" | "Reset zoom" | "Print"
            | "Cancel" | "Send" | "Compose" | "New" | "New event" | "Reply" | "Reply all" | "Forward"
            | "Mail" | "Calendar" | "People" | "Tasks" | "Next pane" | "Previous pane"
    )
}
/// Ctrl+N makes a new item of the kind shown, like Outlook.
fn new_item(mode: &str) -> &'static str {
    match mode {
        "Calendar" => "New event",
        "People" | "Tasks" | "Rules" => "New",
        _ => "Compose",
    }
}
fn delete(mode: &str) -> Option<&'static str> {
    match mode {
        "Mail" => Some("Trash"),
        "Drafts" | "Calendar" | "People" | "Tasks" | "Rules" => Some("Delete"),
        _ => None,
    }
}

/// Rows a Page Up or Page Down moves.
pub const PAGE_STEP: usize = 8;
/// The row a list movement lands on, from the picked row (if any) in a list
/// of `len` rows; None for an empty list or a command that is not movement.
pub fn step(current: Option<usize>, len: usize, command: &str) -> Option<usize> {
    let last = len.checked_sub(1)?;
    Some(match (command, current) {
        ("First item", _) => 0,
        ("Last item", _) => last,
        ("Next item" | "Previous item" | "Page down" | "Page up", None) => 0,
        ("Next item", Some(i)) => (i + 1).min(last),
        ("Previous item", Some(i)) => i.saturating_sub(1).min(last),
        ("Page down", Some(i)) => (i + PAGE_STEP).min(last),
        ("Page up", Some(i)) => i.saturating_sub(PAGE_STEP).min(last),
        _ => return None,
    })
}

/// The shortcuts list shown from Settings or with F1 / "?": keys and what they do.
pub fn scheme_help(mac: bool, scheme: i32) -> Vec<(String, &'static str)> {
    let mut rows: Vec<_> = aliases(scheme)
        .iter()
        .map(|&(key, action)| (key.to_uppercase(), crate::i18n::tr(action)))
        .collect();
    rows.extend(help(mac));
    rows
}

pub fn help(mac: bool) -> Vec<(String, &'static str)> {
    use crate::i18n::tr;
    let k = |s: &str| if mac { s.replace("Ctrl+", "⌘").replace("Shift+", "⇧").replace("Alt+", "⌥") } else { s.to_owned() };
    let mut rows: Vec<(String, &'static str)> = vec![
        (k("Ctrl+N"), tr("New message (new event, contact or task in those views)")),
        (k("Ctrl+Shift+I"), tr("Inbox")),
        (k("Ctrl+Shift+O"), tr("Outbox")),
        (k("Ctrl+6"), tr("Folders")),
        (k("Ctrl+Y"), tr("Go to folder")),
        (k("Ctrl+Shift+Y"), tr("Copy to")),
        (k("Ctrl+Alt+J"), tr("Junk")),
        (k("Ctrl+Delete"), tr("Ignore conversation")),
        (k("Shift+Delete"), tr("Delete permanently")),
        (k("Ctrl+Shift+A"), tr("New event")),
        (k("Ctrl+Shift+C"), tr("New contact")),
        (k("Ctrl+Shift+K"), tr("New task")),
        // The Mac's own order of these signs, as the switcher shows them.
        (if mac { "⇧⌘B".into() } else { "Ctrl+Shift+B".into() }, tr("Switch account")),
        (k("Ctrl+."), tr("Next item")),
        (k("Ctrl+,"), tr("Previous item")),
        ((if crate::i18n::is_rtl() { "←" } else { "→" }).into(), tr("Expand conversation")),
        ((if crate::i18n::is_rtl() { "→" } else { "←" }).into(), tr("Collapse conversation")),
        (k("Ctrl+R"), tr("Reply")),
        (k("Ctrl+Shift+R"), tr("Reply all")),
        (k(if mac { "Ctrl+J" } else { "Ctrl+F" }), tr("Forward")),
        (k(if mac { "Ctrl+T" } else { "Ctrl+Q" }), tr("Mark as read")),
        (k(if mac { "Ctrl+Shift+T" } else { "Ctrl+U" }), tr("Mark as unread")),
        (if mac { "Delete or ⌘⌫".into() } else { "Delete".into() }, tr("Delete (moves mail to Deleted Items)")),
        (k(if mac { "Ctrl+Shift+M" } else { "Ctrl+Shift+V" }), tr("Move to folder")),
        (if mac { k("Ctrl+Shift+G") } else { "Insert or Ctrl+Shift+G".into() }, tr("Flag or unflag")),
        (k("Ctrl+A"), tr("Select all messages in the list")),
        (k("Shift+↑ ↓"), tr("Select more or fewer messages")),
        (k("Ctrl+↑ ↓, Ctrl+Space"), tr("Go to a message and select it with the others")),
        (k("Ctrl++ / Ctrl+- / Ctrl+0"), tr("Zoom reading pane in, out, or reset")),
        (k("Ctrl+Enter"), tr("Send (in a new message)")),
        (k("Ctrl+S"), tr("Save draft (in compose)")),
        (k("Ctrl+B / I / U"), tr("Bold, italic, underline (in compose)")),
        (k("Ctrl+K"), tr("Insert link (in compose)")),
        (k("Ctrl+Shift+L"), tr("Bulleted list (in compose)")),
        (k("Ctrl+[ / ]"), tr("Decrease or increase font size (in compose)")),
        (k("Ctrl+L / E / R"), tr("Align left, center, right (in compose)")),
        (k("Ctrl+Space"), tr("Clear formatting (in compose)")),
        ("Esc".into(), tr("Close the dialog, clear the selection, or leave search")),
        ("F6 / Shift+F6".into(), tr("Switch between panes")),
        ("↑ ↓ Home End PgUp PgDn".into(), tr("Move through the list")),
        ("Enter".into(), tr("Open the row; expands a conversation")),
        (k("Ctrl+1  2  3  4"), tr("Mail, Calendar, People, Tasks")),
        (k("Shift+↑ / Shift+↓, F2"), tr("Calendar: select an event on the chosen day, then edit it")),
        (
            "\u{2066}← → ↑ ↓ Enter Delete Esc\u{2069}".into(),
            tr("Calendar hours: move by half an hour or a day, open or add an event, delete it, or leave"),
        ),
        (k("1..5 or Ctrl+Alt+1..5"), tr("Calendar views: Day, Work week, Week, Month, Agenda")),
        if crate::i18n::is_rtl() {
            ("→ ← ↑ ↓ PgUp PgDn T".into(), tr("Calendar: → previous day, ← next day, ↑ ↓ week, PgUp/PgDn period, T Today"))
        } else {
            ("← → ↑ ↓ PgUp PgDn T".into(), tr("Calendar: move day, week, period, or jump to Today"))
        },
        (k("Ctrl+Z"), tr("Undo the last action")),
        (k("Ctrl+P"), tr("Print")),
        (if mac { k("Ctrl+E or Ctrl+Alt+F") } else { "Ctrl+E or F3".into() }, tr("Search")),
        (k("Ctrl+S"), tr("Save search")),
        (k("Ctrl+Shift+S"), tr("Next search scope")),
        (if mac { k("Ctrl+K") } else { "F5 or F9".into() }, tr("Sync now")),
        (if mac { "?".into() } else { "F1 or ?".into() }, tr("This list")),
    ];
    if !mac {
        rows.insert(1, (k("Ctrl+Shift+M"), tr("New message")));
    }
    // Outlook for Windows archives with Backspace; on a Mac it deletes, so ⇧⌘E archives.
    if mac {
        rows.insert(7, (k("Ctrl+Shift+E"), tr("Archive the message")));
    } else {
        rows.insert(7, ("Backspace".into(), tr("Archive the message")));
        rows.push(("\u{2066}F10 \u{2192} 1 / 2 / 3\u{2069}".into(), tr("Home, View or Help tab")));
    }
    rows.push((
        tr("Search terms").into(),
        tr("from: to: cc: bcc: participants: subject: body: filename: category: has:attachment is:unread is:read is:flagged before:YYYY-MM-DD after:YYYY-MM-DD received:YYYY-MM-DD size:>5mb AND OR NOT \"exact words\""),
    ));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(k: Key) -> String {
        char::from(k).to_string()
    }
    fn press(text: &str, ctrl: bool, shift: bool) -> Press<'_> {
        Press { text, ctrl, shift, alt: false }
    }
    #[test]
    fn presets_only_add_single_keys_while_the_mail_list_has_focus() {
        for scheme in 1..4 {
            for &(text, expected) in aliases(scheme) {
                let p = press(text, false, false);
                assert_eq!(for_scheme(scheme, p, &mail(), false), Some(expected));
                assert_eq!(for_scheme(scheme, p, &mail(), true), None);
                assert_eq!(for_scheme(scheme, p, &Context { typing: true, ..mail() }, false), None);
                assert_eq!(
                    for_scheme(
                        scheme,
                        p,
                        &Context {
                            form: COMPOSE,
                            ..mail()
                        },
                        false
                    ),
                    None
                );
            }
        }
    }

    #[test]
    fn navigation_and_filing_respect_focus_in_every_scheme() {
        let delete = key(Key::Delete);
        for scheme in 0..4 {
            for (p, expected) in [
                (press(&delete, false, true), "Delete permanently"),
                (press(&delete, true, false), "Ignore conversation"),
                (
                    Press {
                        alt: true,
                        ..press("j", true, false)
                    },
                    "Junk",
                ),
                (press("y", true, true), "Copy to"),
                (press("غ", true, false), "Go to folder"),
                (press("٦", true, false), "Folders"),
                (press("خ", true, true), "Outbox"),
                (press("×", true, true), "Outbox"),
                (press("÷", true, true), "Inbox"),
                (press("ز", true, false), "Next item"),
                (press("و", true, false), "Previous item"),
            ] {
                assert_eq!(for_scheme(scheme, p, &mail(), false), Some(expected));
                for c in [
                    Context { typing: true, ..mail() },
                    Context {
                        form: COMPOSE,
                        ..mail()
                    },
                ] {
                    assert_eq!(for_scheme(scheme, p, &c, false), None);
                }
            }
            for mode in ["Mail", "Drafts", "Calendar", "People", "Tasks", "Rules", "Settings"] {
                for (text, cmd) in [
                    ("M", "Compose"),
                    ("A", "New event"),
                    ("C", "New contact"),
                    ("K", "New task"),
                ] {
                    assert_eq!(
                        for_scheme(scheme, press(text, true, true), &Context { mode, ..mail() }, false),
                        Some(cmd)
                    );
                }
            }
        }
    }

    fn mail() -> Context<'static> {
        Context { mode: "Mail", ..Default::default() }
    }

    #[test]
    fn search_keys_respect_focus_dialogs_and_arabic_layouts() {
        let active = Context {
            typing: true,
            searching: true,
            ..mail()
        };
        for key in ["s", "س", "ٍ"] {
            assert_eq!(command(press(key, true, false), &active), Some("Save search"));
            assert_eq!(command(press(key, true, true), &active), Some("Next search scope"));
            assert_eq!(
                command(
                    press(key, true, false),
                    &Context {
                        form: COMPOSE,
                        ..active
                    }
                ),
                None
            );
            assert_eq!(
                command(
                    press(key, true, true),
                    &Context {
                        mode: "People",
                        ..active
                    }
                ),
                None
            );
            assert_eq!(
                command(
                    press(key, true, false),
                    &Context {
                        searching: false,
                        ..active
                    }
                ),
                None
            );
        }
    }

    #[test]
    fn no_command_for_the_list_fits_a_draft() {
        for mode in ["Mail", "Drafts", "Calendar", "People", "Tasks", "Rules"] {
            for mac in [false, true] {
                let c = Context { mode, mac, ..Default::default() };
                if mac {
                    assert!(command(press("m", true, true), &c).is_none_or(|name| !fits_a_draft(name)));
                }
                let list = [Key::Backspace, Key::Delete, Key::Insert, Key::PageUp, Key::PageDown, Key::UpArrow, Key::Return];
                for k in list.map(key) {
                    let command = command(press(&k, false, false), &c);
                    assert!(command.is_none_or(|name| !fits_a_draft(name)), "{mode} {mac} {command:?}");
                }
                for (text, shift) in [("q", false), ("u", false), ("t", false), ("t", true), ("v", true), ("g", true), ("e", true), ("a", false), ("z", false)] {
                    let command = command(press(text, true, shift), &c);
                    assert!(command.is_none_or(|name| !fits_a_draft(name)), "{mode} {mac} Ctrl+{text} {command:?}");
                }
            }
        }
        assert!(fits_a_draft("Help") && fits_a_draft("Reply") && fits_a_draft("Search"));
    }
    #[test]
    fn inbox_shortcut_works_in_both_layouts() {
        for key in ["I", "\u{647}"] {
            assert_eq!(
                command(press(key, true, true), &mail()),
                Some("Inbox")
            );
        }
    }
    #[test]
    fn the_windows_table_matches_outlook() {
        let c = mail();
        let table: &[(&str, bool, bool, Option<&str>)] = &[
            ("n", true, false, Some("Compose")),
            ("r", true, false, Some("Reply")),
            ("R", true, true, Some("Reply all")),
            ("f", true, false, Some("Forward")),
            ("F", true, false, Some("Forward")), // caps lock
            ("e", true, false, Some("Search")),
            ("p", true, false, Some("Print")),
            ("P", true, true, Some("Print")),
            ("q", true, false, Some("Mark read")),
            ("u", true, false, Some("Mark unread")),
            ("V", true, true, Some("Move")),
            ("v", true, false, None), // Ctrl+V pastes
            ("G", true, true, Some("Toggle star")),
            ("z", true, false, Some("Undo")),
            ("1", true, false, Some("Mail")),
            ("2", true, false, Some("Calendar")),
            ("3", true, false, Some("People")),
            ("4", true, false, Some("Tasks")),
            ("5", true, false, None),
            ("r", false, false, None), // a plain letter does nothing
        ];
        for &(text, ctrl, shift, want) in table {
            assert_eq!(command(press(text, ctrl, shift), &c), want, "{text} ctrl={ctrl} shift={shift}");
        }
        let keys: &[(Key, Option<&str>)] = &[
            (Key::Delete, Some("Trash")),
            (Key::Insert, Some("Toggle star")),
            (Key::F1, Some("Help")),
            (Key::F3, Some("Search")),
            (Key::F5, Some("Refresh")),
            (Key::F9, Some("Refresh")),
            (Key::UpArrow, Some("Previous item")),
            (Key::DownArrow, Some("Next item")),
            (Key::Home, Some("First item")),
            (Key::End, Some("Last item")),
            (Key::PageUp, Some("Page up")),
            (Key::PageDown, Some("Page down")),
            (Key::Return, Some("Open item")),
            (Key::Escape, None),
            (Key::Backspace, Some("Archive")),
        ];
        for (k, want) in keys {
            assert_eq!(command(press(&key(*k), false, false), &c), *want, "{k:?}");
        }
        assert_eq!(command(press("?", false, true), &c), Some("Help"));
        // Alt combinations belong to the system and the menus.
        assert_eq!(command(Press { text: "r", ctrl: true, shift: false, alt: true }, &c), None);
    }

    #[test]
    fn each_view_gets_its_own_new_and_delete_and_mail_keys_stay_in_mail() {
        let del = key(Key::Delete);
        for (mode, new, delete) in [
            ("Calendar", Some("New event"), Some("Delete")),
            ("People", Some("New"), Some("Delete")),
            ("Tasks", Some("New"), Some("Delete")),
            ("Rules", Some("New"), Some("Delete")),
            ("Drafts", Some("Compose"), Some("Delete")),
            ("Settings", Some("Compose"), None),
            ("Accounts", Some("Compose"), None),
        ] {
            let c = Context { mode, ..Default::default() };
            assert_eq!(command(press("n", true, false), &c), new, "{mode}");
            assert_eq!(command(press(&del, false, false), &c), delete, "{mode}");
            for mail_only in ["r", "f", "q", "u"] {
                assert_eq!(command(press(mail_only, true, false), &c), None, "{mode} {mail_only}");
            }
            assert_eq!(command(press(&key(Key::Insert), false, false), &c), None);
            assert_eq!(command(press("2", true, false), &c), Some("Calendar"));
        }
        // Calendar moves dates with arrows / PageUp / PageDown and switches views with 1..5 or Ctrl+Alt+1..5.
        let c = Context { mode: "Calendar", ..Default::default() };
        assert_eq!(command(press(&key(Key::F2), false, false), &c), Some("Edit"));
        assert_eq!(command(press(&key(Key::DownArrow), false, true), &c), Some("Next event"));
        assert_eq!(command(press(&key(Key::UpArrow), false, true), &c), Some("Previous event"));
        assert_eq!(command(press(&key(Key::LeftArrow), false, false), &c), Some("Previous day"));
        assert_eq!(command(press(&key(Key::RightArrow), false, false), &c), Some("Next day"));
        assert_eq!(command(press(&key(Key::UpArrow), false, false), &c), Some("Previous week"));
        assert_eq!(command(press(&key(Key::DownArrow), false, false), &c), Some("Next week"));
        assert_eq!(command(press(&key(Key::PageUp), false, false), &c), Some("Previous period"));
        assert_eq!(command(press(&key(Key::PageDown), false, false), &c), Some("Next period"));
        assert_eq!(command(press("t", false, false), &c), Some("Today"));
        assert_eq!(command(press("1", false, false), &c), Some("Calendar day"));
        assert_eq!(command(press("2", false, false), &c), Some("Calendar work week"));
        assert_eq!(command(press("3", false, false), &c), Some("Calendar week"));
        assert_eq!(command(press("4", false, false), &c), Some("Calendar month"));
        assert_eq!(command(press("5", false, false), &c), Some("Calendar agenda"));
        assert_eq!(command(Press { text: "3", ctrl: true, shift: false, alt: true }, &c), Some("Calendar week"));
        assert_eq!(command(Press { text: "5", ctrl: true, shift: false, alt: true }, &c), Some("Calendar agenda"));
        assert_eq!(command(press(&key(Key::Return), false, false), &c), None);
        // No list to move through in Settings.
        let s = Context { mode: "Settings", ..Default::default() };
        assert_eq!(command(press(&key(Key::DownArrow), false, false), &s), None);
        assert_eq!(command(press(&key(Key::Return), false, false), &s), None);
    }

    #[test]
    fn typing_in_a_text_field_suppresses_all_but_leaving_it() {
        let c = Context { typing: true, ..mail() };
        for text in ["r", "f", "n", "q", "1", "e"] {
            assert_eq!(command(press(text, true, false), &c), None, "Ctrl+{text}");
            assert_eq!(command(press(text, false, false), &c), None, "{text}");
        }
        for k in [Key::Delete, Key::Insert, Key::UpArrow, Key::Home, Key::End, Key::Return, Key::F5, Key::F1, Key::Backspace] {
            assert_eq!(command(press(&key(k), false, false), &c), None, "{k:?}");
        }
        assert_eq!(command(press(&key(Key::Escape), false, false), &c), Some("Clear search"));
        // Out of the box, Escape still leaves a search that is shown.
        let c = Context { searching: true, ..mail() };
        assert_eq!(command(press(&key(Key::Escape), false, false), &c), Some("Clear search"));
        assert_eq!(command(press(&key(Key::Escape), false, false), &mail()), None);
    }

    #[test]
    fn a_dialog_takes_only_escape_and_compose_takes_ctrl_enter() {
        let enter = key(Key::Return);
        let compose = Context { form: COMPOSE, typing: true, ..mail() };
        assert_eq!(command(press(&enter, true, false), &compose), Some("Send"));
        assert_eq!(command(press(&enter, false, false), &compose), None, "a plain Enter is a new line");
        assert_eq!(command(press(&key(Key::Escape), false, false), &compose), Some("Cancel"));
        for text in ["r", "n", "1", "e", "q"] {
            assert_eq!(command(press(text, true, false), &compose), None);
        }
        assert_eq!(command(press(&key(Key::Delete), false, false), &compose), None);
        assert_eq!(command(press(&key(Key::F5), false, false), &compose), None);
        let other = Context { form: "Move", ..mail() };
        assert_eq!(command(press(&enter, true, false), &other), None, "only compose sends");
        assert_eq!(command(press(&key(Key::Escape), false, false), &other), Some("Cancel"));
        // Ctrl+Enter does nothing outside a dialog.
        assert_eq!(command(press(&enter, true, false), &mail()), None);
        // The shortcuts list closes with Escape and blocks the rest.
        let help = Context { help: true, ..mail() };
        assert_eq!(command(press(&key(Key::Escape), false, false), &help), Some("Close help"));
        assert_eq!(command(press("r", true, false), &help), None);
    }

    #[test]
    fn macos_uses_command_and_mac_outlook_keys() {
        let c = Context { mac: true, ..mail() };
        let alt = |text| Press { text, ctrl: true, shift: false, alt: true };
        assert_eq!(command(press("j", true, false), &c), Some("Forward"));
        assert_eq!(command(press("f", true, false), &c), None, "⌘F is not forward on a Mac");
        assert_eq!(command(alt("f"), &c), Some("Search"));
        assert_eq!(command(press("t", true, false), &c), Some("Mark read"));
        assert_eq!(command(press("T", true, true), &c), Some("Mark unread"));
        assert_eq!(command(press("q", true, false), &c), None, "⌘Q quits");
        assert_eq!(command(press("M", true, true), &c), Some("Move"));
        assert_eq!(command(press("k", true, false), &c), Some("Refresh"));
        assert_eq!(command(press("r", true, false), &c), Some("Reply"));
        assert_eq!(command(press("n", true, false), &c), Some("Compose"));
        assert_eq!(command(press(&key(Key::Backspace), true, false), &c), Some("Trash"));
        assert_eq!(command(press(&key(Key::Backspace), false, false), &c), Some("Trash"));
        assert_eq!(command(press("1", true, false), &c), Some("Mail"));
        let help = help(true);
        assert!(help.iter().any(|(k, _)| k == "⌘J") && !help.iter().any(|(k, _)| k.contains("Ctrl")));

        // In Calendar mode, Ctrl+Alt+1..5 switches calendar views, while other
        // Ctrl+Alt combinations (including macOS ⌘⌥F search) still fall through.
        let cal_mac = Context { mode: "Calendar", mac: true, ..Default::default() };
        assert_eq!(command(alt("f"), &cal_mac), Some("Search"), "⌘⌥F searches in Calendar");
        assert_eq!(command(alt("1"), &cal_mac), Some("Calendar day"));
        assert_eq!(command(alt("2"), &cal_mac), Some("Calendar work week"));
        assert_eq!(command(alt("3"), &cal_mac), Some("Calendar week"));
        assert_eq!(command(alt("4"), &cal_mac), Some("Calendar month"));
        assert_eq!(command(alt("5"), &cal_mac), Some("Calendar agenda"));
        assert_eq!(command(alt("z"), &cal_mac), None);
    }

    #[test]
    fn list_movement_stays_in_the_list() {
        assert_eq!(step(None, 0, "Next item"), None);
        assert_eq!(step(None, 5, "Next item"), Some(0));
        assert_eq!(step(Some(2), 5, "Next item"), Some(3));
        assert_eq!(step(Some(4), 5, "Next item"), Some(4));
        assert_eq!(step(Some(0), 5, "Previous item"), Some(0));
        assert_eq!(step(Some(3), 5, "Previous item"), Some(2));
        assert_eq!(step(Some(3), 5, "First item"), Some(0));
        assert_eq!(step(Some(1), 5, "Last item"), Some(4));
        assert_eq!(step(Some(1), 30, "Page down"), Some(1 + PAGE_STEP));
        assert_eq!(step(Some(28), 30, "Page down"), Some(29));
        assert_eq!(step(Some(3), 30, "Page up"), Some(0));
        assert_eq!(step(Some(9), 5, "Previous item"), Some(4), "a stale pick is brought back in");
        assert_eq!(step(Some(1), 5, "Open item"), None);
    }

    #[test]
    fn arabic_keyboard_layout_shortcuts_and_zoom_work() {
        let c = mail();
        let table: &[(&str, bool, bool, Option<&str>)] = &[
            ("ى", true, false, Some("Compose")),       // Ctrl+N
            ("ق", true, false, Some("Reply")),         // Ctrl+R
            ("ق", true, true, Some("Reply all")),      // Ctrl+Shift+R
            ("ٌ", true, true, Some("Reply all")),      // Ctrl+Shift+R (shifted diacritic)
            ("ب", true, false, Some("Forward")),       // Ctrl+F
            ("ث", true, false, Some("Search")),        // Ctrl+E
            ("ح", true, false, Some("Print")),         // Ctrl+P
            ("ض", true, false, Some("Mark read")),     // Ctrl+Q
            ("ع", true, false, Some("Mark unread")),   // Ctrl+U
            ("ر", true, true, Some("Move")),           // Ctrl+Shift+V
            ("ل", true, true, Some("Toggle star")),    // Ctrl+Shift+G
            ("لأ", true, true, Some("Toggle star")),   // Ctrl+Shift+G (shifted ligature)
            ("ئ", true, false, Some("Undo")),          // Ctrl+Z
            ("ش", true, false, Some("Select all")),    // Ctrl+A
            ("١", true, false, Some("Mail")),          // Ctrl+1
            ("٢", true, false, Some("Calendar")),      // Ctrl+2
            ("٣", true, false, Some("People")),        // Ctrl+3
            ("٤", true, false, Some("Tasks")),         // Ctrl+4
            ("؟", false, false, Some("Help")),         // ?
            ("؟", false, true, Some("Help")),          // Shift+?
            ("+", true, false, Some("Zoom in")),
            ("=", true, false, Some("Zoom in")),
            ("-", true, false, Some("Zoom out")),
            ("0", true, false, Some("Reset zoom")),
            ("٠", true, false, Some("Reset zoom")),    // Arabic-Indic 0
        ];
        for &(text, ctrl, shift, want) in table {
            assert_eq!(command(press(text, ctrl, shift), &c), want, "{text} ctrl={ctrl} shift={shift}");
        }
        // Calendar keys work on an Arabic keyboard too.
        let cal = Context { mode: "Calendar", ..Default::default() };
        assert_eq!(command(press("ف", false, false), &cal), Some("Today"));
        assert_eq!(command(press("٢", false, false), &cal), Some("Calendar work week"));
        // Typing in a text field never steals Ctrl+Z or Ctrl+A (Latin or Arabic).
        let typing = Context { typing: true, ..mail() };
        for text in ["z", "ئ", "a", "ش"] {
            assert_eq!(command(press(text, true, false), &typing), None, "typing Ctrl+{text}");
        }
        // Dialogs never steal Ctrl+Z or Ctrl+A.
        let compose = Context { form: COMPOSE, typing: true, ..mail() };
        for text in ["z", "ئ", "a", "ش"] {
            assert_eq!(command(press(text, true, false), &compose), None, "dialog Ctrl+{text}");
        }
        // macOS archive shortcut works on both Latin and Arabic keyboards.
        let mac = Context { mac: true, ..mail() };
        assert_eq!(command(press("E", true, true), &mac), Some("Archive"));
        assert_eq!(command(press("ث", true, true), &mac), Some("Archive"));
    }

    #[test]
    fn compose_formatting_keys_cover_outlook_and_arabic_keyboard() {
        let cases: &[(&str, bool, bool, bool, Option<&str>)] = &[
            ("b", true, false, false, Some("Bold")),
            ("B", true, false, false, Some("Bold")),
            ("لا", true, false, false, Some("Bold")),
            ("i", true, false, false, Some("Italic")),
            ("ه", true, false, false, Some("Italic")),
            ("u", true, false, false, Some("Underline")),
            ("ع", true, false, false, Some("Underline")),
            ("k", true, false, false, Some("Link")),
            ("L", true, true, false, Some("Bullets")),
            ("O", true, true, false, Some("Numbers")),
            ("]", true, false, false, Some("Grow font")),
            ("[", true, false, false, Some("Shrink font")),
            (">", true, true, false, Some("Grow font")),
            ("<", true, true, false, Some("Shrink font")),
            (" ", true, false, false, Some("Clear")),
            ("l", true, false, false, Some("Align left")),
            ("e", true, false, false, Some("Align center")),
            ("r", true, false, false, Some("Align right")),
            ("j", true, false, false, Some("Justify")),
            ("z", true, false, false, Some("Editor undo")),
            ("y", true, false, false, Some("Editor redo")),
            ("Z", true, true, false, Some("Editor redo")),
            ("s", true, false, false, Some("Save draft")),
            ("s", false, false, true, Some("Send")),
            ("V", true, true, false, Some("Paste plain")),
            ("b", false, false, false, None),
        ];
        for &(text, ctrl, shift, alt, want) in cases {
            assert_eq!(
                compose_command(Press { text, ctrl, shift, alt }, false),
                want,
                "{text} ctrl={ctrl} shift={shift} alt={alt}"
            );
        }
        assert_eq!(
            compose_command(Press { text: &key(Key::Return), ctrl: true, shift: false, alt: false }, false),
            Some("Send")
        );
    }

    #[test]
    fn f6_cycles_panes_even_while_typing_and_is_documented_in_help() {
        let f6 = key(Key::F6);
        let mail = Context {
            mode: "Mail",
            form: "",
            typing: false,
            searching: false,
            selecting: false,
            help: false,
            mac: false,
        };
        let typing = Context { typing: true, ..mail };
        assert_eq!(
            command(Press { text: &f6, ctrl: false, shift: false, alt: false }, &mail),
            Some("Next pane")
        );
        assert_eq!(
            command(Press { text: &f6, ctrl: false, shift: true, alt: false }, &mail),
            Some("Previous pane")
        );
        assert_eq!(
            command(Press { text: &f6, ctrl: true, shift: false, alt: false }, &typing),
            Some("Next pane")
        );
        assert_eq!(
            command(Press { text: &f6, ctrl: true, shift: true, alt: false }, &typing),
            Some("Previous pane")
        );
        assert!(fits_a_draft("Next pane"));
        assert!(fits_a_draft("Previous pane"));
        assert!(help(false).iter().any(|(k, _)| k.contains("F6")));
    }

    #[test]
    fn ctrl_shift_b_opens_the_account_switcher_in_every_view_and_layout() {
        // Shift turns the letter upper case; the Arabic 101 key of B types a ligature.
        for text in ["b", "B", "لا", "لآ"] {
            for mode in [
                "Mail", "Drafts", "Calendar", "People", "Tasks", "Rules", "Accounts", "Settings",
            ] {
                for mac in [false, true] {
                    let c = Context {
                        mode,
                        mac,
                        ..Default::default()
                    };
                    assert_eq!(
                        command(press(text, true, true), &c),
                        Some("Switch account"),
                        "{text} {mode} {mac}"
                    );
                    let alt = Press {
                        alt: true,
                        ..press(text, true, true)
                    };
                    assert_eq!(command(alt, &c), None, "{text} {mode} {mac}");
                }
            }
            assert_eq!(command(press(text, true, false), &mail()), None, "{text}");
            assert_eq!(command(press(text, false, true), &mail()), None, "{text}");
        }
        // A found list is still a list.
        let searching = Context {
            searching: true,
            ..mail()
        };
        assert_eq!(
            command(press("B", true, true), &searching),
            Some("Switch account")
        );
    }

    #[test]
    fn the_account_switcher_leaves_typing_dialogs_and_drafts_alone() {
        for c in [
            Context {
                typing: true,
                ..mail()
            },
            Context {
                typing: true,
                searching: true,
                ..mail()
            },
            Context {
                form: "New folder",
                ..mail()
            },
            Context {
                form: COMPOSE,
                ..mail()
            },
            Context {
                help: true,
                ..mail()
            },
        ] {
            for text in ["b", "B", "لا", "لآ"] {
                assert_eq!(command(press(text, true, true), &c), None, "{text} {c:?}");
            }
        }
        assert!(!fits_a_draft("Switch account"));
        // In a draft, B stays Bold.
        assert_eq!(
            compose_command(press("b", true, false), false),
            Some("Bold")
        );
        assert_eq!(compose_command(press("B", true, true), false), None);
    }

    #[test]
    fn help_names_the_account_switcher_once() {
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            for (mac, keys) in [(false, "Ctrl+Shift+B"), (true, "⇧⌘B")] {
                let rows = help(mac);
                let name = crate::i18n::tr("Switch account");
                let found: Vec<_> = rows
                    .iter()
                    .filter(|r| r.1 == name)
                    .map(|r| r.0.as_str())
                    .collect();
                assert_eq!(found, [keys], "{lang:?}");
            }
        }
    }
}
