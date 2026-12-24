//! Several formatted signatures, the list to pick one while writing, the
//! editor for a signature, and how new messages start.

use super::*;
use crate::compose_pane::signing;
use crate::signature::{Compose, Writing};
use base64::{engine::general_purpose::STANDARD, Engine};

/// "Sam Lee" in bold, with a picture under it.
fn formatted(name: &str) -> Value {
    let mut doc = RichDocument::from_plain_text("Sam Lee\nContoso");
    doc.set_selection(DocSelection { anchor: DocPos::new(0, 0), focus: DocPos::new(0, 3) });
    doc.toggle_bold();
    doc.move_doc_end(false);
    doc.insert_newline();
    doc.insert_picture("logo", "Contoso logo", Some(2), Some(2));
    let mut kept = json!({});
    doc.save_to_draft(&mut kept);
    json!({"save":{"name":name,"text":doc.to_plain_text(),"doc":kept["richDoc"],
        "pictures":[{"id":"logo","name":"logo.png","data":STANDARD.encode(tiny_png_bytes())}]}})
}
/// The first account has a formatted signature for new messages, and "Short" for replies.
fn signatures() -> Signature {
    let mut s = Signature::default();
    s.change(&formatted("Work")).unwrap();
    let short = s.change(&json!({"save":{"name":"Short","text":"Sam"}})).unwrap();
    s.change(&json!({"forReplies":short})).unwrap();
    s
}
fn start(kind: Compose) -> DraftInit {
    let mut init = sample_init("a1", "imap");
    init.accounts[0].signature = signatures();
    let opening = signing::open(kind, "", &init.accounts[0].signature, &mut init.draft_base);
    init.body = opening.body;
    init.files = opening.files;
    init
}
fn text(id: u64) -> String {
    with_session(id, |s| s.doc.to_plain_text()).unwrap()
}
fn pictures(id: u64) -> Vec<String> {
    with_session(id, |s| s.files.iter().filter(|f| f.kind == AttachmentKind::InlineBody).map(|f| f.id.clone()).collect()).unwrap()
}
fn is_bold(id: u64, word: &str) -> bool {
    with_session(id, |s| s.doc.blocks().iter().any(|b| b.text.contains(word) && b.spans.iter().any(|s| s.style.bold))).unwrap()
}

#[test]
fn a_formatted_signature_follows_the_account_and_can_be_changed_while_writing() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(start(Compose::New), None);
    assert!(text(id).starts_with("\n\n-- \nSam Lee\nContoso"));
    assert!(is_bold(id, "Sam Lee"));
    let picture = pictures(id);
    assert_eq!(picture.len(), 1);
    assert_ne!(picture[0], "logo", "every message has its own copy");
    assert!(!with_session(id, |s| s.would_lose_content()).unwrap());

    // Before typing, another account brings its own signature and nothing of the first.
    handle_switch_account(id, 1);
    assert_eq!(text(id), "\n\n-- \nPat Secondary");
    assert!(pictures(id).is_empty());
    assert!(!with_session(id, |s| s.lifecycle.is_dirty() || s.doc.can_undo()).unwrap());
    handle_switch_account(id, 0);
    assert_eq!(pictures(id).len(), 1);

    // After typing, only the signature changes.
    handle_key_pressed(id, "H", false, false, false);
    handle_switch_account(id, 1);
    assert_eq!(text(id), "H\n\n-- \nPat Secondary");
    handle_switch_account(id, 0);
    assert!(text(id).starts_with("H\n\n-- \nSam Lee"));
    let listed: Vec<String> = ui.get_compose_signature_choices().iter().map(|s| crate::bidi::strip_bidi_controls(&s)).collect();
    assert_eq!(listed, ["No signature", "Work", "Short"]);
    handle_action(id, "signature", "2");
    assert_eq!(text(id), "H\n\n-- \nSam");
    assert!(pictures(id).is_empty());
    handle_action(id, "undo", "");
    assert!(text(id).starts_with("H\n\n-- \nSam Lee"), "one step back");
    assert_eq!(pictures(id).len(), 1, "with its picture");
    handle_action(id, "signature", "0");
    assert_eq!(text(id), "H\n");
    handle_action(id, "signature", "1");
    assert_eq!(text(id).matches("-- \n").count(), 1);
    // Typing goes on where it was.
    handle_key_pressed(id, "i", false, false, false);
    assert!(text(id).starts_with("Hi\n"), "{}", text(id));

    // The picture goes with the message, and the text alone stays readable.
    handle_action(id, "save", "");
    let (_, _, req, files, _) = jobs.borrow().last().unwrap().clone();
    assert_eq!(req["body"]["attachmentPlan"].as_array().unwrap().len(), 1);
    assert_eq!(files.len(), 1);
    let plain = req["body"]["body"].as_str().unwrap();
    assert!(plain.contains("-- \nSam Lee\nContoso") && !plain.contains('\u{FFFC}'), "{plain:?}");
}

