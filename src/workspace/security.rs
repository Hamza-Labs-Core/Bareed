//! What the reading pane says about a message's signature, its rights and its
//! votes, and the keys that Bareed trusts.
use super::*;
use crate::bidi::{isolate_ltr, safe_address, safe_identity, strip_bidi_controls};
use crate::i18n::{tr, tr1, tr2};
use crate::provider::{
    protection::trust,
    rights::{self, Act, Rights},
};
use crate::{MessageRights, MessageTrust, VoteOption, VoteRow, VoteTally};
use std::cell::RefCell;
use std::collections::HashMap;

pub(super) const FORM: &str = "Encryption keys";
const RECALL: &str = "Recall message";
/// Results kept for messages opened again.
const KEPT: usize = 64;
/// The card names this many voters; the counts are of all.
const VOTERS: usize = 8;

pub(super) type Key = (String, String);
/// How much of a conversation this computer has: its messages, and the date
/// of the newest. A vote that arrives changes it.
pub(super) type Stamp = (usize, String);

/// The answers about messages opened before, and what was asked about the one
/// that is open now.
#[derive(Default)]
pub(super) struct Shown {
    pub(super) now: Key,
    /// With the keys (`trust::generation`) that each was checked with.
    trust: HashMap<Key, (u64, Value)>,
    votes: HashMap<Key, (Stamp, Value)>,
    /// What the open message was asked with, so that a question that got no
    /// answer isn't asked over and over, but is once more is known.
    pub(super) trust_asked: Option<(u64, usize)>,
    votes_asked: Option<Stamp>,
}
impl Shown {
    /// Makes `key` the open message.
    pub(super) fn open(&mut self, key: &Key) {
        if self.now != *key {
            self.now = key.clone();
            self.trust_asked = None;
            self.votes_asked = None;
        }
    }
    /// What the saved keys of now say about a message.
    pub(super) fn trusted(&self, key: &Key, keys: u64) -> Option<Value> {
        let (then, value) = self.trust.get(key)?;
        (*then == keys).then(|| value.clone())
    }
    /// Keeps an answer, unless the keys changed since it was asked for.
    pub(super) fn keep_trust(&mut self, key: Key, asked: u64, keys: u64, value: &Value) -> bool {
        if asked != keys {
            return false;
        }
        // A message that couldn't be read says nothing about the next time.
        if !value.is_null() {
            if self.trust.len() >= KEPT {
                self.trust.clear();
            }
            self.trust.insert(key, (asked, value.clone()));
        }
        true
    }
}
thread_local! {
    static SHOWN: RefCell<Shown> = RefCell::default();
}

/// What is stored of the files of a message: more of them, or their bytes,
/// may arrive while it is open.
pub(super) fn evidence(v: &Value) -> usize {
    let files = ["attachments", "attachmentList"]
        .iter()
        .map(|list| v[*list].as_array().map_or(0, Vec::len))
        .sum::<usize>();
    let readable = [&v["remote"], &v["importedSource"]]
        .into_iter()
        .filter(|s| s.as_str().is_some_and(|s| !s.is_empty()))
        .count();
    files * 4 + readable
}

pub(super) fn stamp(v: &Value) -> Stamp {
    // Without conversations in the list no messages are shown to count.
    let size = &v["conversationSize"];
    if let Some(count) = size["count"].as_u64() {
        return (count as usize, val(size, "/newest"));
    }
    let messages: Vec<&Value> = v["thread"].as_array().into_iter().flatten().collect();
    let latest = messages.iter().map(|m| val(m, "/date")).max();
    (messages.len(), latest.unwrap_or_default())
}

/// What the rights of a message are asked for before a command runs.
fn act_of(action: &str) -> Option<Act> {
    match action {
        "Forward" | "Forward as attachment" => Some(Act::Forward),
        "Print" => Some(Act::Print),
        "Export message" | "Export as Markdown" | "Export as mbox" => Some(Act::Export),
        _ => None,
    }
}

