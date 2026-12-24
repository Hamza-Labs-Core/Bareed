//! Matching people in a search: a part of a name or address, or one whole
//! address, which is never found inside a longer one.

/// Whether `text` is a complete address, not a part of one or a name.
fn whole(text: &str) -> bool {
    let Some((local, domain)) = text.split_once('@') else { return false };
    let label = |l: &str| !l.is_empty() && !l.contains('@');
    !local.is_empty()
        && domain.contains('.')
        && domain.split('.').all(label)
        && !text.contains(|c: char| c.is_whitespace() || matches!(c, ',' | '<' | '>'))
}

/// Whether the sender has `wanted` in the name or address, or is that
/// address. A name can say anything, so it never counts as an address.
pub fn is_from(wanted: &str, name: &str, address: &str) -> bool {
    if whole(wanted) { address.trim() == wanted } else { name.contains(wanted) || address.contains(wanted) }
}

/// Whether `wanted` is in the recipients, kept as `Name address, Name address`.
pub fn is_among(wanted: &str, recipients: &str) -> bool {
    if !whole(wanted) {
        return recipients.contains(wanted);
    }
    recipients.match_indices(wanted).any(|(at, _)| {
        let (before, after) = (&recipients[..at], &recipients[at + wanted.len()..]);
        (before.is_empty() || before.ends_with(char::is_whitespace)) && (after.is_empty() || after.starts_with(','))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_address_is_not_found_inside_another() {
        assert!(is_from("ann@x.test", "ann", "ann@x.test"));
        assert!(!is_from("ann@x.test", "joann", "joann@x.test"));
        assert!(!is_from("ann@x.test", "ann", "ann@x.test.example"));
        assert!(!is_from("ann@x.test", "ann@x.test", "other@y.test"), "a name is not an address");
        // Parts still find both.
        for part in ["ann", "ann@", "@x.test", "ann@x", "x.test"] {
            assert!(is_from(part, "", "joann@x.test") && is_from(part, "", "ann@x.test"), "{part}");
        }
        let to = "joann joann@x.test, ann lee ann@x.test,  bo@x.test";
        assert!(is_among("ann@x.test", to) && is_among("joann@x.test", to) && is_among("bo@x.test", to));
        assert!(!is_among("lee@x.test", to) && !is_among("ann@x.test", "joann joann@x.test"));
        assert!(!is_among("ann@x.test", "ann@x.test someone@y.test"), "a name is not an address");
        assert!(is_among("ann", "joann joann@x.test"));
    }
}
