//! Outlook-style colour categories: the 25 Microsoft Graph presets
//! (`preset0`..`preset24`), per-account master category records, and
//! validation/matching helpers.
use crate::{store::val, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum length of a category display name (matches Outlook/Exchange).
pub const MAX_NAME_LEN: usize = 255;

/// Shown when a Microsoft account signed in before Bareed asked for `MailboxSettings.ReadWrite`.
pub const NEEDS_CONSENT: &str = "Bareed needs your permission to manage Outlook categories. Reconnect this account (Settings → Add account) and allow it, then try again.";

/// Shown before deleting a category from the master list (matches Outlook).
pub const DELETE_NOTE: &str = "Deleting this category removes it from your master list only. Existing assignments on messages and calendar events remain.";

/// One of Outlook's 25 preset category colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preset {
    pub code: &'static str,
    pub label: &'static str,
    pub rgb: (u8, u8, u8),
}

/// The 25 Microsoft Graph `categoryColor` presets (`preset0`..`preset24`).
pub const PRESETS: [Preset; 25] = [
    Preset { code: "preset0", label: "Red", rgb: (0xd1, 0x34, 0x38) },
    Preset { code: "preset1", label: "Orange", rgb: (0xe8, 0x6f, 0x2c) },
    Preset { code: "preset2", label: "Brown", rgb: (0x9c, 0x6b, 0x3e) },
    Preset { code: "preset3", label: "Yellow", rgb: (0xd9, 0xa4, 0x04) },
    Preset { code: "preset4", label: "Green", rgb: (0x2e, 0x9b, 0x43) },
    Preset { code: "preset5", label: "Teal", rgb: (0x17, 0x9c, 0x9c) },
    Preset { code: "preset6", label: "Olive", rgb: (0x77, 0x99, 0x36) },
    Preset { code: "preset7", label: "Blue", rgb: (0x2f, 0x74, 0xd0) },
    Preset { code: "preset8", label: "Purple", rgb: (0x87, 0x55, 0xc2) },
    Preset { code: "preset9", label: "Cranberry", rgb: (0xc4, 0x45, 0x76) },
    Preset { code: "preset10", label: "Steel", rgb: (0x6e, 0x82, 0x96) },
    Preset { code: "preset11", label: "Dark Steel", rgb: (0x4b, 0x5c, 0x6b) },
    Preset { code: "preset12", label: "Gray", rgb: (0x8a, 0x8a, 0x8a) },
    Preset { code: "preset13", label: "Dark Gray", rgb: (0x5c, 0x5c, 0x5c) },
    Preset { code: "preset14", label: "Black", rgb: (0x2e, 0x2e, 0x33) },
    Preset { code: "preset15", label: "Dark Red", rgb: (0x99, 0x1f, 0x28) },
    Preset { code: "preset16", label: "Dark Orange", rgb: (0xb3, 0x4c, 0x12) },
    Preset { code: "preset17", label: "Dark Brown", rgb: (0x6e, 0x47, 0x24) },
    Preset { code: "preset18", label: "Dark Yellow", rgb: (0x9e, 0x74, 0x00) },
    Preset { code: "preset19", label: "Dark Green", rgb: (0x1b, 0x6b, 0x2a) },
    Preset { code: "preset20", label: "Dark Teal", rgb: (0x0f, 0x66, 0x69) },
    Preset { code: "preset21", label: "Dark Olive", rgb: (0x4e, 0x6b, 0x20) },
    Preset { code: "preset22", label: "Dark Blue", rgb: (0x1c, 0x4a, 0x8c) },
    Preset { code: "preset23", label: "Dark Purple", rgb: (0x5b, 0x2f, 0x8f) },
    Preset { code: "preset24", label: "Dark Cranberry", rgb: (0x8a, 0x24, 0x4f) },
];

/// One category in an account's master category list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub id: String,
    pub name: String,
    pub color: String,
}

/// Looks up one of the 25 preset colours by its Graph code (`preset0`..`preset24`).
pub fn preset(code: &str) -> Option<&'static Preset> {
    let code = code.trim();
    PRESETS.iter().find(|p| p.code.eq_ignore_ascii_case(code))
}

/// Looks up a preset by either its Graph code (`preset0`) or its human label (`Red`).
pub fn resolve_preset(input: &str) -> Option<&'static Preset> {
    let input = input.trim();
    PRESETS
        .iter()
        .find(|p| p.code.eq_ignore_ascii_case(input) || p.label.eq_ignore_ascii_case(input))
}

/// Validates and normalizes a Graph category colour (`preset0`..`preset24` or `none`).
pub fn normalize_color(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Ok("none".into());
    }
    resolve_preset(trimmed)
        .map(|p| p.code.to_owned())
        .ok_or_else(|| crate::i18n::tr("Choose one of the 25 category colours.").into())
}

/// RGB colour for a preset code or Proton label; `None` for `"none"` or unknown codes.
pub fn rgb(code: &str) -> Option<(u8, u8, u8)> {
    if let Some(hex) = code.strip_prefix('#') {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
        return Some((r, g, b));
    }
    preset(code).map(|p| p.rgb)
}