/// Refuses a command that the sender of `record` does not allow.
pub(super) fn allow(record: &Value, action: &str) -> Result<()> {
    act_of(action).map_or(Ok(()), |act| rights::check(record, act))
}

pub(super) fn rights_card(found: Option<Rights>) -> MessageRights {
    let Some(r) = found else {
        return Default::default();
    };
    let strict = r.restricts();
    MessageRights {
        shown: true,
        no_forward: !r.allows(Act::Forward),
        no_print: !r.allows(Act::Print),
        title: tr(if r.locked {
            "Protected by Microsoft Purview"
        } else if r.do_not_forward {
            "Do Not Forward"
        } else if strict {
            "Restricted message"
        } else {
            "Labeled message"
        })
        .into(),
        text: if r.locked {
            tr("Bareed can't decrypt this message. Outlook opens it when your organization gives you access. Forward, Print and Export are off here.")
        } else if r.do_not_forward {
            tr("The sender doesn't allow this message to be forwarded, printed or exported.")
        } else if strict {
            tr("The sender doesn't allow some actions on this message.")
        } else {
            ""
        }
        .into(),
        label: safe_identity(&r.label).into(),
        in_outlook: r.locked,
    }
}

fn day(at: &Value) -> String {
    at.as_i64()
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|d| isolate_ltr(&d.format("%Y-%m-%d").to_string()))
        .unwrap_or_default()
}

pub(super) fn trust_card(v: &Value) -> MessageTrust {
    let state = val(v, "/state");
    if state.is_empty() {
        return Default::default();
    }
    let (title, detail) = match state.as_str() {
        "valid" if v["encrypted"] == true => ("Encrypted and signed", "The signature matches the key you trust for this sender."),
        "valid" => ("Signature verified", "The signature matches the key you trust for this sender."),
        "encrypted" => ("Encrypted, not signed", "Nothing proves who wrote this message."),
        "untrusted" => ("Signer not trusted yet", "The message is signed, but you haven't saved a key for this sender. Compare the fingerprint with the sender before you trust it."),
        "expired" => ("Signer's certificate expired", "Ask the sender for a current certificate or key."),
        "revoked" => ("You stopped trusting this key", "The message is signed with a key you marked as revoked."),
        "mismatch" => ("Signature is not valid", "The message was changed, or someone else signed it."),
        "locked" => ("Encrypted message", "It can't be opened with the keys saved for this account."),
        _ => ("Checking the signature…", ""),
    };
    let text: String = strip_bidi_controls(&val(v, "/text"));
    let signer = val(v, "/signer");
    MessageTrust {
        title: tr(title).into(),
        detail: tr(detail).into(),
        signer: if signer.is_empty() {
            Default::default()
        } else {
            safe_address(&signer).into()
        },
        scheme: val(v, "/scheme").into(),
        algorithm: val(v, "/algorithm").into(),
        fingerprint: val(v, "/fingerprint").into(),
        expires: day(&v["expires"]).into(),
        can_pin: state == "untrusted" && v["certificate"].is_string(),
        // Signed mail is readable already; only decrypted text is added.
        text: if v["encrypted"] == true {
            text.chars().take(20_000).collect::<String>().into()
        } else {
            Default::default()
        },
        state: state.into(),
    }
}

pub(super) fn vote_card(tally: &Value) -> VoteTally {
    let options = tally["options"].as_array().cloned().unwrap_or_default();
    if options.is_empty() {
        return Default::default();
    }
    let voters = tally["voters"].as_array().cloned().unwrap_or_default();
    let count = |o: &Value| o["count"].as_u64().unwrap_or(0);
    let most = options.iter().map(count).max().unwrap_or(0).max(1);
    VoteTally {
        shown: true,
        options: model(
            options
                .iter()
                .enumerate()
                .map(|(i, o)| VoteOption {
                    name: safe_identity(&val(o, "/name")).into(),
                    count: count(o) as i32,
                    share: count(o) as f32 / most as f32,
                    slot: i as i32,
                })
                .collect(),
        ),
        more: voters.len().saturating_sub(VOTERS) as i32,
        note: tr2(
            "{} of {} people voted. Counted from the replies in this mailbox.",
            &voters.len(),
            &tally["asked"].as_u64().unwrap_or(0),
        )
        .into(),
        voters: model(
            voters
                .iter()
                .take(VOTERS)
                .map(|v| {
                    let name = val(v, "/name");
                    VoteRow {
                        name: if name.is_empty() {
                            safe_address(&val(v, "/address"))
                        } else {
                            safe_identity(&name)
                        }
                        .into(),
                        choice: safe_identity(&val(v, "/choice")).into(),
                        slot: v["slot"].as_i64().unwrap_or(0) as i32,
                    }
                })
                .collect(),
        ),
    }
}