#[test]
fn a_signature_written_over_or_taken_away_stays_that_way() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _, _) = install_controlled_host(&ui);
    let id = open_draft(start(Compose::New), None);
    handle_action(id, "signature", "0");
    assert_eq!(text(id).trim(), "");
    // Before typing too, and through an account without one.
    handle_switch_account(id, 1);
    handle_switch_account(id, 0);
    assert_eq!(text(id).trim(), "");
    handle_key_pressed(id, "H", false, false, false);
    handle_switch_account(id, 1);
    assert_eq!(text(id).trim(), "H", "no signature was wanted");

    let id = open_draft(start(Compose::New), None);
    with_session(id, |s| {
        s.doc.move_doc_end(false);
        s.doc.insert_text(" edited");
        s.mark_dirty();
    });
    let before = text(id);
    handle_switch_account(id, 1);
    assert_eq!(text(id), before);
}

#[test]
fn a_signature_changed_in_the_message_is_replaced_only_when_chosen_twice() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _, _) = install_controlled_host(&ui);
    let id = open_draft(start(Compose::Reply), None);
    let edit = |id: u64| {
        with_session(id, |s| {
            s.doc.move_doc_end(false);
            s.doc.insert_text(" edited");
            s.mark_dirty();
        });
        text(id)
    };
    let status = |id: u64| with_session(id, |s| s.status.clone()).unwrap();
    let before = edit(id);
    assert_eq!(before, "\n\n-- \nSam edited");
    handle_action(id, "signature", "2");
    assert_eq!(text(id), before, "it asks first");
    assert!(status(id).contains("Choose again"), "{}", status(id));
    assert_eq!(with_session(id, |s| s.doc.selection.anchor).unwrap(), DocPos::new(2, 0));
    handle_action(id, "signature", "2");
    assert_eq!(text(id), "\n\n-- \nSam", "one signature");
    assert_eq!(status(id), "");
    handle_action(id, "undo", "");
    assert_eq!(text(id), before, "one step back");

    // Anything done in between asks anew; then none is left.
    handle_action(id, "signature", "0");
    let before = edit(id);
    handle_action(id, "signature", "0");
    assert_eq!(text(id), before);
    handle_action(id, "signature", "0");
    assert_eq!(text(id).trim(), "");
    handle_action(id, "signature", "2");
    assert_eq!(text(id).matches("-- \n").count(), 1);
}

#[test]
fn mail_forwarded_as_a_file_has_the_signature_for_forwards() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _, _) = install_controlled_host(&ui);
    let mut init = start(Compose::Forward);
    init.draft_base["attachedMessage"] = json!("m1");
    init.accounts[1].signature = signatures();
    let id = open_draft(init, None);
    assert_eq!(text(id), "\n\n-- \nSam");
    handle_switch_account(id, 1);
    assert_eq!(text(id), "\n\n-- \nSam", "the short one there too");
}

#[test]
fn a_reopened_draft_keeps_one_signature_that_can_still_be_changed() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(start(Compose::New), None);
    handle_key_pressed(id, "H", false, false, false);
    handle_action(id, "save", "");
    let saved = jobs.borrow().last().unwrap().2["body"].clone();
    remove_session(id);

    let mut init = sample_init("a1", "imap");
    init.accounts[0].signature = signatures();
    let mut base = saved.clone();
    base["id"] = json!("d1");
    let body = val_text(&saved);
    let opening = signing::open(Compose::Draft, &body, &init.accounts[0].signature, &mut base);
    assert_eq!(opening.body, body);
    assert!(opening.files.is_empty());
    (init.draft_id, init.draft_base, init.body) = (Some("d1".into()), base, opening.body);
    let id = open_draft(init, None);
    assert_eq!(text(id).matches("Sam Lee").count(), 1);
    assert!(!with_session(id, |s| s.would_lose_content()).unwrap());
    handle_action(id, "signature", "2");
    assert_eq!(text(id), "H\n\n-- \nSam");
    assert!(with_session(id, |s| s.lifecycle.is_dirty()).unwrap(), "the change is saved");
}
fn val_text(draft: &Value) -> String {
    draft["editorText"].as_str().unwrap().to_owned()
}

