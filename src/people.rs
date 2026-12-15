//! Reading pane people and the local profile flyout.
use crate::{
    bidi::{safe_address, safe_identity, strip_bidi_controls},
    pictures::{self, ReceivingProvider},
    store::{val, Store},
    workspace::model,
    Desktop, Person, RecipientRow, Result,
};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc};

#[cfg(test)]
mod review_repros;

/// A person as a chip, a row or a card shows them. `name` is empty when the
/// display name adds nothing or cannot be trusted, and the view then shows
/// `address`, so a name is never the only thing standing in for an address.
pub fn person(name: &str, address: &str) -> Person {
    let address = plain_address(address);
    Person {
        name: safe_identity(&shown_name(name, &address)).into(),
        address: safe_address(&address).into(),
        group: false,
    }
}

/// An address without anything that could reorder, hide or split it.
fn plain_address(address: &str) -> String {
    strip_bidi_controls(address)
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace() && !hidden(*c))
        .collect()
}

/// Zero-width and invisible characters that can hide inside a name.
fn hidden(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{34f}' | '\u{180e}' | '\u{200b}'..='\u{200d}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
}

/// The display name worth showing beside `address`: without controls or
/// hidden characters, and empty when it only repeats the address or shows a
/// different one, including with a full-width or small `@`.
pub(crate) fn shown_name(name: &str, address: &str) -> String {
    let mut clean = String::new();
    for c in strip_bidi_controls(name).chars().filter(|c| !hidden(*c)) {
        match c {
            '\u{ff20}' | '\u{fe6b}' => clean.push('@'),
            c if c.is_whitespace() || c.is_control() => {
                if c.is_whitespace() && !clean.ends_with(' ') {
                    clean.push(' ')
                }
            }
            c => clean.push(c),
        }
    }
    let clean = clean.trim();
    let address = plain_address(address);
    if clean.to_lowercase() == address.to_lowercase()
        || pictures::display_name_impersonates(clean, &address)
    {
        return String::new();
    }
    clean.to_owned()
}