/// Runs `ask` off the UI thread and gives its answer to `done`, back on it.
fn ask(
    ui: &Desktop,
    votes: bool,
    ask: impl FnOnce(&std::sync::Arc<crate::store::Store>) -> Result<Value> + Send + 'static,
    done: impl FnOnce(&Desktop, Option<Value>) + Send + 'static,
) {
    let Some(store) = crate::DB.with(|c| c.borrow().clone()) else {
        return;
    };
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        // An error is not `Send`, and nothing of it is shown.
        let answer = ask(&store).ok();
        tracing::debug!(
            event = "reader.card",
            votes,
            success = answer.is_some(),
            milliseconds = started.elapsed().as_millis() as u64,
            "Checked an open message"
        );
        let _ = weak.upgrade_in_event_loop(move |ui| done(&ui, answer));
    });
}

/// Checks the open message with the keys saved now. Keys that change while it
/// is read make it be read again: the first answer is about the old ones.
fn check_trust(ui: &Desktop, key: Key) {
    let asked = trust::generation();
    let (account, id) = key.clone();
    ask(
        ui,
        false,
        move |s| crate::jobs::message_trust(s, &account, &id),
        move |ui, answer| {
            let value = answer.unwrap_or_default();
            let (open, current) = SHOWN.with(|s| {
                let mut s = s.borrow_mut();
                let current = s.keep_trust(key.clone(), asked, trust::generation(), &value);
                (s.now == key, current)
            });
            if open && current {
                ui.set_message_trust(trust_card(&value));
            } else if open {
                check_trust(ui, key);
            }
        },
    );
}

/// Checks the open message again, if it was checked, with the keys saved now.
fn recheck(ui: &Desktop) {
    let asked = SHOWN.with(|s| {
        let mut s = s.borrow_mut();
        let now = trust::generation();
        let (_, files) = s.trust_asked?;
        s.trust_asked = Some((now, files));
        Some(s.now.clone())
    });
    if let Some(key) = asked {
        ui.set_message_trust(trust_card(&json!({"state":"checking"})));
        check_trust(ui, key);
    }
}

fn count_votes(ui: &Desktop, key: Key, stamp: Stamp) {
    let (account, id) = key.clone();
    ask(
        ui,
        true,
        move |s| {
            let request =
                json!({"op":"exchange","body":{"action":"votes","account":account,"id":id}});
            Ok(crate::jobs::execute(s, &account, request)?["tally"].clone())
        },
        move |ui, answer| {
            let open = SHOWN.with(|s| {
                let mut s = s.borrow_mut();
                // More replies came meanwhile: their count is on its way.
                let open = s.now == key && s.votes_asked.as_ref() == Some(&stamp);
                if let Some(value) = &answer {
                    if s.votes.len() >= KEPT {
                        s.votes.clear();
                    }
                    if open || !s.votes.contains_key(&key) {
                        s.votes.insert(key, (stamp, value.clone()));
                    }
                }
                open
            });
            // The count shown before stays when a new one can't be had.
            if let Some(value) = answer.filter(|_| open) {
                ui.set_vote_tally(vote_card(&value));
            }
        },
    );
}

pub(super) fn clear(ui: &Desktop) {
    SHOWN.with(|s| s.borrow_mut().open(&Key::default()));
    ui.set_message_trust(Default::default());
    ui.set_message_rights(Default::default());
    ui.set_vote_tally(Default::default());
}

