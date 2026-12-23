//! An account's signatures: which one new messages and replies start with, and
//! making, changing and deleting them.

use super::*;
use crate::signature::{Compose, Saved};

const NEW_MAIL: &str = "New messages";
const REPLIES: &str = "Replies and forwards";
const CHANGE: &str = "Edit or delete";
pub(super) const DELETE: &str = "Delete signature";

impl Workspace {
    /// Another way to reply was chosen in Settings: the toolbar is built
    /// again, also for a message that has not changed.
    pub fn writing_changed(&mut self, ui: &Desktop) -> Result<()> {
        sync_tools(ui, &[]);
        self.refresh(ui)
    }

    /// The form for the signatures of `acc`.
    pub(super) fn show_signatures(&mut self, acc: &Account, ui: &Desktop) {
        let all = acc.signature.all();
        let named = |s: &Saved| (s.id.clone(), crate::bidi::safe_identity(&s.name));
        let mut fields = vec![];
        let mut actions = vec!["Cancel", "New signature"];
        if !all.is_empty() {
            let mut pairs = vec![(String::new(), crate::i18n::tr("No signature").to_owned())];
            pairs.extend(all.iter().map(named));
            let (new, replies) = acc.signature.choices();
            fields.push(choose_mapped_value(NEW_MAIL, &pairs, &new));
            fields.push(choose_mapped_value(REPLIES, &pairs, &replies));
            fields.push(choose_mapped_value(CHANGE, &pairs[1..], &all[0].id));
            actions.extend(["Edit", "Delete", "Save"]);
        }
        self.dialog(ui, "Signature", fields, None, &actions);
        self.settings_account = acc.id.clone();
        ui.set_form_title(crate::i18n::tr1("Signature for {}", &crate::bidi::safe_address(&acc.email)).into());
        ui.set_status(crate::i18n::tr("Bareed adds the signature below what you write, after a \"-- \" line, and above quoted text.").into());
    }
    /// The signature chosen under "Edit or delete".
    fn picked_signature(&self) -> Option<Saved> {
        let id = self.fields.iter().find(|f| f.key == CHANGE).map(canonical_field_value)?;
        let acc = self.accounts.iter().find(|a| a.id == self.settings_account)?;
        acc.signature.all().into_iter().find(|s| s.id == id)
    }
    /// The answers to that form, and to the question before deleting.
    pub(super) fn submit_signatures(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let account = self.settings_account.clone();
        let request = |body: Value| json!({"op":"signature","account":account,"body":body});
        if ui.get_form() == DELETE {
            if action != "Delete" {
                return Err(crate::i18n::tr("Confirm the action first.").into());
            }
            return Ok(Some(request(self.draft_base.clone())));
        }
        let field = |key: &str| self.fields.iter().find(|f| f.key == key).map(canonical_field_value).unwrap_or_default();
        match action {
            "New signature" | "Edit" => {
                let saved = if action == "Edit" { self.picked_signature() } else { None };
                let Some(acc) = self.accounts.iter().find(|a| a.id == account).cloned() else {
                    return Err(crate::i18n::tr("Select an account first.").into());
                };
                self.close_form(ui);
                ui.set_status("".into());
                let provider = self.receiving_provider();
                crate::compose_pane::signing::edit(&acc, saved, provider, Some(self));
                Ok(None)
            }
            "Delete" => {
                let Some(saved) = self.picked_signature() else {
                    return Err(crate::i18n::tr("Choose a signature first.").into());
                };
                self.dialog(ui, DELETE, vec![], None, &["Cancel", "Delete"]);
                self.settings_account = account;
                self.draft_base = json!({"remove": saved.id});
                ui.set_status(crate::i18n::tr1(
                    "Delete the signature {}? Messages that already have it keep it.",
                    &crate::bidi::safe_identity(&saved.name),
                ).into());
                Ok(None)
            }
            _ => Ok(Some(request(json!({"forNew": field(NEW_MAIL), "forReplies": field(REPLIES)})))),
        }
    }
}

/// What a message opened by `action` starts with: its text, and the pictures
/// of its signature.
pub(super) fn sign(action: &str, body: &str, account: &Account, draft: &mut Value) -> crate::compose_pane::signing::Opening {
    crate::compose_pane::signing::open(compose_kind(action), body, &account.signature, draft)
}
pub(super) fn compose_kind(action: &str) -> Compose {
    match action {
        "Edit" => Compose::Draft,
        "Reply" | "Reply all" => Compose::Reply,
        "Forward" => Compose::Forward,
        _ => Compose::New,
    }
}
