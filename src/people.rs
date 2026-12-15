//! Reading pane people and the local profile flyout.
use crate::{
    bidi::{safe_address, strip_bidi_controls},
    pictures::{self, ReceivingProvider},
    store::{val, Store},
    workspace::model,
    Desktop, Person, RecipientRow, Result,
};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc};

pub fn person(name: &str, address: &str) -> Person {
    let address = safe_address(address.trim());
    let name = strip_bidi_controls(name.trim());
    Person {
        name: if safe_address(&name) == address {
            "".into()
        } else {
            if name.contains('@') {
                safe_address(&name).into()
            } else {
                name.into()
            }
        },
        address: address.into(),
        group: false,
    }
}

fn delivery(m: &Value, provider: ReceivingProvider, host: &str) -> Option<String> {
    let trace = &m["deliveryTrace"];
    let trusted = |id: &str| match provider {
        ReceivingProvider::Generic => !host.is_empty() && pictures::authserv_matches_host(id, host),
        _ => provider.matches_authserv_id(id),
    };
    let receiver = val(trace, "/receiver");
    if !trusted(&receiver) {
        return None;
    }
    let fields = trace["fields"].as_array()?;
    for key in [
        "delivered-to",
        "x-ms-exchange-organization-originalenveloperecipients",
        "x-original-to",
        "envelope-to",
        "x-forwarded-to",
        "for",
        "x-forwarded-for",
    ] {
        for entry in fields.iter().filter(|e| e["field"] == key) {
            if key == "for" && !trusted(&val(entry, "/host")) {
                continue;
            }
            if key.starts_with("x-ms-") && provider != ReceivingProvider::Microsoft {
                continue;
            }
            let raw = val(entry, "/value");
            let addr = raw
                .split([' ', ',', ';'])
                .next()
                .unwrap_or("")
                .trim_matches(['<', '>']);
            if !addr.starts_with('@')
                && !addr.ends_with('@')
                && addr.len() <= 320
                && addr.matches('@').count() == 1
                && !addr
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || "<>".contains(c))
                && strip_bidi_controls(addr) == addr
            {
                return Some(addr.into());
            }
        }
    }
    None
}

pub fn recipients(m: &Value, provider: ReceivingProvider, host: &str) -> ModelRc<RecipientRow> {
    let mut rows = vec![];
    let mut delivered = delivery(m, provider, host);
    for (kind, key) in ["to", "cc", "bcc"].iter().enumerate() {
        let parsed;
        let mut source = &m[format!("{key}Recipients")];
        if !source.is_array() {
            parsed = crate::provider::mime::graph_recipients(m[key].as_str().unwrap_or(""))
                .unwrap_or_default();
            source = &parsed;
        }
        let mut people = vec![];
        for r in source.as_array().into_iter().flatten() {
            let email = &r["emailAddress"];
            let addr = val(email, "/address");
            if addr.trim().is_empty() {
                continue;
            }
            if kind < 2
                && delivered
                    .as_ref()
                    .is_some_and(|d| d.eq_ignore_ascii_case(addr.trim()))
            {
                delivered = None;
            }
            let mut who = person(&val(email, "/name"), &addr);
            who.group =
                r["isGroup"] == true || email["type"] == "group" || r["type"] == "distributionList";
            people.push(who);
        }
        if !people.is_empty() {
            rows.push(RecipientRow {
                kind: kind as i32,
                people: model(people),
            });
        }
    }
    if let Some(d) = delivered {
        rows.push(RecipientRow {
            kind: 3,
            people: model(vec![person("", &d)]),
        });
    }
    model(rows)
}

pub fn wire(ui: &Desktop) {
    let weak = ui.as_weak();
    ui.on_copy_person(move |name, addr, both| {
        let addr = strip_bidi_controls(&addr);
        let name = strip_bidi_controls(&name);
        let text = if both && !name.is_empty() && name != addr {
            format!("{name} <{addr}>")
        } else {
            addr
        };
        if let Some(ui) = weak.upgrade() {
            ui.invoke_write_clipboard(text.into());
        }
    });
    let weak = ui.as_weak();
    ui.on_open_person(move |name, addr| {
        if let Some(ui) = weak.upgrade() {
            let addr = strip_bidi_controls(&addr);
            if addr.is_empty() {
                return;
            }
            ui.set_person_name(if name.is_empty() {
                safe_address(&addr).into()
            } else {
                name
            });
            ui.set_person_address(safe_address(&addr).into());
            let initials: String = ui
                .get_person_name()
                .split_whitespace()
                .filter_map(|s| s.chars().find(|c| c.is_alphanumeric()))
                .take(2)
                .collect();
            ui.set_person_initials(initials.to_uppercase().into());
            ui.set_person_ready(false);
            ui.set_person_open(true);
            ui.invoke_lookup_person(addr.into());
        }
    });
    let weak = ui.as_weak();
    let links = ui.global::<crate::PersonLinks>();
    links.on_open(move |p| {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_open_person(p.name, p.address)
        }
    });
    let weak = ui.as_weak();
    links.on_copy(move |p, both| {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_copy_person(p.name, p.address, both)
        }
    });
    links.on_parse(|s| {
        model(
            crate::provider::mime::recipients(&s)
                .unwrap_or_default()
                .into_iter()
                .map(|(n, a)| person(&n, &a))
                .collect(),
        )
    });
}

