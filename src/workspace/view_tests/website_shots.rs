//! Website artwork. Only the dedicated CI step sets BAREED_WEBSITE_SHOTS.
use super::*;
use crate::compose_pane as compose;
use slint::platform::WindowEvent;
use slint::ComponentHandle;
use std::path::Path;

const EMAIL: &str = "hi@example.com";

pub(super) fn size(window: &slint::Window, scale_factor: f32) {
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
    window.set_size(slint::LogicalSize::new(1440., 900.));
}

pub(super) fn save(window: &slint::Window, out: &Path, name: &str) {
    let size = window.size().to_logical(window.scale_factor());
    assert_eq!((size.width, size.height), (1440., 900.));
    save_any(window, out, name);
}

/// Saves the window at whatever size it has.
pub(super) fn save_any(window: &slint::Window, out: &Path, name: &str) {
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.take_snapshot().unwrap();
    }
    let pixels = window.take_snapshot().unwrap();
    let suffix = match window.scale_factor() {
        1. => "",
        2. => "@2x",
        scale => panic!("Unexpected scale {scale}"),
    };
    let size = window.size();
    assert_eq!((pixels.width(), pixels.height()), (size.width, size.height));
    image::save_buffer(
        out.join(format!("{name}{suffix}.png")),
        pixels.as_bytes(),
        size.width,
        size.height,
        image::ColorType::Rgba8,
    )
    .unwrap();
}

// A self-contained confirmation, with no network resources or tracking links.
fn ticket(rtl: bool, dark: bool) -> String {
    let (dir, line, heading, route, date, seat, note) = if rtl {
        (
            "rtl",
            "قطار السوسن",
            "تذكرتك جاهزة",
            "عمّان إلى العقبة",
            "الخميس 14 مايو، الساعة 09:00",
            "العربة 3   •   المقعد 12",
            "ننتظرك على الرصيف قبل المغادرة بربع ساعة.",
        )
    } else {
        (
            "ltr",
            "FERNLINE RAIL",
            "You're all set",
            "Portland to Seattle",
            "Thursday, May 14 at 09:00",
            "Coach 3   •   Seat 12",
            "Please be on the platform 15 minutes before departure.",
        )
    };
    let (paper, ink, accent) = if dark {
        ("#152d31", "#ecfaf7", "#73e6c0")
    } else {
        ("#eaf7f2", "#123d39", "#076755")
    };
    format!(
        r##"<table dir="{dir}" width="100%" cellpadding="0" cellspacing="0">
        <tr><td style="padding:24px;background-color:#07594f;color:#ffffff;font-size:18px"><b>{line}</b></td></tr>
        <tr><td style="padding:24px;background-color:{paper};color:{ink}">
        <p style="font-size:18px;color:{accent}">{heading}</p>
        <p style="font-size:28px"><b>{route}</b></p>
        <p style="font-size:19px">{date}</p><p style="font-size:19px">{seat}</p>
        <p style="font-size:16px">{note}</p></td></tr>
        <tr><td style="padding:24px;background-color:#07594f;color:#ffffff;font-size:18px"><b>FR 123  ·  7059</b></td></tr></table>"##
    )
}

