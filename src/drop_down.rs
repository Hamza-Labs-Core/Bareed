//! Typing a letter in a drop-down (`ui/dropdown.slint`).
use crate::search::normalize;
use slint::Model;

/// The next of `choices` after `from` that starts with `typed`, going round at
/// the end, so that the same letter goes through all that start with it.
/// `from` itself comes last; it is -1 when no choice is made.
fn jump(choices: &[String], from: i32, typed: &str) -> Option<usize> {
    // Keys like the arrows come as characters too, but not as letters.
    if typed.is_empty() || !typed.chars().all(char::is_alphanumeric) {
        return None;
    }
    let start = usize::try_from(from + 1).unwrap_or(0);
    // Without the invisible marks that keep names and numbers in order.
    let plain = |s: &str| normalize(s.trim_start_matches(|c: char| !c.is_alphanumeric()));
    let find = |letter: &str| {
        (0..choices.len())
            .map(|i| (start + i) % choices.len())
            .find(|&i| plain(&choices[i]).starts_with(letter))
    };
    // Font names are Latin also for someone with an Arabic keyboard.
    find(&normalize(typed)).or_else(|| find(&crate::keyboard_layout::normalize_shortcut_key(typed)))
}

/// Needed once for every window that has drop-downs.
pub fn install(keys: &crate::DropDownKeys) {
    keys.on_jump(|choices, from, typed| {
        let choices: Vec<String> = choices.iter().map(Into::into).collect();
        jump(&choices, from, &typed).map_or(-1, |i| i as i32)
    });
}

/// Closes the open lists and menus of a window. The keyboard goes back to where
/// it was before they opened.
pub fn close_lists(window: &slint::Window) {
    // Neither Window nor PopupWindow of the pinned Slint 1.19 can be asked for
    // this from outside. Keep the version-specific call here until there is a
    // public one.
    slint::private_unstable_api::re_exports::WindowInner::from_pub(window).close_all_popups();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(choices: &[&str]) -> Vec<String> {
        choices.iter().map(|c| (*c).to_owned()).collect()
    }

    #[test]
    fn a_letter_goes_through_the_choices_that_start_with_it() {
        let fonts = list(&["Default", "Alexandria", "Arial", "Georgia", "Tahoma"]);
        assert_eq!(jump(&fonts, 0, "a"), Some(1));
        assert_eq!(jump(&fonts, 1, "A"), Some(2));
        assert_eq!(jump(&fonts, 2, "a"), Some(1), "round at the end");
        assert_eq!(jump(&fonts, 3, "g"), Some(3), "the only one");
        assert_eq!(jump(&fonts, -1, "d"), Some(0), "no choice made yet");
        assert_eq!(jump(&fonts, 0, "z"), None);
        assert_eq!(jump(&list(&["10", "12", "20"]), 0, "2"), Some(2));
    }

    #[test]
    fn arabic_letters_match_with_or_without_hamza_and_hidden_marks() {
        let when = list(&["أي وقت", "اليوم", "\u{2067}آخر 7 أيام\u{2069}", "هذا العام"]);
        assert_eq!(jump(&when, 0, "ا"), Some(1));
        assert_eq!(jump(&when, 1, "ا"), Some(2));
        assert_eq!(jump(&when, 2, "أ"), Some(0));
        assert_eq!(jump(&when, 0, "ه"), Some(3));
        // The key of "g" on an Arabic keyboard.
        assert_eq!(jump(&list(&["Arial", "Georgia"]), 0, "ل"), Some(1));
    }

    #[test]
    fn other_keys_and_an_empty_list_find_nothing() {
        let list = list(&["Today", "- none"]);
        for key in ["", " ", "\u{f700}", "\t", "\u{1b}", "-"] {
            assert_eq!(jump(&list, 0, key), None, "{key:?}");
        }
        assert_eq!(jump(&[], -1, "a"), None);
    }
}
