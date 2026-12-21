//! Outlook's Outbox: the folder and its count, its actions, the Sender name
//! setting, and the question Bareed asks when closing with mail waiting.
use super::*;

fn english() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En)
}
fn waiting(v: &View, subject: &str) -> String {
    let d = v
        .store
        .store_item("a", "drafts", json!({"to":"friend@x.test","subject":subject,"body":"b","outbox":true,"retryAt":2_000_000_000}), false)
        .unwrap();
    val(&d, "/id")
}

#[test]
fn outbox_folder_shows_its_count_lists_waiting_mail_and_offers_retry() {
    let _lang = english();
    let mut v = parity_view();
    let id = waiting(&v, "Queued report");
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    let sidebar = v.w.sidebar();
    let at = sidebar.iter().position(|f| f.0 == "@outbox").expect("Outbox in the folder list");
    assert_eq!(sidebar[at].1, "Outbox");
    let nav = v.ui.get_folders().iter().find(|n| n.id == "@outbox").unwrap();
    assert_eq!(nav.unread, 1, "the Outbox shows how many wait");
    v.w.pick_folder(at, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.rows(), [id.clone()]);
    assert_eq!(v.w.entries[0].subtitle.to_string(), format!("Waiting to send · next try {}", crate::timed::display(&json!(2_000_000_000))));
    assert_eq!(v.tools(), ["Edit", "Retry", "Delete"]);
    let job = v.command("Retry").unwrap().unwrap();
    assert_eq!((job["op"].clone(), job["id"].clone()), (json!("outbox-retry"), json!(id)));
    // Edit takes it out of the Outbox before the form opens.
    let job = v.command("Edit").unwrap().unwrap();
    assert_eq!((job["op"].clone(), job["id"].clone()), (json!("outbox-edit"), json!(id)));
    assert!(v.ui.get_form().is_empty());
    // Drafts and Scheduled no longer list it.
    assert!(v.store.items("a", "drafts", "", 0, &|| false).unwrap().is_empty());
}

#[test]
fn outlook_shows_one_outbox() {
    let _lang = english();
    let mut v = parity_view();
    v.w.accounts[0].provider = "outlook".into();
    v.w.accounts[0].folders.push(("ou".into(), "Outbox".into(), String::new(), false));
    let names: Vec<String> = v.w.sidebar().into_iter().filter(|f| f.1 == "Outbox").map(|f| f.0).collect();
    assert_eq!(names, ["@outbox"]);
    v.w.accounts[0].provider = "imap".into();
    assert_eq!(v.w.sidebar().iter().filter(|f| f.1 == "Outbox").count(), 2, "other servers keep their own folder");
    let _ = &mut v;
}

#[test]
fn closing_with_mail_in_the_outbox_asks_first() {
    let _lang = english();
    let mut v = parity_view();
    assert!(!v.w.confirm_exit_with_outbox(0, &v.ui), "nothing waiting: Bareed just closes");
    assert!(v.w.confirm_exit_with_outbox(2, &v.ui));
    assert_eq!(v.ui.get_form().as_str(), "Exit Bareed?");
    assert!(v.ui.get_status().contains("2 messages are still in the Outbox"), "{}", v.ui.get_status());
    // Cancel keeps Bareed open; Exit closes it.
    v.w.submit("Cancel", &v.ui).unwrap();
    assert!(v.ui.get_form().is_empty());
    assert!(v.w.confirm_exit_with_outbox(1, &v.ui));
    assert!(v.ui.get_status().contains("1 message is still in the Outbox"));
    assert_eq!(v.w.submit("Exit", &v.ui).unwrap(), Some(json!({"op":"exit-app"})));
    // An open editor is answered first, as before.
    v.w.close_form(&v.ui);
    v.command("Compose").unwrap();
    assert!(!v.w.confirm_exit_with_outbox(3, &v.ui));
}

