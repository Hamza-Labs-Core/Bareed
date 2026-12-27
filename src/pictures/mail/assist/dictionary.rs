//! Plain UTF-8 pairs, longest phrase first. No mail content enters pack acquisition.
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io::Read, path::PathBuf, time::Duration};

const EXTRA: &str = "mail-business-v1.tsv";
const DIGEST: &str = "5ad0a4262a8cdd9de12155a9a858c0d8ab1bcdc3dacf873600aa232bc3eabe66";
const LIMIT: u64 = 64 * 1024;

fn verified(bytes: &[u8]) -> Option<&str> {
    (format!("{:x}", Sha256::digest(bytes)) == DIGEST)
        .then(|| std::str::from_utf8(bytes).ok())
        .flatten()
}

pub(super) fn install(root: PathBuf) -> bool {
    let agent = crate::provider::net::agent(
        ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(15)))
            .build(),
    );
    const URL: &str =
        "https://raw.githubusercontent.com/Hamza-Labs-Core/Bareed/main/assets/mail-business-v1.tsv";
    let Ok(response) = agent.get(URL).call() else {
        return false;
    };
    let mut bytes = Vec::new();
    if response
        .into_body()
        .into_reader()
        .take(LIMIT)
        .read_to_end(&mut bytes)
        .is_err()
        || verified(&bytes).is_none()
    {
        return false;
    }
    // Never overwrite or follow an existing file in the profile.
    use std::io::Write;
    let path = root.join(EXTRA);
    let Ok(mut file) = std::fs::File::create_new(&path) else {
        return false;
    };
    if file.write_all(&bytes).is_err() {
        drop(file);
        let _ = std::fs::remove_file(path);
        return false;
    }
    true
}

pub(super) fn cached() -> Option<String> {
    let path = crate::DB.with(|db| db.borrow().as_ref().map(|s| s.root.join(EXTRA)))?;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(LIMIT)
        .read_to_end(&mut bytes)
        .ok()?;
    verified(&bytes).map(str::to_owned)
}

#[derive(Default)]
struct Dictionary<'a> {
    pairs: HashMap<&'a str, &'a str>,
    longest: usize,
}
impl<'a> Dictionary<'a> {
    fn add(&mut self, pack: &'a str, arabic: bool) {
        for (en, ar) in pack.lines().filter_map(|row| row.split_once('\t')) {
            let (from, to) = if arabic { (en, ar) } else { (ar, en) };
            self.longest = self.longest.max(from.split_whitespace().count());
            self.pairs.insert(from, to);
        }
    }

    fn translate(&self, mut input: &str) -> String {
        let mut result = String::new();
        while !input.is_empty() {
            let token = input.split_whitespace().next().unwrap_or("");
            let gap = input.len() - input.trim_start().len();
            if gap > 0 {
                result.push_str(&input[..gap]);
                input = &input[gap..];
                continue;
            }
            let edge = |c: char| {
                matches!(
                    c,
                    ',' | '.'
                        | '!'
                        | '?'
                        | ':'
                        | ';'
                        | '،'
                        | '؟'
                        | '؛'
                        | '"'
                        | '('
                        | ')'
                        | '“'
                        | '”'
                )
            };
            let prefix = token.len() - token.trim_start_matches(edge).len();
            if prefix > 0 {
                result.push_str(&input[..prefix]);
                input = &input[prefix..];
                continue;
            }
            let mut best = None;
            let mut key = String::new();
            let mut end = 0;
            for word in input.split_whitespace().take(self.longest) {
                if !key.is_empty() {
                    if !input[end..].starts_with(' ')
                        || input[end + 1..].starts_with(char::is_whitespace)
                    {
                        break;
                    }
                    end += 1;
                    key.push(' ');
                }
                let clean = word.trim_end_matches(edge);
                if clean.is_empty() || !clean.chars().all(char::is_alphabetic) {
                    break;
                }
                key.push_str(&clean.to_ascii_lowercase());
                end += clean.len();
                if let Some(&translation) = self.pairs.get(key.as_str()) {
                    best = Some((end, translation))
                }
                if clean.len() != word.len() {
                    break;
                }
            }
            let (used, text) = best.unwrap_or((token.len(), token));
            result.push_str(text);
            input = &input[used..];
        }
        result
    }
}
pub(super) fn translate(input: &str, arabic: bool, extra: Option<&str>) -> String {
    let mut dict = Dictionary::default();
    dict.add(include_str!("../../../../assets/mail-phrases.tsv"), arabic);
    if let Some(pack) = extra {
        dict.add(pack, arabic)
    }
    dict.translate(input)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_identifiers_and_match_longest_phrase() {
        assert_eq!(translate("Hello, THANK YOU VERY MUCH!\nhello@meeting.test ١٢:30 https://hello.test/meeting مرحبا",true,None),"مرحبا, شكرا جزيلا!\nhello@meeting.test ١٢:30 https://hello.test/meeting مرحبا");
        assert_eq!(
            translate("صباح الخير، الاجتماع غدا 08:30 a@b.test", false, None),
            "good morning، the meeting tomorrow 08:30 a@b.test"
        );
        assert_eq!(
            translate("  ...\n\t👋   \n", true, None),
            "  ...\n\t👋   \n"
        );
    }
    #[test]
    fn pinned_local_fixture_changes_only_covered_phrases() {
        let data = include_str!("../../../../assets/mail-business-v1.tsv").replace("\r\n", "\n");
        let extra = verified(data.as_bytes()).unwrap();
        assert!(verified(b"bogus").is_none());
        assert_eq!(
            translate("Bank transfer 42", true, None),
            "Bank transfer 42"
        );
        assert_eq!(
            translate("Bank transfer 42", true, Some(extra)),
            "تحويل مصرفي 42"
        );
        assert_eq!(
            translate("تحويل مصرفي 42", false, Some(extra)),
            "bank transfer 42"
        );
    }
}
