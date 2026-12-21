//! Linked copies: a Bareed rule copied from a server rule says which rule it
//! is linked to, is flagged when that rule changes or is deleted, and keeps
//! the versions it had; the server rule says it has a copy.
use super::*;
use crate::server_rules::linked;

/// A linked copy's commands.
pub(crate) const OPEN_SERVER: &str = "Open server rule";
pub(crate) const UNLINK: &str = "Unlink";
/// For a copy whose server rule changed.
pub(crate) const UPDATE: &str = "Update copy";
pub(crate) const KEEP: &str = "Keep my copy as it is";
/// For a copy whose server rule is gone.
pub(crate) const KEEP_UNLINKED: &str = "Keep as unlinked";
/// For one of two copies of a server rule.
pub(crate) const KEEP_COPY: &str = "Keep this copy";
/// A rule's earlier versions, and the form that lists them.
pub(crate) const VERSIONS: &str = "Versions";
/// A server rule's command: shows its copy among the Bareed rules.
pub(crate) const OPEN_COPY: &str = "Open copy";
/// Delete, as a linked copy's toolbar names it.
pub(crate) const DELETE_COPY: &str = "Delete copy";
/// What Keep this copy answers when the other copy was deleted meanwhile.
pub(crate) const OTHER_COPY_GONE: &str = "The other copy is already gone; the rules are being checked again.";
/// The form that asks before the other copy is deleted, and its button.
pub(crate) const KEEP_FORM: &str = "Keep this copy?";
pub(crate) const DELETE_OTHER: &str = "Delete other copy";

/// What the toolbar offers for a Bareed rule: the usual commands, then
/// those of its link and its versions.
pub(super) fn tools(rule: &Value, can_reorder: bool) -> Vec<&'static str> {
    let mut tools = vec!["New", "Edit"];
    if rule["paused"] == true {
        tools.push("Resume");
    }
    tools.extend(["Toggle", "Run rule now", "Run on folder"]);
    if can_reorder {
        tools.extend(["Move up", "Move down"]);
    }
    tools.push(if linked::linked(rule) {
        DELETE_COPY
    } else {
        "Delete"
    });
    if linked::linked(rule) {
        match val(rule, "/source/drift").as_str() {
            "changed" => tools.extend([UPDATE, KEEP, OPEN_SERVER, UNLINK]),
            "deleted" => tools.push(KEEP_UNLINKED),
            // The other copy is the only one of its part: it stays.
            "duplicate" if rule["source"]["twinOnly"] == true => {
                tools.extend([KEEP_UNLINKED, OPEN_SERVER])
            }
            "duplicate" => tools.extend([KEEP_COPY, OPEN_SERVER, UNLINK]),
            _ => tools.extend([OPEN_SERVER, UNLINK]),
        }
    }
    if !linked::history(rule).is_empty() {
        tools.push(VERSIONS);
    }
    tools
}
/// What made a version, as the list of versions says it.
fn how(by: &str) -> &'static str {
    match by {
        "copy" => crate::i18n::tr("Copied from the server rule"),
        "server" => crate::i18n::tr("Updated from the server rule"),
        "edit" => crate::i18n::tr("Changed in Bareed"),
        "restore" => crate::i18n::tr("Restored"),
        "new" => crate::i18n::tr("Made in Bareed"),
        _ => crate::i18n::tr("Earlier version"),
    }
}
/// A version in one line: its number, what made it and when.
fn version_line(version: &Value) -> String {
    let mut parts = vec![
        server::group_digits(version["n"].as_u64().unwrap_or(0) as usize),
        how(&val(version, "/by")).to_owned(),
    ];
    let made = version["at"]
        .as_i64()
        .and_then(|at| chrono::DateTime::from_timestamp(at, 0));
    if let Some(at) = made {
        parts.push(crate::i18n::format_mail_datetime(
            &at.with_timezone(&chrono::Local),
        ));
    }
    parts.join(" · ")
}
/// A version in full: its line, then the rule as it was.
fn version_text(version: &Value) -> String {
    let rule = &version["rule"];
    let (when, then) = rules_view::local_when_do(rule);
    let mut parts = vec![
        version_line(version),
        crate::bidi::safe_identity(&crate::store::display_rule_name(rule)),
        if rule["enabled"] == true {
            crate::i18n::tr("Enabled").to_owned()
        } else {
            crate::i18n::tr("Disabled").to_owned()
        },
    ];
    if !when.is_empty() {
        parts.push(crate::i18n::tr("When it runs:").to_owned());
        parts.extend(when.iter().map(|x| format!("• {}", crate::bidi::strip_bidi_controls(x))));
    }
    if !then.is_empty() {
        parts.push(crate::i18n::tr("What it does:").to_owned());
        parts.extend(then.iter().map(|x| format!("• {}", crate::bidi::strip_bidi_controls(x))));
    }
    parts.join("\n")
}

