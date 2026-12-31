//! A detached reader owns its targets. No callback consults the current workspace.
use crate::{
    bidi, i18n,
    store::{val, Store},
    Desktop, MessageWindow, Result, ThreadItem,
};
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, VecModel};
use std::{cell::RefCell, rc::Rc};

pub(crate) struct Target {
    pub account: String,
    pub id: String,
    pub thread: String,
}

struct PendingChange {
    window: slint::Weak<MessageWindow>,
    index: usize,
    flag: bool,
}

thread_local! {
    static PENDING: RefCell<std::collections::HashMap<u64, PendingChange>> = RefCell::new(std::collections::HashMap::new());
    static WINDOWS: RefCell<Vec<(String, slint::Weak<MessageWindow>)>> = const { RefCell::new(Vec::new()) };
}

pub fn finished(token: u64, success: bool) {
    let Some(PendingChange {
        window: weak,
        index,
        flag,
    }) = PENDING.with(|pending| pending.borrow_mut().remove(&token))
    else {
        return;
    };
    let Some(window) = weak.upgrade() else { return };
    let model = window.get_letters();
    if let Some(mut row) = model.row_data(index) {
        row.changing = false;
        if success {
            if flag {
                row.flagged = !row.flagged;
            } else {
                row.unread = !row.unread;
            }
        }
        model.set_row_data(index, row);
    }
    tracing::debug!(success, "Detached message change finished");
    let notice = if success {
        i18n::tr("Message updated")
    } else {
        i18n::tr("Could not update the message.")
    };
    window.set_notice(notice.into());
}

pub fn close(account: Option<&str>) {
    WINDOWS.with(|list| {
        list.borrow_mut().retain(|(owner, weak)| {
            let Some(window) = weak.upgrade() else {
                return false;
            };
            if account.is_some_and(|a| a != owner) {
                return true;
            }
            let _ = window.hide();
            false
        })
    });
}

/// Adds a window that was not opened by [`open`], which needs a running event loop.
#[cfg(test)]
pub fn shown_for_test(account: &str, window: &MessageWindow) {
    WINDOWS.with(|list| {
        list.borrow_mut()
            .push((account.to_owned(), window.as_weak()))
    });
}

/// Keep interleaved replies. Only a trailing run of quote lines or an explicit
/// reply delimiter starts history. Never fold a message consisting only of quotes.
pub fn preview(body: &str, html: Option<&str>) -> Option<String> {
    let rendered;
    let text = if let Some(html) = html.filter(|s| s.contains("<blockquote")) {
        rendered = bidi::strip_bidi_controls(&crate::rich::plain(html));
        rendered.as_str()
    } else {
        body
    };
    let mut start = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == "-----Original Message-----" || trimmed == "-----الرسالة الأصلية-----"
        {
            start = Some(offset);
            break;
        }
        if trimmed.starts_with(['>', '│']) {
            start.get_or_insert(offset);
        } else if !trimmed.is_empty() {
            start = None;
        }
        offset += line.len();
    }
    let current = text[..start?].trim_end();
    (!current.is_empty()).then(|| current.to_owned())
}

impl Target {
    pub(crate) fn load(&self, store: &Store) -> Result<(String, Vec<Value>)> {
        let mut record = store.listed_record(&self.account, "Mail", &self.id)?;
        crate::jobs::proton_body(store, &self.account, &mut record, None)?;
        let subject = bidi::strip_bidi_controls(&val(&record, "/subject"));
        let mut cards = if self.thread.is_empty() {
            vec![]
        } else {
            store.thread_for(&self.account, &self.thread, Some(&self.id))?
        };
        let mut selected = json!({"id": self.id, "sender":record["from"]["emailAddress"]["name"],
            "address":record["from"]["emailAddress"]["address"], "date":record["receivedDateTime"],
            "read":record["isRead"] == true,"flagged":record["flagged"] == true});
        set_body(&mut selected, &record);
        if let Some(at) = cards.iter().position(|m| m["id"] == self.id) {
            cards[at] = selected;
        } else {
            cards = vec![selected];
        }
        if record["protonBody"] == true {
            for card in &mut cards {
                if card["id"] != self.id && card["text"] == "" {
                    let mut member = store.record(&self.account, "Mail", &val(card, "/id"))?;
                    crate::jobs::proton_body(store, &self.account, &mut member, None)?;
                    set_body(card, &member);
                }
            }
        }
        Ok((subject, cards))
    }

    pub(crate) fn request(&self, id: &str, change: &str) -> (&str, Value) {
        (
            &self.account,
            json!({"op":"mail","id":id,"body":{"type":change}}),
        )
    }
}

