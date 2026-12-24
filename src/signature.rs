//! Per-account signatures, below a "-- " line and above any quoted or
//! forwarded text. An account can keep several, formatted and with pictures,
//! and choose one for new messages and another for replies.
use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The pictures of one signature together: they go with every message.
pub const MAX_PICTURES: usize = 1024 * 1024;
const MAX_SAVED: usize = 50;
const MAX_NAME: usize = 60;
/// The id the one text signature of earlier versions gets.
const FIRST: &str = "first";

/// The conventional signature separator line ("dash dash space").
pub const SEPARATOR: &str = "-- ";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Signature {
    pub text: String,
    /// Add it to new messages.
    pub new_messages: bool,
    /// Add it to replies and forwards.
    pub replies: bool,
    /// The named signatures. Empty until the first one is made: then `text` is
    /// the only signature. Once there are some, the three fields above follow
    /// the choices below, for a profile that goes back to an earlier version.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub saved: Vec<Saved>,
    /// The id of the signature for new messages, or empty for none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub for_new: String,
    /// The id of the signature for replies and forwards, or empty for none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub for_replies: String,
}

/// One named signature.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Saved {
    pub id: String,
    pub name: String,
    /// The signature without formatting, for plain text messages.
    pub text: String,
    /// The formatted signature as the editor keeps it, or null for text alone.
    #[serde(skip_serializing_if = "Value::is_null")]
    pub doc: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<Picture>,
}

/// A picture in a signature. The signature's text names it by `id`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Picture {
    pub id: String,
    pub name: String,
    /// The file, as base64.
    pub data: String,
}
impl Default for Signature {
    fn default() -> Self {
        Self {
            text: String::new(),
            new_messages: true,
            replies: true,
            saved: vec![],
            for_new: String::new(),
            for_replies: String::new(),
        }
    }
}
impl Signature {
    /// The text as stored: Windows line ends made plain, trailing blank space dropped.
    pub fn clean(text: &str) -> String {
        text.replace("\r\n", "\n").replace('\r', "\n").trim_end().to_owned()
    }
    /// Every signature there is, the one of earlier versions included.
    pub fn all(&self) -> Vec<Saved> {
        if self.saved.is_empty() && !Self::clean(&self.text).is_empty() {
            return vec![Saved {
                id: FIRST.into(),
                name: crate::i18n::tr("Signature").to_owned(),
                text: Self::clean(&self.text),
                ..Default::default()
            }];
        }
        self.saved.clone()
    }
    /// The ids chosen for new messages, and for replies and forwards.
    pub fn choices(&self) -> (String, String) {
        if !self.saved.is_empty() {
            return (self.for_new.clone(), self.for_replies.clone());
        }
        let first = |on: bool| if on && !Self::clean(&self.text).is_empty() { FIRST.to_owned() } else { String::new() };
        (first(self.new_messages), first(self.replies))
    }
    /// The signature a message starts with, if any.
    pub fn chosen(&self, kind: Compose) -> Option<Saved> {
        let (new, replies) = self.choices();
        let id = match kind {
            Compose::New => new,
            Compose::Reply | Compose::Forward => replies,
            Compose::Draft => return None,
        };
        self.all().into_iter().find(|s| !id.is_empty() && s.id == id)
    }
    /// Saves, removes or chooses signatures, as `change` asks:
    /// `{"save": Saved}`, `{"remove": id}`, `{"forNew": id, "forReplies": id}`.
    /// Returns the id of the signature that was saved.
    pub fn change(&mut self, change: &Value) -> Result<String> {
        let (new, replies) = self.choices();
        let first = self.all().is_empty();
        self.saved = self.all();
        (self.for_new, self.for_replies) = (new, replies);
        let mut id = String::new();
        if change["save"].is_object() {
            let mut one: Saved = serde_json::from_value(change["save"].clone())?;
            one.text = Self::clean(&one.text);
            let size: usize = one.pictures.iter().map(|p| p.data.len() / 4 * 3).sum();
            if size > MAX_PICTURES {
                return Err(too_large().into());
            }
            if one.text.is_empty() && one.pictures.is_empty() {
                return Err(crate::i18n::tr("Write the signature first.").into());
            }
            let at = self.saved.iter().position(|s| !one.id.is_empty() && s.id == one.id);
            if at.is_none() {
                if self.saved.len() >= MAX_SAVED {
                    return Err(crate::i18n::tr("There are too many signatures. Delete one first.").into());
                }
                one.id = uuid::Uuid::new_v4().to_string();
            }
            one.name = self.free_name(&one);
            id = one.id.clone();
            match at {
                Some(at) => self.saved[at] = one,
                None => self.saved.push(one),
            }
            if first {
                (self.for_new, self.for_replies) = (id.clone(), id.clone());
            }
        }
        if let Some(gone) = change["remove"].as_str() {
            self.saved.retain(|s| s.id != gone);
        }
        for (key, choice) in [("forNew", &mut self.for_new), ("forReplies", &mut self.for_replies)] {
            if let Some(id) = change[key].as_str() {
                *choice = id.to_owned();
            }
            if !self.saved.iter().any(|s| s.id == *choice) {
                choice.clear();
            }
        }
        // What an earlier version of Bareed reads.
        let text = |id: &str| self.saved.iter().find(|s| s.id == id).map(|s| s.text.clone());
        self.text = text(&self.for_new).or_else(|| text(&self.for_replies)).unwrap_or_default();
        self.new_messages = self.saved.is_empty() || !self.for_new.is_empty();
        self.replies = self.saved.is_empty() || !self.for_replies.is_empty();
        Ok(id)
    }
    /// The name `one` asks for, or the start of its text, told apart from the
    /// names the other signatures have.
    fn free_name(&self, one: &Saved) -> String {
        let line = |s: &str| {
            let s = crate::bidi::strip_bidi_controls(s.trim());
            s.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect::<String>().trim().to_owned()
        };
        let mut name = line(&one.name);
        if name.is_empty() {
            name = line(one.text.lines().find(|l| !l.trim().is_empty() && !l.contains('\u{FFFC}')).unwrap_or(""));
        }
        if name.is_empty() {
            name = crate::i18n::tr("Signature").to_owned();
        }
        let taken = |n: &str| self.saved.iter().any(|s| s.id != one.id && s.name == n);
        if !taken(&name) {
            return name;
        }
        (2..).map(|n| format!("{name} {n}")).find(|n| !taken(n)).unwrap_or(name)
    }
}
/// How new messages and replies start, for every account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Writing {
    /// Empty for the editor's own font.
    pub font: String,
    /// 0 for the editor's own size.
    pub size: u16,
    /// Plain text instead of formatted.
    pub plain: bool,
    /// Offer "Reply all" before "Reply".
    pub reply_all: bool,
    /// Write in a window of its own instead of the reading pane.
    pub own_window: bool,
}
/// The fonts and sizes the compose toolbar offers too.
pub const FONTS: [&str; 6] = ["Alexandria", "Arial", "Georgia", "Tahoma", "Times New Roman", "Courier New"];
pub const SIZES: [u16; 9] = [10, 12, 14, 16, 18, 20, 24, 28, 36];
impl Writing {
    /// The stored setting; anything Bareed does not know is the default.
    pub fn parse(raw: &str) -> Self {
        let mut w: Self = serde_json::from_str(raw).unwrap_or_default();
        if !FONTS.contains(&w.font.as_str()) {
            w.font.clear();
        }
        if !SIZES.contains(&w.size) {
            w.size = 0;
        }
        w
    }
}