fn inbox(v: &mut View, rtl: bool, dark: bool) {
    let letters = if rtl {
        [
            (
                "قطار السوسن",
                "تأكيد حجز رحلة العقبة",
                "احتفظ بهذه التذكرة حتى نهاية الرحلة.",
            ),
            (
                "ريم الورقي",
                "صور من سوق الحرف",
                "اخترت 12 صورة للمعرض، ما رأيك بالأولى؟",
            ),
            (
                "نديم السنابل",
                "موعد افتتاح المرسم",
                "نتفق إذن على مساء السبت بعد السادسة.",
            ),
            (
                "مطبعة لوزة",
                "طلب الطباعة رقم 123",
                "اكتملت طباعة البطاقات وهي جاهزة للاستلام.",
            ),
            (
                "سلمى النهرية",
                "توزيع الأدوار في الورشة",
                "سأتولى استقبال الضيوف وتسجيل الحضور.",
            ),
            (
                "دار فيروزان",
                "أمسية حكايات البحر",
                "يسرّنا أن نخصص لك مقعدين في الصف الأول.",
            ),
            ("غيث السرو", "عينات الورق الجديدة", "وصل الورق القطني هذا الصباح."),
            (
                "نادي الشرفة",
                "جولة في البلدة القديمة",
                "نلتقي عند مدخل السوق في التاسعة.",
            ),
            (
                "ليان التوتي",
                "قائمة الكتب المقترحة",
                "أضفت كتابين عن فن الخط إلى القائمة.",
            ),
            ("مرسم زعفران", "ورشة الألوان المائية", "بقيت 3 مقاعد في مجموعة الخميس."),
            ("نديم السنابل", "موعد افتتاح المرسم", "هل يناسبكم يوم السبت؟"),
        ]
    } else {
        [
            (
                "Fernline Rail",
                "Your ticket to Seattle",
                "Your seat is confirmed for Thursday.",
            ),
            (
                "Mira Alderfen",
                "First cut of the field recordings",
                "I kept the gulls at the end.",
            ),
            (
                "Otis Baycroft",
                "Summer atlas cover",
                "The blue cover looks great in print.",
            ),
            (
                "Birchwick Press",
                "Proofs for issue 123",
                "The new spreads are ready to review.",
            ),
            (
                "Tess Reedvale",
                "Can we move lunch to Friday?",
                "The courtyard has a table at 12:30.",
            ),
            (
                "Pinefold Studio",
                "Your studio booking",
                "We reserved the daylight room for two hours.",
            ),
            (
                "Ivo Fernwick",
                "Notes from the harbor walk",
                "Here are the three locations we shortlisted.",
            ),
            (
                "Copperleaf Club",
                "A night of short films",
                "Doors open at 7. Bring a friend along.",
            ),
            (
                "Nell Mossford",
                "Updated production budget",
                "The new estimate includes shipping and framing.",
            ),
            (
                "Larkfold Editions",
                "Dispatch from the bindery",
                "The first 50 copies are off the press.",
            ),
            (
                "Otis Baycroft",
                "Summer atlas cover",
                "Could we try a second version in blue?",
            ),
        ]
    };
    for (i, (sender, subject, body)) in letters.into_iter().enumerate() {
        let parent = if i == 2 { "<10@example.com>" } else { "" };
        let mut mail = message(
            subject,
            sender,
            &format!("2026-05-12T{:02}:15:00Z", 18 - i),
            &format!("<{i}@example.com>"),
            parent,
        );
        let mailbox = [
            "tickets", "photos", "design", "press", "events", "studio", "paper", "club", "books", "arts", "design",
        ][i];
        mail["from"]["emailAddress"]["address"] = json!(format!("{mailbox}@example.com"));
        mail["body"]["content"] = json!(body);
        mail["toRecipients"] = json!([{"emailAddress":{"address":EMAIL}}]);
        mail["isRead"] = json!(!matches!(i, 1 | 3 | 5 | 8));
        mail["flagged"] = json!(matches!(i, 2 | 4));
        mail["hasAttachments"] = json!(matches!(i, 1 | 3 | 8));
        // Arabic rows are taller. Keep the last visible preview whole and
        // file older correspondence in the project folders.
        if i == 8 {
            mail["folder"] = json!("Suppliers");
        } else if i == 9 || (rtl && i == 7) {
            mail["folder"] = json!("Exhibition");
        }
        if matches!(i, 1 | 3) || (!rtl && i == 6) {
            mail["categories"] = json!([if rtl { "المرسم" } else { "Studio" }]);
        }
        if i == 0 {
            let html = ticket(rtl, dark);
            mail["html"] = json!(html);
            mail["pictureHtml"] = json!(html);
        }
        v.store.ingest("a", &i.to_string(), mail, &[]).unwrap();
    }
    v.w.refresh(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.selected_id(), "0");
    assert!(v.w.entries.iter().any(|row| row.members.len() == 2));
    let job = v.picture_job.take().unwrap();
    crate::pictures::render_local(&mut v.w, &v.ui, &job.html);
    assert!(v.ui.get_body_blocks().row_count() > 0);
}

