//! Copy to Bareed rules: an account's server rules copied to its own Bareed
//! rules, which run on this computer while Bareed is open.
use super::*;
use crate::server_rules::to_local::{self, Fit};

/// A server rule's command (the rules picked together, or the rule picked),
/// and its source's (every rule of the account).
pub(crate) const COPY: &str = "Copy to Bareed rules";
pub(crate) const COPY_ALL: &str = "Copy all to Bareed rules";
/// The action of the bar that tells what was copied: shows the copies that
/// need a look.
pub(crate) const SHOW: &str = "Show copied rules";
/// The confirmation's form.
pub(crate) const FORM: &str = "Copy rules";

/// The copy its confirmation asks about.
pub(super) struct PendingCopy {
    account: String,
    rules: Vec<Value>,
    names: Vec<String>,
    /// Every rule of the account, when only some are copied.
    all: Vec<Value>,
    /// The server rules the question counted as ones to turn off.
    turn_off: Vec<String>,
}

/// A part a copy left out, as it is told.
fn told(gap: &Value) -> String {
    to_local::gap_text(gap, &server::graph_label)
}
/// What a Bareed rule copied from a server rule left out, for its details.
/// None for any other rule.
pub(super) fn left_out(rule: &Value) -> Option<String> {
    let gaps = rule["source"]["gaps"]
        .as_array()
        .filter(|g| !g.is_empty())?;
    let mut text = if rule["source"]["file"].is_string() {
        crate::i18n::tr("Imported from a file. Left out:")
    } else {
        crate::i18n::tr("Copied from a server rule. Left out:")
    }
    .to_string();
    for gap in gaps {
        text.push_str("\n• ");
        text.push_str(&told(gap));
    }
    // Turning it on is saying it was looked at.
    if rule["enabled"] != true {
        text.push('\n');
        text.push_str(crate::i18n::tr("Check the rule before you turn it on."));
    }
    Some(text)
}

