//! The screens of Bareed as PNG files, for comparing two builds pixel by pixel.
//!
//! `.github/workflows/kit-compare.yml` runs this one test twice: on `main`,
//! where Bareed draws its chrome itself, and on a branch that takes it from
//! Maktab-Kit. The same file is used for both (the workflow copies it onto
//! `main`), so the fixture, the window size and the steps are the same and
//! only the build differs.
//!
//! Nothing is written unless `BAREED_KIT_SHOTS` names a folder, so the
//! ordinary test run passes without drawing anything. The mail is made up:
//! every name is a placeholder and every address ends in `.test`.

use super::*;
use slint::ComponentHandle;

/// The size the user's window has in the screenshots this is checked against.
const SIZE: (u32, u32) = (1770, 1110);

/// English and Arabic, each light and dark: name, dark, right to left.
const THEMES: [(&str, bool, bool); 4] =
    [("en-light", false, false), ("en-dark", true, false), ("ar-light", false, true), ("ar-dark", true, true)];

fn letter(id: &str, subject: &str, name: &str, address: &str, at: &str, read: bool, body: &str) -> (String, Value) {
    (
        id.to_owned(),
        json!({"folder":"Inbox","subject":subject,"isRead":read,"categories":[],
            "from":{"emailAddress":{"name":name,"address":address}},
            "body":{"content":body},"receivedDateTime":at,
            "internetMessageId":format!("<{id}@example.test>"),"inReplyTo":"","references":""}),
    )
}

/// Old dates, so no row says "today" or "yesterday" on the day of the run.
fn mail() -> Vec<(String, Value)> {
    vec![
        letter("m1", "Quarterly plan review", "Ann Example", "ann@example.test", "2020-03-09T09:00:00Z", false,
            "Hello,\n\nThe plan for the next quarter is attached. Please read the second section before Thursday and send your notes.\n\nThank you,\nAnn"),
        letter("m2", "Lunch on Thursday?", "Bob Sample", "bob@sample.test", "2020-03-08T12:30:00Z", true,
            "Are you free for lunch on Thursday? The place near the office has a table at one."),
        letter("m3", "Your invoice 1042", "Billing Desk", "billing@shop.test", "2020-03-07T08:15:00Z", false,
            "Invoice 1042 is ready. The amount is due in thirty days."),
        letter("m4", "جدول الاجتماع القادم", "سارة مثال", "sara@example.test", "2020-03-06T10:00:00Z", true,
            "مرحبا،\n\nمرفق جدول الاجتماع القادم. نرجو مراجعته قبل يوم الأحد.\n\nمع التحية"),
        letter("m5", "Build 318 passed", "Build Robot", "robot@ci.test", "2020-03-05T23:45:00Z", true,
            "All 412 checks passed on the main branch."),
        letter("m6", "Photos from the trip", "Carla Placeholder", "carla@photos.test", "2020-03-04T17:20:00Z", false,
            "Here are the photos from the trip. Tell me which ones you want printed."),
        letter("m7", "Welcome to the newsletter", "News Letter", "news@letters.test", "2020-03-03T06:00:00Z", true,
            "Thank you for signing up. A new issue arrives every Monday."),
        letter("m8", "Reminder: renew the domain", "Dan Fixture", "dan@domains.test", "2020-03-02T14:10:00Z", true,
            "The domain example.test renews next month."),
    ]
}

fn view() -> View {
    let mail = mail();
    let mail: Vec<(&str, Value)> = mail.iter().map(|(id, m)| (id.as_str(), m.clone())).collect();
    let v = View::new(false, &mail);
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(SIZE.0, SIZE.1));
    v
}

fn save(v: &View, out: &std::path::Path, name: &str) {
    settled(v);
    let buf = v.ui.window().take_snapshot().unwrap();
    assert_eq!((buf.width(), buf.height()), SIZE, "{name} is not drawn at the asked size");
    image::save_buffer(out.join(format!("{name}.png")), buf.as_bytes(), buf.width(), buf.height(), image::ColorType::Rgba8).unwrap();
    println!("kit shot: {name}.png");
}

