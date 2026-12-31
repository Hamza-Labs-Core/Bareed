//! The panel that settles changes made offline against newer server versions.
//! It covers every mailbox, whichever is shown.
use super::*;
use crate::bidi::{isolate_ltr, safe_identity};
use crate::i18n::{tr, tr1};
use crate::store::organizer_queue::{MutationKind, OrganizerKind, OrganizerMutation};
use crate::SyncConflict;

/// How many differing fields a card names before it only counts them.
const SHOWN: usize = 3;

fn clean(text: &str) -> String {
    // Notes run long: the card is there to tell two versions apart.
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = line.chars().take(120).collect();
    safe_identity(&if short.len() < line.len() {
        format!("{short}…")
    } else {
        short
    })
}
fn number(text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        isolate_ltr(text)
    }
}
fn listed(v: &Value, one: impl Fn(&Value) -> String) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .map(one)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}
fn when(v: &Value) -> String {
    let Some(e) = crate::calendar::event_in(&chrono::Local, v.clone()) else {
        return String::new();
    };
    format!(
        "{} · {}",
        crate::i18n::format_short_weekday_date(e.start.date()),
        crate::calendar::time_label(&e, e.start.date())
    )
}
fn day(v: &Value) -> String {
    val(v, "/dateTime")
        .get(..10)
        .and_then(|d| d.parse::<NaiveDate>().ok())
        .map(crate::i18n::format_short_month_day_year)
        .unwrap_or_default()
}
/// What a version says, field by field, in the words of the editor.
fn told(kind: OrganizerKind, v: &Value) -> Vec<(&'static str, String)> {
    let text = |path: &str| clean(&val(v, path));
    let categories = (
        tr("Categories"),
        clean(&crate::categories::names_of(v).join(", ")),
    );
    match kind {
        OrganizerKind::Calendar => vec![
            (tr("Time"), when(v)),
            (tr("Title"), text("/subject")),
            (tr("Location"), text("/location/displayName")),
            (
                tr("Attendees"),
                listed(&v["attendees"], |a| {
                    crate::bidi::safe_address(&val(a, "/emailAddress/address"))
                }),
            ),
            (
                tr("Notes"),
                clean(&crate::rich::plain(&val(v, "/body/content"))),
            ),
            categories,
        ],
        OrganizerKind::People => vec![
            (tr("Name"), text("/displayName")),
            (
                tr("Email"),
                listed(&v["emailAddresses"], |a| {
                    crate::bidi::safe_address(&val(a, "/address"))
                }),
            ),
            (
                tr("Phone"),
                std::iter::once(number(&val(v, "/mobilePhone")))
                    .chain(
                        ["businessPhones", "homePhones"]
                            .iter()
                            .map(|f| listed(&v[*f], |p| number(p.as_str().unwrap_or("")))),
                    )
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            (tr("Company"), text("/companyName")),
            (tr("Notes"), text("/personalNotes")),
            categories,
        ],
        OrganizerKind::Tasks => vec![
            (tr("Title"), text("/title")),
            (
                tr("Status"),
                if v["status"] == "completed" {
                    tr("Completed").into()
                } else {
                    tr("Not completed").into()
                },
            ),
            (tr("Due date"), day(&v["dueDateTime"])),
            (
                tr("Notes"),
                clean(&crate::rich::plain(&val(v, "/body/content"))),
            ),
            categories,
        ],
    }
}
/// What differs, then the two sides.
fn compared(m: &OrganizerMutation) -> (String, String, String) {
    let empty = Value::Null;
    let (local, server) = (
        m.local.as_ref().unwrap_or(&empty),
        m.server.as_ref().unwrap_or(&empty),
    );
    let gone = tr("Deleted").to_owned();
    let (mine, theirs) = (told(m.collection, local), told(m.collection, server));
    let whole = |fields: &[(&str, String)]| {
        fields
            .iter()
            .map(|f| f.1.as_str())
            .filter(|s| !s.is_empty())
            .take(SHOWN)
            .collect::<Vec<_>>()
            .join("\n")
    };
    if m.operation == MutationKind::Delete {
        return (tr("Deleted").into(), gone, whole(&theirs));
    }
    if m.server_deleted {
        return (tr("Deleted").into(), whole(&mine), gone);
    }
    let differing: Vec<_> = mine
        .iter()
        .zip(&theirs)
        .filter(|(a, b)| a.1 != b.1)
        .collect();
    if differing.is_empty() {
        let other = tr("Other details").to_owned();
        return (
            other,
            tr("Changed on this computer").into(),
            tr("Changed on the server").into(),
        );
    }
    let side = |mine: bool| {
        differing
            .iter()
            .take(SHOWN)
            .map(
                |(a, b)| match if mine { a.1.as_str() } else { b.1.as_str() } {
                    "" => tr("(Empty)"),
                    text => text,
                },
            )
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut names: Vec<_> = differing
        .iter()
        .take(SHOWN)
        .map(|(a, _)| a.0.to_owned())
        .collect();
    if differing.len() > SHOWN {
        names.push(tr1("+{} more", &(differing.len() - SHOWN)));
    }
    (names.join(" · "), side(true), side(false))
}
fn card(m: &OrganizerMutation) -> SyncConflict {
    let named = |v: &Option<Value>| {
        let v = v.as_ref()?;
        ["/subject", "/displayName", "/title"]
            .iter()
            .map(|p| clean(&val(v, p)))
            .find(|s| !s.is_empty())
    };
    let (fields, local, server) = compared(m);
    SyncConflict {
        id: m.operation_id.clone().into(),
        account: m.account_id.clone().into(),
        kind: m.collection.name().into(),
        fields: fields.into(),
        title: named(&m.local)
            .or_else(|| named(&m.server))
            .or_else(|| named(&m.base))
            .unwrap_or_else(|| tr("(No title)").into())
            .into(),
        local: local.into(),
        server: server.into(),
        can_copy: m.can_copy(),
    }
}

impl Workspace {
    /// Brings the panel, the pill in the title bar and the rail's dots up to date.
    pub(super) fn show_offline_sync(&self, ui: &Desktop) {
        let Some(store) = &self.contact_store else {
            return;
        };
        let queued = self
            .accounts
            .iter()
            .map(|a| store.organizer_queue(&a.id))
            .collect::<Result<Vec<_>>>();
        let Ok(queued) = queued else {
            tracing::warn!(
                event = "organizer.queue_unread",
                "The queued changes could not be read"
            );
            return;
        };
        let (conflicts, waiting): (Vec<_>, Vec<_>) = queued
            .into_iter()
            .flatten()
            .partition(|m| m.state == crate::store::organizer_queue::MutationState::Conflict);
        let cards: Vec<SyncConflict> = conflicts.iter().map(card).collect();
        ui.set_sync_waiting(waiting.len() as i32);
        if !ui.get_sync_conflicts().iter().eq(cards.iter().cloned()) {
            tracing::debug!(
                event = "organizer.conflicts_shown",
                conflicts = cards.len(),
                waiting = waiting.len(),
                "Offline sync panel changed"
            );
            let count = |kind| conflicts.iter().filter(|m| m.collection == kind).count() as i32;
            ui.set_conflict_pages(model(vec![
                0,
                count(OrganizerKind::Calendar),
                count(OrganizerKind::People),
                count(OrganizerKind::Tasks),
            ]));
            ui.set_sync_conflicts(model(cards));
        }
    }
    /// The job that carries out a choice. One at a time: a second click is dropped.
    pub fn resolve_conflict(
        &mut self,
        account: &str,
        operation: &str,
        choice: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        if !ui.get_sync_resolving().is_empty()
            || !ui.get_sync_conflicts().iter().any(|c| {
                c.id == operation && c.account == account && (c.can_copy || choice != "copy")
            })
        {
            return Ok(None);
        }
        ui.set_sync_resolving(operation.into());
        Ok(Some(
            json!({"op":"resolve-conflict","account":account,"body":{"operation":operation,"choice":choice}}),
        ))
    }
    pub fn conflict_resolved(&mut self, result: std::result::Result<Value, String>, ui: &Desktop) {
        ui.set_sync_resolving("".into());
        self.show_offline_sync(ui);
        ui.set_status(
            match result {
                Err(e) => e,
                Ok(v) if v["note"].is_string() => crate::store::val(&v, "/note"),
                Ok(_)
                    if !ui.get_sync_conflicts().iter().any(|_| true)
                        && ui.get_sync_waiting() > 0 =>
                {
                    tr("Conflict resolved. Your version will sync when you're back online.").into()
                }
                Ok(_) => tr("Conflict resolved.").into(),
            }
            .into(),
        );
    }
}