fn ring(account: &str) -> Result<crate::provider::protection::KeyRing> {
    crate::DB
        .with(|c| c.borrow().clone())
        .ok_or(tr("Account not found"))?
        .protection_keys(account)
}

impl Workspace {
    /// The cards of the message that the reading pane now shows.
    pub(super) fn show_security(&mut self, v: &Value, ui: &Desktop) {
        let key: Key = (self.current().id.clone(), self.selected_id.clone());
        SHOWN.with(|s| s.borrow_mut().open(&key));
        ui.set_message_rights(rights_card(rights::of(v)));
        // The files of a message can arrive after its text, while it is open:
        // each is looked at anew, not only the message's first showing.
        let asked = (trust::generation(), evidence(v));
        let before = SHOWN.with(|s| s.borrow_mut().trust_asked.replace(asked));
        if !matches!(self.current().provider.as_str(), "imap" | "outlook") || !trust::hinted(v) {
            ui.set_message_trust(Default::default());
        } else if let Some(found) = SHOWN.with(|s| s.borrow().trusted(&key, asked.0)) {
            ui.set_message_trust(trust_card(&found));
        } else if before != Some(asked) {
            ui.set_message_trust(trust_card(&json!({"state":"checking"})));
            check_trust(ui, key.clone());
        }
        if !self.microsoft_work() || v["remote"].as_str().is_none_or(str::is_empty) {
            ui.set_vote_tally(Default::default());
            return;
        }
        let stamp = stamp(v);
        let kept = SHOWN.with(|s| s.borrow().votes.get(&key).cloned());
        let fresh = kept.as_ref().is_some_and(|(then, _)| *then == stamp);
        // An earlier count stays in view while a new reply is counted.
        ui.set_vote_tally(kept.map_or_else(Default::default, |(_, found)| vote_card(&found)));
        let before = SHOWN.with(|s| s.borrow_mut().votes_asked.replace(stamp.clone()));
        if !fresh && before.as_ref() != Some(&stamp) {
            count_votes(ui, key, stamp);
        }
    }

    fn open_trust(&self) -> Value {
        SHOWN.with(|s| {
            let s = s.borrow();
            s.trusted(&s.now, trust::generation()).unwrap_or_default()
        })
    }

    fn key_page(
        &mut self,
        ui: &Desktop,
        page: &str,
        title: &'static str,
        fields: Vec<Field>,
        message: String,
        button: &str,
    ) {
        let actions = if button.is_empty() {
            vec!["Cancel"]
        } else {
            vec!["Cancel", button]
        };
        self.dialog(ui, FORM, fields, None, &actions);
        self.draft_base =
            json!({"account":self.current().id,"page":page,"messageId":self.selected_id});
        ui.set_form_title(tr(title).into());
        ui.set_form_message(message.into());
    }

    pub(super) fn security_command(
        &mut self,
        action: &str,
        ui: &Desktop,
    ) -> Option<Result<Option<Value>>> {
        match action {
            "Copy fingerprint" => {
                let text = ui.get_message_trust().fingerprint;
                if !text.is_empty() {
                    ui.invoke_write_clipboard(text);
                    ui.set_status(tr("Fingerprint copied").into());
                }
            }
            "Trust signer" => {
                let found = self.open_trust();
                if !found["certificate"].is_string() {
                    return Some(Err(tr("Select a message first.").into()));
                }
                let text = tr2(
                    "Compare this fingerprint with {} in person or by phone. Trust it only if it is the same.\n\n{}",
                    &safe_address(&val(&found, "/signer")),
                    &isolate_ltr(&val(&found, "/fingerprint")),
                );
                self.key_page(ui, "pin", "Trust this signer", vec![], text, "Continue");
            }
            FORM => {
                let account = self.current().id.clone();
                if let Err(e) = self.key_manager(&account, ui) {
                    return Some(Err(e));
                }
            }
            RECALL => {
                if !self.can_recall() {
                    return Some(Err(tr(
                        "Outlook can recall only a message you sent from this mailbox.",
                    )
                    .into()));
                }
                self.key_page(
                    ui,
                    "recall",
                    RECALL,
                    vec![],
                    tr("Microsoft lets only Outlook recall a message. Bareed opens this message in Outlook on the web, where you choose Recall Message.\n\nA recall works only for recipients in your organization, and only when its settings allow it. Outlook then sends you a recall report. Bareed can't tell you whether the recall worked.").into(),
                    "Continue",
                );
            }
            "Open protected message" => {
                if self.current().provider != "outlook" || self.selected_id.is_empty() {
                    return Some(Err(tr("Select a message first.").into()));
                }
                let id = self.selected_id.clone();
                self.microsoft_resources(ui);
                return Some(Ok(Some(
                    self.exchange_job(json!({"action":"message","id":id})),
                )));
            }
            _ => return None,
        }
        Some(Ok(None))
    }

