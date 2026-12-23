//! What a search asks beyond the words of a message: sizes, file names, Bcc
//! recipients, and terms joined by `OR` or left out.
use super::*;
use crate::search::Filter;

type Whole<'a> = &'a dyn Fn(&str) -> Result<Option<Value>>;

fn bcc_recipients(msg: &Value) -> String {
    msg["bccRecipients"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| format!("{} {}", val(r, "/emailAddress/name"), val(r, "/emailAddress/address")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether the message summarized by `v` has the size, people and files asked
/// for. The whole message is read only when its summary cannot tell.
pub(super) fn sizes_and_names(f: &Filter, v: &Value, whole: Whole) -> Result<bool> {
    let norm = |text: &str| crate::search::normalize(text);
    if f.larger.is_some() || f.smaller.is_some() {
        let size = match v["size"].as_u64() {
            Some(size) => Some(size),
            None => whole(&val(v, "/id"))?.and_then(|m| m["size"].as_u64()),
        };
        // A size nobody told is neither large nor small.
        let Some(size) = size else { return Ok(false) };
        if f.larger.is_some_and(|n| size <= n) || f.smaller.is_some_and(|n| size >= n) {
            return Ok(false);
        }
    }
    if f.participants.is_empty() && f.bcc.is_empty() && f.filename.is_empty() {
        return Ok(true);
    }
    if !f.filename.is_empty() && v["attach"] == false {
        return Ok(false);
    }
    // Only mail sent from here has Bcc recipients.
    let own = f.own.is_empty() || f.own.contains(&val(v, "/address").to_lowercase());
    if !f.bcc.is_empty() && !own {
        return Ok(false);
    }
    let old = v.get("to").is_none() || v.get("cc").is_none();
    let known = [val(v, "/sender"), val(v, "/address"), val(v, "/to"), val(v, "/cc")].map(|t| norm(&t));
    let in_known = |w: &String| known.iter().any(|t| t.contains(w));
    if f.bcc.is_empty() && f.filename.is_empty() {
        if f.participants.iter().all(in_known) {
            return Ok(true);
        }
        if !old && !own {
            return Ok(false);
        }
    }
    let Some(m) = whole(&val(v, "/id"))? else { return Ok(false) };
    let bcc = norm(&bcc_recipients(&m));
    let (to, cc) = (norm(&recipients(&m)), norm(&cc_recipients(&m)));
    let names: Vec<String> =
        m["attachments"].as_array().into_iter().flatten().map(|a| norm(&val(a, "/name"))).collect();
    Ok(f.bcc.iter().all(|w| bcc.contains(w))
        && f.participants.iter().all(|w| in_known(w) || to.contains(w) || cc.contains(w) || bcc.contains(w))
        && f.filename.iter().all(|w| names.iter().any(|n| n.contains(w))))
}

impl Store {
    /// Whether one of each `OR` group matches, and nothing left out does.
    pub(super) fn matches_groups(&self, f: &Filter, v: &Value, whole: Whole) -> Result<bool> {
        for group in &f.any {
            let mut found = false;
            for one in group {
                if self.matches_alone(one, v, whole)? {
                    found = true;
                    break;
                }
            }
            if !found {
                return Ok(false);
            }
        }
        for one in &f.not {
            if self.matches_alone(one, v, whole)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn matches_alone(&self, f: &Filter, v: &Value, whole: Whole) -> Result<bool> {
        let zone = crate::zones::local();
        let day = |d: chrono::NaiveDate| crate::zones::day_start(&zone, d);
        if !self.matches(f, v, f.after.and_then(day), f.before.and_then(day), whole)? {
            return Ok(false);
        }
        if f.categories.is_empty() {
            return Ok(true);
        }
        let names = if v.get("categories").is_some() {
            crate::categories::names_of(v)
        } else {
            whole(&val(v, "/id"))?.map(|m| crate::categories::names_of(&m)).unwrap_or_default()
        };
        Ok(f.categories.iter().all(|want| names.iter().any(|n| crate::search::normalize_category(n) == *want)))
    }
}