pub(super) fn calendar_week(v: &mut View, rtl: bool) {
    let monday = NaiveDate::from_ymd_opt(2026, 5, 11).unwrap();
    let first = calendar::week_start(monday);
    let studio = if rtl { "المرسم" } else { "Studio" };
    let personal = if rtl { "شخصي" } else { "Personal" };
    v.store
        .set_calendars(
            "a",
            &json!([
                {"id":"studio","name":studio,"color":"lightBlue","canEdit":true,"isDefaultCalendar":true},
                {"id":"personal","name":personal,"color":"lightGreen","canEdit":true}
            ]),
        )
        .unwrap();
    for (day, hour, duration, en, ar) in [
        (0, 9, 1, "Weekly plan", "خطة الأسبوع"),
        (0, 13, 2, "Print proofs", "مراجعة الطباعة"),
        (1, 10, 2, "Studio portraits", "جلسة تصوير"),
        (1, 15, 1, "Team call", "لقاء الفريق"),
        (2, 9, 2, "Cover review", "مراجعة الغلاف"),
        (2, 12, 1, "Lunch with Tess", "غداء مع ريم"),
        (2, 15, 2, "Pack prints", "تجهيز اللوحات"),
        (3, 9, 3, "Train to Seattle", "قطار العقبة"),
        (3, 14, 2, "Gallery visit", "زيارة المعرض"),
        (4, 10, 2, "Sound check", "تجربة الصوت"),
        (4, 14, 3, "Open studio", "المرسم المفتوح"),
        (5, 11, 2, "Book fair", "معرض الكتاب"),
        (6, 9, 2, "Harbor walk", "جولة في الميناء"),
    ] {
        // Keep weekday appointments fixed, including Thursday's train. Sunday
        // opens the Arabic week and closes the English one.
        let offset = (monday + chrono::Duration::days(day) - first).num_days().rem_euclid(7);
        let date = first + chrono::Duration::days(offset);
        let at = |h| {
            date.and_hms_opt(h, 0, 0)
                .unwrap()
                .and_local_timezone(Local)
                .earliest()
                .unwrap()
                .to_rfc3339()
        };
        let title = if rtl { ar } else { en };
        let source = if day >= 5 || (day, hour) == (2, 12) {
            "personal"
        } else {
            "studio"
        };
        v.store
            .save_item(
                "a",
                "calendar",
                json!({"subject":title,"calendarId":source,
                "start":{"dateTime":at(hour)},"end":{"dateTime":at(hour + duration)}}),
            )
            .unwrap();
    }
    v.command("Calendar").unwrap();
    v.w.day = monday + chrono::Duration::days(2);
    v.command("Calendar week").unwrap();
    assert!(v.run(Lane::List));
    // Position the visible grid between hour labels once the viewport exists.
    settled(v);
    v.ui.set_cal_scroll_y(6.5 * 52.);
    v.ui.set_cal_scroll_rev(v.ui.get_cal_scroll_rev() + 1);
    assert_eq!(v.ui.get_cal_cols().row_count(), 7);
    assert_eq!(v.ui.get_cal_blocks().row_count(), 13);
}

fn rules(v: &mut View, rtl: bool) {
    for (id, en, ar, pattern, arabic, action) in [
        (
            "rail",
            "Flag train tickets",
            "تمييز تذاكر القطار",
            "ticket",
            "حجز",
            "flag",
        ),
        (
            "print",
            "File print receipts",
            "أرشفة فواتير الطباعة",
            "receipt",
            "فاتورة",
            "archive",
        ),
        (
            "invite",
            "Keep invitations handy",
            "متابعة الدعوات",
            "invitation",
            "دعوة",
            "flag",
        ),
        (
            "news",
            "Mark digests as read",
            "قراءة الملخصات تلقائياً",
            "digest",
            "ملخص",
            "mark read",
        ),
        (
            "proof",
            "Follow up on proofs",
            "مراجعة النسخ الأولية",
            "proof",
            "نسخة",
            "flag",
        ),
    ] {
        let name = if rtl { ar } else { en };
        let term = if rtl { arabic } else { pattern };
        v.store
            .save_item(
                "a",
                "Rules",
                json!({
                    "id":id,"name":name,"enabled":id != "news","folder":"Inbox","mode":"all",
                    "conditions":[{"field":"subject","op":"contains","value":term}],
                    "actions":[{"type":action}],"stop":true,"exceptions":[]
                }),
            )
            .unwrap();
    }
    v.command("Rules").unwrap();
    assert!(v.run(Lane::List));
    let index = v.w.entries.iter().position(|e| e.id == "rail").unwrap();
    v.w.pick(index, &v.ui).unwrap();
    v.run(Lane::Detail);
    assert!(v.ui.get_rule_when().row_count() > 0);
    if rtl {
        assert!(v
            .ui
            .get_rule_when()
            .iter()
            .any(|line| line.contains("الموضوع يحتوي على حجز")));
        assert!(v.ui.get_rule_do().iter().any(|line| line == "إضافة علم"));
    }
}

