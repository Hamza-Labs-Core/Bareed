//! Import rules and Export rules: the account's Bareed rules from a file and
//! to one.
use super::*;
use crate::i18n::{tr, tr1, tr_n_fmt};
use crate::server_rules::to_local::{self, interchange::MAX_BYTES};

pub(crate) const IMPORT: &str = "Import rules";
pub(crate) const EXPORT: &str = "Export rules";

/// What was left out, a line for each rule.
fn left_out_lines(report: &Value) -> String {
    let mut lines = vec![];
    for one in report["left"].as_array().into_iter().flatten() {
        let mut why: Vec<String> = one["gaps"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|gap| to_local::gap_text(gap, &server::graph_label))
            .collect();
        let problem = val(one, "/problem");
        if !problem.is_empty() {
            why.push(problem);
        }
        let label = val(one, "/label");
        let label = if label.trim().is_empty() {
            tr("Rule from a file").to_owned()
        } else {
            crate::bidi::safe_identity(&label)
        };
        lines.push(format!("{label}: {}", why.join("; ")));
    }
    lines.join("\n")
}
fn imported(report: &Value) -> String {
    let number = |key: &str| report[key].as_u64().unwrap_or(0) as usize;
    let digits = server::group_digits;
    let (added, off, already) = (number("added"), number("off"), number("already"));
    let left = report["left"].as_array().map_or(0, Vec::len);
    let mut said = vec![if added == 0 {
        tr("No rules were added.").to_owned()
    } else {
        tr_n_fmt(
            "Added {0} rule.",
            "Added {0} rules.",
            added as i64,
            &[&digits(added)],
        )
    }];
    if off > 0 {
        said.push(tr_n_fmt(
            "{0} is turned off. Check it before you turn it on.",
            "{0} are turned off. Check them before you turn them on.",
            off as i64,
            &[&digits(off)],
        ));
    }
    if already > 0 {
        said.push(tr_n_fmt(
            "{0} was already there.",
            "{0} were already there.",
            already as i64,
            &[&digits(already)],
        ));
    }
    if left > 0 {
        said.push(incomplete(left));
    }
    said.join(" ")
}
fn incomplete(left: usize) -> String {
    tr_n_fmt(
        "{0} rule left something out.",
        "{0} rules left something out.",
        left as i64,
        &[&server::group_digits(left)],
    )
}
fn say(ui: &Desktop, status: String, details: String) {
    ui.set_status(status.into());
    ui.set_status_details(details.into());
}

impl Workspace {
    /// Import rules and Export rules. None for any other command.
    pub(super) fn rules_files_command(
        &mut self,
        action: &str,
        ui: &Desktop,
    ) -> Option<Result<Option<Value>>> {
        if self.section != "Rules" || !matches!(action, IMPORT | EXPORT) {
            return None;
        }
        let store = crate::DB.with(|c| c.borrow().clone())?;
        let account = self.current().id.clone();
        if action == IMPORT {
            import(store, account, ui);
        } else {
            export(store, account, ui);
        }
        Some(Ok(None))
    }
}

fn import(store: std::sync::Arc<crate::store::Store>, account: String, ui: &Desktop) {
    let picker = rfd::AsyncFileDialog::new()
        .set_parent(&ui.window().window_handle())
        .set_title(tr("Import rules"))
        .add_filter(
            tr("Rules files"),
            &["json", "sieve", "siv", "sv", "txt", "rwz"],
        )
        .pick_file();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let Some(file) = crate::attachments::block_on(picker) else {
            return;
        };
        let read = || -> Result<Value> {
            use std::io::Read;
            let mut bytes = vec![];
            std::fs::File::open(file.path())?
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            crate::jobs::import_rules(&store, &account, &bytes, chrono::Utc::now())
        };
        let (status, details) = match read() {
            Ok(report) => (imported(&report), left_out_lines(&report)),
            Err(e) => (tr1("Couldn't import the rules. {}", &e), String::new()),
        };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            crate::with_state(|w| {
                let _ = w.refresh(&ui);
            });
            say(&ui, status, details);
        });
    });
}

fn export(store: std::sync::Arc<crate::store::Store>, account: String, ui: &Desktop) {
    let picker = rfd::AsyncFileDialog::new()
        .set_parent(&ui.window().window_handle())
        .set_title(tr("Export rules"))
        .set_file_name("bareed-rules.json")
        .add_filter(tr("Bareed rules"), &["json"])
        .add_filter(tr("Sieve script"), &["sieve"])
        .save_file();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let Some(file) = crate::attachments::block_on(picker) else {
            return;
        };
        let sieve = file
            .path()
            .extension()
            .is_some_and(|e| !e.eq_ignore_ascii_case("json"));
        let write = || -> Result<Option<Vec<Value>>> {
            let Some((text, left)) = crate::jobs::export_rules(&store, &account, sieve)? else {
                return Ok(None);
            };
            std::fs::write(file.path(), text)?;
            Ok(Some(left))
        };
        let (status, details) = match write() {
            Ok(None) => (
                tr("There are no rules to export.").to_owned(),
                String::new(),
            ),
            Ok(Some(left)) => {
                let mut said = tr("Rules exported.").to_owned();
                if !left.is_empty() {
                    said = format!("{said} {}", incomplete(left.len()));
                }
                (said, left_out_lines(&json!({"left":left})))
            }
            Err(e) => (tr1("Couldn't export the rules. {}", &e), String::new()),
        };
        let _ = weak.upgrade_in_event_loop(move |ui| say(&ui, status, details));
    });
}
