//! The Rules pane's list at scale: the rules of the source picked,
//! filtered, sorted and paged, and several rules picked together for one
//! change to all of them.
use super::*;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;

/// Rules a page can show.
pub(crate) const PAGE_SIZES: [usize; 3] = [50, 100, 250];
/// Which rules the list shows.
pub(crate) const FILTERS: [&str; 4] = ["All", "Enabled", "Disabled", "With problems"];
/// The order the list shows them in. Only run order can be changed by moving.
pub(crate) const SORTS: [&str; 3] = ["Run order", "Name", "Enabled state"];

pub(crate) struct RulesView {
    pub(super) page: Cell<usize>,
    pub(super) page_size: usize,
    pub(super) filter: &'static str,
    pub(super) sort: &'static str,
    /// Rules picked together (Ctrl or Shift click, Ctrl+A), by row ID.
    pub(super) marked: HashSet<String>,
    /// Where a Shift click's range starts.
    pub(super) anchor: String,
    /// The picked rule the page last followed: the page turns to a rule
    /// picked anew, never back to one the reader paged away from.
    followed: RefCell<String>,
    /// A change to several rules waiting for its confirmation: the
    /// dialog's button and the rules' rows.
    pub(super) pending: Option<(String, Vec<String>)>,
}
impl Default for RulesView {
    fn default() -> Self {
        Self {
            page: Cell::new(0),
            page_size: 100,
            filter: "All",
            sort: "Run order",
            marked: HashSet::new(),
            anchor: String::new(),
            followed: RefCell::new(String::new()),
            pending: None,
        }
    }
}

/// Puts `rows` in the model shown, in place when it is ours, and only when
/// they changed, so a list keeps its scroll.
fn set_if_changed<T: Clone + PartialEq + 'static>(
    shown: &ModelRc<T>,
    rows: Vec<T>,
    set: impl FnOnce(ModelRc<T>),
) {
    if let Some(vm) = shown.as_any().downcast_ref::<VecModel<T>>() {
        if vm.iter().eq(rows.iter().cloned()) {
            return;
        }
        vm.set_vec(rows);
        return;
    }
    if rows.is_empty() && shown.row_count() == 0 {
        return;
    }
    set(ModelRc::new(VecModel::from(rows)));
}

/// The reading pane's state icon (`kind`, as `Entry::rule_state`) and its
/// When and Do lists; all empty for anything but a rule.
pub(super) fn show_rule_parts(ui: &Desktop, kind: &str, when: Vec<String>, then: Vec<String>) {
    let list = |items: Vec<String>| -> ModelRc<SharedString> {
        ModelRc::new(VecModel::from(items.into_iter().map(SharedString::from).collect::<Vec<_>>()))
    };
    ui.set_rule_detail_state(kind.into());
    ui.set_rule_when(list(when));
    ui.set_rule_do(list(then));
}
/// A Bareed rule as the reading pane lists it: when it runs, and what it does.
pub(super) fn local_when_do(v: &Value) -> (Vec<String>, Vec<String>) {
    local_when_do_for(v, "", &[])
}

