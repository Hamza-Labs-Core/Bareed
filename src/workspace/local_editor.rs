//! Additional local rule rows share the ordinary keyboard-accessible form controls.
//! Original array indexes keep unsupported entries and provider metadata in place.
use super::*;

pub(super) const FIELDS: &[&str] = &[
    "subject",
    "sender",
    "to",
    "cc",
    "bcc",
    "sent only to me",
    "body",
    "category",
    "importance",
    "attachments",
    "size at least",
    "size at most",
    "received between",
    "header",
    "sensitivity",
    "meeting request",
];
pub(super) const ACTIONS: &[&str] = &[
    "mark read",
    "flag",
    "unflag",
    "mark unread",
    "move",
    "delete",
    "archive",
    "mark read and move",
    "categorize",
    "forward",
    "redirect",
    "reply",
    "forward as file",
    "copy",
    "pin",
    "unpin",
    "set importance",
    "play sound",
    "show alert",
    "permanently delete",
];
const OPS: &[&str] = &[
    "wildcard",
    "contains",
    "equals",
    "starts with",
    "ends with",
    "domain",
    "regex",
];
const REMOVE: &str = "Remove entry";
const ADD: &str = "Add to rule";
const MODE: &str = "Match conditions";
const CONFIRM: &str = "Confirm deletion by this rule";

fn numbered(mut f: Field, n: usize) -> Field {
    f.label = format!("{} \u{2066}{}\u{2069}", f.label, n).into();
    f
}

impl Workspace {
    pub(super) fn local_rows(&self, shown: Option<&ShownRule>) -> Vec<Field> {
        let rule = shown.map(|s| &s.rule).unwrap_or(&Value::Null);
        let mut rows = vec![choose_value(
            MODE,
            &["all", "any"],
            (if rule["mode"] == "any" { "any" } else { "all" }).into(),
        )];
        for (group, label) in [
            ("conditions", "Condition"),
            ("exceptions", "Exception"),
            ("actions", "Additional action"),
        ] {
            for (i, row) in rule[group].as_array().into_iter().flatten().enumerate() {
                if shown.is_some_and(|s| match group {
                    "conditions" => s.condition_at == Some(i) || s.keep_at == Some(i),
                    "actions" => s.action_at.contains(&i),
                    _ => false,
                }) {
                    continue;
                }
                rows.extend(self.local_row(label, i + 1, row));
            }
        }
        rows.push(choose(
            ADD,
            &[
                "Choose an entry",
                "Condition",
                "Exception",
                "Additional action",
            ],
        ));
        rows.push(choose(CONFIRM, &["No", "Yes"]));
        rows
    }

    fn local_row(&self, label: &str, n: usize, row: &Value) -> Vec<Field> {
        let action = label == "Additional action";
        let mut options = if action {
            ACTIONS.to_vec()
        } else {
            FIELDS.to_vec()
        };
        options.push(REMOVE);
        let kind = if action && row["purgeAfterMove"] == true {
            "permanently delete"
        } else {
            row[if action { "type" } else { "field" }]
                .as_str()
                .unwrap_or(options[0])
        };
        let mut rows = vec![numbered(choose_value(label, &options, kind.into()), n)];
        if action {
            rows.push(numbered(self.extra_target(kind, &val(row, "/value")), n));
        } else {
            rows.push(numbered(
                choose_value(
                    "Match type",
                    OPS,
                    row["op"].as_str().unwrap_or("contains").into(),
                ),
                n,
            ));
            rows.push(numbered(field("Pattern", val(row, "/value")), n));
        }
        rows
    }

    fn extra_target(&self, kind: &str, value: &str) -> Field {
        match kind {
            "copy" | "move" | "mark read and move" => {
                let mut pairs = self.rule_folder_pairs();
                if !value.is_empty() && !pairs.iter().any(|(id, _)| id == value) {
                    pairs.push((value.to_owned(), crate::rules::missing_folder_label(value)));
                }
                choose_mapped_value("Destination folder or category", &pairs, value)
            }
            "reply" => choose_mapped_value(
                "Reply template",
                &self
                    .rule_template_pairs()
                    .into_iter()
                    .filter(|p| p.0 != "__new__")
                    .collect::<Vec<_>>(),
                value,
            ),
            "set importance" => {
                choose_value("importance", &["low", "normal", "high"], value.into())
            }
            "forward" | "forward as file" | "redirect" => {
                field("Forward to addresses", value.into())
            }
            _ => field("Action value", value.into()),
        }
    }