#[derive(Default)]
pub struct Card {
    pub count: usize,
    pub first: String,
    pub last: String,
    pub messages: Vec<Value>,
    pub files: Vec<Value>,
    pub contact: Value,
    pub blocked: bool,
    pub trusted: bool,
    pub auth: i32,
}
pub fn lookup(store: &Store, account: &str, addr: &str) -> Result<Card> {
    let mut card = Card {
        blocked: store.is_blocked_sender(account, addr)?,
        trusted: store.picture_permission(account, addr, None)?,
        contact: store.person_contact(account, addr)?,
        ..Default::default()
    };
    let mut latest = 0;
    for a in store.accounts()? {
        let hits = store.person_history(&a.id, addr)?;
        card.count += hits.count;
        if !hits.first.is_empty() && (card.first.is_empty() || hits.first < card.first) {
            card.first = hits.first;
        }
        for mut item in hits.messages {
            item["accountName"] = safe_address(&a.email).into();
            if let Some(folder) = a.folders.iter().find(|f| item["folder"] == f.0) {
                item["folderName"] = folder.1.clone().into();
            }
            card.messages.push(item);
        }
        if let Some(msg) = hits
            .inbound
            .filter(|m| m["stamp"].as_i64().unwrap_or_default() >= latest)
        {
            latest = msg["stamp"].as_i64().unwrap_or_default();
            let pol = pictures::policy_input_from_map(
                &a.id,
                msg.as_object().unwrap(),
                None,
                a.receiving_provider,
                "",
            );
            card.auth = match pictures::evaluate_auth_with_host(
                &pol.auth_headers,
                a.receiving_provider,
                store.trusted_auth_host(&a.id)?.as_deref(),
            ) {
                pictures::AuthOutcome::Pass => 1,
                pictures::AuthOutcome::Fail => -1,
                _ => 0,
            };
        }
        card.files.extend(hits.files);
    }
    for list in [&mut card.messages, &mut card.files] {
        list.sort_by_key(|v| std::cmp::Reverse(v["stamp"].as_i64().unwrap_or_default()));
        list.truncate(5);
    }
    if let Some(m) = card.messages.first() {
        card.last = val(m, "/date");
    }
    Ok(card)
}
fn day(v: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(v)
        .map(|d| {
            crate::i18n::format_short_month_day_year(d.with_timezone(&chrono::Local).date_naive())
        })
        .unwrap_or_default()
}

pub fn install(ui: &Desktop, card: &Card) {
    let contact = &card.contact;
    let name = val(contact, "/displayName");
    if !name.is_empty() {
        ui.set_person_name(strip_bidi_controls(&name).into());
    }
    ui.set_person_count(card.count.min(i32::MAX as usize) as i32);
    ui.set_person_first(day(&card.first).into());
    ui.set_person_last(day(&card.last).into());
    ui.set_person_contact(contact.is_object());
    ui.set_person_blocked(card.blocked);
    ui.set_person_trusted(card.trusted);
    ui.set_person_auth(card.auth);
    let mut info = vec![];
    for key in [
        "jobTitle",
        "title",
        "companyName",
        "company",
        "mobilePhone",
        "phone",
        "businessPhones",
        "homePhones",
    ] {
        for text in contact[key]
            .as_array()
            .into_iter()
            .flatten()
            .chain(std::iter::once(&contact[key]))
            .filter_map(Value::as_str)
        {
            if !text.is_empty() && !info.contains(&text) {
                info.push(text);
            }
        }
    }
    ui.set_person_info(strip_bidi_controls(&info.join(" · ")).into());
    let mut emails = vec![person(&ui.get_person_name(), &ui.get_person_address())];
    for addr in contact["emailAddresses"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| val(e, "/address"))
        .chain([val(contact, "/email")])
    {
        if !addr.is_empty()
            && !emails
                .iter()
                .any(|e| e.address.eq_ignore_ascii_case(&safe_address(&addr)))
        {
            emails.push(person(&ui.get_person_name(), &addr));
        }
    }
    ui.set_person_emails(model(emails));
    ui.set_person_messages(model(
        card.messages
            .iter()
            .map(|m| crate::PersonEntry {
                title: strip_bidi_controls(&val(m, "/title")).into(),
                detail: format!(
                    "{} · {} · {}",
                    day(&val(m, "/date")),
                    val(m, "/accountName"),
                    val(m, "/folderName")
                )
                .into(),
            })
            .collect(),
    ));
    ui.set_person_files(model(
        card.files
            .iter()
            .map(|f| crate::PersonEntry {
                title: strip_bidi_controls(&val(f, "/name")).into(),
                detail: format!(
                    "{} · {}",
                    day(&val(f, "/date")),
                    crate::attachments::size_label(f["size"].as_u64().unwrap_or_default())
                )
                .into(),
            })
            .collect(),
    ));
    ui.set_person_ready(true);
}