#[test]
fn closing_while_the_open_message_is_being_sent_warns_once() {
    let _lang = english();
    let mut v = parity_view();
    v.command("Compose").unwrap();
    let open = v.ui.get_form().to_string();
    assert!(!open.is_empty());
    assert!(!v.w.warn_exit_while_sending(0, &v.ui), "nothing is being sent");
    assert!(v.w.warn_exit_while_sending(1, &v.ui));
    assert!(v.ui.get_status().contains("still sending this message"), "{}", v.ui.get_status());
    assert_eq!(v.ui.get_form().to_string(), open, "the message stays open");
    assert!(!v.w.warn_exit_while_sending(1, &v.ui), "closing again goes ahead");
    v.w.close_form(&v.ui);
    v.command("Compose").unwrap();
    assert!(v.w.warn_exit_while_sending(1, &v.ui), "another message warns again");
    // Closing right after SMTP accepted, while saving the Sent copy, also warns once.
    v.w.close_form(&v.ui);
    v.command("Compose").unwrap();
    assert!(!v.w.warn_exit_while_saving_sent(0, &v.ui));
    assert!(v.w.warn_exit_while_saving_sent(1, &v.ui));
    assert!(v.ui.get_status().contains("saving a copy to Sent"), "{}", v.ui.get_status());
    assert!(!v.w.warn_exit_while_saving_sent(1, &v.ui), "closing again goes ahead");
    // And with no form open, saving a Sent copy asks before exiting.
    v.w.close_form(&v.ui);
    assert!(!v.w.confirm_exit_while_saving_sent(0, &v.ui));
    assert!(v.w.confirm_exit_while_saving_sent(1, &v.ui));
    assert_eq!(v.ui.get_form().as_str(), "Exit Bareed?");
    assert!(v.ui.get_status().contains("saving a copy to Sent"), "{}", v.ui.get_status());
    assert_eq!(v.w.submit("Exit", &v.ui).unwrap(), Some(json!({"op":"exit-app"})));
}

#[test]
fn plain_imap_uncertain_retry_requires_explicit_confirmation() {
    let _lang = english();
    let mut v = parity_view();
    let old = chrono::Utc::now().timestamp() - 2 * 86_400;
    // Plain IMAP uncertain message (no serverSent): Retry opens a confirmation dialog.
    let plain = v.store.store_item("a", "drafts", json!({
        "to":"friend@x.test","subject":"Plain unsure","body":"b",
        "outbox":true,"deliveryNote":"May have been sent. Check Sent before resending.","uncertainAt":old
    }), false).unwrap();
    let plain_id = val(&plain, "/id");
    // Server-Sent uncertain message (Gmail/Outlook/Proton) after a day: Retry sends without confirmation.
    let server = v.store.store_item("a", "drafts", json!({
        "to":"friend@x.test","subject":"Server unsure","body":"b",
        "outbox":true,"deliveryNote":"May have been sent. Check Sent before resending.","uncertainAt":old,"serverSent":true
    }), false).unwrap();
    let server_id = val(&server, "/id");
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    let at = v.w.sidebar().iter().position(|f| f.0 == "@outbox").unwrap();
    v.w.pick_folder(at, &v.ui).unwrap();
    v.run(Lane::List);
    let pick = |v: &mut View, id: &str| {
        let idx = v.rows().iter().position(|r| r == id).unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.run(Lane::Detail);
    };
    pick(&mut v, &plain_id);
    assert!(v.command("Retry").unwrap().is_none(), "opens confirmation instead of sending");
    assert_eq!(v.ui.get_form().as_str(), "Send again");
    assert!(v.ui.get_status().contains("may already have been sent"), "{}", v.ui.get_status());
    let job = v.w.submit("Send again", &v.ui).unwrap().unwrap();
    assert_eq!((job["op"].clone(), job["id"].clone(), job["confirmed"].clone()), (json!("outbox-retry"), json!(plain_id), json!(true)));
    v.w.close_form(&v.ui);
    pick(&mut v, &server_id);
    let job = v.command("Retry").unwrap().unwrap();
    assert_eq!((job["op"].clone(), job["id"].clone()), (json!("outbox-retry"), json!(server_id)));
    assert!(job["confirmed"].is_null());
}

#[test]
fn removing_an_account_says_how_much_waiting_mail_goes_with_it() {
    let _lang = english();
    let mut v = parity_view();
    v.w.section = "Accounts".into();
    v.w.picked_account = "a".into();
    v.command("Remove account").unwrap();
    assert!(!v.ui.get_status().contains("Outbox"));
    v.w.close_form(&v.ui);
    v.w.accounts[0].outbox_count = 2;
    v.command("Remove account").unwrap();
    assert!(v.ui.get_status().contains("2 messages in the Outbox will be deleted without being sent."), "{}", v.ui.get_status());
    // The count shown goes with the request, so Bareed can check it again.
    let request = v.w.submit("Remove", &v.ui).unwrap().unwrap();
    assert_eq!((request["op"].clone(), request["outbox"].clone()), (json!("remove-account"), json!(2)));
    // It changed meanwhile: the warning comes back with the new number.
    v.w.confirm_remove_account("a", 5, &v.ui);
    assert_eq!(v.ui.get_form().as_str(), "Remove account");
    assert!(v.ui.get_status().contains("5 messages in the Outbox will be deleted without being sent."), "{}", v.ui.get_status());
    assert_eq!(v.w.submit("Remove", &v.ui).unwrap().unwrap()["outbox"], 5);
}