pub fn too_large() -> &'static str {
    crate::i18n::tr("The pictures of a signature can be 1 MB together at most.")
}

/// What the compose form is opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compose {
    New,
    Reply,
    Forward,
    /// An existing draft: it already holds whatever signature it had.
    Draft,
}

/// The block placed at the top of the body: two blank lines to write in,
/// the separator, then the signature.
fn block(text: &str) -> String {
    format!("\n\n{SEPARATOR}\n{text}")
}

/// The body the compose form opens with. The signature goes above any quoted
/// or forwarded text, and only where the account asks for it. A draft is
/// never signed again, and a body that already starts with this signature
/// is left as it is, so the signature is never there twice.
pub fn place(kind: Compose, body: &str, signature: &Signature) -> String {
    let text = Signature::clean(&signature.chosen(kind).unwrap_or_default().text);
    if text.is_empty() {
        return body.to_owned();
    }
    let block = block(&text);
    if body.starts_with(&block) {
        return body.to_owned();
    }
    if body.is_empty() {
        block
    } else {
        format!("{block}\n\n{body}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(text: &str, new_messages: bool, replies: bool) -> Signature {
        Signature { text: text.into(), new_messages, replies, ..Default::default() }
    }

    #[test]
    fn new_messages_start_with_room_to_write_then_the_signature() {
        let s = sig("Sam Lee\r\nContoso\r\n\r\n", true, true);
        assert_eq!(place(Compose::New, "", &s), "\n\n-- \nSam Lee\nContoso");
        assert_eq!(place(Compose::New, "", &sig("Sam", false, true)), "", "not wanted on new messages");
        assert_eq!(place(Compose::New, "", &sig("  \n", true, true)), "", "an empty signature adds nothing");
    }

    #[test]
    fn replies_and_forwards_sign_above_the_quoted_text() {
        let s = sig("Sam", true, true);
        assert_eq!(place(Compose::Reply, "", &s), "\n\n-- \nSam");
        let forwarded = "From: Ann\nSubject: Plan\n\nThe plan.";
        let body = place(Compose::Forward, forwarded, &s);
        assert_eq!(body, "\n\n-- \nSam\n\nFrom: Ann\nSubject: Plan\n\nThe plan.");
        assert!(body.find("-- \nSam").unwrap() < body.find("The plan.").unwrap());
        let off = sig("Sam", true, false);
        assert_eq!(place(Compose::Reply, "", &off), "");
        assert_eq!(place(Compose::Forward, forwarded, &off), forwarded);
    }

    #[test]
    fn drafts_and_signed_bodies_are_never_signed_twice() {
        let s = sig("Sam", true, true);
        let signed = place(Compose::New, "", &s);
        assert_eq!(place(Compose::Draft, &signed, &s), signed);
        assert_eq!(place(Compose::Draft, "Hi\n\n-- \nSam", &s), "Hi\n\n-- \nSam");
        assert_eq!(place(Compose::Draft, "", &s), "", "a draft without one stays without one");
        // Placing again is harmless.
        assert_eq!(place(Compose::New, &signed, &s), signed);
        let forward = place(Compose::Forward, "Original", &s);
        assert_eq!(place(Compose::Forward, &forward, &s), forward);
        assert_eq!(forward.matches("-- \nSam").count(), 1);
    }

    #[test]
    fn stored_settings_read_back_with_defaults() {
        let s: Signature = serde_json::from_value(serde_json::json!({"text":"Sam"})).unwrap();
        assert_eq!(s, sig("Sam", true, true));
        let s: Signature = serde_json::from_value(serde_json::json!({"text":"Sam","newMessages":false})).unwrap();
        assert_eq!(s, sig("Sam", false, true));
        assert_eq!(serde_json::to_value(sig("Sam", true, false)).unwrap(), serde_json::json!({"text":"Sam","newMessages":true,"replies":false}));
    }
    fn saved(id: &str, name: &str, text: &str) -> serde_json::Value {
        serde_json::json!({"save":{"id":id,"name":name,"text":text}})
    }

    #[test]
    fn the_signature_of_an_earlier_version_becomes_the_first_of_several() {
        let mut s = sig("Sam Lee", false, true);
        assert_eq!(s.all().len(), 1);
        assert_eq!(s.choices(), (String::new(), FIRST.to_owned()), "what was chosen stays chosen");
        let short = s.change(&saved("", "Short", "Sam")).unwrap();
        assert_eq!(s.saved.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["Sam Lee", "Sam"]);
        assert_eq!(s.choices(), (String::new(), FIRST.to_owned()));
        s.change(&serde_json::json!({"forNew":FIRST,"forReplies":short})).unwrap();
        assert_eq!(place(Compose::New, "", &s), "\n\n-- \nSam Lee");
        assert_eq!(place(Compose::Reply, "", &s), "\n\n-- \nSam");
        // An earlier version of Bareed still finds a signature.
        let stored = serde_json::to_value(&s).unwrap();
        assert_eq!((&stored["text"], &stored["newMessages"], &stored["replies"]), (&"Sam Lee".into(), &true.into(), &true.into()));
        assert_eq!(serde_json::from_value::<Signature>(stored).unwrap(), s);
    }

    #[test]
    fn unknown_writing_settings_are_the_defaults() {
        let w = Writing { font: "Georgia".into(), size: 18, plain: true, reply_all: true, own_window: true };
        assert_eq!(Writing::parse(&serde_json::to_string(&w).unwrap()), w);
        assert_eq!(Writing::parse(r#"{"font":"Papyrus","size":13,"replyAll":true}"#), Writing { reply_all: true, ..Default::default() });
        assert_eq!(Writing::parse(""), Writing::default());
    }

    #[test]
    fn signatures_are_saved_chosen_and_removed() {
        let mut s = Signature::default();
        let work = s.change(&saved("", "Work", "Sam Lee")).unwrap();
        assert_eq!(s.choices(), (work.clone(), work.clone()), "the first one is used at once");
        let twin = s.change(&saved("", "Work", "Sam")).unwrap();
        assert_ne!(work, twin);
        assert_eq!(s.saved[1].name, "Work 2", "two signatures never look the same in a list");
        assert_eq!(s.choices().0, work, "a second one is not used until it is chosen");
        s.change(&saved(&work, "Work", "Sam Lee, Contoso")).unwrap();
        assert_eq!(s.saved.len(), 2);
        assert_eq!(s.saved[0].text, "Sam Lee, Contoso");
        s.change(&saved("", "", "\n  Regards\nSam")).unwrap();
        assert_eq!(s.saved[2].name, "Regards", "no name: the first line");
        s.change(&serde_json::json!({"remove":work})).unwrap();
        assert_eq!(s.choices(), (String::new(), String::new()));
        assert_eq!(place(Compose::New, "", &s), "");
        s.change(&serde_json::json!({"forNew":"nowhere"})).unwrap();
        assert_eq!(s.choices().0, "");
        assert!(s.change(&saved("", "Empty", " \n ")).is_err());
        let big = "A".repeat(MAX_PICTURES / 3 * 4 + 8);
        let picture = serde_json::json!({"save":{"name":"Logo","text":"Sam","pictures":[{"id":"p","name":"logo.png","data":big}]}});
        assert_eq!(s.change(&picture).unwrap_err().to_string(), too_large());
        for id in s.saved.iter().map(|s| s.id.clone()).collect::<Vec<_>>() {
            s.change(&serde_json::json!({"remove":id})).unwrap();
        }
        assert_eq!(s, Signature::default(), "with none left it is as if there never was one");
    }
}
