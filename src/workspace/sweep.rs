//! Two-tab Sweep dialog (Server tab matching Outlook's Sweep + enhanced Local tab).
use super::*;
use crate::server_rules::{quote as sieve_quote, Script};

/// Outlook-style radio options on the Server tab, in Outlook's exact order.
pub(crate) const SERVER_OPTION_ALL_NOW: i32 = 0;
pub(crate) const SERVER_OPTION_ALL_FUTURE: i32 = 1;
pub(crate) const SERVER_OPTION_KEEP_LATEST: i32 = 2;
pub(crate) const SERVER_OPTION_OLDER_THAN_10: i32 = 3;

/// Active Sweep dialog state kept on `Workspace`.
#[derive(Clone, Debug, Default)]
pub(crate) struct SweepState {
    pub(crate) account: String,
    pub(crate) folder_id: String,
    pub(crate) folder_name: String,
    pub(crate) sender: String,
    pub(crate) domain: Option<String>,
    pub(crate) server_label: Option<String>,
    /// `"server"` or `"local"`.
    pub(crate) tab: String,
    /// Server tab radio index (`0..=3`).
    pub(crate) server_option: i32,
    /// Destination folder choices as `(id, display_name, role)`.
    pub(crate) dest_folders: Vec<(String, String, String)>,
    /// Selected destination index for Server tab.
    pub(crate) server_dest_index: usize,
    /// Local tab state.
    pub(crate) match_domain: bool,
    /// `"this"` or `"all"` (`"*"`).
    pub(crate) folder_scope: String,
    /// `"all"`, `"keep-latest"`, or `"older-than"`.
    pub(crate) keep_mode: String,
    pub(crate) keep_n: String,
    pub(crate) older_days: String,
    /// `"move"`, `"delete"`, `"archive"`, or `"mark-read-move"`.
    pub(crate) local_action: String,
    pub(crate) local_dest_index: usize,
    /// `false` = now only, `true` = now and future messages.
    pub(crate) always: bool,
    /// Preview state.
    pub(crate) preview_rev: u64,
    pub(crate) preview_count: Option<usize>,
    /// The messages that count stands for, so a Sweep moves those and no others.
    pub(crate) preview_ids: Value,
    pub(crate) existing_rule_id: Option<String>,
    pub(crate) existing_rule_name: Option<String>,
    /// The folder of that rule, when it isn't the one being swept.
    pub(crate) existing_rule_folder: Option<String>,
    pub(crate) update_existing: bool,
    /// Whether the reader chose `update_existing`; until then it follows the
    /// rule found.
    pub(crate) update_chosen: bool,
    /// Whether the server tab currently needs OAuth consent to create rules.
    pub(crate) needs_consent: bool,
    /// Optional server error / notice shown inside the Server tab.
    pub(crate) server_error: String,
    /// Deferred local preview request waiting to be dispatched by `main.rs`.
    pub(crate) pending_preview: Option<Value>,
    /// Deferred preference save request (`sweep-tab`) waiting for `main.rs`.
    pub(crate) pending_tab_save: Option<Value>,
}

/// Returns the Server tab's label for `account` if its provider implements
/// `ServerRules` (and has not been detected as unsupported ManageSieve), or
/// `None` to hide the Server tab.
pub(crate) fn server_tab_label(account: &Account, cache: Option<&Value>) -> Option<&'static str> {
    if cache.is_some_and(|v| v["unsupported"] == true) {
        return None;
    }
    match account.provider.as_str() {
        "outlook" => Some("Outlook"),
        "proton-native" => Some("Proton"),
        "imap" if account.google => Some("Gmail"),
        "imap" if !account.gmail && !account.bridge => Some("Server"),
        _ => None,
    }
}

/// The address a server rule matches. Servers compare it ignoring case, and
/// folding a look-alike (a Kelvin sign for `k`) would name the genuine sender,
/// so the rule would move or delete that person's mail: refused instead.
fn server_rule_sender(sender: &str) -> Result<String> {
    use crate::junk::{RawSender, SenderCheck};
    match RawSender::new(sender).check_trust() {
        SenderCheck::Empty => Ok(String::new()),
        SenderCheck::Trusted(key) => Ok(key.as_str().to_owned()),
        SenderCheck::Forbidden => Err(crate::i18n::tr(
            "This sender's address uses look-alike characters, so a server rule could catch someone else's mail. Use the Local tab.",
        )
        .into()),
    }
}

