//! Group boundaries are part of the row, so they never take a selection index.
use super::*;
use crate::i18n::tr;
use crate::list_sort::SortField;

fn day(e: &Entry) -> Option<NaiveDate> {
    chrono::DateTime::parse_from_rfc3339(&e.received)
        .ok()
        .map(|d| d.with_timezone(&Local).date_naive())
}

pub(crate) fn reaches(e: &Entry, target: NaiveDate) -> bool {
    !e.child && !e.pinned && day(e).is_some_and(|d| d <= target)
}

fn bucket(date: NaiveDate, today: NaiveDate) -> &'static str {
    let age = (today - date).num_days();
    let monday = i64::from(today.weekday().num_days_from_monday());
    match age {
        ..=-1 => tr("Future"),
        0 => tr("Today"),
        1 => tr("Yesterday"),
        n if n <= monday => tr("Earlier this week"),
        n if n <= monday + 7 => tr("Last week"),
        _ => tr("Older"),
    }
}

pub(super) fn headings(entries: &[Entry], field: SortField) -> Vec<String> {
    let today = Local::now().date_naive();
    let mut last = None;
    entries
        .iter()
        .map(|e| {
            if e.child {
                return String::new();
            }
            let label = if e.pinned {
                tr("Pinned").to_owned()
            } else if field == SortField::From {
                crate::bidi::safe_sender_list(&e.subtitle)
            } else if field == SortField::Date {
                day(e)
                    .map(|d| bucket(d, today))
                    .unwrap_or_else(|| tr("Older"))
                    .to_owned()
            } else {
                String::new()
            };
            let key = (e.pinned, label.clone());
            if last.as_ref() == Some(&key) {
                return String::new();
            }
            last = Some(key);
            label
        })
        .collect()
}

impl Workspace {
    pub(super) fn row_place(&self, e: &Entry, search: bool) -> (bool, String) {
        let account = if e.mailbox.is_empty() {
            Some(self.current())
        } else {
            self.accounts.iter().find(|a| a.id == e.mailbox)
        };
        let id = if e.folder.is_empty() {
            &self.folder
        } else {
            &e.folder
        };
        let folder = account.and_then(|a| a.folders.iter().find(|f| &f.0 == id));
        let outgoing =
            folder.is_some_and(|f| matches!(f.2.as_str(), "sent" | "draft" | "drafts" | "outbox"));
        let name = if search {
            let raw = folder.map_or_else(
                || id.clone(),
                |f| crate::i18n::format_folder_name(&f.0, &f.1, &f.2),
            );
            crate::bidi::safe_identity(&raw)
        } else {
            String::new()
        };
        (outgoing, name)
    }

    // Use the old model's group heights before publishing the new rows.
    pub(super) fn scroll_anchor(
        &self,
        entries: &[Entry],
        groups: &[String],
        ui: &Desktop,
    ) -> Option<f32> {
        if self.viewport_top <= 0. || self.jump_day.is_some() {
            return None;
        }
        let rows = ui.get_rows();
        let height = |e: &Entry, heading: bool| {
            ui.invoke_row_height(true, e.child, !e.categories.is_empty())
                + if heading { ui.get_group_height() } else { 0. }
        };
        let mut y = 0.;
        for (i, old) in self.entries.iter().enumerate() {
            let h = height(old, !rows.row_data(i)?.group_heading.is_empty());
            if y + h > self.viewport_top {
                let index = entries.iter().position(|e| {
                    e.id == old.id && e.child == old.child && e.mailbox == old.mailbox
                })?;
                let bottom: f32 = entries[..=index]
                    .iter()
                    .zip(groups)
                    .map(|(e, g)| height(e, !g.is_empty()))
                    .sum();
                return Some((bottom - (y + h - self.viewport_top)).max(0.));
            }
            y += h;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn week_boundaries_and_conversation_children() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        for (age, expected) in [
            (0, "Today"),
            (1, "Yesterday"),
            (3, "Earlier this week"),
            (4, "Last week"),
            (10, "Last week"),
            (11, "Older"),
        ] {
            assert_eq!(
                bucket(today - chrono::Duration::days(age), today),
                tr(expected)
            );
        }
        let mut entries = vec![Entry::default(); 5];
        entries[0].pinned = true;
        entries[1].subtitle = "Ann".into();
        entries[2].child = true;
        entries[3].subtitle = "Ann".into();
        entries[4].subtitle = "Ben".into();
        let groups = headings(&entries, SortField::From);
        assert_eq!(groups[0], tr("Pinned"));
        assert!(groups[1].contains("Ann"));
        assert!(groups[2].is_empty() && groups[3].is_empty());
        assert!(groups[4].contains("Ben"));
    }
}