    pub(super) fn local_row_changed(&mut self, i: usize, ui: &Desktop) {
        let Some(f) = self.fields.get(i) else { return };
        let value = canonical_field_value(f);
        if f.key == ADD
            && matches!(
                value.as_str(),
                "Condition" | "Exception" | "Additional action"
            )
        {
            let n = self
                .fields
                .iter()
                .filter(|f| f.key.as_str() == value)
                .count()
                + if value == "Exception" { 1 } else { 2 };
            let rows = self.local_row(&value, n, &Value::Null);
            self.fields[i] = choose(
                ADD,
                &[
                    "Choose an entry",
                    "Condition",
                    "Exception",
                    "Additional action",
                ],
            );
            self.fields.splice(i..i, rows);
            ui.set_fields(model(self.fields.clone()));
        } else if f.key == "Additional action" {
            let n = self.fields[..=i]
                .iter()
                .filter(|f| f.key == "Additional action")
                .count()
                + 1;
            self.fields[i + 1] = numbered(self.extra_target(&value, ""), n);
            ui.set_fields(model(self.fields.clone()));
        }
    }

    pub(super) fn predicate(&self, kind: String, op: String, mut value: String) -> Result<Value> {
        let mut test = op;
        match kind.as_str() {
            "sent only to me" => {
                value = self.current().email.clone();
                test = "equals".into();
            }
            "meeting request" => {
                value = "yes".into();
                test = "equals".into();
            }
            "received between" => {
                if crate::rules::date_range(&value).is_none() {
                    return Err(crate::i18n::tr("Enter dates as YYYY-MM-DD..YYYY-MM-DD.").into());
                }
                test = "equals".into();
            }
            "size at least" | "size at most" => {
                if value.parse::<u64>().is_err() {
                    return Err(crate::i18n::tr("Enter a size in bytes.").into());
                }
                test = "equals".into();
            }
            _ => {}
        }
        let pattern = if kind == "header" {
            value
                .split_once(':')
                .filter(|(name, _)| !name.is_empty() && name.bytes().all(|b| b.is_ascii_graphic()))
                .map(|(_, v)| v.trim())
                .ok_or(crate::i18n::tr(
                    "Enter a header name followed by a colon and a pattern.",
                ))?
        } else {
            value.trim()
        };
        if pattern.is_empty() {
            return Err(crate::i18n::tr("Enter a value.").into());
        }
        if test == "regex" {
            crate::rules::validate_regex(pattern)?;
        }
        Ok(json!({"field":kind,"op":test,"value":value}))
    }

    pub(super) fn local_action(&self, kind: &str, value: &str, scope: &str) -> Result<Vec<Value>> {
        if kind == "copy"
            && !matches!(
                self.current().provider.as_str(),
                "outlook" | "imap" | "sample"
            )
        {
            return Err(crate::i18n::tr("No supported destination for this copy.").into());
        }
        let mut actions = vec![];
        let a = match kind {
            "copy" | "move" | "mark read and move" => {
                if !self.current().folders.iter().any(|f| f.0 == value) {
                    return Err(crate::i18n::tr("Enter an existing folder name").into());
                }
                if kind == "mark read and move" {
                    actions.push(json!({"type":"mark read"}));
                }
                if kind == "copy" {
                    json!({"type":"copy","value":value})
                } else {
                    move_action(self.current(), value)
                }
            }
            "archive" => archive_action(
                self.current(),
                &self.role_for_scope(scope, "inbox").unwrap_or_default(),
            )?
            .ok_or(crate::i18n::tr("This mailbox has no Archive folder."))?,
            "delete" | "permanently delete" => {
                let trash = self
                    .role_for_scope(scope, "trash")
                    .ok_or(crate::i18n::tr("This mailbox has no Trash folder."))?;
                let mut a = move_action(self.current(), &trash);
                if kind == "permanently delete" {
                    a["purgeAfterMove"] = json!(true);
                }
                a
            }
            "set importance" if !matches!(value, "low" | "normal" | "high") => {
                return Err(crate::i18n::tr("Choose an importance level.").into())
            }
            "forward" | "forward as file" | "redirect" => {
                json!({"type":kind,"value":crate::rules::parse_target_addresses(value,&self.own_account_addresses())?.join(", ")})
            }
            "categorize" => json!({"type":kind,"value":crate::categories::clean_name(value)?}),
            "reply" | "set importance" => json!({"type":kind,"value":value}),
            _ => json!({"type":kind}),
        };
        actions.push(a);
        Ok(actions)
    }

