//! What a search asks beyond the words of a message: sizes, file names, Bcc
//! recipients, and terms joined by `OR` or left out.
use super::*;
use crate::search::Filter;

/// Why a search may lack some of what it was asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Missing {
    /// Mail is still being indexed.
    pub indexing: bool,
    /// The size of some messages is not known yet.
    pub sizes: bool,
    /// The files of some messages are not listed yet.
    pub files: bool,
    /// The text of some files has not been read yet.
    pub reading: bool,
    /// The text of files cannot be read safely on this computer.
    pub unreadable: bool,
    /// The headers of messages with files are not here, so their files are
    /// not opened.
    pub unjudged: bool,
}
impl Missing {
    const SIZES: Self = Self { indexing: false, sizes: true, files: false, reading: false, unreadable: false, unjudged: false };
    const FILES: Self = Self { indexing: false, sizes: false, files: true, reading: false, unreadable: false, unjudged: false };
    pub fn with(self, other: Self) -> Self {
        Self {
            indexing: self.indexing || other.indexing,
            sizes: self.sizes || other.sizes,
            files: self.files || other.files,
            reading: self.reading || other.reading,
            unreadable: self.unreadable || other.unreadable,
            unjudged: self.unjudged || other.unjudged,
        }
    }
    #[cfg(test)]
    pub fn any(self) -> bool {
        self != Self::default()
    }
}

/// Whether a message matches, as far as can be told from what is stored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Told {
    No,
    Yes,
    Unknown(Missing),
}
impl From<bool> for Told {
    fn from(yes: bool) -> Self {
        if yes { Self::Yes } else { Self::No }
    }
}
impl Told {
    pub fn and(self, other: impl FnOnce() -> Result<Told>) -> Result<Told> {
        Ok(match self {
            Self::No => Self::No,
            Self::Yes => other()?,
            Self::Unknown(a) => match other()? {
                Self::No => Self::No,
                Self::Yes => self,
                Self::Unknown(b) => Self::Unknown(a.with(b)),
            },
        })
    }
    fn or(self, other: impl FnOnce() -> Result<Told>) -> Result<Told> {
        Ok(self.not().and(|| Ok(other()?.not()))?.not())
    }
    fn not(self) -> Told {
        match self {
            Self::No => Self::Yes,
            Self::Yes => Self::No,
            Self::Unknown(_) => self,
        }
    }
}

/// How a search reads what a summary does not say.
pub(super) struct Look<'a> {
    pub whole: Whole<'a>,
    /// The names and texts of a message's files, as far as they were read.
    pub files: &'a dyn Fn(&str) -> Result<Vec<(String, String)>>,
    /// Whether an older summary's size may be a guess.
    pub guesses: bool,
}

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

fn fits_size(f: &Filter, v: &Value, look: &Look) -> Result<Told> {
    if f.larger.is_none() && f.smaller.is_none() {
        return Ok(Told::Yes);
    }
    let read = || (look.whole)(&val(v, "/id"));
    let (size, known) = match (v["size"].as_u64(), v["sized"].as_bool()) {
        (Some(size), Some(known)) => (size, known),
        (Some(size), None) if !look.guesses || v["attach"] == false => (size, true),
        _ => match read()? {
            Some(m) => (crate::body_index::estimate_size(&m), crate::body_index::knows_size(&m)),
            None => return Ok(Told::No),
        },
    };
    let (larger, smaller) = (f.larger.is_none_or(|n| size > n), f.smaller.is_none_or(|n| size < n));
    // The real size is no less than what is known of it.
    Ok(match (larger, smaller) {
        _ if known => (larger && smaller).into(),
        (_, false) => Told::No,
        (true, true) if f.smaller.is_none() => Told::Yes,
        _ => Told::Unknown(Missing::SIZES),
    })
}

/// Whether the message summarized by `v` has the size, people and files asked
/// for. The whole message is read only when its summary cannot tell.
pub(super) fn sizes_and_names(f: &Filter, v: &Value, look: &Look) -> Result<Told> {
    fits_size(f, v, look)?.and(|| people_and_files(f, v, look.whole))
}