    /// Whether the open message is one Outlook may be able to recall.
    pub(super) fn can_recall(&self) -> bool {
        self.section == "Mail"
            && self.microsoft_work()
            && !self.selected_id.is_empty()
            && self.selected["remote"]
                .as_str()
                .is_some_and(|r| !r.is_empty())
            && self
                .current()
                .folders
                .iter()
                .any(|f| f.2 == "sent" && self.selected["folder"] == f.0.as_str())
    }

    pub(super) fn key_manager(&mut self, account: &str, ui: &Desktop) -> Result<()> {
        if !self
            .accounts
            .iter()
            .any(|a| a.id == account && matches!(a.provider.as_str(), "imap" | "outlook"))
        {
            return Err(tr("This account doesn't use saved keys.").into());
        }
        let keys = trust::list(&ring(account)?.0);
        tracing::info!(
            event = "protection.keys_listed",
            keys = keys.len(),
            "Opened the key manager"
        );
        let entries: Vec<(String, String)> = keys
            .iter()
            .map(|k| {
                let mut parts = vec![safe_address(&val(k, "/address")), val(k, "/scheme")];
                if k["private"] == true {
                    parts.push(tr("Private key").into());
                }
                if k["revoked"] == true {
                    parts.push(tr("Revoked").into());
                } else if k["expired"] == true {
                    parts.push(tr("Expired").into());
                } else if k["expires"].is_i64() {
                    parts.push(tr1("Until {}", &day(&k["expires"])));
                }
                // The end is what people compare first.
                let print = val(k, "/fingerprint");
                let end: Vec<&str> = print.split(' ').rev().take(4).collect();
                let end: Vec<&str> = end.into_iter().rev().collect();
                parts.push(isolate_ltr(&end.join(" ")));
                (
                    format!("{}\n{}", val(k, "/scheme"), val(k, "/address")),
                    parts.join(" · "),
                )
            })
            .collect();
        let mut actions = vec![("import".to_owned(), tr("Import keys…").to_owned())];
        let mut fields = vec![];
        if !entries.is_empty() {
            for (key, text) in [
                ("export", tr("Export public key…")),
                ("revoke", tr("Revoke")),
                ("allow", tr("Trust again")),
                ("remove", tr("Remove")),
            ] {
                actions.push((key.into(), text.into()));
            }
            fields.push(choose_mapped("Key", &entries));
        }
        fields.push(choose_mapped("Action", &actions));
        let note = if entries.is_empty() {
            tr("No keys are saved for this account. Import files named with the email address and .crt, .key or .asc.")
        } else {
            tr("Bareed picks a recipient's key by email address when you encrypt a message.")
        };
        self.key_page(ui, "keys", FORM, fields, note.into(), "Continue");
        self.draft_base["account"] = json!(account);
        Ok(())
    }