impl Workspace {
    /// The server rules a copy takes, in the order they run: every rule of
    /// the account (`all`, or a source is picked), the rules picked
    /// together, or the rule picked. With them, every rule of the account
    /// when only some are taken: a rule that stops the rules after it
    /// counts for them whether or not it is copied.
    fn copy_rules(&self, all: bool) -> Option<(String, Vec<Value>, Vec<Value>)> {
        let row = self.entries.iter().find(|e| e.id == self.row_id)?;
        if row.folder.is_empty() || !row.id.starts_with("@rules/") || row.tab == "unsupported" {
            return None;
        }
        let account = row.folder.clone();
        let listed = self.server.cache.get(&account)?.1["rules"].as_array()?;
        let rules: Vec<Value> = if all || row.tab != "rule" {
            listed.clone()
        } else {
            let (_, view) = self.rule_view();
            let marked = &self.server.view.marked;
            let mut ids: Vec<String> = view
                .iter()
                .map(|&i| self.entries[i].id.clone())
                .filter(|id| marked.contains(id))
                .collect();
            if ids.len() < 2 || !ids.contains(&row.id) {
                ids = vec![row.id.clone()];
            }
            let prefix = format!("{}/", server::header(&account));
            listed
                .iter()
                .filter(|r| {
                    ids.iter()
                        .any(|id| id.strip_prefix(prefix.as_str()) == Some(server::rid(r)))
                })
                .cloned()
                .collect()
        };
        let others = if rules.len() == listed.len() {
            vec![]
        } else {
            listed.clone()
        };
        (!rules.is_empty()).then_some((account, rules, others))
    }
    /// The copies of server rules among the Bareed rules listed for
    /// `account`, as far as a copy needs them: whether each is on, and where
    /// it came from.
    fn copied_before(&self, account: &str) -> Vec<Value> {
        // Bareed rules are listed for the mailbox shown: a rule that is no
        // copy is this account's only then.
        let shown = self.current().id.as_str() == account;
        self.entries
            .iter()
            .filter_map(|e| {
                let source: Value = serde_json::from_str(&e.rule_source).unwrap_or_default();
                let stops: Value = serde_json::from_str(&e.rule_stops).unwrap_or_default();
                let ours = if source["account"].is_string() {
                    source["account"] == account
                } else {
                    shown && stops.is_object()
                };
                ours.then(|| {
                    json!({
                        "enabled": e.rule_enabled,
                        "source": source,
                        "stop": stops.is_object(),
                        "mode": stops["mode"],
                        "conditions": stops["conditions"],
                        "exceptions": stops["exceptions"],
                    })
                })
            })
            .collect()
    }
    /// The names of `rules` and the Bareed rules each would be copied as.
    fn copy_plan(
        &self,
        account: &str,
        rules: &[Value],
        all: &[Value],
    ) -> Option<(Vec<String>, to_local::Planned)> {
        let a = self.accounts.iter().find(|a| a.id == account)?;
        let folders: Vec<to_local::Folder> = a
            .folders
            .iter()
            .filter(|f| !f.3)
            .map(|f| to_local::Folder {
                id: f.0.clone(),
                name: f.1.clone(),
                role: f.2.clone(),
                parent_id: None,
            })
            .collect();
        let labels = self.copy_labels(account);
        let cx = to_local::Context {
            account,
            imap: a.provider == "imap",
            outlook: a.provider == "outlook",
            folders: &folders,
            labels: &labels,
        };
        let names: Vec<String> = rules.iter().map(server::label).collect();
        Some((names.clone(), to_local::plan_all(rules, &names, all, &cx)))
    }
    /// Gmail's label names, as the account's server last listed them.
    pub(super) fn copy_labels(&self, account: &str) -> Value {
        self.server
            .cache
            .get(account)
            .map(|(_, d)| d["capabilities"]["labels"].clone())
            .unwrap_or_default()
    }
    /// Copy to Bareed rules, Copy all to Bareed rules and the result bar's
    /// Show. None for any other command.
    pub(super) fn rules_import_command(
        &mut self,
        action: &str,
        ui: &Desktop,
    ) -> Option<Result<Option<Value>>> {
        match action {
            SHOW => Some(self.show_copied_rules(ui).map(|()| None)),
            COPY if self.section == "Rules" => Some(self.confirm_rule_copy(false, ui)),
            COPY_ALL if self.section == "Rules" => Some(self.confirm_rule_copy(true, ui)),
            _ => None,
        }
    }
    /// What a right click on row `i` of Rules offers.
    pub(super) fn rule_row_context(&self, i: usize) -> Vec<&'static str> {
        let Some(row) = self.entries.get(i) else {
            return vec![];
        };
        if row.folder.is_empty() || !row.id.starts_with("@rules/") {
            return vec![];
        }
        let listed = self
            .server
            .cache
            .get(&row.folder)
            .and_then(|(_, d)| d["rules"].as_array())
            .is_some_and(|rules| !rules.is_empty());
        match row.tab.as_str() {
            "rule" if self.server_rule(row).is_object() => vec![COPY],
            "header" if listed => vec![COPY_ALL],
            _ => vec![],
        }
    }
    /// A pick from that menu: the row is picked first, and stays among the
    /// rules picked together if it is one of them.
    pub(super) fn rule_row_command(
        &mut self,
        i: usize,
        action: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        let Some(id) = self.entries.get(i).map(|e| e.id.clone()) else {
            return Ok(None);
        };
        if self.row_id != id {
            self.pick(i, ui)?;
            self.sync_rule_list(ui);
        }
        self.command(action, ui)
    }
    /// Asks once before copying: how many rules copy in full, in part and
    /// not at all, and whether to turn off on the server those that copy in
    /// full.
    fn confirm_rule_copy(&mut self, all: bool, ui: &Desktop) -> Result<Option<Value>> {
        let Some((account, rules, others)) = self.copy_rules(all) else {
            return Ok(None);
        };
        let existing = self.copied_before(&account);
        let Some((names, (copies, before))) = self.copy_plan(&account, &rules, &others) else {
            return Ok(None);
        };
        // Server rules are counted, as the reader picked them: a script
        // with several blocks is one rule that becomes several Bareed rules.
        // A rule that changed since it was copied has its copy brought up
        // to date in place: no rule is made for it.
        let (mut full, mut partial, mut none, mut made, mut changed) = (0, 0, 0, 0, 0);
        for of_rule in &copies {
            let current: Vec<String> = of_rule.iter().map(|c| c.fingerprint.clone()).collect();
            if of_rule.iter().all(|c| c.fit == Fit::None) {
                none += 1;
            } else if of_rule.iter().any(|c| {
                c.fit != Fit::None
                    && to_local::known(c, &existing, &current) == to_local::Known::Changed
            }) {
                changed += 1;
            } else if of_rule.iter().all(|c| c.fit == Fit::Full) {
                made += of_rule.len();
                full += 1;
            } else {
                made += of_rule.iter().filter(|c| c.fit != Fit::None).count();
                partial += 1;
            }
        }
        let total = full + partial + none + changed;
        if full + partial + changed == 0 {
            // Nothing to ask: says why none can be copied.
            let details: Vec<String> = copies
                .iter()
                .flatten()
                .map(|c| self.not_copied_line(&c.name, &c.gaps))
                .collect();
            ui.set_status(
                crate::i18n::tr("None of these rules can be copied to Bareed rules.").into(),
            );
            ui.set_status_details(details.join("\n").into());
            return Ok(None);
        }
        let caps = self
            .server
            .cache
            .get(&account)
            .map(|(_, d)| d["capabilities"].clone())
            .unwrap_or_default();
        // Gmail filters can't be turned off, and a server that runs one
        // script has it turned off on its own.
        let turn_off: Vec<String> = if to_local::can_turn_off(&caps) {
            let ok: Vec<usize> = (0..rules.len())
                .filter(|&k| {
                    // Not one a Bareed rule already there keeps mail from.
                    to_local::turn_off_ok(&rules[k], &copies[k], &existing)
                        && !to_local::shadowed(&existing, &copies[k], &before[k])
                })
                .collect();
            // A rule that stops the others stays on unless they all go off.
            to_local::turn_off_set(&rules, &others, &ok)
                .into_iter()
                .map(|k| to_local::rule_id(&rules[k]).to_owned())
                .collect()
        } else {
            vec![]
        };
        let whole = turn_off.len();
        let digits = server::group_digits;
        let mut message: Vec<String> = vec![];
        if full > 0 {
            message.push(crate::i18n::tr_n_fmt(
                "{0} rule copies in full.",
                "{0} rules copy in full.",
                full as i64,
                &[&digits(full)],
            ));
        }
        if partial > 0 {
            message.push(crate::i18n::tr_n_fmt(
                "{0} rule copies in part, and its copy will be turned off.",
                "{0} rules copy in part, and their copies will be turned off.",
                partial as i64,
                &[&digits(partial)],
            ));
        }
        if changed > 0 {
            message.push(crate::i18n::tr_n_fmt(
                "{0} rule changed on the server since it was copied. Its copy will be updated, and the copy as it is now is kept as a version.",
                "{0} rules changed on the server since they were copied. Their copies will be updated, and the copies as they are now are kept as versions.",
                changed as i64,
                &[&digits(changed)],
            ));
        }
        if none > 0 {
            message.push(crate::i18n::tr_n_fmt(
                "{0} rule can't be copied.",
                "{0} rules can't be copied.",
                none as i64,
                &[&digits(none)],
            ));
        }
        if made != full + partial {
            message.push(crate::i18n::tr_n_fmt(
                "{0} Bareed rule will be made.",
                "{0} Bareed rules will be made.",
                made as i64,
                &[&digits(made)],
            ));
        }
        message.push(crate::i18n::tr("Bareed rules run only while Bareed is open.").to_string());
        self.dialog(ui, FORM, vec![], None, &["Cancel", "Copy"]);
        ui.set_form_title(
            crate::i18n::tr_n_fmt(
                "Copy {0} rule to Bareed rules?",
                "Copy {0} rules to Bareed rules?",
                total as i64,
                &[&digits(total)],
            )
            .into(),
        );
        ui.set_form_message(message.join("\n").into());
        if whole > 0 {
            ui.set_form_check_text(
                crate::i18n::tr_n_fmt(
                    "Turn off the {0} server rule that copies in full",
                    "Turn off the {0} server rules that copy in full",
                    whole as i64,
                    &[&digits(whole)],
                )
                .into(),
            );
        }
        ui.set_form_height(if whole > 0 { 320.0 } else { 280.0 });
        self.server.copy = Some(PendingCopy {
            account,
            rules,
            names,
            all: others,
            turn_off,
        });
        Ok(None)
    }
    /// The confirmed copy: one request that copies the rules one after
    /// another and, when asked, turns off those copied in full.
    pub(super) fn submit_rule_copy(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let Some(pending) = self.server.copy.take() else {
            self.close_form(ui);
            return Ok(None);
        };
        if action != "Copy" {
            self.server.copy = Some(pending);
            return Ok(None);
        }
        let turn_off = ui.get_form_check() && !ui.get_form_check_text().is_empty();
        self.close_form(ui);
        self.server.view.marked.clear();
        self.sync_rule_list(ui);
        let labels = self.copy_labels(&pending.account);
        ui.set_status(crate::i18n::tr("Copying the rules…").into());
        if turn_off {
            self.supersede_rule_lists(&pending.account);
        }
        Ok(Some(json!({
            "op": "import-server-rules",
            "account": pending.account,
            "rules": pending.rules,
            "names": pending.names,
            "all": pending.all,
            "labels": labels,
            "turnOff": turn_off,
            "turnOffIds": pending.turn_off,
        })))
    }
    fn not_copied_line(&self, name: &str, gaps: &[Value]) -> String {
        let why: Vec<String> = gaps.iter().map(told).collect();
        format!("{}: {}", crate::bidi::safe_identity(name), why.join("; "))
    }
    /// A copy finished: shows the rules as they are now and tells what was
    /// copied, what needs a look and what could not be copied.
    pub fn finish_rule_copy(
        &mut self,
        account: &str,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) {
        let mut v = match result {
            Ok(v) => v,
            Err(e) => {
                ui.set_status(crate::i18n::tr1("Couldn't copy the rules. {}", &e).into());
                // The rules may have changed anyway: a list past fresh loads again.
                self.queue_rule_load(account, false);
                let _ = self.refresh(ui);
                return;
            }
        };
        let report = v["import"].take();
        if v["rules"].is_array() {
            self.server_result(account, Ok(v), ui);
        } else if v["listError"].is_string() {
            self.queue_rule_load(account, true);
        }
        let _ = self.refresh(ui);
        let number = |key: &str| report[key].as_u64().unwrap_or(0) as usize;
        let list = |key: &str| report[key].as_array().cloned().unwrap_or_default();
        let (full, partial, already, turned_off) = (
            number("copied"),
            number("partial"),
            number("already"),
            number("turnedOff"),
        );
        let (skipped, failed, still_on) = (list("skipped"), list("failed"), list("stillOn"));
        let outdated = list("outdated");
        let (updated, updated_off) = (number("updated"), number("updatedOff"));
        let copied = full + partial;
        let not_copied = skipped.len() + failed.len();
        let digits = server::group_digits;
        let mut said: Vec<String> = vec![];
        if copied > 0 {
            said.push(crate::i18n::tr_n_fmt(
                "Copied {0} rule to Bareed rules.",
                "Copied {0} rules to Bareed rules.",
                copied as i64,
                &[&digits(copied)],
            ));
        } else if updated == 0 {
            said.push(crate::i18n::tr("No rules were copied.").to_string());
        }
        // A copy made before was changed in place; what it was is a version.
        if updated > 0 {
            said.push(crate::i18n::tr_n_fmt(
                "Updated {0} copy.",
                "Updated {0} copies.",
                updated as i64,
                &[&digits(updated)],
            ));
        }
        // A copy that leaves part of its rule out, new or updated, is off.
        let partial = partial + updated_off;
        if partial > 0 {
            said.push(crate::i18n::tr_n_fmt(
                "{0} needs a look.",
                "{0} need a look.",
                partial as i64,
                &[&digits(partial)],
            ));
        }
        if not_copied > 0 {
            said.push(crate::i18n::tr1(
                "{} couldn't be copied.",
                &digits(not_copied),
            ));
        }
        if already > 0 {
            said.push(crate::i18n::tr_n_fmt(
                "{0} was already copied.",
                "{0} were already copied.",
                already as i64,
                &[&digits(already)],
            ));
        }
        if turned_off > 0 {
            said.push(crate::i18n::tr_n_fmt(
                "Turned off {0} server rule.",
                "Turned off {0} server rules.",
                turned_off as i64,
                &[&digits(turned_off)],
            ));
        }
        if !still_on.is_empty() {
            said.push(crate::i18n::tr_n_fmt(
                "{0} server rule couldn't be turned off.",
                "{0} server rules couldn't be turned off.",
                still_on.len() as i64,
                &[&digits(still_on.len())],
            ));
        }
        let mut details: Vec<String> = vec![];
        for s in &skipped {
            details.push(self.not_copied_line(
                &val(s, "/label"),
                s["gaps"].as_array().map(Vec::as_slice).unwrap_or_default(),
            ));
        }
        for f in &failed {
            details.push(format!(
                "{}: {}",
                crate::bidi::safe_identity(&val(f, "/label")),
                val(f, "/problem")
            ));
        }
        // An earlier copy of a rule that changed still does what the rule
        // did before, and the new copy waits turned off.
        if !outdated.is_empty() {
            said.push(crate::i18n::tr_n_fmt(
                "{0} earlier copy is still on.",
                "{0} earlier copies are still on.",
                outdated.len() as i64,
                &[&digits(outdated.len())],
            ));
        }
        for f in &outdated {
            details.push(format!(
                "{}: {}",
                crate::bidi::safe_identity(&val(f, "/label")),
                crate::i18n::tr(
                    "This earlier copy is still on, and the server rule has changed since."
                )
            ));
        }
        for f in &still_on {
            let problem = server::friendly_rule_error(&val(f, "/problem"), ui);
            details.push(format!(
                "{}: {problem}",
                crate::bidi::safe_identity(&val(f, "/label"))
            ));
        }
        let status = said.join(" ");
        ui.set_status(status.as_str().into());
        ui.set_status_details(details.join("\n").into());
        // The bar is for this line: any other line takes it away.
        ui.set_status_bar_for(status.as_str().into());
        ui.set_status_action(if partial > 0 { SHOW } else { "" }.into());
        self.server.copied = Some(account.to_owned());
    }
    /// Shows the Bareed rules of the account last copied to, only those
    /// with a problem: the copies that left something out.
    fn show_copied_rules(&mut self, ui: &Desktop) -> Result<()> {
        let account = self
            .server
            .copied
            .clone()
            .unwrap_or_else(|| self.current().id.clone());
        if self.section != "Rules" || self.current().id != account {
            // Bareed rules are listed for the mailbox shown.
            if let Some(i) = self.accounts.iter().position(|a| a.id == account) {
                self.account = i;
                self.folder = self.home_inbox().unwrap_or_default();
            }
            self.navigate("Rules", ui)?;
        } else {
            ui.set_status("".into());
            ui.set_status_details("".into());
        }
        self.server.view.filter = "With problems";
        self.server.view.page.set(0);
        self.server.view.marked.clear();
        let folded = self.server.collapsed.remove("@rules/");
        match self.entries.iter().position(|e| e.id == "@rules/") {
            Some(i) if !folded => {
                self.pick(i, ui)?;
                self.sync_rule_list(ui);
            }
            // The list is on its way: its Bareed rules are picked when it comes.
            _ => {
                self.row_id = "@rules/".into();
                self.row_child = false;
                self.refresh(ui)?;
            }
        }
        Ok(())
    }
}
