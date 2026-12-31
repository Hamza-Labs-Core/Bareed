//! Sending for a shared mailbox: who the draft is from, and in which way.
//! The choice is part of the draft, so it is saved, restored and sent with it.
use super::*;
use crate::bidi::{safe_address, safe_identity};
use crate::store::mailboxes::SharedMailbox;
use crate::{store::val, ComposeIdentity};

/// The draft's field for it, read by `provider::delivery::delegated`.
pub(crate) const FIELD: &str = "delegatedSender";
/// Says that a draft has such a sender, should the sender itself get lost.
pub(crate) const KIND: &str = "senderKind";

/// A draft's sender: this mailbox, by Send As until the user chooses otherwise.
pub(crate) fn from_mailbox(mailbox: &SharedMailbox) -> Value {
    json!({"owner":mailbox.address,"name":mailbox.name.trim(),"mode":"as","mount":mailbox.id})
}
/// The same for a mailbox that isn't in the folder pane.
pub(crate) fn from_address(address: &str) -> Value {
    json!({"owner":address,"name":"","mode":"as"})
}
/// Makes `sender` the one a draft is from.
pub(crate) fn stamp(draft: &mut Value, sender: Value) {
    draft[KIND] = json!("delegated");
    draft[FIELD] = sender;
}
fn id_of(sender: &Value) -> String {
    sender["mount"].as_str().map_or_else(
        || format!("address:{}", val(sender, "/owner")),
        str::to_owned,
    )
}

impl DraftSession {
    pub(super) fn delegated(&self) -> bool {
        self.draft_base.get(FIELD).is_some()
            || self
                .draft_base
                .get(KIND)
                .is_some_and(|kind| kind != "personal")
    }
    /// Every sender but the user's own, the draft's included when it is not
    /// among the open mailboxes.
    fn delegates(&self) -> Vec<Value> {
        if self.provider != "outlook" || self.is_signature() {
            return vec![];
        }
        let account = self.accounts.iter().find(|a| a.id == self.account);
        let mut all: Vec<Value> = account
            .into_iter()
            .flat_map(|a| &a.shared)
            .map(from_mailbox)
            .collect();
        let chosen = &self.draft_base[FIELD];
        if chosen.is_object() && !all.iter().any(|d| id_of(d) == id_of(chosen)) {
            all.push(chosen.clone());
        }
        all
    }
    /// Takes the sender picked in the list, by its ID there; empty for the
    /// user's own address.
    pub(super) fn choose_sender(&mut self, id: &str) {
        let next = if id.is_empty() {
            Value::Null
        } else {
            let Some(found) = self.delegates().into_iter().find(|d| id_of(d) == id) else {
                return;
            };
            found
        };
        self.set_sender(next);
    }
    pub(super) fn choose_mode(&mut self, mode: &str) {
        if self.delegated()
            && matches!(mode, "as" | "onBehalf")
            && self.draft_base[FIELD]["mode"] != mode
        {
            let mut next = self.draft_base[FIELD].clone();
            next["mode"] = json!(mode);
            self.set_sender(next);
        }
    }
    fn set_sender(&mut self, next: Value) {
        if !self.draft_base.is_object() {
            self.draft_base = json!({});
        }
        if let Some(fields) = self.draft_base.as_object_mut() {
            if next.is_null() {
                fields.remove(FIELD);
                fields.remove(KIND);
            } else {
                // An alias or a Reply-To of the user's own has no place on it.
                fields.remove("deliveryFrom");
                fields.remove("messageReplyTo");
                stamp(&mut self.draft_base, next);
            }
        }
        // What was approved was approved for the other sender.
        self.send_guard_approved = None;
        self.send_guard_fingerprint = None;
        self.send_guard_warnings.clear();
        self.status.clear();
        self.mark_dirty();
        tracing::info!(
            event = "delegated.sender",
            delegated = self.delegated(),
            on_behalf = self.draft_base[FIELD]["mode"] == "onBehalf",
            "Changed who a draft is from"
        );
    }
    /// Why the draft can't be sent for its shared mailbox, if it can't.
    pub(super) fn sender_problem(&self) -> Option<String> {
        if !self.delegated() {
            return None;
        }
        if crate::provider::protection::requested(&self.draft_base) {
            return Some(
                i18n::tr("Turn off message protection to send for a shared mailbox.").into(),
            );
        }
        let readable = matches!(
            crate::provider::delivery::delegated(&self.draft_base),
            Ok(Some(_))
        );
        let open = match self.draft_base[FIELD]["mount"].as_str() {
            Some(mount) => self
                .accounts
                .iter()
                .any(|a| a.id == self.account && a.shared.iter().any(|m| m.id == mount)),
            None => true,
        };
        if self.provider != "outlook" || !readable {
            return Some(i18n::tr("Choose an authorized From address.").into());
        }
        (!open).then(|| i18n::tr("This shared mailbox is no longer open in Bareed.").into())
    }
    /// The senders to choose from, the one chosen, and what recipients see.
    pub(super) fn identities(&self) -> (Vec<ComposeIdentity>, i32, String) {
        let delegates = self.delegates();
        let chosen = &self.draft_base[FIELD];
        // A sender that can't be read is shown as none, so any can be picked.
        let lost = self.delegated() && !chosen.is_object();
        if delegates.is_empty() && !(lost && self.provider == "outlook") {
            return (vec![], -1, String::new());
        }
        let index = if lost {
            None
        } else if chosen.is_object() {
            delegates.iter().position(|d| id_of(d) == id_of(chosen))
        } else {
            Some(delegates.len())
        };
        let mut rows: Vec<ComposeIdentity> = delegates
            .iter()
            .map(|d| ComposeIdentity {
                id: id_of(d).into(),
                name: safe_identity(&val(d, "/name")).into(),
                address: safe_address(&val(d, "/owner")).into(),
            })
            .collect();
        let own = self
            .accounts
            .iter()
            .find(|a| a.id == self.account)
            .map_or("", |a| a.email.as_str());
        rows.push(ComposeIdentity {
            id: "".into(),
            name: "".into(),
            address: safe_address(own).into(),
        });
        let (name, address) = (val(chosen, "/name"), safe_address(&val(chosen, "/owner")));
        let owner = if name.is_empty() {
            address
        } else {
            format!("{} <{address}>", safe_identity(&name))
        };
        let preview = if chosen["mode"] == "onBehalf" {
            i18n::tr2("{} on behalf of {}", &safe_address(own), &owner)
        } else {
            owner
        };
        (rows, index.map_or(-1, |i| i as i32), preview)
    }
}

impl DraftSession {
    /// A sender as From lists it: with the name its provider keeps for it.
    pub(super) fn sender_label(&self, address: &str) -> slint::SharedString {
        let shown = safe_address(address);
        self.accounts
            .iter()
            .find(|a| a.id == self.account)
            .and_then(|a| a.alias_names.get(&address.to_lowercase()))
            .filter(|name| !name.is_empty())
            .map_or_else(
                || shown.clone(),
                |name| format!("{} <{shown}>", safe_identity(name)),
            )
            .into()
    }
}