fn set_body(card: &mut Value, record: &Value) {
    let body = record["protonRefused"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(i18n::tr_str)
        .unwrap_or_else(|| val(record, "/body/content"));
    if record["protonRefused"].is_null() {
        card["preview"] = json!(preview(&body, record["html"].as_str()));
    }
    card["text"] = json!(body);
}

pub(crate) fn populate(window: &MessageWindow, target: Target, subject: String, cards: Vec<Value>) {
    let mut ids = Vec::new();
    let mut rows = Vec::new();
    for card in cards {
        let id = val(&card, "/id");
        let text = bidi::strip_bidi_controls(&val(&card, "/text"));
        let date = chrono::DateTime::parse_from_rfc3339(&val(&card, "/date"))
            .map(|d| i18n::format_mail_datetime(&d.with_timezone(&chrono::Local)))
            .unwrap_or_default();
        rows.push(ThreadItem {
            sender: bidi::format_person(
                &val(&card, "/sender"),
                &crate::lookalike::format_sender_address(&val(&card, "/address")),
                window.get_rtl(),
            )
            .into(),
            info: date.into(),
            history_preview: card["preview"]
                .as_str()
                .map(bidi::strip_bidi_controls)
                .or_else(|| preview(&text, None))
                .unwrap_or_default()
                .into(),
            text_rtl: bidi::is_rtl_paragraph(&text, window.get_rtl()),
            flagged: card["flagged"] == true,
            text: text.into(),
            open: id == target.id,
            unread: card["read"] != true,
            ..Default::default()
        });
        ids.push(id);
    }
    window.set_heading(subject.into());
    let model = Rc::new(VecModel::from(rows));
    window.set_letters(model.clone().into());
    let weak = window.as_weak();
    window.on_command(move |index, action| {
        let Some(window) = weak.upgrade() else { return };
        let Some(mut row) = model.row_data(index as usize) else {
            return;
        };
        let result = match action.as_str() {
            "toggle" => {
                row.open = !row.open;
                if row.open {
                    i18n::tr("Message expanded")
                } else {
                    i18n::tr("Message collapsed")
                }
            }
            "read" | "flag" => {
                if row.changing {
                    return;
                }
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let token = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let flag = action == "flag";
                let change = if flag {
                    if row.flagged {
                        "unflag"
                    } else {
                        "flag"
                    }
                } else if row.unread {
                    "mark read"
                } else {
                    "mark unread"
                };
                let (account, mut job) = target.request(&ids[index as usize], change);
                job["_readerToken"] = json!(token);
                if !crate::background(account, job) {
                    tracing::warn!("Detached message action queue unavailable");
                    window.set_notice(i18n::tr("Could not queue the message change.").into());
                    return;
                }
                PENDING.with(|pending| {
                    pending.borrow_mut().insert(
                        token,
                        PendingChange {
                            window: window.as_weak(),
                            index: index as usize,
                            flag,
                        },
                    )
                });
                row.changing = true;
                i18n::tr("Message change queued")
            }
            "expand" | "collapse" => {
                for i in 0..model.row_count() {
                    if let Some(mut letter) = model.row_data(i) {
                        letter.open = action == "expand";
                        model.set_row_data(i, letter);
                    }
                }
                window.set_notice(
                    if action == "expand" {
                        i18n::tr("Conversation expanded")
                    } else {
                        i18n::tr("Conversation collapsed")
                    }
                    .into(),
                );
                return;
            }
            _ => return,
        };
        model.set_row_data(index as usize, row);
        window.set_notice(result.into());
    });
    window.set_notice(i18n::tr("Message opened").into());
}

pub fn open(ui: &Desktop, target: Target) -> Result<()> {
    let error = i18n::tr("Could not open the message window.");
    let store = crate::DB.with(|db| db.borrow().clone()).ok_or(error)?;
    let window = MessageWindow::new().map_err(|_| error)?;
    window.set_dark(ui.get_dark());
    window.set_rtl(ui.get_rtl());
    window.set_notice(i18n::tr("Opening message…").into());
    let weak = window.as_weak();
    window.on_dismiss(move || {
        if let Some(window) = weak.upgrade() {
            let _ = window.hide();
        }
    });
    window.show().map_err(|_| error)?;
    #[cfg(windows)]
    crate::window_theme::apply(window.window(), window.get_dark());
    WINDOWS.with(|list| {
        let mut list = list.borrow_mut();
        list.retain(|(_, w)| w.upgrade().is_some());
        list.push((target.account.clone(), window.as_weak()));
    });
    let weak = window.as_weak();
    let hold = store.holders.hold(crate::holders::Holder::MailReader);
    std::thread::Builder::new()
        .spawn(move || {
            let _hold = hold;
            let data = target.load(&store).ok();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = weak.upgrade() else { return };
                if let Some((subject, cards)) = data {
                    tracing::info!(messages = cards.len(), "Opened detached reader");
                    populate(&window, target, subject, cards);
                } else {
                    tracing::warn!("Detached message read failed");
                    window.set_notice(i18n::tr("Could not load the message.").into());
                }
            });
        })
        .map_err(|_| {
            let _ = window.hide();
            error
        })?;
    ui.set_status(i18n::tr("Opened in a new window").into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_trailing_history_is_folded() {
        assert_eq!(
            preview("Reply\r\n> old\r\n>> older", None).as_deref(),
            Some("Reply")
        );
        assert_eq!(
            preview("وقت 12:30\n> first\nرد\n> last", None).as_deref(),
            Some("وقت 12:30\n> first\nرد")
        );
        assert_eq!(
            preview("Now\n-----Original Message-----\nThen", None).as_deref(),
            Some("Now")
        );
        assert_eq!(preview("> question\nanswer", None), None);
        assert_eq!(preview("> only text", None), None);
        let html =
            "<p>موعد 12:30</p><blockquote><p>old</p><blockquote>older</blockquote></blockquote>";
        assert_eq!(preview("", Some(html)).as_deref(), Some("موعد 12:30"));
    }
}