fn people_and_files(f: &Filter, v: &Value, whole: Whole) -> Result<Told> {
    let norm = |text: &str| crate::search::normalize(text);
    if f.participants.is_empty() && f.bcc.is_empty() && f.filename.is_empty() {
        return Ok(Told::Yes);
    }
    if !f.filename.is_empty() && v["attach"] == false {
        return Ok(Told::No);
    }
    // Only mail sent from here has Bcc recipients.
    let (sender, address) = (norm(&val(v, "/sender")), norm(&val(v, "/address")));
    let own = f.own.is_empty() || f.own.contains(&address);
    if !f.bcc.is_empty() && !own {
        return Ok(Told::No);
    }
    let old = v.get("to").is_none() || v.get("cc").is_none();
    let known = [norm(&val(v, "/to")), norm(&val(v, "/cc"))];
    let in_known = |w: &String| {
        crate::search::is_from(w, &sender, &address) || known.iter().any(|t| crate::search::is_among(w, t))
    };
    if f.bcc.is_empty() && f.filename.is_empty() {
        if f.participants.iter().all(in_known) {
            return Ok(Told::Yes);
        }
        if !old && !own {
            return Ok(Told::No);
        }
    }
    let Some(m) = whole(&val(v, "/id"))? else { return Ok(Told::No) };
    let bcc = norm(&bcc_recipients(&m));
    let (to, cc) = (norm(&recipients(&m)), norm(&cc_recipients(&m)));
    let among = |w: &String, who: &str| crate::search::is_among(w, who);
    if !f.bcc.iter().all(|w| among(w, &bcc))
        || !f.participants.iter().all(|w| in_known(w) || among(w, &to) || among(w, &cc) || among(w, &bcc))
    {
        return Ok(Told::No);
    }
    let files = m["attachments"].as_array().map(Vec::as_slice).unwrap_or_default();
    let names: Vec<String> = files.iter().map(|a| norm(&val(a, "/name"))).collect();
    if f.filename.iter().all(|w| names.iter().any(|n| n.contains(w))) {
        return Ok(Told::Yes);
    }
    // The server said there are files, and Bareed has not listed them all.
    let listed = files.iter().any(|a| a["isInline"] != true)
        && m["attachmentsSkipped"].as_array().is_none_or(|s| s.is_empty());
    Ok(if m["hasAttachments"] == true && !listed { Told::Unknown(Missing::FILES) } else { Told::No })
}

impl Store {
    /// Resolve related mail once per read. Follow merges without the reader's display cap.
    pub(super) fn resolve_conversations(&self, account: &str, f: &mut Filter, cancelled: &dyn Fn() -> bool) -> Result<()> {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        for nested in f.any.iter_mut().flatten().chain(&mut f.not) {
            self.resolve_conversations(account, nested, cancelled)?;
        }
        let Some(anchor) = &f.conversation else { return Ok(()) };
        f.members.clear();
        let Some((mailbox, id)) = URL_SAFE_NO_PAD
            .decode(anchor)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<(String, String)>(&bytes).ok())
        else {
            return Ok(());
        };
        if mailbox != account || id.contains('\0') {
            return Ok(());
        }
        let Some(msg) = self.record_if_present(account, "Mail", &id)? else {
            return Ok(());
        };
        let tag = self.tag(&conversation_of(&msg, &id));
        let root = self.root_tag(|k| Ok(self.db.get(k)?), account, &tag)?;
        for row in self.rows(key(&["members", account, &root])) {
            if cancelled() {
                break;
            }
            let (k, _) = row?;
            if let Some(member) = split_key(&k).get(4) {
                f.members.insert(String::from_utf8_lossy(member).into_owned());
            }
        }
        Ok(())
    }

    /// Whether one of each `OR` group matches, and nothing left out does.
    pub(super) fn matches_groups(&self, f: &Filter, v: &Value, look: &Look) -> Result<Told> {
        let mut all = Told::Yes;
        for group in &f.any {
            all = all.and(|| {
                group.iter().try_fold(Told::No, |found, one| found.or(|| self.matches_alone(one, v, look)))
            })?;
        }
        for one in &f.not {
            all = all.and(|| Ok(self.matches_alone(one, v, look)?.not()))?;
        }
        Ok(all)
    }

    fn matches_alone(&self, f: &Filter, v: &Value, look: &Look) -> Result<Told> {
        let zone = crate::zones::local();
        let day = |d: chrono::NaiveDate| crate::zones::day_start(&zone, d);
        self.matches(f, v, f.after.and_then(day), f.before.and_then(day), look)?.and(|| {
            if f.categories.is_empty() {
                return Ok(Told::Yes);
            }
            let names = if v.get("categories").is_some() {
                crate::categories::names_of(v)
            } else {
                (look.whole)(&val(v, "/id"))?.map(|m| crate::categories::names_of(&m)).unwrap_or_default()
            };
            let has = |want: &String| names.iter().any(|n| crate::search::normalize_category(n) == *want);
            Ok(f.categories.iter().all(has).into())
        })
    }
}