/// Cleans and validates a category name.
pub fn clean_name(raw: &str) -> Result<String> {
    let name: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    if name.is_empty() {
        return Err(crate::i18n::tr("Enter a category name.").into());
    }
    if name.chars().count() > MAX_NAME_LEN {
        return Err(crate::i18n::tr1("Category names must be {} characters or fewer.", &MAX_NAME_LEN).into());
    }
    Ok(name)
}

/// Case-insensitive category name match (Outlook treats category names case-insensitively).
pub fn same_name(a: &str, b: &str) -> bool {
    unicode_casefold::UnicodeCaseFold::case_fold(a).eq(unicode_casefold::UnicodeCaseFold::case_fold(b))
}

/// Parses one item returned by `GET /me/outlook/masterCategories`.
pub fn from_graph(item: &Value) -> Option<Category> {
    let name = clean_name(&val(item, "/displayName")).ok()?;
    let id = val(item, "/id");
    let raw_color = val(item, "/color");
    let color = normalize_color(&raw_color).unwrap_or_else(|_| "none".into());
    Some(Category { id, name, color })
}

/// Finds a category in a master list by name (case-insensitive).
pub fn find_by_name<'a>(master: &'a [Category], name: &str) -> Option<&'a Category> {
    master.iter().find(|c| same_name(&c.name, name))
}

/// Picks a preset colour not yet used in `master`, cycling through the 25 presets.
pub fn next_unused_color(master: &[Category]) -> &'static str {
    PRESETS
        .iter()
        .find(|p| !master.iter().any(|c| c.color.eq_ignore_ascii_case(p.code)))
        .map(|p| p.code)
        .unwrap_or(PRESETS[master.len() % PRESETS.len()].code)
}

/// Deduplicates category names case-insensitively, trimming whitespace and
/// skipping empties while preserving the first spelling and order.
pub fn dedupe_names<I, S>(names: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out: Vec<String> = vec![];
    for raw in names {
        let trimmed = raw.as_ref().trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|existing| same_name(existing, trimmed)) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Deduplicates a master category list case-insensitively by name, keeping the first entry.
pub fn dedupe_master(cats: Vec<Category>) -> Vec<Category> {
    let mut out: Vec<Category> = vec![];
    for cat in cats {
        if !out.iter().any(|existing| same_name(&existing.name, &cat.name)) {
            out.push(cat);
        }
    }
    out
}

/// Extracts category names from a JSON record's `categories` array,
/// deduplicated case-insensitively.
pub fn names_of(record: &Value) -> Vec<String> {
    dedupe_names(
        record["categories"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn proton_label_colours() {
        assert_eq!(rgb("#aB018f"), Some((171, 1, 143)));
        for bad in ["#abc", "#+00001", "#ffffff00", "#ffffffg"] {
            assert_eq!(rgb(bad), None);
        }
    }

    #[test]
    fn all_25_presets_are_unique_and_resolvable() {
        assert_eq!(PRESETS.len(), 25);
        for (i, p) in PRESETS.iter().enumerate() {
            let expected = format!("preset{i}");
            assert_eq!(p.code, expected);
            assert_eq!(preset(&expected), Some(p));
            assert_eq!(resolve_preset(p.label), Some(p));
            assert_eq!(normalize_color(&expected).unwrap(), expected);
            assert_eq!(normalize_color(&expected.to_uppercase()).unwrap(), expected);
            assert_eq!(normalize_color(p.label).unwrap(), expected);
        }
        assert_eq!(normalize_color("none").unwrap(), "none");
        assert_eq!(normalize_color("").unwrap(), "none");
        assert!(normalize_color("preset25").is_err());
        assert!(normalize_color("#ff0000").is_err());
    }

    #[test]
    fn clean_name_trims_strips_controls_and_rejects_empty_or_oversized() {
        assert_eq!(clean_name("  Bills & Tax\t\n ").unwrap(), "Bills & Tax");
        assert!(clean_name("   ").is_err());
        assert!(clean_name("\n\t").is_err());
        let too_long = "a".repeat(MAX_NAME_LEN + 1);
        assert!(clean_name(&too_long).is_err());
        let ok_len = "a".repeat(MAX_NAME_LEN);
        assert_eq!(clean_name(&ok_len).unwrap().len(), MAX_NAME_LEN);
    }

    #[test]
    fn graph_category_parsing_and_case_insensitive_matching() {
        let cat = from_graph(&json!({"id":"c1","displayName":"Urgent","color":"preset0"})).unwrap();
        assert_eq!(cat, Category { id: "c1".into(), name: "Urgent".into(), color: "preset0".into() });
        let unknown_color = from_graph(&json!({"id":"c2","displayName":"Other","color":"weird"})).unwrap();
        assert_eq!(unknown_color.color, "none");
        assert!(from_graph(&json!({"id":"c3","displayName":"  ","color":"preset1"})).is_none());
        assert!(same_name("Urgent", "URGENT"));
        assert!(same_name("Straße", "STRASSE"));
        assert_eq!(find_by_name(&[cat.clone()], "urgent"), Some(&cat));
        assert_eq!(next_unused_color(&[cat]), "preset1");
    }
}