fn draft(v: &View, rtl: bool, out: &Path, theme: &str) {
    use crate::rich_editor::{BlockKind, DocPos, DocSelection, RichDocument};
    use std::rc::Rc;
    compose::install(
        &v.ui,
        compose::ComposeHostCallbacks::simple(Rc::new(|_, _, _, _, _| unreachable!())),
    );
    let ar = "مرحباً يا فريق،\n\nنلتقي في المرسم يوم الخميس الساعة 10 صباحاً لاختيار صور المعرض.\nأرفقت مخطط القاعة لنجرّب توزيع الصور على الجدران.";
    let en = "Hi team,\n\nLet’s meet at the studio on Thursday at 10 to choose the exhibition prints.\nI’ve attached the floor plan so we can try a few layouts.";
    let body = if rtl {
        format!("{ar}\n\nأحضروا معكم:\nنسختين من كل صورة\nبطاقة بعنوان الصورة واسم المصوّر\nمقاسات الإطارات المتوفرة\n\nإلى اللقاء،\nريم\n\n{en}\nPlease bring two copies of each print, caption cards and frame sizes.\n\nSee you there,\nMira")
    } else {
        format!("{en}\n\nPlease bring:\nTwo copies of each print\nA card with the title and photo credit\nMeasurements for the available frames\n\nSee you there,\nMira\n\n{ar}\nأحضروا معكم نسختين من كل صورة وبطاقات العناوين ومقاسات الإطارات.\n\nإلى اللقاء،\nريم")
    };
    let mut doc = RichDocument::from_plain_text(&body);
    doc.set_selection(DocSelection {
        anchor: DocPos::new(6, 0),
        focus: DocPos::new(8, 2),
    });
    doc.set_block_kind(BlockKind::BulletItem);
    let mut draft_base = json!({});
    doc.save_to_draft(&mut draft_base);
    let id = compose::open_draft(
        compose::DraftInit {
            account: "a".into(),
            account_label: EMAIL.into(),
            provider: "imap".into(),
            accounts: v.w.compose_account_choices(),
            can_switch_account: true,
            draft_id: None,
            draft_base,
            to: "team@example.com".into(),
            cc: String::new(),
            bcc: String::new(),
            subject: if rtl {
                "اختيار صور المعرض يوم الخميس"
            } else {
                "Thursday’s exhibition print review"
            }
            .into(),
            body,
            has_quote: false,
            quote_summary: String::new(),
            delivery_note: String::new(),
            initial_status: String::new(),
            files: vec![compose::SessionFile {
                id: "floor-plan".into(),
                name: if rtl { "مخطط القاعة.pdf" } else { "Gallery floor plan.pdf" }.into(),
                size: 248 * 1024,
                kind: compose::AttachmentKind::Regular,
                picked: None,
                raw_bytes: None,
                preview: None,
            }],
            default_rtl: rtl,
            prefilled_init: crate::compose_recipients::ComposePrefilledInit::None,
            receiving_provider: crate::pictures::ReceivingProvider::Generic,
            restored_schedule: None,
        },
        Some(&v.w),
    );
    compose::pop_out_session(id);
    let win = compose::draft_window(id);
    size(win.window(), 2.);
    assert_eq!(win.get_files().row_count(), 1);
    assert!(win.get_runs().row_count() > 0);
    save(win.window(), out, &format!("compose-{theme}"));
    win.hide().unwrap();
    compose::uninstall_for_test();
}

/// The mailbox of the pictures, in the language in use, with its letters listed.
pub(super) fn mailbox(rtl: bool, dark: bool, scale: f32) -> View {
    let mut v = View::new(true, &[]);
    let folders: Vec<_> = [
        ("inbox", "Inbox", "الوارد"),
        ("drafts", "Drafts", "المسودات"),
        ("sent", "Sent", "المرسلة"),
        ("archive", "Archive", "الأرشيف"),
        ("junk", "Junk", "البريد العشوائي"),
        ("trash", "Trash", "المحذوفات"),
        ("", "Exhibition", "المعرض"),
        ("", "Suppliers", "المورّدون"),
    ]
    .into_iter()
    .map(|(role, id, ar)| json!({"id":id,"role":role,"name":if rtl { ar } else { id }}))
    .collect();
    v.store
        .save_config(
            "a",
            &json!({"id":"a","provider":"imap","email":EMAIL,"folders":folders}),
        )
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    v.ui.show().unwrap();
    size(v.ui.window(), scale);
    dressed(&v, dark, rtl);
    v.ui.set_theme_mode(if dark { "Dark" } else { "Light" }.into());
    inbox(&mut v, rtl, dark);
    v
}

#[test]
fn website_shots() {
    let Some(out) = std::env::var_os("BAREED_WEBSITE_SHOTS") else {
        return;
    };
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    crate::i18n::register_bundled_fonts();
    for (theme, dark, rtl) in [
        ("en-light", false, false),
        ("en-dark", true, false),
        ("ar-light", false, true),
        ("ar-dark", true, true),
    ] {
        let lang = if rtl {
            crate::i18n::Lang::Ar
        } else {
            crate::i18n::Lang::En
        };
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = mailbox(rtl, dark, 1.);
        save(v.ui.window(), &out, &format!("inbox-{theme}"));
        size(v.ui.window(), 2.);
        save(v.ui.window(), &out, &format!("inbox-{theme}"));
        draft(&v, rtl, &out, theme);
        calendar_week(&mut v, rtl);
        save(v.ui.window(), &out, &format!("calendar-{theme}"));
        rules(&mut v, rtl);
        save(v.ui.window(), &out, &format!("rules-{theme}"));
        v.ui.hide().unwrap();
    }
}