#[test]
fn removing_an_account_keeps_displayed_outbox_count_across_list_refresh() {
    let _lang = english();
    let mut v = parity_view();
    v.w.section = "Accounts".into();
    v.w.picked_account = "a".into();
    // Dialog opens while the displayed Outbox count is 0 (no Outbox warning shown).
    v.command("Remove account").unwrap();
    assert_eq!(v.ui.get_form().as_str(), "Remove account");
    assert!(!v.ui.get_status().contains("Outbox"));
    // While the confirmation dialog is open, a waiting Outbox message appears and a
    // pending list refresh updates `self.accounts[0].outbox_count` via `set_accounts`.
    waiting(&v, "Queued while dialog open");
    let refreshed = v.store.accounts().unwrap();
    v.w.set_accounts(refreshed, vec![], &v.ui);
    assert_eq!(v.w.accounts[0].outbox_count, 1, "list refresh updated mutable account count");
    // Submitting MUST send the immutable count (0) that was shown in the dialog,
    // so the backend detects the mismatch and forces a recount warning.
    let request = v.w.submit("Remove", &v.ui).unwrap().unwrap();
    assert_eq!(
        (request["op"].clone(), request["account"].clone(), request["outbox"].clone()),
        (json!("remove-account"), json!("a"), json!(0))
    );
    let reply = crate::jobs::execute(&v.store, "a", request).unwrap();
    assert_eq!((reply["outboxChanged"].clone(), reply["outbox"].clone()), (json!(true), json!(1)), "{reply}");
    assert!(v.store.config("a").is_ok(), "account was not deleted before recount warning");
    // After re-prompting with 1, another mutable count change still submits the displayed 1.
    v.w.confirm_remove_account("a", 1, &v.ui);
    v.w.accounts[0].outbox_count = 4;
    let request = v.w.submit("Remove", &v.ui).unwrap().unwrap();
    assert_eq!(request["outbox"], json!(1));
}

#[test]
fn sender_name_setting_saves_name_and_reply_to() {
    let _lang = english();
    let mut v = parity_view();
    v.w.section = "Accounts".into();
    v.w.picked_account = "a".into();
    v.w.accounts[0].sender_name = "Ann".into();
    v.command("Sender name").unwrap();
    assert_eq!(v.ui.get_form().as_str(), "Sender name");
    let labels: Vec<String> = v.w.fields.iter().map(|f| f.key.to_string()).collect();
    assert_eq!(labels, ["Your name", "Reply-to address (optional)"]);
    assert_eq!(v.w.fields[0].value.as_str(), "Ann");
    v.w.fields[0].value = "حمزة العلي".into();
    v.w.fields[1].value = "team@x.test".into();
    v.ui.set_fields(model(v.w.fields.clone()));
    let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"sender-identity","account":"a","body":{"name":"حمزة العلي","replyTo":"team@x.test"}}));
    let saved = crate::jobs::execute(&v.store, "a", job).unwrap();
    v.w.account_setting_saved("a", "sender-identity", &saved, &v.ui);
    assert_eq!(v.w.accounts[0].sender_name, "حمزة العلي");
    assert_eq!(v.store.config("a").unwrap()["replyTo"], "team@x.test");
    // Two reply-to addresses are refused before saving.
    v.command("Sender name").unwrap();
    v.w.fields[1].value = "a@x.test, b@x.test".into();
    v.ui.set_fields(model(v.w.fields.clone()));
    assert!(v.w.submit("Save", &v.ui).is_err());
}

#[test]
fn outbox_strings_are_in_arabic() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    for key in [
        "Outbox",
        "Waiting to send",
        "Retry",
        "Sender name",
        "Your name",
        "Exit Bareed?",
        "Can't reach the mail server. The message is waiting in the Outbox and Bareed will send it when the connection returns.",
        "This message may have been sent. Check Sent, then choose Edit to send it again.",
        "Message sent, but saving a Sent copy failed. {}",
        "Bareed is still sending this message. Wait a moment, or close again to exit now: you'll find it in the Outbox.",
        "Still not in Sent after a day: choose Retry to send it again.",
        "Send again",
        "This message may already have been sent. Send it again anyway?",
        "Message sent; Bareed is still saving a copy to Sent. Wait a moment, or close again to exit now.",
        "Message sent; Bareed is still saving a copy to Sent. Exit now?",
    ] {
        let shown = crate::i18n::tr_str(key);
        assert_ne!(shown, key, "{key} has no Arabic translation");
        assert!(shown.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c)), "{key}: {shown}");
    }
    assert_eq!(crate::i18n::format_folder_name("@outbox", "Outbox", "draft"), crate::i18n::tr("Outbox"));
    let line = crate::i18n::tr_n(
        "{} message is still in the Outbox. Bareed can't send it while it's closed.",
        "{} messages are still in the Outbox. Bareed can't send them while it's closed.",
        3,
    );
    assert!(line.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c)), "{line}");
}