/// Builds the server-rules `change` payload (and whether a newly created
/// ManageSieve script must be activated afterwards) for Outlook's
/// `"Move all messages from the <folder> folder and any future messages"`
/// option.
pub(crate) fn build_server_sweep_change(
    account: &Account,
    sender: &str,
    dest_id: &str,
    dest_name: &str,
    dest_role: &str,
    cache: Option<&Value>,
) -> Result<(Value, bool)> {
    let sender = server_rule_sender(sender)?;
    if sender.is_empty() {
        return Err(crate::i18n::tr("Choose a sender in this folder.").into());
    }
    let rule_name = format!("Sweep: {sender}");
    match account.provider.as_str() {
        "outlook" => {
            let next_seq = cache
                .and_then(|d| d["rules"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|r| r["sequence"].as_u64())
                .max()
                .unwrap_or(0)
                + 1;
            let actions = if dest_role == "trash" {
                json!({"delete": true})
            } else {
                json!({"moveToFolder": dest_id})
            };
            let patch = json!({
                "displayName": rule_name,
                "sequence": next_seq,
                "isEnabled": true,
                "conditions": {
                    "fromAddresses": [{"emailAddress": {"address": sender}}]
                },
                "actions": actions,
            });
            Ok((json!({"kind": "create", "before": Value::Null, "patch": patch}), false))
        }
        "imap" if account.google => {
            let action = match dest_role {
                "trash" => json!({"addLabelIds": ["TRASH"]}),
                "junk" => json!({"addLabelIds": ["SPAM"]}),
                "archive" | "all" => json!({"removeLabelIds": ["INBOX"]}),
                _ => {
                    let labels = cache.and_then(|d| d["capabilities"]["labels"].as_object());
                    let found = labels.and_then(|map| {
                        map.iter()
                            .find(|(id, name)| {
                                id.starts_with("Label_")
                                    && (name.as_str() == Some(dest_name)
                                        || name.as_str() == Some(dest_id)
                                        || name
                                            .as_str()
                                            .is_some_and(|n| n.eq_ignore_ascii_case(dest_name))
                                        || name
                                            .as_str()
                                            .is_some_and(|n| n.eq_ignore_ascii_case(dest_id)))
                            })
                            .map(|(id, _)| id.clone())
                    });
                    let Some(label_id) = found else {
                        return Err(crate::i18n::tr(
                            "Couldn't match that folder to a Gmail label. Refresh server rules or choose Trash or Archive.",
                        )
                        .into());
                    };
                    json!({"addLabelIds": [label_id], "removeLabelIds": ["INBOX"]})
                }
            };
            let patch = json!({
                "criteria": {"from": sender},
                "action": action,
            });
            Ok((json!({"kind": "create", "before": Value::Null, "patch": patch}), false))
        }
        "proton-native" => {
            let target = match dest_role {
                "trash" => "trash",
                "archive" => "archive",
                "junk" => "spam",
                "inbox" => "inbox",
                _ => dest_name,
            };
            let script = format!(
                "require [\"fileinto\"];\r\nif address :is \"From\" {} {{\r\n  fileinto {};\r\n}}",
                sieve_quote(&sender),
                sieve_quote(target),
            );
            let patch = json!({
                "Name": rule_name,
                "Sieve": script,
            });
            Ok((json!({"kind": "create", "before": Value::Null, "patch": patch}), false))
        }
        "imap" if !account.gmail && !account.bridge => sieve_sweep_change(&sender, dest_id, cache),
        _ => Err(crate::i18n::tr("This account doesn't support server rules.").into()),
    }
}

/// The Sweep rule for a server that runs one script at a time: added to the
/// script it runs, or a new script, to be turned on once made (`true`).
/// `cache` is the server's rules list.
pub(crate) fn sieve_sweep_change(sender: &str, dest_id: &str, cache: Option<&Value>) -> Result<(Value, bool)> {
    let sender = server_rule_sender(sender)?;
    let dest_id = dest_id.trim();
    if sender.is_empty() || dest_id.is_empty() {
        return Err(crate::i18n::tr("Choose a sender in this folder.").into());
    }
    let block = format!(
        "if address :is \"From\" {} {{\r\n  fileinto {};\r\n  stop;\r\n}}",
        sieve_quote(&sender),
        sieve_quote(dest_id),
    );
    let rules = cache
        .and_then(|d| d["rules"].as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let caps = cache
        .and_then(|d| d["capabilities"]["sieve"].as_str())
        .unwrap_or("fileinto");
    if let Some(active) = rules.iter().find(|r| r["enabled"] == true) {
        let existing = active["script"].as_str().unwrap_or("");
        if Script::parse(existing).is_err() {
            return Err(crate::i18n::tr(
                "Your active Sieve script couldn't be updated automatically. Use the Local tab or edit it in Rules.",
            )
            .into());
        }
        let mut appended = server::append_sieve_rule(existing, &block, caps)?;
        let ast = Script::parse(&appended)?;
        if !ast
            .required()
            .iter()
            .any(|r| r.eq_ignore_ascii_case("fileinto"))
        {
            appended.insert_str(0, "require \"fileinto\";\r\n");
        }
        return Ok((
            json!({
                "kind": "update",
                "before": active,
                "patch": {"script": appended},
            }),
            false,
        ));
    }
    let mut script_name = "bareed".to_owned();
    if rules.iter().any(|r| r["id"] == script_name.as_str()) {
        for n in 1..=999 {
            let cand = format!("bareed-sweep-{n}");
            if !rules.iter().any(|r| r["id"] == cand.as_str()) {
                script_name = cand;
                break;
            }
        }
    }
    let full = format!("require [\"fileinto\"];\r\n{block}\r\n");
    Ok((
        json!({
            "kind": "create",
            "before": Value::Null,
            "patch": {"id": script_name, "script": full},
        }),
        true,
    ))
}

/// Plain-sentence explanation when an Outlook Sweep option cannot be kept
/// running on the server on its own (`keep-latest` or `older-than-10`).
pub(crate) fn server_unsupported_option_note(server_label: &str) -> String {
    if server_label == "Server" {
        crate::i18n::tr(
            "This server can't keep this rule running on its own, so Bareed can save it as a local rule instead.",
        )
        .to_owned()
    } else {
        crate::i18n::tr1(
            "{} can't keep this rule running on its own, so Bareed can save it as a local rule instead.",
            &crate::bidi::safe_identity(server_label),
        )
    }
}

/// Formats the live preview line above the Sweep button on the Local tab.
pub(crate) fn format_sweep_preview(action: &str, count: usize) -> String {
    match action {
        "delete" => crate::i18n::tr_n(
            "This deletes {} message now.",
            "This deletes {} messages now.",
            count as i64,
        ),
        "archive" => crate::i18n::tr_n(
            "This archives {} message now.",
            "This archives {} messages now.",
            count as i64,
        ),
        _ => crate::i18n::tr_n(
            "This moves {} message now.",
            "This moves {} messages now.",
            count as i64,
        ),
    }
}

impl SweepState {
    /// The rule found was for another sender or folder: look again.
    fn forget_existing_rule(&mut self) {
        self.existing_rule_id = None;
        self.existing_rule_name = None;
        self.existing_rule_folder = None;
        self.update_existing = false;
        self.update_chosen = false;
    }
}

/// Extracts the raw sender address for Sweep from a selected message record.
/// Trims only ordinary ASCII spaces (`' '`) so Unicode whitespace and look-alike
/// characters (such as ideographic space `\u{3000}`, zero-width characters, or
/// Kelvin sign `\u{212A}`) are never stripped or folded into another person's address.
pub(crate) fn extract_sweep_sender(v: &Value) -> Option<String> {
    let sender = crate::junk::RawSender::from_message(v)
        .as_raw()
        .trim_matches(' ')
        .to_owned();
    (!sender.trim().is_empty()).then_some(sender)
}

impl Workspace {
    /// Opens the two-tab Sweep dialog for the currently selected message.
    pub(super) fn open_sweep_dialog(&mut self, v: &Value, ui: &Desktop) -> Result<()> {
        let Some(cur_folder) = self
            .current()
            .folders
            .iter()
            .find(|f| f.0 == self.folder && crate::store::physical_folder(&f.2, f.3))
            .cloned()
        else {
            return Err(crate::i18n::tr("Choose a physical folder to Sweep.").into());
        };
        let Some(sender) = extract_sweep_sender(v).filter(|_| v["folder"] == self.folder) else {
            return Err(crate::i18n::tr("Choose a sender in this folder.").into());
        };
        let mut folders: Vec<(String, String, String)> = self
            .destinations("Sweep")
            .into_iter()
            .map(|f| {
                (
                    f.0.clone(),
                    crate::rules::format_folder_path(&f.0, &f.1, &f.2),
                    f.2.clone(),
                )
            })
            .collect();
        folders.sort_by_key(|f| f.2 != "trash");
        if folders.is_empty() {
            return Err(crate::i18n::tr("No destination folder available.").into());
        }
        let account_id = self.current().id.clone();
        let cache = self.server.cache.get(&account_id).map(|(_, d)| d);
        let server_label = server_tab_label(self.current(), cache).map(str::to_owned);
        let saved_tab = self.sweep_tabs.get(&account_id).map(String::as_str);
        let tab = if server_label.is_some() {
            match saved_tab {
                Some("local") => "local",
                _ => "server",
            }
        } else {
            "local"
        };
        let needs_consent = self
            .server
            .last_errors
            .get(&account_id)
            .is_some_and(|(_, consent)| *consent);
        let folder_display =
            crate::rules::format_folder_path(&cur_folder.0, &cur_folder.1, &cur_folder.2);
        let domain = crate::rules::sender_domain(&sender);
        let state = SweepState {
            account: account_id.clone(),
            folder_id: cur_folder.0,
            folder_name: folder_display,
            sender: sender.clone(),
            domain,
            server_label: server_label.clone(),
            tab: tab.to_owned(),
            server_option: SERVER_OPTION_ALL_NOW,
            dest_folders: folders,
            server_dest_index: 0,
            match_domain: false,
            folder_scope: "this".into(),
            keep_mode: "all".into(),
            keep_n: "1".into(),
            older_days: "10".into(),
            local_action: "move".into(),
            local_dest_index: 0,
            always: false,
            preview_rev: 0,
            preview_count: None,
            preview_ids: Value::Null,
            existing_rule_id: None,
            existing_rule_name: None,
            existing_rule_folder: None,
            update_existing: false,
            update_chosen: false,
            needs_consent,
            server_error: String::new(),
            pending_preview: None,
            pending_tab_save: None,
        };
        self.sweep = Some(state);
        self.draft_base = json!({"folder": self.folder, "sender": sender});
        self.dialog(ui, "Sweep", vec![], None, &["Cancel", "Sweep"]);
        ui.set_form_title(
            crate::i18n::tr1("Sweep messages from {}", &crate::bidi::safe_address(&sender)).into(),
        );
        // Queue a background server-rules list if the Server tab is shown and
        // cache isn't loaded yet, so labels/active Sieve/ManageSieve support/
        // consent status are ready before the user hits Sweep.
        if server_label.is_some() && !self.server.cache.contains_key(&account_id) {
            self.queue_rule_load(&account_id, false);
        }
        self.queue_sweep_preview();
        self.sync_sweep_ui(ui);
        Ok(())
    }

    /// Synchronizes all Slint properties for the two-tab Sweep dialog.
    pub(super) fn sync_sweep_ui(&self, ui: &Desktop) {
        let Some(s) = self.sweep.as_ref() else {
            return;
        };
        let has_server = s.server_label.is_some();
        let server_label = s.server_label.as_deref().unwrap_or("");
        ui.set_sweep_has_server(has_server);
        ui.set_sweep_server_label(crate::i18n::tr_str(server_label).into());
        ui.set_sweep_tab(s.tab.as_str().into());
        ui.set_sweep_server_option(s.server_option);

        let folder_safe = crate::bidi::safe_identity(&s.folder_name);
        let opts = vec![
            SharedString::from(crate::i18n::tr1(
                "Move all messages from the {} folder",
                &folder_safe,
            )),
            SharedString::from(crate::i18n::tr1(
                "Move all messages from the {} folder and any future messages",
                &folder_safe,
            )),
            SharedString::from(crate::i18n::tr1(
                "Always keep the latest message and move the rest from the {} folder",
                &folder_safe,
            )),
            SharedString::from(crate::i18n::tr1(
                "Always move messages older than 10 days from the {} folder",
                &folder_safe,
            )),
        ];
        ui.set_sweep_server_options(model(opts));

        let dest_labels: Vec<SharedString> = s
            .dest_folders
            .iter()
            .map(|(_, label, _)| SharedString::from(label.as_str()))
            .collect();
        ui.set_sweep_destinations(model(dest_labels));
        let srv_dest_name = s
            .dest_folders
            .get(s.server_dest_index)
            .map(|(_, l, _)| l.as_str())
            .unwrap_or("");
        ui.set_sweep_server_dest(srv_dest_name.into());

        let server_unsupported =
            matches!(s.server_option, SERVER_OPTION_KEEP_LATEST | SERVER_OPTION_OLDER_THAN_10);
        let server_note = if s.tab == "server" && server_unsupported {
            server_unsupported_option_note(server_label)
        } else if s.tab == "server" && s.needs_consent && s.server_option == SERVER_OPTION_ALL_FUTURE
        {
            crate::i18n::tr(crate::server_rules::CONSENT).to_owned()
        } else if s.tab == "server" && !s.server_error.is_empty() {
            s.server_error.clone()
        } else {
            String::new()
        };
        ui.set_sweep_server_note(server_note.into());
        ui.set_sweep_server_fallback(s.tab == "server" && server_unsupported);
        ui.set_sweep_needs_consent(
            s.tab == "server" && s.needs_consent && s.server_option == SERVER_OPTION_ALL_FUTURE,
        );

        // Local tab properties.
        ui.set_sweep_sender_text(
            crate::i18n::tr1("From is {}", &crate::bidi::safe_address(&s.sender)).into(),
        );
        ui.set_sweep_has_domain(s.domain.is_some());
        ui.set_sweep_domain_label(
            s.domain
                .as_deref()
                .map(|d| crate::i18n::tr1("Match everyone at @{}", &crate::bidi::safe_identity(d)))
                .unwrap_or_default()
                .into(),
        );
        ui.set_sweep_match_domain(s.match_domain);

        let folder_choices = vec![
            SharedString::from(crate::i18n::tr1("This folder ({})", &folder_safe)),
            SharedString::from(crate::i18n::tr("Every folder")),
        ];
        ui.set_sweep_folder_choices(model(folder_choices.clone()));
        ui.set_sweep_folder_value(
            if s.folder_scope == "all" {
                folder_choices[1].clone()
            } else {
                folder_choices[0].clone()
            },
        );

        let keep_choices = vec![
            SharedString::from(crate::i18n::tr("All messages")),
            SharedString::from(crate::i18n::tr("All except the latest")),
            SharedString::from(crate::i18n::tr("Only messages older than")),
        ];
        ui.set_sweep_keep_choices(model(keep_choices.clone()));
        ui.set_sweep_keep_value(match s.keep_mode.as_str() {
            "keep-latest" => keep_choices[1].clone(),
            "older-than" => keep_choices[2].clone(),
            _ => keep_choices[0].clone(),
        });
        ui.set_sweep_keep_mode(s.keep_mode.as_str().into());
        ui.set_sweep_keep_n(s.keep_n.as_str().into());
        ui.set_sweep_older_days(s.older_days.as_str().into());

        let action_choices = vec![
            SharedString::from(crate::i18n::tr("Move to folder")),
            SharedString::from(crate::i18n::tr("Delete")),
            SharedString::from(crate::i18n::tr("Archive")),
            SharedString::from(crate::i18n::tr("Mark read and move")),
        ];
        ui.set_sweep_action_choices(model(action_choices.clone()));
        ui.set_sweep_action_value(match s.local_action.as_str() {
            "delete" => action_choices[1].clone(),
            "archive" => action_choices[2].clone(),
            "mark-read-move" => action_choices[3].clone(),
            _ => action_choices[0].clone(),
        });
        ui.set_sweep_action_needs_folder(matches!(
            s.local_action.as_str(),
            "move" | "mark-read-move"
        ));
        let local_dest_name = s
            .dest_folders
            .get(s.local_dest_index)
            .map(|(_, l, _)| l.as_str())
            .unwrap_or("");
        ui.set_sweep_local_dest(local_dest_name.into());

        let when_choices = vec![
            SharedString::from(crate::i18n::tr("Now only")),
            SharedString::from(crate::i18n::tr("Now and future messages")),
        ];
        ui.set_sweep_when_choices(model(when_choices.clone()));
        ui.set_sweep_when_value(if s.always {
            when_choices[1].clone()
        } else {
            when_choices[0].clone()
        });

        // Duplicate Sweep rule update offer.
        let show_dup = s.existing_rule_id.is_some()
            && ((s.tab == "local" && s.always) || (s.tab == "server" && server_unsupported && !s.match_domain));
        let existing_name = crate::bidi::safe_identity(s.existing_rule_name.as_deref().unwrap_or(""));
        ui.set_sweep_dup_notice(if show_dup {
            match &s.existing_rule_folder {
                Some(folder) => crate::i18n::tr2(
                    "A Sweep rule already exists ({}) for another folder: {}.",
                    &existing_name,
                    &crate::bidi::safe_identity(folder),
                ),
                None => crate::i18n::tr1("A Sweep rule already exists ({}).", &existing_name),
            }
            .into()
        } else {
            "".into()
        });
        ui.set_sweep_update_existing(s.update_existing);

        // Live preview above the Sweep button on the Local tab.
        let preview_text = if s.tab == "local" {
            match s.preview_count {
                Some(n) => format_sweep_preview(&s.local_action, n),
                None => crate::i18n::tr("Counting matching messages…").to_owned(),
            }
        } else {
            String::new()
        };
        ui.set_sweep_preview(preview_text.into());

        // Footer buttons and height.
        let actions: &[&str] = if s.tab == "server" {
            if s.needs_consent && s.server_option == SERVER_OPTION_ALL_FUTURE {
                &["Cancel", "Reconnect"]
            } else if server_unsupported {
                &["Cancel", "Save locally"]
            } else {
                &["Cancel", "Sweep"]
            }
        } else {
            &["Cancel", "Sweep"]
        };
        ui.set_form_actions(strings(actions));
        ui.set_form_height(if s.tab == "local" { 560.0 } else { 440.0 });
    }

    /// Builds a Local tab `sweep` / `sweep-preview` spec from the current state.
    pub(super) fn build_local_sweep_spec(&self) -> Result<Value> {
        let s = self
            .sweep
            .as_ref()
            .ok_or_else(|| crate::i18n::tr("Sweep dialog is not open."))?;
        let folder = if s.folder_scope == "all" {
            "*".to_owned()
        } else {
            s.folder_id.clone()
        };
        let mut spec = json!({
            "folder": folder,
            "sender": s.sender,
            "matchDomain": s.match_domain,
            "action": s.local_action,
            "always": s.always,
        });
        match s.local_action.as_str() {
            "move" | "mark-read-move" => {
                let (dest_id, _, _) = s
                    .dest_folders
                    .get(s.local_dest_index)
                    .ok_or_else(|| crate::i18n::tr("Choose an available folder."))?;
                spec["destination"] = json!(dest_id);
            }
            "delete" => {
                if let Some(trash) = self.role("trash") {
                    spec["destination"] = json!(trash);
                }
            }
            "archive" => {
                if let Some(arch) = self.role("archive").or_else(|| {
                    (self.current().provider == "imap")
                        .then(|| self.role("all"))
                        .flatten()
                }) {
                    spec["destination"] = json!(arch);
                }
            }
            _ => {}
        }
        match s.keep_mode.as_str() {
            "keep-latest" => {
                let n: u64 = s
                    .keep_n
                    .trim()
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| crate::i18n::tr("Enter a whole number greater than 0."))?;
                spec["keepLatest"] = json!(n);
            }
            "older-than" => {
                let days: u64 = s
                    .older_days
                    .trim()
                    .parse()
                    .ok()
                    .filter(|&d| d > 0)
                    .ok_or_else(|| crate::i18n::tr("Enter a whole number greater than 0."))?;
                spec["olderThanDays"] = json!(days);
            }
            _ => {
                spec["scope"] = json!("All messages");
            }
        }
        if s.always && s.update_existing {
            if let Some(id) = &s.existing_rule_id {
                spec["updateRuleId"] = json!(id);
            }
        }
        Ok(spec)
    }

    /// Queues a non-destructive `sweep-preview` request for the current Local
    /// tab settings.
    pub(super) fn queue_sweep_preview(&mut self) {
        let spec = self.build_local_sweep_spec();
        if let Some(s) = self.sweep.as_mut() {
            // What was counted is for other settings now, and so is any
            // answer still on its way.
            s.preview_count = None;
            s.preview_ids = Value::Null;
            s.preview_rev = s.preview_rev.wrapping_add(1);
            s.pending_preview = None;
            let Ok(spec) = spec else { return };
            s.pending_preview = Some(json!({
                "op": "sweep-preview",
                "account": s.account,
                "revision": s.preview_rev,
                "body": spec,
            }));
        }
    }

    /// Takes a pending `sweep-preview` request for `main.rs` to run on the
    /// local worker.
    pub fn take_pending_sweep_preview(&mut self) -> Option<Value> {
        self.sweep.as_mut()?.pending_preview.take()
    }

    /// Takes a pending `sweep-tab` preference save request for `main.rs`.
    pub fn take_pending_sweep_tab_save(&mut self) -> Option<Value> {
        self.sweep.as_mut()?.pending_tab_save.take()
    }

    /// Applies the result of a `sweep-preview` job to the open Sweep dialog.
    pub fn finish_sweep_preview(&mut self, result: Value, ui: &Desktop) {
        let Some(s) = self.sweep.as_mut() else {
            return;
        };
        if let Some(rev) = result["revision"].as_u64() {
            if rev != s.preview_rev {
                return;
            }
        }
        s.preview_count = result["count"].as_u64().map(|n| n as usize);
        s.preview_ids = result["ids"].clone();
        s.existing_rule_folder = result["existingRuleFolder"]
            .as_str()
            .filter(|f| *f != if s.folder_scope == "all" { "*" } else { s.folder_id.as_str() })
            .map(str::to_owned);
        if !s.update_chosen {
            s.update_existing = result["existingRuleSame"] == true;
        }
        s.existing_rule_id = result["existingRuleId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        s.existing_rule_name = result["existingRuleName"]
            .as_str()
            .filter(|n| !n.is_empty())
            .map(str::to_owned);
        if let Some(folder) = self.sweep.as_ref().and_then(|s| s.existing_rule_folder.clone()) {
            let label = crate::rules::format_rule_folder_scope(&json!({"folder": folder}), &self.current().folders);
            if let Some(s) = self.sweep.as_mut() {
                s.existing_rule_folder = Some(label);
            }
        }
        self.sync_sweep_ui(ui);
    }

    /// Refreshes the open Sweep dialog when a background server-rules list or
    /// error arrives (e.g. hiding the Server tab if ManageSieve turned out to
    /// be unsupported, or displaying the consent banner if consent is missing).
    pub(super) fn refresh_sweep_after_server_list(&mut self, account: &str, ui: &Desktop) {
        let Some(s) = self.sweep.as_mut() else {
            return;
        };
        if s.account != account || ui.get_form() != "Sweep" {
            return;
        }
        let cache = self.server.cache.get(account).map(|(_, d)| d);
        let acct = self.accounts.iter().find(|a| a.id == account);
        let next_label = acct.and_then(|a| server_tab_label(a, cache)).map(str::to_owned);
        s.server_label = next_label.clone();
        if next_label.is_none() && s.tab == "server" {
            s.tab = "local".into();
        }
        s.needs_consent = self
            .server
            .last_errors
            .get(account)
            .is_some_and(|(_, consent)| *consent);
        self.sync_sweep_ui(ui);
    }

    /// Handles interactive changes inside the two-tab Sweep dialog (`sweep_change` callback).
    pub fn sweep_change(&mut self, kind: &str, value: &str, ui: &Desktop) {
        let Some(s) = self.sweep.as_mut() else {
            return;
        };
        let mut need_preview = false;
        match kind {
            "tab" => {
                if value == "server" && s.server_label.is_none() {
                    return;
                }
                if matches!(value, "server" | "local") && s.tab != value {
                    s.tab = value.to_owned();
                    s.server_error.clear();
                    let acct = s.account.clone();
                    s.pending_tab_save = Some(json!({
                        "op": "sweep-tab",
                        "account": acct,
                        "body": {"tab": value},
                    }));
                    self.sweep_tabs.insert(acct, value.to_owned());
                    if value == "local" {
                        need_preview = true;
                    }
                }
            }
            "server-option" => {
                if let Ok(idx) = value.parse::<i32>() {
                    if (0..=3).contains(&idx) {
                        s.server_option = idx;
                        s.server_error.clear();
                    }
                }
            }
            "server-dest" => {
                if let Ok(idx) = value.parse::<usize>() {
                    if idx < s.dest_folders.len() {
                        s.server_dest_index = idx;
                    }
                } else if let Some(idx) = s
                    .dest_folders
                    .iter()
                    .position(|(id, label, _)| id == value || label == value)
                {
                    s.server_dest_index = idx;
                }
            }
            "customize-local" => {
                s.tab = "local".into();
                s.match_domain = false;
                s.forget_existing_rule();
                s.folder_scope = "this".into();
                s.local_action = "move".into();
                s.local_dest_index = s.server_dest_index;
                s.always = true;
                match s.server_option {
                    SERVER_OPTION_KEEP_LATEST => {
                        s.keep_mode = "keep-latest".into();
                        s.keep_n = "1".into();
                    }
                    SERVER_OPTION_OLDER_THAN_10 => {
                        s.keep_mode = "older-than".into();
                        s.older_days = "10".into();
                    }
                    _ => {
                        s.keep_mode = "all".into();
                    }
                }
                let acct = s.account.clone();
                s.pending_tab_save = Some(json!({
                    "op": "sweep-tab",
                    "account": acct,
                    "body": {"tab": "local"},
                }));
                self.sweep_tabs.insert(acct, "local".into());
                need_preview = true;
            }
            "match-domain" => {
                if s.domain.is_some() {
                    s.match_domain = value == "true" || value == "1";
                    s.forget_existing_rule();
                    need_preview = true;
                }
            }
            "folder-scope" => {
                s.forget_existing_rule();
                s.folder_scope = if value == "1" || value == "all" || value == "*" {
                    "all".into()
                } else {
                    "this".into()
                };
                need_preview = true;
            }
            "keep-mode" => {
                s.keep_mode = match value {
                    "1" | "keep-latest" => "keep-latest".into(),
                    "2" | "older-than" => "older-than".into(),
                    _ => "all".into(),
                };
                need_preview = true;
            }
            "keep-n" => {
                s.keep_n = value.to_owned();
                need_preview = true;
            }
            "older-days" => {
                s.older_days = value.to_owned();
                need_preview = true;
            }
            "local-action" => {
                s.local_action = match value {
                    "1" | "delete" => "delete".into(),
                    "2" | "archive" => "archive".into(),
                    "3" | "mark-read-move" => "mark-read-move".into(),
                    _ => "move".into(),
                };
                need_preview = true;
            }
            "local-dest" => {
                if let Ok(idx) = value.parse::<usize>() {
                    if idx < s.dest_folders.len() {
                        s.local_dest_index = idx;
                        need_preview = true;
                    }
                } else if let Some(idx) = s
                    .dest_folders
                    .iter()
                    .position(|(id, label, _)| id == value || label == value)
                {
                    s.local_dest_index = idx;
                    need_preview = true;
                }
            }
            "when" => {
                s.always = value == "1" || value == "future" || value == "true";
                need_preview = true;
            }
            "update-existing" => {
                s.update_existing = value == "true" || value == "1";
                s.update_chosen = true;
                need_preview = true;
            }
            _ => {}
        }
        if need_preview {
            self.queue_sweep_preview();
        }
        self.sync_sweep_ui(ui);
    }

    /// Submits the open Sweep dialog (either Server tab or Local tab).
    pub(super) fn submit_sweep(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let Some(s) = self.sweep.clone() else {
            return Err(crate::i18n::tr("Sweep dialog is not open.").into());
        };
        if action == "Reconnect" {
            let Some(acc) = self.accounts.iter().find(|a| a.id == s.account).cloned() else {
                return Err(crate::i18n::tr("Select an account first.").into());
            };
            self.sweep = None;
            return self.reconnect_account_with(&acc, true, ui);
        }
        if s.tab == "server" {
            let (dest_id, dest_name, dest_role) = s
                .dest_folders
                .get(s.server_dest_index)
                .cloned()
                .ok_or_else(|| crate::i18n::tr("Choose an available folder."))?;
            match s.server_option {
                SERVER_OPTION_ALL_NOW => {
                    let spec = json!({
                        "folder": s.folder_id,
                        "destination": dest_id,
                        "sender": s.sender,
                        "scope": "All messages",
                        "always": false,
                    });
                    return Ok(Some(json!({"op": "sweep", "body": spec})));
                }
                SERVER_OPTION_ALL_FUTURE => {
                    let Some(acc) = self.accounts.iter().find(|a| a.id == s.account).cloned() else {
                        return Err(crate::i18n::tr("Account not found").into());
                    };
                    if s.needs_consent {
                        self.sweep = None;
                        return self.reconnect_account_with(&acc, true, ui);
                    }
                    let cache = self.server.cache.get(&s.account).map(|(_, d)| d);
                    // The server knows the folder by its own name, not by the
                    // one shown here.
                    let dest_name = acc.folders.iter().find(|f| f.0 == dest_id).map_or(dest_name, |f| f.1.clone());
                    let (change, activate_after_create) = build_server_sweep_change(
                        &acc,
                        &s.sender,
                        &dest_id,
                        &dest_name,
                        &dest_role,
                        cache,
                    )?;
                    let move_spec = json!({
                        "folder": s.folder_id,
                        "destination": dest_id,
                        "sender": s.sender,
                        "scope": "All messages",
                        "always": false,
                    });
                    return Ok(Some(json!({
                        "op": "sweep-server",
                        "account": s.account,
                        "change": change,
                        "activateAfterCreate": activate_after_create,
                        "body": move_spec,
                    })));
                }
                SERVER_OPTION_KEEP_LATEST | SERVER_OPTION_OLDER_THAN_10 => {
                    let mut spec = json!({
                        "folder": s.folder_id,
                        "destination": dest_id,
                        "sender": s.sender,
                        "always": true,
                    });
                    if s.server_option == SERVER_OPTION_KEEP_LATEST {
                        spec["keepLatest"] = json!(1);
                    } else {
                        spec["olderThanDays"] = json!(10);
                    }
                    if s.update_existing && !s.match_domain {
                        if let Some(id) = &s.existing_rule_id {
                            spec["updateRuleId"] = json!(id);
                        }
                    }
                    return Ok(Some(json!({"op": "sweep", "body": spec})));
                }
                _ => return Err(crate::i18n::tr("Unknown Sweep option.").into()),
            }
        }
        // Local tab submission.
        let mut spec = self.build_local_sweep_spec()?;
        if s.preview_ids.is_array() {
            spec["ids"] = s.preview_ids.clone();
        }
        Ok(Some(json!({"op": "sweep", "body": spec})))
    }

    /// Shows the server's rules as they are after an undone Sweep took one back.
    pub fn undo_server_rule_done(&mut self, account: &str, listed: &Value, ui: &Desktop) {
        if listed["rules"].is_array() {
            let mut listed = listed.clone();
            listed["conflict"] = json!(false);
            // Not while a form is open: it may be about one of those rules.
            if ui.get_form().is_empty() {
                self.server_result(account, Ok(listed), ui);
            } else {
                self.server.cache.remove(account);
            }
        }
    }

    /// Handles the completion of a `sweep-server` job: updates the server rules
    /// cache (and linked copies!) or surfaces consent/error right in the dialog.
    pub fn finish_sweep_server(
        &mut self,
        account: &str,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) {
        match result {
            Ok(v) if v["ok"] == true => {
                if v["serverRules"]["rules"].is_array() {
                    self.server_result(account, Ok(v["serverRules"].clone()), ui);
                }
                self.sweep = None;
                self.close_form(ui);
                ui.set_show_undo(v["undoable"] == true);
                let _ = self.refresh(ui);
                let note = val(&v, "/note");
                if !note.is_empty() {
                    ui.set_status(note.into());
                }
            }
            Ok(v) => {
                if v["serverRules"]["unsupported"] == true {
                    self.server_result(account, Ok(v["serverRules"].clone()), ui);
                    self.refresh_sweep_after_server_list(account, ui);
                    return;
                }
                let detail = val(&v, "/detail");
                if v["serverRules"]["rules"].is_array() {
                    // What the server has now, so the next try starts from it.
                    let mut listed = v["serverRules"].clone();
                    listed["conflict"] = json!(false);
                    self.server_result(account, Ok(listed), ui);
                }
                if let Some(s) = self.sweep.as_mut() {
                    s.needs_consent = v["needsConsent"] == true;
                    s.server_error = if detail.is_empty() {
                        crate::i18n::tr("Couldn't save the server rule.").to_owned()
                    } else {
                        detail.clone()
                    };
                }
                if v["needsConsent"] == true {
                    self.server
                        .last_errors
                        .insert(account.to_owned(), (detail, true));
                }
                self.sync_sweep_ui(ui);
            }
            Err(e) => {
                if let Some(s) = self.sweep.as_mut() {
                    s.server_error = e.clone();
                }
                self.sync_sweep_ui(ui);
                ui.set_status(e.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::extract_sweep_sender;
    use serde_json::json;

    #[test]
    fn extract_sweep_sender_preserves_unicode_space_and_lookalikes() {
        let msg = |addr: &str| json!({"from": {"emailAddress": {"address": addr}}});

        // Ideographic space U+3000 must NOT be trimmed into clean "kate@example.com"
        // (reverting trim_matches(' ') back to trim() breaks this assertion).
        assert_eq!(
            extract_sweep_sender(&msg("\u{3000}kate@example.com")).as_deref(),
            Some("\u{3000}kate@example.com")
        );
        // Kelvin sign U+212A and zero-width characters must be preserved verbatim.
        assert_eq!(
            extract_sweep_sender(&msg("\u{212A}ate@example.com")).as_deref(),
            Some("\u{212A}ate@example.com")
        );
        assert_eq!(
            extract_sweep_sender(&msg("b\u{200B}ad@example.com")).as_deref(),
            Some("b\u{200B}ad@example.com")
        );
        // Ordinary ASCII spaces on the edges are trimmed normally.
        assert_eq!(
            extract_sweep_sender(&msg("  kate@example.com  ")).as_deref(),
            Some("kate@example.com")
        );
        // Empty or whitespace-only senders return None.
        assert_eq!(extract_sweep_sender(&msg("")), None);
        assert_eq!(extract_sweep_sender(&msg("   ")), None);
        assert_eq!(extract_sweep_sender(&msg("\u{3000}")), None);
    }
}