impl Workspace {
    /// The name the account's server last listed rule `server_id` under.
    fn server_rule_name(&self, account: &str, server_id: &str) -> Option<String> {
        self.server
            .cache
            .get(account)?
            .1["rules"]
            .as_array()?
            .iter()
            .find(|r| server::rid(r) == server_id)
            .map(server::label)
            .filter(|name| !name.trim().is_empty())
    }
    /// What a Bareed rule's details say besides when it runs and what it
    /// does: the server rule it is linked to, why it needs a look, what its
    /// copy left out, and how many versions it keeps. None when there is
    /// nothing to say.
    pub(super) fn link_details(&self, rule: &Value) -> Option<String> {
        let mut parts: Vec<String> = vec![];
        if linked::linked(rule) {
            let account = val(rule, "/source/account");
            let mailbox = self
                .accounts
                .iter()
                .find(|a| a.id == account)
                .map(|a| a.email.clone())
                .filter(|email| !email.is_empty())
                .unwrap_or(account.clone());
            let mailbox = crate::bidi::safe_address(&mailbox);
            parts.push(match self.server_rule_name(&account, linked::server_id(rule)) {
                Some(name) => crate::i18n::tr_fmt(
                    "Linked to the server rule {0} on {1}.",
                    &[&crate::bidi::safe_identity(&name), &mailbox],
                ),
                None => crate::i18n::tr1("Linked to a server rule on {}.", &mailbox),
            });
            let told = match val(rule, "/source/drift").as_str() {
                "changed" => Some((
                    crate::i18n::tr("Server rule changed"),
                    crate::i18n::tr("The server rule changed after this copy was made, and the copy still does what the rule did before. Choose Update copy to bring it up to date, or Keep my copy as it is to leave it."),
                )),
                // The rule is still there: only this copy's part is gone.
                "deleted" if !val(rule, "/source/server").is_empty() => Some((
                    crate::i18n::tr("Server rule part removed"),
                    crate::i18n::tr("The part of the server rule this copy was made from is no longer there. The copy keeps running in Bareed. Choose Keep as unlinked to keep it as a rule of its own, or delete it."),
                )),
                "deleted" => Some((
                    crate::i18n::tr("Server rule deleted"),
                    crate::i18n::tr("The server rule is no longer on the server, and the copy keeps running in Bareed. Choose Keep as unlinked to keep it as a rule of its own, or delete it."),
                )),
                "duplicate" if rule["source"]["twinOnly"] == true => Some((
                    crate::i18n::tr("Two copies of this server rule"),
                    crate::i18n::tr("Another Bareed rule is the only copy of this server rule as it is now, and this copy is an earlier one. Choose Keep as unlinked to keep both as separate rules, or delete this copy."),
                )),
                "duplicate" => Some((
                    crate::i18n::tr("Two copies of this server rule"),
                    crate::i18n::tr("Another Bareed rule is a copy of the same server rule. Choose Keep this copy to delete the other one, or Unlink to keep both as separate rules."),
                )),
                _ => None,
            };
            if let Some((what, why)) = told {
                parts.push([what, why].join("\n"));
            }
        }
        if let Some(note) = rules_import::left_out(rule) {
            parts.push(note);
        }
        let kept = linked::history(rule).len();
        if kept > 0 {
            parts.push(crate::i18n::tr_n_fmt(
                "{0} earlier version is kept. Choose Versions to view or restore it.",
                "{0} earlier versions are kept. Choose Versions to view or restore one.",
                kept as i64,
                &[&server::group_digits(kept)],
            ));
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }
    /// The Bareed rules that are linked copies of `account`'s server rule
    /// `server_id`, by ID and name: from the Bareed rules listed when they
    /// are this account's, and otherwise as the last listing of the
    /// server's rules named them.
    fn rule_copies(&self, account: &str, server_id: &str) -> Vec<(String, String)> {
        let listed: Vec<(String, String)> = if self.current().id == account {
            self.entries
                .iter()
                .filter(|e| !e.rule_source.is_empty())
                .filter_map(|e| {
                    let source: Value = serde_json::from_str(&e.rule_source).ok()?;
                    (source["account"] == account && source["serverId"] == server_id)
                        .then(|| (e.id.clone(), e.title.clone()))
                })
                .collect()
        } else {
            vec![]
        };
        if !listed.is_empty() {
            return listed;
        }
        self.server
            .cache
            .get(account)
            .and_then(|(_, d)| d["copies"].as_array())
            .into_iter()
            .flatten()
            .filter(|c| c["serverId"] == server_id)
            .map(|c| (val(c, "/id"), val(c, "/name")))
            .collect()
    }
    /// What a server rule's details say of its copies among the Bareed
    /// rules. None for a rule that was not copied.
    pub(super) fn copied_note(&self, account: &str, server_id: &str) -> Option<String> {
        if server_id.is_empty() {
            return None;
        }
        let copies = self.rule_copies(account, server_id);
        match copies.as_slice() {
            [] => None,
            [(_, name)] => Some(crate::i18n::tr1(
                "Copied to Bareed rules as {}. Choose Open copy to see it.",
                &crate::bidi::safe_identity(name),
            )),
            several => Some(crate::i18n::tr_n_fmt(
                "Copied to Bareed rules as {0} rule. Choose Open copy to see it.",
                "Copied to Bareed rules as {0} rules. Choose Open copy to see the first.",
                several.len() as i64,
                &[&server::group_digits(several.len())],
            )),
        }
    }
    /// Shows rule row `id` of the Rules pane, whatever the list was
    /// filtered to and whether or not its source was folded shut.
    fn show_rule_row(&mut self, id: &str, source: &str, ui: &Desktop) -> Result<()> {
        self.server.view.filter = "All";
        self.server.view.page.set(0);
        self.server.view.marked.clear();
        let folded = self.server.collapsed.remove(source);
        match self.entries.iter().position(|e| e.id == id) {
            Some(i) if !folded => {
                self.pick(i, ui)?;
                self.sync_rule_list(ui);
            }
            // The row is on its way: it is picked when the list comes.
            _ => {
                self.row_id = id.to_owned();
                self.row_child = false;
                self.refresh(ui)?;
            }
        }
        Ok(())
    }
    /// Open copy, on a server rule: shows its copy among the Bareed rules
    /// of its account, the first when it has several.
    fn open_rule_copy(&mut self, ui: &Desktop) -> Result<()> {
        let Some(row) = self.entries.iter().find(|e| e.id == self.row_id).cloned() else {
            return Ok(());
        };
        let rule = self.server_rule(&row);
        let account = row.folder.clone();
        let Some((id, _)) = self
            .rule_copies(&account, server::rid(&rule))
            .into_iter()
            .next()
        else {
            return Err(crate::i18n::tr("The copy is no longer among the Bareed rules.").into());
        };
        if self.current().id != account {
            // Bareed rules are listed for the mailbox shown.
            let Some(i) = self.accounts.iter().position(|a| a.id == account) else {
                return Ok(());
            };
            self.account = i;
            self.folder = self.role("inbox").unwrap_or_default();
            self.navigate("Rules", ui)?;
        }
        self.show_rule_row(&id, "@rules/", ui)
    }
    /// Open server rule, on a linked copy: shows the rule among its
    /// account's server rules.
    fn open_server_rule(&mut self, rule: &Value, ui: &Desktop) -> Result<()> {
        let account = val(rule, "/source/account");
        let server_id = linked::server_id(rule).to_owned();
        if self.server_rule_name(&account, &server_id).is_none()
            && !self
                .server
                .cache
                .get(&account)
                .and_then(|(_, d)| d["rules"].as_array())
                .is_some_and(|rules| rules.iter().any(|r| server::rid(r) == server_id))
        {
            return Err(crate::i18n::tr(
                "The server rule isn't listed. Refresh the account's server rules and try again.",
            )
            .into());
        }
        let source = server::header(&account);
        self.show_rule_row(&format!("{source}/{server_id}"), &source, ui)
    }
    /// The versions of the rule shown, the newest first, with View and
    /// Restore.
    fn show_versions(&mut self, rule: Value, ui: &Desktop) -> Result<()> {
        let pairs: Vec<(String, String)> = linked::history(&rule)
            .iter()
            .rev()
            .map(|v| (v["n"].as_u64().unwrap_or(0).to_string(), version_line(v)))
            .collect();
        let Some(newest) = linked::history(&rule).last().cloned() else {
            return Err(crate::i18n::tr("This rule has no earlier versions.").into());
        };
        let first = pairs[0].0.clone();
        self.dialog(
            ui,
            VERSIONS,
            vec![choose_mapped_value("Version", &pairs, &first)],
            None,
            &["Cancel", "Restore", "View"],
        );
        ui.set_form_title(
            crate::i18n::tr1(
                "Versions of {}",
                &crate::bidi::safe_identity(&crate::store::display_rule_name(&rule)),
            )
            .into(),
        );
        ui.set_form_message(version_text(&newest).into());
        ui.set_form_height(460.0);
        self.server.versions = Some(rule);
        Ok(())
    }
    /// View and Restore in the list of versions.
    pub(super) fn submit_versions(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let Some(rule) = self.server.versions.clone() else {
            self.close_form(ui);
            return Ok(None);
        };
        let n: u64 = self.form_value(0).parse().unwrap_or(0);
        let Some(version) = linked::history(&rule)
            .iter()
            .find(|v| v["n"].as_u64() == Some(n))
        else {
            return Err(crate::i18n::tr("That version is no longer kept.").into());
        };
        if action != "Restore" {
            ui.set_form_message(version_text(version).into());
            return Ok(None);
        }
        self.server.versions = None;
        self.close_form(ui);
        Ok(Some(json!({
            "op": "rule-link",
            "action": "restore",
            "id": val(&rule, "/id"),
            "version": n,
        })))
    }
    /// The confirmed Keep this copy: the other copy is deleted.
    pub(super) fn submit_keep_copy(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let Some((id, twin)) = self.server.keep_copy.clone() else {
            self.close_form(ui);
            return Ok(None);
        };
        if action != DELETE_OTHER {
            return Ok(None);
        }
        self.server.keep_copy = None;
        self.close_form(ui);
        // The copy the reader was shown is the only one that may go.
        Ok(Some(json!({"op": "rule-link", "action": "keep-copy", "id": id, "twin": twin})))
    }
    /// The commands of a linked copy and of a rule's versions, and Open
    /// copy on a server rule. None for any other command.
    pub(super) fn rules_link_command(
        &mut self,
        action: &str,
        ui: &Desktop,
    ) -> Option<Result<Option<Value>>> {
        if self.section != "Rules" {
            return None;
        }
        if action == OPEN_COPY {
            return Some(self.open_rule_copy(ui).map(|()| None));
        }
        // Delete under the name a linked copy's toolbar gives it.
        if action == DELETE_COPY {
            return Some(self.command("Delete", ui));
        }
        if !matches!(
            action,
            OPEN_SERVER | UNLINK | UPDATE | KEEP | KEEP_UNLINKED | KEEP_COPY | VERSIONS
        ) {
            return None;
        }
        // The Bareed rule picked, once its details are shown.
        let rule = self.selected.clone();
        let id = self.row_id.clone();
        if id.starts_with("@rules/") || !rule.is_object() || self.selected_id != id {
            return Some(Err(crate::i18n::tr("Select an item first.").into()));
        }
        if action == VERSIONS {
            return Some(self.show_versions(rule, ui).map(|()| None));
        }
        if !linked::linked(&rule) {
            return Some(Err(
                crate::i18n::tr("This rule isn't linked to a server rule.").into(),
            ));
        }
        Some(match action {
            OPEN_SERVER => self.open_server_rule(&rule, ui).map(|()| None),
            UNLINK | KEEP_UNLINKED => {
                Ok(Some(json!({"op": "rule-link", "action": "unlink", "id": id})))
            }
            KEEP => Ok(Some(json!({"op": "rule-link", "action": "keep", "id": id}))),
            KEEP_COPY => {
                self.dialog(ui, KEEP_FORM, vec![], None, &["Cancel", DELETE_OTHER]);
                ui.set_form_title(crate::i18n::tr("Keep this copy?").into());
                // The one rule that goes, by name where the list has it.
                let twin = val(&rule, "/source/twin");
                let named = self
                    .entries
                    .iter()
                    .find(|e| !twin.is_empty() && e.id == twin)
                    .map(|e| crate::bidi::safe_identity(&e.title));
                let asked = match named {
                    Some(name) => crate::i18n::tr1(
                        "The other copy, {}, will be deleted. This can't be undone.",
                        &name,
                    ),
                    None => crate::i18n::tr(
                        "The other copy of the same server rule will be deleted. This can't be undone.",
                    )
                    .to_owned(),
                };
                ui.set_form_message(asked.into());
                self.server.keep_copy = Some((id, twin));
                Ok(None)
            }
            _ => {
                let account = val(&rule, "/source/account");
                let name = self
                    .server_rule_name(&account, linked::server_id(&rule))
                    .unwrap_or_else(|| val(&rule, "/name"));
                Ok(Some(json!({
                    "op": "update-rule-copy",
                    "id": id,
                    "name": name,
                })))
            }
        })
    }
    /// A choice about a linked copy or a version finished: shows the rules
    /// as they are now and says what was done.
    pub fn finish_rule_link(
        &mut self,
        account: &str,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) {
        let mut v = match result {
            Ok(v) => v,
            Err(e) => {
                // The copy it was to be kept instead of is gone: the rules
                // are read again, so this one is told how it stands now.
                if e == crate::i18n::tr(OTHER_COPY_GONE) {
                    self.queue_rule_load(account, true);
                }
                let _ = self.refresh(ui);
                ui.set_status(e.into());
                return;
            }
        };
        let note = val(&v, "/note");
        // The copies there are now: a server rule no longer names one that
        // was unlinked or deleted, even from a list kept while it is read
        // again.
        if v["copies"].is_array() {
            if let Some((_, listed)) = self.server.cache.get_mut(account) {
                listed["copies"] = v["copies"].take();
            }
        }
        let list = v["list"].take();
        if list["rules"].is_array() {
            self.server_result(account, Ok(list), ui);
        } else if v["reload"] == true {
            // The copy is told again how it stands with its server rule.
            self.queue_rule_load(account, true);
        }
        let _ = self.refresh(ui);
        ui.set_status(note.into());
    }
}