    pub(super) fn merge_local_rows(
        &self,
        rule: &mut Value,
        shown: &ShownRule,
        changes: &mut Vec<(Option<usize>, Option<Value>)>,
        first: Option<Vec<Value>>,
        scope: &str,
        test: bool,
        ui: &Desktop,
    ) -> Result<()> {
        let mode = self.rule_field_value(MODE);
        if mode == "any" || rule["mode"] == "any" {
            rule["mode"] = json!(mode);
        }
        for (group, label) in [
            ("conditions", "Condition"),
            ("exceptions", "Exception"),
            ("actions", "Additional action"),
        ] {
            let mut rows = rule[group].as_array().cloned().unwrap_or_default();
            let mut available = (0..rows.len()).filter(|i| match group {
                "conditions" => Some(*i) != shown.condition_at && Some(*i) != shown.keep_at,
                "actions" => !shown.action_at.contains(i),
                _ => true,
            });
            let mut edits = vec![];
            for (i, f) in self
                .fields
                .iter()
                .enumerate()
                .filter(|(_, f)| f.key == label)
            {
                let at = available.next();
                let old = at.map(|j| &rows[j]).unwrap_or(&Value::Null);
                let kind = canonical_field_value(f);
                if kind == REMOVE {
                    edits.push((at, vec![]));
                    continue;
                }
                let next = self.form_value(i + 1);
                let replacement = if group == "actions" {
                    if (old["type"] == kind && old["purgeAfterMove"] != true
                        || (kind == "permanently delete" && old["purgeAfterMove"] == true))
                        && val(old, "/value") == next
                    {
                        continue;
                    }
                    self.local_action(&kind, &next, scope)?
                } else {
                    let value = self.form_value(i + 2);
                    if old["field"] == kind && old["op"] == next && val(old, "/value") == value {
                        continue;
                    }
                    vec![self.predicate(kind, next, value)?]
                };
                edits.push((at, replacement));
            }
            if group == "conditions" {
                changes.extend(edits.into_iter().map(|(i, v)| (i, v.into_iter().next())));
                put_back(&mut rows, std::mem::take(changes));
            } else {
                if group == "actions" {
                    if let Some(new) = first.as_ref() {
                        let start = shown.action_at.iter().min().copied().unwrap_or(0);
                        for &i in &shown.action_at {
                            if i != start {
                                edits.push((Some(i), vec![]));
                            }
                        }
                        if shown.action_at.is_empty() {
                            rows.splice(0..0, new.clone());
                        } else {
                            edits.push((Some(start), new.clone()));
                        }
                    }
                }
                edits.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
                for (at, new) in edits {
                    if let Some(i) = at {
                        rows.splice(i..=i, new);
                    } else {
                        rows.extend(new);
                    }
                }
            }
            if !rows.is_empty() || rule[group].is_array() {
                rule[group] = Value::Array(rows);
            }
        }
        let repaired_from_malformed = crate::rules::has_malformed_folder_spec(&shown.rule);
        let prior_scope = crate::rules::rule_folder_scope(&shown.rule);
        let implicit_inbox_missing = crate::rules::needs_sweep_pass(&shown.rule)
            && prior_scope.is_empty()
            && self.role("inbox").is_none();
        let prior_effective_scope =
            if prior_scope.is_empty() && crate::rules::needs_sweep_pass(&shown.rule) {
                self.role("inbox").unwrap_or_default()
            } else {
                prior_scope
            };
        let subfolders_expanded = shown.rule.is_object()
            && !matches!(scope, "" | "*")
            && ui.get_rule_include_subfolders()
            && shown.rule["includeSubfolders"] != true;
        let scope_changed = shown.rule.is_object()
            && (implicit_inbox_missing || prior_effective_scope != scope || subfolders_expanded);
        let actions = &rule["actions"];
        if !test
            && (*actions != shown.rule["actions"]
                || ui.get_rule_run_now()
                || repaired_from_malformed
                || scope_changed)
        {
            let scope_trash = self.role_for_scope(scope, "trash");
            if actions.as_array().into_iter().flatten().any(|a| {
                a["type"] == "move"
                    && (a["purgeAfterMove"] == true
                        || ((*actions != shown.rule["actions"]
                            || repaired_from_malformed
                            || scope_changed)
                            && (a["value"].as_str().is_some_and(|v| self.is_trash_folder(v))
                                || scope_trash.as_deref().is_some_and(|t| a["value"] == t))))
            }) && self.rule_field_value(CONFIRM) != "Yes"
            {
                return Err(crate::i18n::tr("Confirm deletion by this rule").into());
            }
            if !ui.get_form_check_text().is_empty() && !ui.get_form_check() {
                return Err(crate::i18n::tr(
                    "Confirm that you want to automatically send mail outside your domain.",
                )
                .into());
            }
        }
        tracing::debug!(
            event = "local_rule.edited",
            preview = test,
            actions = actions.as_array().map_or(0, Vec::len)
        );
        Ok(())
    }
}