thread_local! {static CURRENT:std::cell::RefCell<Card>=std::cell::RefCell::new(Card::default());}

pub(super) fn connect(ui: &Desktop, send: crate::WorkQueues) {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };
    // A single consumer coalesces clicks while the store is busy. Never
    // install the result of a previous click over a newer card.
    let serial = Arc::new(AtomicU64::new(0));
    let (wake, requests) = std::sync::mpsc::sync_channel::<()>(1);
    type Request = (u64, Arc<Store>, String, String);
    let latest = Arc::new(std::sync::Mutex::new(None::<Request>));
    let pending = latest.clone();
    let worker_serial = serial.clone();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        while requests.recv().is_ok() {
            let next = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some((token, db, account, address)) = next else {
                continue;
            };
            let result = lookup(&db, &account, &address).map_err(|e| e.to_string());
            let serial = worker_serial.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if !ui.get_person_open() || serial.load(Ordering::Acquire) != token {
                    return;
                }
                match result {
                    Ok(card) => {
                        install(&ui, &card);
                        CURRENT.with(|c| *c.borrow_mut() = card);
                    }
                    Err(e) => {
                        ui.set_person_open(false);
                        ui.set_status(e.into());
                    }
                }
            });
        }
    });
    ui.on_lookup_person(move |addr| {
        let Some(db) = crate::DB.with(|d| d.borrow().clone()) else {
            return;
        };
        let mut account = String::new();
        crate::with_state(|w| account = w.current().id.clone());
        CURRENT.with(|c| *c.borrow_mut() = Card::default());
        let token = serial.fetch_add(1, Ordering::AcqRel) + 1;
        *latest.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((token, db, account, addr.to_string()));
        let _ = wake.try_send(());
    });
    let weak = ui.as_weak();
    ui.on_person_action(move |action, index| {
        let Some(ui) = weak.upgrade() else { return };
        let address = strip_bidi_controls(&ui.get_person_address());
        crate::with_state(|w| {
            let result = CURRENT
                .with(|c| w.person_action(&ui, &action, index as usize, &address, &c.borrow()));
            if result.is_ok() {
                ui.set_person_open(false);
            }
            crate::dispatch(&send, w, &ui, result);
        });
    });
}

#[cfg(test)]
mod ui_review {
    use crate::{Desktop, Row};
    use slint::platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PointerEventButton, WindowAdapter, WindowEvent,
    };
    use slint::{ComponentHandle, LogicalPosition, PhysicalSize};
    use std::{cell::Cell, rc::Rc};

    struct Screen(Rc<MinimalSoftwareWindow>);
    impl Platform for Screen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    fn window() -> (Desktop, Rc<MinimalSoftwareWindow>) {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Screen(win.clone()))).unwrap();
        let ui = Desktop::new().unwrap();
        win.set_size(PhysicalSize::new(1280, 840));
        ui.set_has_account(true);
        ui.set_is_inbox(true);
        ui.set_heading("Inbox".into());
        ui.set_account_name("alex@studio.example".into());
        ui.set_mode("Mail".into());
        ui.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![
            Row {
                title: "First message".into(),
                subtitle: "Mira".into(),
                ..Default::default()
            },
            Row {
                title: "Second message".into(),
                subtitle: "Sam".into(),
                ..Default::default()
            },
        ])));
        ui.set_row_people(slint::ModelRc::new(slint::VecModel::from(vec![
            crate::Person {
                name: "Mira".into(),
                address: "mira@studio.example".into(),
                ..Default::default()
            },
            crate::Person {
                name: "Sam".into(),
                address: "sam@studio.example".into(),
                ..Default::default()
            },
        ])));
        ui.set_picked(0);
        ui.show().unwrap();
        render(&win);
        (ui, win)
    }
    fn render(win: &MinimalSoftwareWindow) {
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); 1280 * 840];
        win.draw_if_needed(|r| {
            r.render(&mut buf, 1280);
        });
    }
    fn click(ui: &Desktop, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }
    #[test]
    fn clicking_list_sender_selects_second_message() {
        let (ui, win) = window();
        let selected = Rc::new(Cell::new(-1));
        let track = selected.clone();
        ui.on_select_row(move |index| track.set(index));
        click(&ui, 310., 248.);
        render(&win);
        assert_eq!(
            selected.get(),
            1,
            "sender click must select the second message"
        );
        assert!(!ui.get_person_open());
    }
}