#[test]
fn a_signature_is_written_in_a_window_of_its_own_and_saved_with_its_pictures() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, statuses) = install_controlled_host(&ui);
    let draft = open_draft(sample_init("a1", "imap"), None);
    let account = crate::store::Account { id: "a1".into(), email: "me@example.test".into(), provider: "imap".into(), ..Default::default() };
    let mut kept = signatures();
    let work = kept.saved[0].clone();
    let id = signing::edit(&account, Some(work.clone()), ReceivingProvider::Generic, None);
    assert_eq!(signing::edit(&account, Some(work.clone()), ReceivingProvider::Generic, None), id, "one window for each signature");
    let win = draft_window(id);
    assert!(win.get_view().signature);
    assert_eq!(win.get_view().subject, "Work");
    assert!(is_bold(id, "Sam Lee"));
    assert_eq!(pictures(id).len(), 1);
    assert_eq!(ui.get_compose_view().session_id, draft as i32, "the open draft stays where it was");
    assert!(!with_session(id, |s| s.would_lose_content()).unwrap());

    // It is not a draft: nothing saves it by itself, and it takes no files.
    handle_field_edited(id, "subject", "Work, formal");
    with_session(id, |s| s.last_edit = Instant::now() - AUTOSAVE_IDLE * 2);
    tick_autosave();
    assert!(jobs.borrow().is_empty());
    with_session(id, |s| s.attaching += 1);
    finish_files_attach(id, vec![attachments::stage("plan.txt", b"x".to_vec())], vec![]);
    assert_eq!(pictures(id).len(), with_session(id, |s| s.files.len()).unwrap());
    assert_eq!(win.get_view().status, "A signature can hold pictures, but no other files.");
    handle_action(id, "dock", "");
    assert!(with_session(id, |s| s.window.is_some()).unwrap());

    handle_action(id, "send", "");
    let (sid, owner, req, _, auto) = jobs.borrow().last().unwrap().clone();
    assert_eq!((sid, owner.as_str(), auto), (id, "a1", false));
    assert_eq!(req["op"], "signature");
    let saved = kept.change(&req["body"]).unwrap();
    assert_eq!(saved, work.id);
    assert_eq!(kept.saved.len(), 2);
    assert_eq!(kept.saved[0].name, "Work, formal");
    assert_eq!(kept.saved[0].pictures.len(), 1);
    assert_eq!(kept.saved[0].pictures[0].data, work.pictures[0].data);
    on_job_done(id, "signature", false, Ok(json!({"ok":true,"id":saved})));
    assert!(with_session(id, |_| ()).is_none(), "saved and closed");
    assert_eq!(statuses.borrow().last().unwrap().0, "Signature saved.");

    // A new one with plain words is kept as plain words. A failed save keeps the window.
    let id = signing::edit(&account, None, ReceivingProvider::Generic, None);
    assert_eq!(draft_window(id).get_view().title, "New signature");
    with_session(id, |s| {
        s.doc.insert_text("Regards\nSam");
        s.mark_dirty();
    });
    handle_action(id, "send", "");
    let req = jobs.borrow().last().unwrap().2.clone();
    assert_eq!(req["body"]["save"]["text"], "Regards\nSam");
    assert!(req["body"]["save"]["doc"].is_null());
    on_job_done(id, "signature", false, Err("Disk full".into()));
    assert_eq!(draft_window(id).get_view().status, "Disk full");
    assert!(with_session(id, |s| s.would_lose_content()).unwrap());
    remove_session(id);
    remove_session(draft);
}

#[test]
fn new_messages_start_the_way_settings_say() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _, _) = install_controlled_host(&ui);
    signing::set_writing(Writing { font: "Georgia".into(), size: 18, ..Default::default() });
    let id = open_draft(start(Compose::Reply), None);
    assert_eq!(text(id), "\n\n-- \nSam", "replies have their own signature");
    let fmt = ui.get_compose_view().fmt;
    assert_eq!((fmt.font_family.as_str(), fmt.font_size), ("Georgia", 18));
    handle_key_pressed(id, "H", false, false, false);
    with_session(id, |s| s.doc.insert_newline());
    handle_key_pressed(id, "i", false, false, false);
    let html = with_session(id, |s| s.doc.to_html().unwrap()).unwrap();
    assert_eq!(html.matches("Georgia").count(), 2, "both lines: {html}");
    let own = with_session(id, |s| s.doc.blocks().last().unwrap().spans.is_empty()).unwrap();
    assert!(own, "the signature keeps its own look");
    remove_session(id);

    signing::set_writing(Writing { plain: true, own_window: true, ..Default::default() });
    let id = open_draft(start(Compose::New), None);
    assert!(draft_window(id).get_view().fmt.plain_text);
    assert!(!ui.get_compose_view().open, "not in the reading pane as well");
    assert!(text(id).starts_with("\n\n-- \nSam Lee\nContoso"));
    assert!(pictures(id).is_empty());
    signing::set_writing(Writing::default());
    remove_session(id);
}