/// The tip of the maximize button, put up by the button itself: the pointer
/// rests on it for longer than the 500ms the button waits. Nothing is
/// written to the tip from here.
fn tip_on_maximize(v: &View, rtl: bool) {
    let b = v.ui.get_maximize_bounds();
    assert!(b.width > 0. && b.height > 0., "the title bar reports no maximize button");
    let tips = v.ui.global::<crate::Tips>();
    assert!(tips.get_message().is_empty(), "a tip is up before the pointer comes");
    moved_to(v, slint::LogicalPosition::new(b.x + b.width / 2., b.y + b.height / 2.));
    settled(v);
    assert!(tips.get_message().is_empty(), "the tip does not wait");
    // The wait is on the wall clock. A slow runner gets more of it.
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(150));
        settled(v);
        if !tips.get_message().is_empty() {
            break;
        }
    }
    let want = if rtl { "تكبير أو استعادة" } else { "Maximize or restore" };
    assert_eq!(tips.get_message(), want, "the tip of the maximize button");
    // It is drawn, and not only asked for.
    let bubble = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&v.ui, "Tooltip")
        .find(|e| e.size().width > 40.)
        .expect("the tip is on screen");
    assert!(bubble.size().height > 10.);
}

#[test]
fn kit_comparison_shots() {
    let Some(out) = std::env::var_os("BAREED_KIT_SHOTS") else { return };
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    // The typefaces the app registers when it starts, before the first window
    // is made: a window made earlier has already settled on a fallback face.
    let _ = slint::platform::set_platform(Box::new(Headless));
    crate::i18n::register_bundled_fonts();
    for (theme, dark, rtl) in THEMES {
        let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let fonts = |v: &View| dressed(v, dark, rtl);

        // The mail list with the first message in the reading pane.
        let v = view();
        fonts(&v);
        // The reading pane has the first message, not an empty page.
        assert_eq!(v.w.selected_id(), "m1");
        assert_eq!(v.ui.get_subject(), "Quarterly plan review");
        assert!(v.ui.get_rows().row_count() > 0, "the list has no messages");
        save(&v, &out, &format!("mail-{theme}"));

        // The same window with the tip of a title bar button up.
        tip_on_maximize(&v, rtl);
        save(&v, &out, &format!("titlebar-tooltip-{theme}"));
        drop(v);

        // The More menu of the ribbon, open.
        let v = view();
        fonts(&v);
        v.ui.invoke_open_menu("More".into(), 10.);
        save(&v, &out, &format!("menu-{theme}"));
        // The menu is open and its rows are drawn, not only asked for.
        let listed = v.ui.get_flyout().row_count();
        let rows: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&v.ui, "MenuRow").collect();
        assert!(listed >= 5, "the More menu lists {listed} commands");
        assert!(rows.len() >= listed, "{} of {listed} rows of the menu are made", rows.len());
        assert!(rows.iter().all(|r| r.size().width > 100. && r.size().height > 20.), "a row of the menu has no size");
        drop(v);

        // A new message.
        let mut v = view();
        fonts(&v);
        v.command("Compose").unwrap();
        assert_eq!(v.ui.get_form(), "New message");
        save(&v, &out, &format!("compose-{theme}"));
        drop(v);

        // Settings.
        let mut v = view();
        fonts(&v);
        v.command("Settings").unwrap();
        v.run(Lane::List);
        assert_eq!(v.ui.get_mode().as_str(), "Settings");
        save(&v, &out, &format!("settings-{theme}"));
        drop(v);

        // Rules, with three rules the server answered with.
        let mut v = view();
        fonts(&v);
        v.store
            .save_config("a", &json!({"id":"a","provider":"outlook","email":"me@x.test","folders":[{"id":"i","name":"Inbox","role":"inbox"}]}))
            .unwrap();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({"capabilities":{"graph":true,"reorder":true},"rules":[
                {"id":"one","displayName":"Invoices to Archive","actions":{"delete":true},"sequence":1},
                {"id":"two","displayName":"Newsletters","sequence":5},
                {"id":"three","displayName":"Build reports","sequence":10}]})),
            &v.ui,
        );
        v.run(Lane::List);
        save(&v, &out, &format!("rules-{theme}"));
    }
}