/// A Bareed rule with its account and folder scope shown in the reading pane.
pub(super) fn local_when_do_for(
    v: &Value,
    account_email: &str,
    folders: &[(String, String, String, bool)],
) -> (Vec<String>, Vec<String>) {
    let rows = |key: &str| -> Vec<String> {
        v[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(crate::rules::format_condition_summary)
            .filter(|s| !s.trim().is_empty())
            .collect()
    };
    let mut when = Vec::new();
    if !account_email.is_empty() {
        when.push(crate::i18n::tr1(
            "Account: {}",
            &crate::bidi::safe_address(account_email),
        ));
    }
    let applies = crate::rules::format_rule_folder_scope(v, folders);
    when.push(crate::i18n::tr1(
        "Applies to: {}",
        &crate::bidi::safe_identity(&applies),
    ));
    when.extend(rows("conditions"));
    when.extend(rows("exceptions").into_iter().map(|x| crate::i18n::tr1("Except {}", &x)));
    let mut then: Vec<String> = v["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(crate::rules::format_action_summary)
        .filter(|s| !s.trim().is_empty())
        .collect();
    if v["stop"] == true {
        then.push(crate::i18n::tr("Stop processing more rules").to_owned());
    }
    (when, then)
}

impl Workspace {
    fn rule_source_of(&self, i: usize) -> Option<usize> {
        self.entries
            .get(..=i)
            .and_then(|s| s.iter().rposition(server::rule_source))
    }
    /// The rules of the source picked, as the pane lists them: filtered and
    /// sorted (rows in `entries`), with the source's row.
    pub(super) fn rule_view(&self) -> (Option<usize>, Vec<usize>) {
        if self.section != "Rules" {
            return (None, vec![]);
        }
        let Some(source) = self.picked_row().and_then(|i| self.rule_source_of(i)) else {
            return (None, vec![]);
        };
        let end = self.entries[source + 1..]
            .iter()
            .position(server::rule_source)
            .map_or(self.entries.len(), |p| source + 1 + p);
        let v = &self.server.view;
        let mut view: Vec<usize> = (source + 1..end)
            .filter(|&i| {
                let e = &self.entries[i];
                match v.filter {
                    "Enabled" => e.rule_enabled,
                    "Disabled" => !e.rule_enabled,
                    "With problems" => e.rule_problem,
                    _ => true,
                }
            })
            .collect();
        match v.sort {
            "Name" => view.sort_by_cached_key(|&i| (self.entries[i].title.to_lowercase(), i)),
            "Enabled state" => view.sort_by_key(|&i| (!self.entries[i].rule_enabled, i)),
            _ => {}
        }
        (Some(source), view)
    }
    /// Fills what the Rules pane shows from `entries`: the sources listed
    /// beside it, and one page of the picked source's rules. The window
    /// makes rows only for those, and in the pane's list only for those in
    /// view.
    pub(super) fn sync_rule_list(&self, ui: &Desktop) {
        let rules = self.section == "Rules";
        let sources: Vec<Row> = if rules {
            self.entries
                .iter()
                .enumerate()
                .filter(|(_, e)| server::rule_source(e))
                .map(|(i, e)| Row {
                    title: crate::bidi::strip_bidi_controls(&e.title).into(),
                    subtitle: crate::bidi::strip_bidi_controls(&e.subtitle).into(),
                    meta: e.meta.clone().into(),
                    rule_source: true,
                    rule_group: i as i32,
                    rule_switch: -1,
                    rule_count: e.count.min(i32::MAX as usize) as i32,
                    rule_collapsed: self.server.collapsed.contains(&e.id),
                    rule_state: e.rule_state.as_str().into(),
                    ..Default::default()
                })
                .collect()
        } else {
            vec![]
        };
        let (source, view) = self.rule_view();
        let v = &self.server.view;
        let size = v.page_size.max(1);
        let pages = view.len().div_ceil(size).max(1);
        let picked = self.picked_row();
        let picked_id = picked
            .map(|i| self.entries[i].id.clone())
            .unwrap_or_default();
        if *v.followed.borrow() != picked_id {
            if let Some(pos) = view.iter().position(|&i| Some(i) == picked) {
                v.page.set(pos / size);
            }
            *v.followed.borrow_mut() = picked_id;
        }
        let page = v.page.get().min(pages - 1);
        v.page.set(page);
        let start = (page * size).min(view.len());
        let end = (start + size).min(view.len());
        let list: Vec<RuleRow> = view[start..end]
            .iter()
            .map(|&i| {
                let e = &self.entries[i];
                RuleRow {
                    index: i as i32,
                    order: (i - source.unwrap_or(0)) as i32,
                    title: crate::bidi::strip_bidi_controls(&e.title).into(),
                    summary: crate::bidi::strip_bidi_controls(&e.preview).into(),
                    state: e.meta.clone().into(),
                    status: crate::bidi::strip_bidi_controls(&e.subtitle).into(),
                    switch: e.rule_on.map_or(-1, i32::from),
                    marked: v.marked.contains(&e.id),
                    // Bareed rules are on or off.
                    kind: if !e.rule_state.is_empty() {
                        e.rule_state.as_str().into()
                    } else if e.rule_enabled {
                        "on".into()
                    } else {
                        "off".into()
                    },
                }
            })
            .collect();
        let rule_picked = list
            .iter()
            .position(|r| Some(r.index as usize) == picked)
            .map_or(-1, |p| p as i32);
        let marked = view
            .iter()
            .filter(|&&i| v.marked.contains(&self.entries[i].id))
            .count();
        set_if_changed(&ui.get_rule_sources(), sources, |m| ui.set_rule_sources(m));
        set_if_changed(&ui.get_rule_rows(), list, |m| ui.set_rule_rows(m));
        ui.set_rule_picked(rule_picked);
        ui.set_rule_page(page as i32);
        ui.set_rule_pages(pages as i32);
        ui.set_rule_shown(view.len() as i32);
        ui.set_rule_page_text(if view.is_empty() {
            "".into()
        } else {
            crate::i18n::tr_fmt(
                "Rules {0}–{1} of {2}",
                &[
                    &server::group_digits(start + 1),
                    &server::group_digits(end),
                    &server::group_digits(view.len()),
                ],
            )
            .into()
        });
        ui.set_rule_filter(v.filter.into());
        ui.set_rule_sort(v.sort.into());
        ui.set_rule_page_size(size as i32);
        ui.set_rule_marked(if marked > 1 { marked as i32 } else { 0 });
    }
    /// A click on rule row `i`: alone it picks the rule; with Ctrl (Cmd on
    /// a Mac) it adds or removes it from the rules picked together; with
    /// Shift it picks the rules from the last one clicked to it.
    pub fn rule_click(&mut self, i: usize, ctrl: bool, shift: bool, ui: &Desktop) -> Result<()> {
        if self.section != "Rules" {
            return self.pick(i, ui);
        }
        let Some(id) = self.entries.get(i).map(|e| e.id.clone()) else {
            return Ok(());
        };
        let (_, view) = self.rule_view();
        let current = self
            .picked_row()
            .filter(|p| view.contains(p))
            .map(|p| self.entries[p].id.clone());
        let v = &mut self.server.view;
        if shift {
            let from = if v.anchor.is_empty() {
                current.clone().unwrap_or_else(|| id.clone())
            } else {
                v.anchor.clone()
            };
            let at = |id: &str| view.iter().position(|&k| self.entries[k].id == id);
            if let (Some(a), Some(b)) = (at(&from), at(&id)) {
                let (a, b) = (a.min(b), a.max(b));
                v.marked = view[a..=b]
                    .iter()
                    .map(|&k| self.entries[k].id.clone())
                    .collect();
                v.anchor = from;
            }
        } else if ctrl {
            if v.marked.is_empty() {
                if let Some(c) = current {
                    v.marked.insert(c);
                }
            }
            if !v.marked.remove(&id) {
                v.marked.insert(id.clone());
            }
            v.anchor = id;
        } else {
            v.marked.clear();
            v.anchor = id;
        }
        self.pick(i, ui)?;
        self.sync_rule_list(ui);
        Ok(())
    }
    /// The list's own commands: filter, sort, page size, pages, picking
    /// every rule shown, and changes to several rules at once. None for any
    /// other command.
    pub(super) fn rules_view_command(
        &mut self,
        action: &str,
        ui: &Desktop,
    ) -> Option<Result<Option<Value>>> {
        if self.section != "Rules" {
            return None;
        }
        let (_, view) = self.rule_view();
        let v = &mut self.server.view;
        let size = v.page_size.max(1);
        let pages = view.len().div_ceil(size).max(1);
        if let Some(f) = action.strip_prefix("Rules filter:") {
            v.filter = FILTERS.iter().copied().find(|x| *x == f)?;
            v.page.set(0);
        } else if let Some(s) = action.strip_prefix("Rules sort:") {
            v.sort = SORTS.iter().copied().find(|x| *x == s)?;
            v.page.set(0);
            // Move up and Move down are offered only in run order.
            if let Some(p) = self.picked_row() {
                if self.entries[p].tab == "rule" {
                    return Some(self.show_rule_section(p, ui).map(|()| None));
                } else if !self.entries[p].id.starts_with("@rules/") {
                    let can_reorder = self.server.view.sort == "Run order";
                    let rule_tools = super::rules_link::tools(&self.selected, can_reorder);
                    sync_tools(ui, rule_tools.as_slice());
                }
            }
        } else if let Some(n) = action.strip_prefix("Rules page size:") {
            v.page_size = n.parse().ok().filter(|n| PAGE_SIZES.contains(n))?;
            // The page turns to the rule picked, if any.
            v.followed.borrow_mut().clear();
            v.page.set(0);
        } else {
            match action {
                "First rules page" => v.page.set(0),
                "Previous rules page" => v.page.set(v.page.get().saturating_sub(1)),
                "Next rules page" => v.page.set((v.page.get() + 1).min(pages - 1)),
                "Last rules page" => v.page.set(pages - 1),
                "Select all rules" => {
                    v.marked = view.iter().map(|&i| self.entries[i].id.clone()).collect();
                }
                "Clear rule selection" => v.marked.clear(),
                "Toggle" | "Delete" | "Duplicate"
                    if view
                        .iter()
                        .filter(|&&i| v.marked.contains(&self.entries[i].id))
                        .count()
                        > 1 =>
                {
                    return Some(self.confirm_rule_batch(action, ui));
                }
                "Move up" | "Move down" if v.sort != "Run order" => {
                    return Some(Err(
                        crate::i18n::tr("Sort by run order to move rules.").into()
                    ));
                }
                _ => return None,
            }
        }
        self.sync_rule_list(ui);
        Some(Ok(None))
    }
    /// A list key on a rule: Up and Down go through the rules as listed
    /// (Up from the first goes to its source), Page Up and Page Down move
    /// within the page, Home and End go to its first and last rule. False
    /// when the key is not the list's here.
    pub(super) fn rule_step(&mut self, command: &str, ui: &Desktop) -> Result<bool> {
        let (source, view) = self.rule_view();
        let (Some(source), Some(picked)) = (source, self.picked_row()) else {
            return Ok(false);
        };
        let size = self.server.view.page_size.max(1);
        let page = self.server.view.page.get();
        let first = (page * size).min(view.len().saturating_sub(1));
        let last = ((page + 1) * size).min(view.len()).saturating_sub(1);
        let target = if picked == source {
            if command != "Next item"
                || view.is_empty()
                || self.server.collapsed.contains(&self.entries[source].id)
            {
                return Ok(false);
            }
            view[first]
        } else {
            let Some(pos) = view.iter().position(|&i| i == picked) else {
                return Ok(false);
            };
            match command {
                // Down from the last rule goes on to the next source.
                "Next item" if pos + 1 == view.len() => return Ok(false),
                "Next item" => view[pos + 1],
                "Previous item" if pos == 0 => source,
                "Previous item" => view[pos - 1],
                "Page down" => view[(pos + crate::shortcuts::PAGE_STEP).min(last).max(pos)],
                "Page up" => {
                    view[pos
                        .saturating_sub(crate::shortcuts::PAGE_STEP)
                        .max(first)
                        .min(pos)]
                }
                "First item" => view[first],
                "Last item" => view[last],
                _ => return Ok(false),
            }
        };
        self.server.view.marked.clear();
        if target != picked {
            self.open_row(target, ui)?;
        }
        self.sync_rule_list(ui);
        Ok(true)
    }
    /// Asks once before changing every rule picked together.
    fn confirm_rule_batch(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let (_, view) = self.rule_view();
        let v = &self.server.view;
        let mut rows: Vec<usize> = view
            .into_iter()
            .filter(|&i| v.marked.contains(&self.entries[i].id))
            .collect();
        let server = rows
            .first()
            .is_some_and(|&i| self.entries[i].id.starts_with("@rules/"));
        let (title, button) = match action {
            "Toggle" => {
                if server {
                    let account = &self.entries[rows[0]].folder;
                    if self
                        .server
                        .cache
                        .get(account)
                        .is_some_and(|(_, d)| d["capabilities"]["singleActive"] == true)
                    {
                        return Err(crate::i18n::tr("Turn scripts on or off one at a time.").into());
                    }
                }
                // Read-only rules and Gmail filters can't be turned off here.
                rows.retain(|&i| self.entries[i].rule_on.is_some());
                if rows.is_empty() {
                    return Err(crate::i18n::tr(
                        "None of the selected rules can be turned on or off here.",
                    )
                    .into());
                }
                // All of them turn the way the rule picked turns.
                let on = !self
                    .picked_row()
                    .is_some_and(|p| self.entries[p].rule_enabled);
                let n = rows.len() as i64;
                let count = server::group_digits(rows.len());
                if on {
                    (
                        crate::i18n::tr_n_fmt(
                            "Turn on {0} rule?",
                            "Turn on {0} rules?",
                            n,
                            &[&count],
                        ),
                        "Turn on",
                    )
                } else {
                    (
                        crate::i18n::tr_n_fmt(
                            "Turn off {0} rule?",
                            "Turn off {0} rules?",
                            n,
                            &[&count],
                        ),
                        "Turn off",
                    )
                }
            }
            "Delete" => {
                rows.retain(|&i| !self.entries[i].rule_locked);
                let count = server::group_digits(rows.len());
                (
                    crate::i18n::tr_n_fmt(
                        "Delete {0} rule?",
                        "Delete {0} rules?",
                        rows.len() as i64,
                        &[&count],
                    ),
                    "Delete",
                )
            }
            _ => {
                let count = server::group_digits(rows.len());
                (
                    crate::i18n::tr_n_fmt(
                        "Duplicate {0} rule?",
                        "Duplicate {0} rules?",
                        rows.len() as i64,
                        &[&count],
                    ),
                    "Duplicate",
                )
            }
        };
        let ids: Vec<String> = rows.iter().map(|&i| self.entries[i].id.clone()).collect();
        self.dialog(ui, "Change rules", vec![], None, &["Cancel", button]);
        ui.set_form_title(title.into());
        if button == "Delete" {
            ui.set_form_message(crate::i18n::tr("This can't be undone.").into());
        }
        self.server.view.pending = Some((button.to_owned(), ids));
        Ok(None)
    }
    /// The confirmed change to several rules: one request that changes them
    /// one after another, each as its own change would (a server checks
    /// each against the rule it last listed), and reports those that failed.
    pub(super) fn submit_rule_batch(
        &mut self,
        action: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        let Some((button, ids)) = self.server.view.pending.take() else {
            self.close_form(ui);
            return Ok(None);
        };
        if action != button {
            self.server.view.pending = Some((button, ids));
            return Ok(None);
        }
        self.close_form(ui);
        self.server.view.marked.clear();
        let on = button == "Turn on";
        let kind = match button.as_str() {
            "Turn on" | "Turn off" => "toggle",
            "Delete" => "delete",
            _ => "duplicate",
        };
        let Some(first) = ids.first() else {
            return Ok(None);
        };
        if !first.starts_with("@rules/") {
            ui.set_status(crate::i18n::tr("Changing the rules…").into());
            return Ok(Some(
                json!({"op":"rules-batch","action":kind,"enabled":on,"ids":ids}),
            ));
        }
        let rows: Vec<Entry> = ids
            .iter()
            .filter_map(|id| self.entries.iter().find(|e| &e.id == id).cloned())
            .collect();
        let Some(account) = rows.first().map(|e| e.folder.clone()) else {
            return Ok(None);
        };
        let a = self
            .accounts
            .iter()
            .find(|a| a.id == account)
            .cloned()
            .ok_or("Account missing")?;
        let mut changes = vec![];
        let mut labels = vec![];
        for row in &rows {
            let r = self.server_rule(row);
            if !r.is_object() {
                continue;
            }
            labels.push(json!(server::op_label(&r)));
            changes.push(match kind {
                "toggle" => json!({"kind":"toggle","enabled":on,"before":r}),
                "delete" => json!({"kind":"delete","before":r,"patch":r}),
                _ => json!({"kind":"create","before":null,"patch":server::duplicate_draft(&r, &a, ui)}),
            });
        }
        ui.set_status(crate::i18n::tr("Changing the rules…").into());
        self.supersede_rule_lists(&account);
        Ok(Some(
            json!({"op":"server-rules-batch","account":account,"changes":changes,"labels":labels}),
        ))
    }
    /// A change to several rules finished: shows the rules as they are now
    /// and says what changed and what did not.
    pub fn finish_rule_batch(
        &mut self,
        account: &str,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) {
        let mut v = match result {
            Ok(v) => v,
            Err(e) => {
                ui.set_status(crate::i18n::tr1("Couldn't change the rules. {}", &e).into());
                // The rules may have changed anyway: a list past fresh loads again.
                self.queue_rule_load(account, false);
                let _ = self.refresh(ui);
                return;
            }
        };
        let batch = v["batch"].take();
        if v["rules"].is_array() {
            self.server_result(account, Ok(v), ui);
        } else {
            if v["listError"].is_string() {
                self.queue_rule_load(account, true);
            }
            let _ = self.refresh(ui);
        }
        let done = batch["done"].as_u64().unwrap_or(0) as usize;
        let failed: Vec<&Value> = batch["failed"]
            .as_array()
            .map(|f| f.iter().collect())
            .unwrap_or_default();
        let total = done + failed.len();
        if failed.is_empty() {
            ui.set_status(
                crate::i18n::tr_n_fmt(
                    "Changed {0} rule.",
                    "Changed {0} rules.",
                    done as i64,
                    &[&server::group_digits(done)],
                )
                .into(),
            );
            ui.set_status_details("".into());
        } else {
            ui.set_status(
                crate::i18n::tr_n_fmt(
                    "Changed {0} of {1} rule. {2} couldn't be changed.",
                    "Changed {0} of {1} rules. {2} couldn't be changed.",
                    total as i64,
                    &[
                        &server::group_digits(done),
                        &server::group_digits(total),
                        &server::group_digits(failed.len()),
                    ],
                )
                .into(),
            );
            let lines: Vec<String> = failed
                .iter()
                .map(|f| {
                    let error = server::friendly_rule_error(&val(f, "/error"), ui);
                    format!("{}: {error}", crate::bidi::safe_identity(&val(f, "/label")))
                })
                .collect();
            ui.set_status_details(lines.join("\n").into());
        }
    }
}
