//! Per-account signatures: plain text the compose form starts with, below
//! a "-- " line, above any quoted or forwarded text.
use serde::{Deserialize, Serialize};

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
}
impl Default for Signature {
    fn default() -> Self {
        Self { text: String::new(), new_messages: true, replies: true }
    }
}
impl Signature {
    /// The text as stored: Windows line ends made plain, trailing blank space dropped.
    pub fn clean(text: &str) -> String {
        text.replace("\r\n", "\n").replace('\r', "\n").trim_end().to_owned()
    }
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
    let text = Signature::clean(&signature.text);
    let wanted = match kind {
        Compose::New => signature.new_messages,
        Compose::Reply | Compose::Forward => signature.replies,
        Compose::Draft => false,
    };
    if !wanted || text.is_empty() {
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
        Signature { text: text.into(), new_messages, replies }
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
}