    pub(super) fn submit_security(&mut self, ui: &Desktop) -> Result<Option<Value>> {
        let account = val(&self.draft_base, "/account");
        // The key list may be another account's; the rest is about the open
        // message.
        if self.draft_base["page"] != "keys" && self.current().id != account {
            return Err(tr("Account not found").into());
        }
        let store = crate::DB
            .with(|c| c.borrow().clone())
            .ok_or(tr("Account not found"))?;
        match self.draft_base["page"].as_str() {
            Some("recall") => {
                let id = val(&self.draft_base, "/messageId");
                self.recall_page(ui);
                return Ok(Some(self.exchange_job(json!({"action":"recall","id":id}))));
            }
            Some("pin") => {
                let found = self.open_trust();
                let (signer, pem) = (val(&found, "/signer"), val(&found, "/certificate"));
                store
                    .change_protection(&account, |ring| {
                        trust::change(ring, &signer, "S/MIME", "pin", &pem)
                    })
                    .map_err(|_| tr("Cannot trust this certificate. It may be expired or belong to another address."))?;
                self.keys_changed(ui);
                self.close_form(ui);
                ui.set_status(tr("Signer trusted for this account.").into());
            }
            Some("keys") => {
                let last = self.fields.len().saturating_sub(1);
                let action = self.form_value(last);
                let chosen = if last == 0 {
                    String::new()
                } else {
                    self.form_value(0)
                };
                let (scheme, address) = chosen.split_once('\n').unwrap_or_default();
                match action.as_str() {
                    "import" => self.import_keys(&account, ui),
                    "export" => {
                        let (kind, text) = trust::export(&ring(&account)?.0, address, scheme)
                            .map_err(|_| tr("Cannot export this key."))?;
                        let name: String = address
                            .chars()
                            .map(|c| {
                                if c.is_alphanumeric() || "@.-_+".contains(c) {
                                    c
                                } else {
                                    '_'
                                }
                            })
                            .collect();
                        self.export_key(format!("{name}.{kind}"), text, ui);
                    }
                    "revoke" | "allow" | "remove" => {
                        store
                            .change_protection(&account, |ring| {
                                trust::change(ring, address, scheme, &action, "")
                            })
                            .map_err(|_| tr("Cannot change this key."))?;
                        self.keys_changed(ui);
                        self.key_manager(&account, ui)?;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(None)
    }

    /// Messages checked with the old keys are checked again.
    fn keys_changed(&mut self, ui: &Desktop) {
        let shown = self.selected.clone();
        if self.section == "Mail" && shown.is_object() {
            self.show_security(&shown, ui);
        }
    }

    fn import_keys(&mut self, account: &str, ui: &Desktop) {
        let Some(store) = crate::DB.with(|c| c.borrow().clone()) else {
            return;
        };
        let picker = rfd::AsyncFileDialog::new()
            .set_parent(&ui.window().window_handle())
            .set_title(tr("Import trusted certificates and keys"))
            .add_filter(tr("Protection files"), &["crt", "key", "asc"])
            .pick_files();
        let (weak, account) = (ui.as_weak(), account.to_owned());
        self.close_form(ui);
        std::thread::spawn(move || {
            let Some(files) = crate::attachments::block_on(picker) else {
                return;
            };
            let paths = files.iter().map(|f| f.path().to_owned()).collect();
            let saved = store.import_protection(&account, paths).is_ok();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if saved {
                    recheck(&ui);
                }
                ui.set_status(
                    tr(if saved {
                        "Protection files saved for this account."
                    } else {
                        "Cannot import. Check the file format and mailbox name."
                    })
                    .into(),
                );
            });
        });
    }

    fn export_key(&mut self, name: String, text: String, ui: &Desktop) {
        let picker = rfd::AsyncFileDialog::new()
            .set_parent(&ui.window().window_handle())
            .set_file_name(name)
            .save_file();
        let weak = ui.as_weak();
        self.close_form(ui);
        std::thread::spawn(move || {
            let Some(file) = crate::attachments::block_on(picker) else {
                return;
            };
            let saved = std::fs::write(file.path(), text).is_ok();
            tracing::info!(
                event = "protection.key_exported",
                success = saved,
                "Exported a public key"
            );
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_status(
                    tr(if saved {
                        "Public key exported."
                    } else {
                        "Cannot export this key."
                    })
                    .into(),
                );
            });
        });
    }
}