/// What "Copy" puts on the clipboard. With `both` it is a single RFC 5322
/// mailbox: a name with any special character is a quoted string, so a comma
/// or an address inside the name can never paste as a second recipient.
pub(crate) fn copy_text(name: &str, address: &str, both: bool) -> String {
    let address = plain_address(address);
    let name = shown_name(name, &address);
    if !both || name.is_empty() {
        return address;
    }
    if name.chars().all(|c| c.is_alphanumeric() || " !#$%&'*+-/=?^_`{|}~".contains(c)) {
        return format!("{name} <{address}>");
    }
    format!("\"{}\" <{address}>", name.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The address a message was delivered to, from trusted envelope evidence
/// only. Any doubt gives `None`: no line is better than a wrong one.
fn delivery(m: &Value, provider: ReceivingProvider, host: &str) -> Option<String> {
    pictures::delivered_to(m, provider == ReceivingProvider::Microsoft, |id| match provider {
        ReceivingProvider::Generic => !host.is_empty() && pictures::authserv_matches_host(id, host),
        _ => provider.matches_authserv_id(id),
    })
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
        if let Some(ui) = weak.upgrade() {
            ui.invoke_write_clipboard(copy_text(&name, &addr, both).into());
        }
    });
    let weak = ui.as_weak();
    ui.on_open_person(move |name, addr| {
        if let Some(ui) = weak.upgrade() {
            let addr = plain_address(&addr);
            if addr.is_empty() {
                return;
            }
            // A caller may pass any text as the name. Check it again here.
            let name = shown_name(&name, &addr);
            ui.set_person_name(if name.is_empty() {
                safe_address(&addr).into()
            } else {
                safe_identity(&name).into()
            });
            ui.set_person_address(safe_address(&addr).into());
            // Nothing of the card before this one may show while the new one loads.
            ui.set_person_contact(false);
            ui.set_person_blocked(false);
            ui.set_person_trusted(false);
            ui.set_person_auth(0);
            ui.set_person_count(0);
            ui.set_person_first("".into());
            ui.set_person_last("".into());
            ui.set_person_info("".into());
            ui.set_person_emails(Default::default());
            ui.set_person_messages(Default::default());
            ui.set_person_files(Default::default());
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
    /// The account every part of this card was read from.
    pub account: String,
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
/// Everything the card shows about `addr`, read from `account` alone. Another
/// account's subjects, folders, files and authentication results never appear
/// in it, and the count is the one a search of this account finds.
pub fn lookup(store: &Store, account: &str, addr: &str) -> Result<Card> {
    let a = store
        .accounts()?
        .into_iter()
        .find(|a| a.id == account)
        .ok_or_else(|| crate::i18n::tr("Account not found"))?;
    let hits = store.person_history(account, addr)?;
    let mut card = Card {
        account: account.to_owned(),
        blocked: store.is_blocked_sender(account, addr)?,
        trusted: store.picture_permission(account, addr, None)?,
        contact: store.person_contact(account, addr)?,
        count: hits.count,
        first: hits.first,
        files: hits.files,
        ..Default::default()
    };
    for mut item in hits.messages {
        if let Some(folder) = a.folders.iter().find(|f| item["folder"] == f.0) {
            item["folderName"] = folder.1.clone().into();
        }
        card.messages.push(item);
    }
    if let Some(msg) = hits.inbound.as_ref().and_then(Value::as_object) {
        let policy = pictures::policy_input_from_map(account, msg, None, a.receiving_provider, "");
        card.auth = match pictures::evaluate_auth_with_host(
            &policy.auth_headers,
            a.receiving_provider,
            store.trusted_auth_host(account)?.as_deref(),
        ) {
            pictures::AuthOutcome::Pass => 1,
            pictures::AuthOutcome::Fail => -1,
            _ => 0,
        };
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
        let name = strip_bidi_controls(&name);
        let initials: String = name
            .split_whitespace()
            .filter_map(|s| s.chars().find(|c| c.is_alphanumeric()))
            .take(2)
            .collect();
        ui.set_person_initials(initials.to_uppercase().into());
        ui.set_person_name(name.into());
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
                    "{} · {}",
                    day(&val(m, "/date")),
                    strip_bidi_controls(&val(m, "/folderName"))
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

type Request = (u64, std::sync::Arc<Store>, String, String);
/// Work handed back to the UI thread.
pub(crate) type Posted = Box<dyn FnOnce(&Desktop) + Send>;

/// The newest card lookup. A single worker reads it, so clicks coalesce while
/// the store is busy, and `serial` names the only lookup allowed to install.
#[derive(Default)]
struct Lookups {
    serial: std::sync::atomic::AtomicU64,
    latest: std::sync::Mutex<Option<Request>>,
}
impl Lookups {
    /// Drops the queued lookup and outdates the running one.
    fn cancel(&self) {
        self.serial.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.latest.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

thread_local! {
    static CURRENT: std::cell::RefCell<Card> = std::cell::RefCell::new(Card::default());
    static LOOKUPS: std::cell::RefCell<Option<std::sync::Arc<Lookups>>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
thread_local! {
    /// Tests receive the worker's results here and run them when they choose.
    pub(crate) static TEST_POST: std::cell::RefCell<Option<std::sync::mpsc::Sender<Posted>>> = const { std::cell::RefCell::new(None) };
}

/// Closes the card and cancels its lookup. The card belongs to the account it
/// was opened from, so switching accounts ends it, and so does closing it.
pub(crate) fn cancel(ui: &Desktop) {
    LOOKUPS.with(|l| {
        if let Some(lookups) = l.borrow().as_ref() {
            lookups.cancel()
        }
    });
    CURRENT.with(|c| *c.borrow_mut() = Card::default());
    ui.set_person_ready(false);
    ui.set_person_open(false);
}

fn poster(ui: &Desktop) -> Box<dyn Fn(Posted) + Send> {
    #[cfg(test)]
    if let Some(tx) = TEST_POST.with(|p| p.borrow().clone()) {
        return Box::new(move |job| {
            let _ = tx.send(job);
        });
    }
    let weak = ui.as_weak();
    Box::new(move |job| {
        let _ = weak.upgrade_in_event_loop(move |ui| job(&ui));
    })
}

/// Installs a finished lookup, unless a newer one replaced it, the card closed
/// or the account it read is no longer the one shown.
fn finish(ui: &Desktop, lookups: &Lookups, token: u64, account: &str, result: std::result::Result<Card, String>) {
    if !ui.get_person_open() || lookups.serial.load(std::sync::atomic::Ordering::Acquire) != token {
        return;
    }
    let mut shown = false;
    crate::with_state(|w| shown = w.current().id == account);
    if !shown {
        cancel(ui);
        return;
    }
    match result {
        Ok(mut card) => {
            // The editor reads the provider shape, including for local contacts.
            if val(&card.contact, "/emailAddresses/0/address").is_empty() {
                let email = val(&card.contact, "/email");
                if !email.is_empty() {
                    let mut emails = card.contact["emailAddresses"].as_array().cloned().unwrap_or_default();
                    emails.insert(0, serde_json::json!({"address":email}));
                    card.contact["emailAddresses"] = Value::Array(emails);
                }
            }
            install(ui, &card);
            CURRENT.with(|c| *c.borrow_mut() = card);
        }
        Err(e) => {
            cancel(ui);
            ui.set_status(e.into());
        }
    }
}

pub(super) fn connect(ui: &Desktop, send: crate::WorkQueues) {
    use std::sync::{atomic::Ordering, Arc};
    let lookups = Arc::new(Lookups::default());
    LOOKUPS.with(|l| *l.borrow_mut() = Some(lookups.clone()));
    let (wake, requests) = std::sync::mpsc::sync_channel::<()>(1);
    let (worker, post) = (lookups.clone(), poster(ui));
    std::thread::spawn(move || {
        while requests.recv().is_ok() {
            let next = worker.latest.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some((token, db, account, address)) = next else {
                continue;
            };
            // Cancelled while it waited: do not read the store for it.
            if worker.serial.load(Ordering::Acquire) != token {
                continue;
            }
            let result = lookup(&db, &account, &address).map_err(|e| e.to_string());
            let lookups = worker.clone();
            post(Box::new(move |ui| finish(ui, &lookups, token, &account, result)));
        }
    });
    ui.on_lookup_person(move |addr| {
        let Some(db) = crate::DB.with(|d| d.borrow().clone()) else {
            return;
        };
        let mut account = None;
        crate::with_state(|w| account = Some(w.current().id.clone()));
        let Some(account) = account else { return };
        CURRENT.with(|c| *c.borrow_mut() = Card::default());
        let token = lookups.serial.fetch_add(1, Ordering::AcqRel) + 1;
        *lookups.latest.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((token, db, account, plain_address(&addr)));
        let _ = wake.try_send(());
    });
    let weak = ui.as_weak();
    ui.on_person_action(move |action, index| {
        let Some(ui) = weak.upgrade() else { return };
        let address = plain_address(&ui.get_person_address());
        crate::with_state(|w| {
            let result = CURRENT
                .with(|c| w.person_action(&ui, &action, index as usize, &address, &c.borrow()));
            if result.is_ok() {
                cancel(&ui);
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
    #[test]
    fn address_like_names_cannot_replace_the_mailbox() {
        let (ui, _) = window();
        let links = ui.global::<crate::PersonLinks>();
        let misleading = super::person("team@company.example", "other@outside.example");
        assert_eq!(
            links.invoke_display_name(misleading.clone()),
            misleading.address
        );
        assert_eq!(
            links.invoke_display_name(super::person("Mira", "mira@atelier.example")),
            crate::bidi::safe_identity("Mira")
        );
    }

    #[test]
    fn stored_display_name_updates_avatar() {
        let (ui, _) = window();
        ui.set_person_initials("A".into());
        let card = super::Card {
            contact: serde_json::json!({"displayName":"Mira Hassan","email":"mira@studio.example"}),
            ..Default::default()
        };
        super::install(&ui, &card);
        assert_eq!(ui.get_person_initials(), "MH");
    }

    #[test]
    fn card_focus_wraps_and_results_support_the_keyboard() {
        use slint::platform::Key;
        let (ui, win) = window();
        let activated = Rc::new(Cell::new(0));
        let track = activated.clone();
        ui.on_person_action(move |action, _| {
            if action == "message" {
                track.set(track.get() | 1);
            }
            if action == "file" {
                track.set(track.get() | 2);
            }
        });
        let entry = super::model(vec![crate::PersonEntry {
            title: "Studio samples".into(),
            ..Default::default()
        }]);
        ui.set_person_messages(entry.clone());
        ui.set_person_files(entry);
        ui.set_person_ready(true);
        ui.set_person_open(true);
        render(&win);
        let press = |text: slint::SharedString| {
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
            render(&win);
        };
        press(Key::Backtab.into());
        press(Key::Tab.into());
        assert!(ui.get_person_open());
        // Walk to the first result, passing the header and the action buttons.
        for _ in 0..11 {
            press(Key::Tab.into());
            press(Key::Return.into());
            if activated.get() != 0 {
                break;
            }
        }
        assert_eq!(activated.get(), 1);
        press(Key::Tab.into());
        press(" ".into());
        assert_eq!(activated.get(), 3);
        press(Key::Tab.into());
        press(Key::Return.into());
        assert!(!ui.get_person_open());
    }

    #[test]
    fn card_body_is_visible_below_status() {
        let (ui, win) = window();
        ui.set_person_open(true);
        ui.set_person_ready(true);
        ui.set_person_contact(true);
        ui.set_person_count(1);
        ui.set_person_messages(super::model(vec![crate::PersonEntry {
            title: "Studio samples".into(),
            ..Default::default()
        }]));
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); 1280 * 840];
        win.draw_if_needed(|r| {
            r.render(&mut buf, 1280);
        });
        let ink = buf
            .chunks_exact(1280)
            .skip(360)
            .take(200)
            .flat_map(|line| &line[880..1240])
            .filter(|pixel| pixel.red < 160)
            .count();
        assert!(
            ink > 50,
            "Card body must render below the status row. Found {ink} ink pixels."
        );
    }

    #[test]
    fn review_captures() {
        let Some(dir) = std::env::var_os("BAREED_REVIEW_CAPTURE") else {
            return;
        };
        let out = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&out).unwrap();
        let (ui, win) = window();
        let address = "mira@atelier.example";
        let author = super::person("Mira Hassan", address);
        let spoof = super::person("director@atelier.example", "external@vendor.example");
        ui.set_rows(super::model(vec![
            Row {
                subtitle: "Mira Hassan".into(),
                title: "Studio review".into(),
                preview: "Hi Alex, could we meet on Thursday?".into(),
                meta: "10:30".into(),
                ..Default::default()
            },
            Row {
                subtitle: spoof.name.clone(),
                title: "Updated estimate".into(),
                preview: "Here are the revised figures.".into(),
                meta: "09:16".into(),
                ..Default::default()
            },
            Row {
                subtitle: "Sam Lee; Alex Kim".into(),
                title: "Material samples".into(),
                count: 3,
                meta: "Mon".into(),
                preview: "The samples are ready.".into(),
                ..Default::default()
            },
        ]));
        ui.set_row_people(super::model(vec![
            author.clone(),
            spoof.clone(),
            super::person("Sam Lee", "sam@studio.example"),
        ]));
        ui.set_author(author.clone());
        ui.set_sender(author.name.clone());
        ui.set_recipients(super::model(vec![
            super::RecipientRow {
                kind: 0,
                people: super::model(vec![
                    super::person("Alex Kim", "alex@studio.example"),
                    spoof,
                ]),
            },
            super::RecipientRow {
                kind: 1,
                people: super::model(vec![super::person("Sam Lee", "sam@studio.example")]),
            },
        ]));
        ui.set_info("10:30".into());
        ui.set_subject("Studio review".into());
        ui.set_body("Hi Alex,\n\nCould we meet on Thursday to review the new material samples?\n\nBest,\nMira".into());
        let capture = |name: &str, dark: bool, rtl: bool| {
            slint::select_bundled_translation(if rtl { "ar" } else { "" }).unwrap();
            ui.set_dark(dark);
            ui.set_rtl(rtl);
            ui.global::<crate::Dir>().set_rtl(rtl);
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); 1280 * 840];
            win.draw_if_needed(|r| {
                r.render(&mut buf, 1280);
            });
            let bytes: Vec<_> = buf
                .iter()
                .flat_map(|p| [p.red, p.green, p.blue, p.alpha])
                .collect();
            image::save_buffer(out.join(name), &bytes, 1280, 840, image::ColorType::Rgba8).unwrap();
        };
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(310., 248.),
        });
        capture("list-row-and-spoofed-chips.png", false, false);
        ui.set_person_open(true);
        ui.set_person_address(author.address);
        ui.set_person_name(author.name);
        ui.set_person_initials("MH".into());
        let date = "2026-12-10T15:30:00Z";
        let mut card = super::Card {
            count: 1,
            first: date.into(),
            last: date.into(),
            auth: 1,
            messages: vec![
                serde_json::json!({"title":"Studio review","accountName":"Studio","folderName":"Inbox","date":date}),
            ],
            files: vec![serde_json::json!({"name":"Studio brief.pdf","size":98304,"date":date})],
            ..Default::default()
        };
        super::install(&ui, &card);
        capture("card-empty-badges.png", false, false);
        card.contact = serde_json::json!({"displayName":"Mira Hassan","companyName":"Atelier","jobTitle":"Designer","email":address});
        card.trusted = true;
        super::install(&ui, &card);
        capture("card-light.png", false, false);
        capture("card-dark.png", true, false);
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        super::install(&ui, &card);
        capture("card-ar.png", false, true);
        capture("card-ar-dark.png", true, true);
    }
}
