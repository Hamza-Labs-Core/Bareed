//! Unsaved drafts at the end of the session and behind the question of the close button:
//! Drafts stays as it was until the user answers, and a copy is there if nobody does.
use super::*;
use crate::compose_pane::unsaved_copy;

const A: &str = "sample";

/// Bareed with the mailbox that the copies go to.
fn app() -> App {
    let app = App::new();
    crate::DB.with(|d| *d.borrow_mut() = Some(app.store.clone()));
    app
}

impl App {
    fn drafts(&self) -> Vec<Value> {
        let list = self.store.items(A, "drafts", "", 0, &|| false).unwrap();
        let mut drafts: Vec<_> = list
            .iter()
            .map(|d| self.store.record(A, "drafts", &d.id).unwrap())
            .collect();
        drafts.sort_by_key(|d| d["subject"].to_string());
        drafts
    }
    fn subjects(&self) -> Vec<String> {
        let subject = |d: &Value| d["subject"].as_str().unwrap().to_owned();
        self.drafts().iter().map(subject).collect()
    }
    /// Runs the jobs of the drafts that wait, and tells the drafts how they ended.
    fn run_jobs(&self) {
        loop {
            let next = self.jobs.borrow_mut().pop_front_job();
            let Some((id, account, request, _files, autosave)) = next else {
                break;
            };
            let op = request["op"].as_str().unwrap().to_owned();
            let ended =
                crate::jobs::execute(&self.store, &account, request).map_err(|e| e.to_string());
            on_job_done(id, &op, autosave, ended);
        }
        self.settle();
    }
    /// A draft that is in Drafts, with changes that are not.
    fn changed_draft(&self, before: &str, now: &str) -> u64 {
        let id = self.unsaved_draft(A, before);
        handle_action(id, "save", "");
        self.run_jobs();
        assert_eq!(with_session(id, |s| s.lifecycle.is_dirty()), Some(false));
        handle_field_edited(id, "subject", now);
        id
    }
    /// What the Kit has done before it asks anything.
    fn keep(&self) -> bool {
        keep_for_shutdown(Keep::Copies, Duration::from_secs(30), || false, || {})
    }
    fn copies(&self) -> usize {
        let start = Instant::now();
        while unsaved_copy::writing() {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
            unsaved_copy::hear();
        }
        self.store.copies_count()
    }
    /// Bareed is gone without an answer, and starts again.
    fn starts_again(&self) -> usize {
        close_all_at_the_end();
        self.store.restore_copies().unwrap()
    }
    /// How many automatic saves begin at the next look.
    fn saves_by_itself(&self, id: u64) -> usize {
        with_session(id, |s| {
            s.last_edit = Instant::now() - Duration::from_secs(10)
        });
        let before = self.jobs.borrow().len();
        tick_autosave();
        self.jobs.borrow().len() - before
    }
}

trait FrontJob {
    fn pop_front_job(&mut self) -> Option<CapturedJob>;
}
impl FrontJob for Vec<CapturedJob> {
    fn pop_front_job(&mut self) -> Option<CapturedJob> {
        (!self.is_empty()).then(|| self.remove(0))
    }
}

fn attach(id: u64, name: &str) {
    let file = crate::attachments::stage(name, b"made up".to_vec());
    with_session(id, |s| s.attaching += 1);
    finish_files_attach(id, vec![file], vec![]);
}

fn files(draft: &Value) -> Vec<&str> {
    let files = draft["attachments"].as_array().unwrap();
    files.iter().map(|f| f["name"].as_str().unwrap()).collect()
}

/// Both ways, for a saved draft and for one that was never saved, each with a new file.
#[test]
fn discard_leaves_drafts_exactly_as_it_was() {
    for session_ends in [true, false] {
        for was_saved in [true, false] {
            let app = app();
            let id = if was_saved {
                app.changed_draft("Old", "New")
            } else {
                app.unsaved_draft(A, "New")
            };
            attach(id, "new.txt");
            let before = app.drafts();
            assert_eq!(before.len(), usize::from(was_saved));
            if session_ends {
                assert!(app.keep());
                assert_eq!(unsaved(&app), Unsaved::of(true, false));
                assert_eq!(app.asked_to_close(), KeepWindowShown);
            } else {
                assert_eq!(app.close(), KeepWindowShown);
            }
            assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
            assert_eq!(app.copies(), 1);
            assert_eq!(app.saves_by_itself(id), 0, "it waits for the answer");
            assert_eq!(app.drafts(), before);

            app.ui.invoke_submit("Discard".into());
            app.settle();
            assert_eq!(gone(), [Leave::Close]);
            assert!(!is_open(id) && app.jobs.borrow().is_empty());
            assert_eq!(app.copies(), 0);
            assert_eq!(app.starts_again(), 0);
            assert_eq!(app.drafts(), before);
        }
    }
}

/// Discard can come before the copy is on the disk.
#[test]
fn discard_at_once_leaves_no_copy_either() {
    let app = app();
    app.changed_draft("Old", "New");
    app.close();
    app.ui.invoke_submit("Discard".into());
    app.settle();
    assert_eq!(gone(), [Leave::Close]);
    assert_eq!(app.copies(), 0);
    assert_eq!(app.subjects(), ["Old"]);
}

#[test]
fn save_draft_saves_once_and_removes_the_copy() {
    let app = app();
    let id = app.changed_draft("Old", "New");
    attach(id, "new.txt");
    assert!(app.keep());
    app.asked_to_close();
    assert_eq!(app.copies(), 1);
    app.ui.invoke_submit("Save draft".into());
    app.settle();
    assert_eq!(app.jobs.borrow().len(), 1);
    app.run_jobs();
    app.pass(210);
    assert_eq!(gone(), [Leave::Close]);
    assert_eq!(app.copies(), 0);
    assert_eq!(app.starts_again(), 0);
    let drafts = app.drafts();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0]["subject"], "New");
    assert_eq!(files(&drafts[0]), ["new.txt"]);
}

/// It runs when the question opens: it is in Drafts before that, or never.
#[test]
fn a_running_automatic_save_ends_in_a_known_way() {
    // It was quick: then nothing is unsaved, and nothing is asked.
    let done = app();
    let id = done.changed_draft("Old", "New");
    assert_eq!(done.saves_by_itself(id), 1);
    done.run_jobs();
    assert!(done.keep());
    assert_eq!(unsaved(&done), Unsaved::NOTHING);
    assert_eq!(done.copies(), 0);
    assert_eq!(done.asked_to_close(), HideWindow);
    assert_eq!(done.subjects(), ["New"]);
    drop(done);

    // It was slow: Drafts stays as it is, and that is no failure.
    let app = app();
    let id = app.changed_draft("Old", "New");
    assert_eq!(app.saves_by_itself(id), 1);
    let first = Cell::new(true);
    assert!(keep_for_shutdown(
        Keep::Copies,
        Duration::from_secs(30),
        || !app.jobs.borrow().is_empty(),
        || {
            if first.replace(false) {
                app.run_jobs();
            }
        },
    ));
    assert_eq!(app.subjects(), ["Old"]);
    assert_eq!(with_session(id, |s| s.failed), Some(false));
    assert_eq!(unsaved(&app), Unsaved::of(true, false));
    assert_eq!(app.asked_to_close(), KeepWindowShown);
    assert_eq!(app.copies(), 1);
    assert_eq!(app.starts_again(), 1);
    assert_eq!(app.subjects(), ["New"]);
}

/// Send was chosen while the automatic save ran: that is no save by itself any more.
#[test]
fn a_send_behind_a_held_save_goes_on() {
    let app = app();
    let id = app.changed_draft("Old", "New");
    assert_eq!(app.saves_by_itself(id), 1);
    handle_action(id, "send", "");
    question_opens();
    app.run_jobs();
    assert!(!is_open(id) && app.drafts().is_empty(), "it was sent");
}

/// The main window asks, and a draft in its own window is written in. The second question
/// is the one about the Outbox, which comes when nothing is unsaved.
#[test]
fn what_is_typed_while_bareed_asks_gets_a_copy() {
    for outbox in [false, true] {
        let app = app();
        let id = app.changed_draft("Old", "New");
        pop_out_session(id);
        if outbox {
            handle_action(id, "save", "");
            app.run_jobs();
            let waiting = json!({"to": "bob@example.test", "subject": "Waiting", "outbox": true});
            app.store.store_item(A, "drafts", waiting, false).unwrap();
        }
        assert_eq!(app.close(), KeepWindowShown);
        let question = if outbox {
            "Exit Bareed?"
        } else {
            UNSAVED_DRAFTS
        };
        assert_eq!(app.ui.get_form(), question);
        assert_eq!(app.copies(), usize::from(!outbox));
        handle_field_edited(id, "subject", "Typed late");
        assert_eq!(app.saves_by_itself(id), 0);
        assert_eq!(app.copies(), 1);
        assert!(!app.subjects().contains(&"Typed late".to_owned()));
        assert_eq!(app.starts_again(), 1);
        assert!(app.subjects().contains(&"Typed late".to_owned()));
    }
}

/// The disk was full for a moment.
#[test]
fn a_copy_that_failed_is_tried_again() {
    let app = app();
    let id = app.changed_draft("Old", "New");
    app.store.refuse_copies_for_test(true);
    app.close();
    assert_eq!(app.copies(), 0);
    app.saves_by_itself(id);
    assert_eq!(app.copies(), 0);
    app.store.refuse_copies_for_test(false);
    assert_eq!(app.saves_by_itself(id), 0);
    assert_eq!(app.copies(), 1);
    app.ui.invoke_submit("Discard".into());
    app.settle();
    assert_eq!(app.copies(), 0);
    assert_eq!(app.subjects(), ["Old"]);
}

/// The question about one draft, while its automatic save runs.
#[test]
fn discard_of_one_draft_stops_its_automatic_save() {
    for was_saved in [true, false] {
        for keeps in [true, false] {
            let app = app();
            let id = if was_saved {
                app.changed_draft("Old", "New")
            } else {
                app.unsaved_draft(A, "New")
            };
            let before = app.drafts();
            assert_eq!(app.saves_by_itself(id), 1);
            handle_action(id, "discard", "");
            assert_eq!(with_session(id, |s| s.discard_confirm), Some(true));
            if keeps {
                app.run_jobs();
                assert_eq!(app.drafts(), before);
                assert_eq!(app.copies(), 1, "at once, for when nobody answers");
                assert_eq!(app.saves_by_itself(id), 0);
                assert_eq!(app.copies(), 1);
                handle_action(id, "discard-cancel", "");
                assert_eq!(app.saves_by_itself(id), 1);
                app.run_jobs();
                assert_eq!(app.subjects(), ["New"]);
            } else {
                handle_action(id, "discard-confirm", "");
                assert!(!is_open(id));
                app.run_jobs();
                assert_eq!(app.drafts(), before);
            }
            assert_eq!(app.copies(), 0);
            assert_eq!(app.starts_again(), 0);
        }
    }
}

/// Changes that were given up must not come back without a word.
#[test]
fn a_copy_that_cannot_be_removed_is_told_and_tried_again() {
    // One draft: Bareed stays open, and goes on trying.
    let one = app();
    let id = one.changed_draft("Old", "New");
    one.close();
    one.press(Key::Escape);
    assert_eq!(one.copies(), 1);
    one.store.refuse_removal_for_test(true);
    handle_action(id, "discard", "");
    handle_action(id, "discard-confirm", "");
    assert!(!is_open(id));
    let told = one.statuses.borrow().last().unwrap().0.clone();
    assert!(told.contains("may come back in Drafts"), "{told}");
    assert_eq!(one.copies(), 1);
    one.store.refuse_removal_for_test(false);
    tick_autosave();
    assert_eq!(one.copies(), 0);
    drop(one);

    // All of them, on the way out: said once, and then nobody is held up.
    for recovers in [true, false] {
        let app = app();
        let id = app.changed_draft("Old", "New");
        // Nobody asks about this one, so nobody gives it up.
        let clean = app.changed_draft("Clean", "Clean");
        handle_action(clean, "save", "");
        app.run_jobs();
        app.store.refuse_removal_for_test(true);
        app.close();
        assert_eq!(app.copies(), 1);
        app.ui.invoke_submit("Discard".into());
        app.settle();
        assert!(gone().is_empty() && !is_open(id) && is_open(clean));
        assert!(app.ui.get_form().is_empty());
        let status = app.ui.get_status();
        assert!(status.contains("may come back in Drafts"), "{status}");
        tick_autosave();
        assert!(app.jobs.borrow().is_empty());
        app.run_jobs();
        assert_eq!(app.subjects(), ["Clean", "Old"]);
        app.store.refuse_removal_for_test(!recovers);
        assert_eq!(app.close(), HideWindow, "it does not ask again");
        app.settle();
        assert_eq!(app.ui.get_form(), "");
        assert!(gone().is_empty(), "the window closes on its own request");
        app.store.refuse_removal_for_test(false);
        if recovers {
            assert_eq!(app.copies(), 0);
        }
        assert!(remove_left_copies());
        assert_eq!(app.copies(), 0);
    }
}

/// The message went out, and that could not be stored: its form closes, as the stored
/// message is the only one that knows of it.
#[test]
fn a_send_without_a_stored_result_leaves_no_second_draft() {
    let app = app();
    let id = app.unsaved_draft(A, "Once");
    handle_action(id, "send", "");
    crate::store::REFUSE_SEND_RESULTS.set(true);
    app.run_jobs();
    crate::store::REFUSE_SEND_RESULTS.set(false);
    assert!(!is_open(id));
    let told = app.statuses.borrow().last().unwrap().0.clone();
    assert!(told.contains("may have been sent"), "{told}");
    assert_eq!(app.copies(), 0);
    assert_eq!(app.starts_again(), 0);
}

/// However the question ends, automatic saves go on, and take the copy with them.
#[test]
fn automatic_saves_go_on_after_every_end_of_the_question() {
    let ends: [(&str, fn(&App, u64)); 6] = [
        ("Keep editing", |app, _| {
            app.close();
            app.ui.invoke_submit("Keep editing".into());
        }),
        ("Escape", |app, _| {
            app.close();
            app.press(Key::Escape);
        }),
        ("closed", |app, _| {
            app.close();
            crate::with_state(|w| w.close_form(&app.ui));
        }),
        ("a shutdown that somebody called off", |app, _| {
            assert!(app.keep());
            unsaved_copy::nobody_asked();
        }),
        ("a shutdown, and Escape", |app, _| {
            assert!(app.keep());
            app.asked_to_close();
            app.answer(&[Key::Escape.into()]);
        }),
        ("a failed save", |app, id| {
            app.close();
            app.ui.invoke_submit("Save draft".into());
            app.settle();
            app.jobs.borrow_mut().clear();
            on_job_done(id, "draft", false, Err("disk full".into()));
            app.pass(210);
        }),
    ];
    for (what, end) in ends {
        let app = app();
        let id = app.changed_draft("Old", "New");
        end(&app, id);
        app.settle();
        assert!(gone().is_empty() && is_open(id), "{what}");
        assert!(app.ui.get_form().is_empty(), "{what}");
        assert_eq!(app.copies(), 1, "{what}: until the next save");
        assert_eq!(app.saves_by_itself(id), 1, "{what}");
        app.run_jobs();
        assert_eq!(app.subjects(), ["New"], "{what}");
        assert_eq!(app.copies(), 0, "{what}");
        assert_eq!(app.starts_again(), 0, "{what}");
    }
}

/// The question about a form holds the drafts beside it as well.
#[test]
fn automatic_saves_wait_behind_the_question_about_a_form() {
    let app = app();
    let id = app.changed_draft("Old", "New");
    app.typed_folder();
    app.close();
    assert!(app.ui.get_leave_open());
    assert_eq!(app.saves_by_itself(id), 0);
    assert_eq!(app.copies(), 1);
    app.press(Key::Escape);
    assert_eq!(app.saves_by_itself(id), 1);
}

/// The disk is full, or the mailbox is not open.
#[test]
fn without_a_copy_the_question_still_comes() {
    for no_mailbox in [false, true] {
        let app = app();
        let id = app.changed_draft("Old", "New");
        if no_mailbox {
            crate::DB.with(|d| d.borrow_mut().take());
        } else {
            app.store.refuse_copies_for_test(true);
        }
        assert!(!app.keep(), "nothing says that the draft is safe");
        assert_eq!(unsaved(&app), Unsaved::of(true, false));
        assert_eq!(app.asked_to_close(), KeepWindowShown);
        assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
        let status = app.ui.get_status();
        assert!(status.contains("will be lost"), "{status}");
        assert_eq!(app.copies(), 0);
        assert!(is_open(id));
        assert_eq!(app.subjects(), ["Old"]);
    }
}

#[test]
fn every_draft_comes_back_once_after_a_forced_end() {
    let app = app();
    app.changed_draft("Old one", "New one");
    let second = app.changed_draft("Old two", "New two");
    attach(second, "new.txt");
    app.unsaved_draft(A, "Never saved");
    let other = app.changed_draft("Old three", "New three");
    assert!(app.keep());
    assert_eq!(app.copies(), 4);
    // Asked again, as Windows does: what has a copy needs no other.
    assert!(app.keep());
    assert_eq!(app.copies(), 4);
    // One is written in once more, and saved elsewhere in the meantime.
    handle_field_edited(other, "subject", "Newest three");
    assert!(app.keep());
    assert_eq!(app.copies(), 4, "the newer one took its place");
    let id = with_session(other, |s| s.draft_id.clone()).flatten();
    let mut elsewhere = app.store.record(A, "drafts", &id.unwrap()).unwrap();
    elsewhere["subject"] = json!("Elsewhere");
    app.store.store_item(A, "drafts", elsewhere, false).unwrap();

    assert_eq!(app.starts_again(), 4);
    let all = [
        "Elsewhere",
        "Never saved",
        "New one",
        "New two",
        "Newest three",
    ];
    assert_eq!(app.subjects(), all);
    assert_eq!(files(&app.drafts()[3]), ["new.txt"]);
    assert_eq!(app.starts_again(), 0);
    assert_eq!(app.subjects(), all);
}

/// "Keep editing", and then the draft is sent, deleted or given up.
#[test]
fn a_draft_that_is_sent_or_deleted_leaves_no_copy() {
    let ends: [(&str, fn(&App, u64)); 3] = [
        ("sent", |app, id| {
            handle_action(id, "send", "");
            app.run_jobs();
        }),
        ("deleted", |app, id| {
            let stored = with_session(id, |s| s.draft_id.clone()).flatten();
            if let Some(stored) = stored {
                app.store.remove(A, "drafts", &stored).unwrap();
            }
            remove_session(id);
        }),
        ("given up", |_, id| {
            handle_action(id, "discard", "");
            handle_action(id, "discard-confirm", "");
        }),
    ];
    for (what, end) in ends {
        for was_saved in [true, false] {
            let app = app();
            let id = if was_saved {
                app.changed_draft("Old", "New")
            } else {
                app.unsaved_draft(A, "New")
            };
            app.close();
            app.press(Key::Escape);
            assert_eq!(app.copies(), 1, "{what}");
            end(&app, id);
            assert!(!is_open(id), "{what}");
            assert_eq!(app.copies(), 0, "{what}");
            let left = app.drafts();
            assert_eq!(app.starts_again(), 0, "{what}");
            assert_eq!(app.drafts(), left, "{what}");
            assert!(!app.subjects().contains(&"New".to_owned()), "{what}");
        }
    }
}

/// A draft that goes to another account takes no copy along.
#[test]
fn a_copy_does_not_stay_with_the_account_before() {
    let app = app();
    let id = app.unsaved_draft(A, "New");
    app.close();
    app.press(Key::Escape);
    assert_eq!(app.copies(), 1);
    assert_eq!(with_session(id, |s| s.switch_account(1)), Some(true));
    assert_eq!(app.copies(), 0);
}

/// Between the click on "Update and restart" and the restart, a draft in its own window
/// can still be written in. Nobody is asked then.
#[test]
fn what_is_typed_during_an_update_gets_a_copy() {
    let app = app();
    let id = app.changed_draft("Old", "Old");
    pop_out_session(id);
    handle_field_edited(id, "subject", "Typed late");
    assert_eq!(leaving::unsaved(&app.ui, true), Unsaved::NOTHING);
    assert!(app.keep());
    assert_eq!(app.starts_again(), 1);
    assert_eq!(app.subjects(), ["Typed late"]);
}

/// What cannot be kept is asked about, and said to be missing.
#[test]
fn what_has_no_copy_is_not_said_to_be_kept() {
    // It waits for an answer about a changed key. Its text has a copy all the same.
    let app = app();
    let id = app.changed_draft("Old", "New");
    with_session(id, |s| {
        s.key_change = Some(PendingKeyChange {
            prompt: "Changed".into(),
            rows: vec![],
            accept_map: json!({}),
            send_kind: PendingSend::SendNow,
        });
    });
    assert!(app.keep());
    assert_eq!(app.copies(), 1);
    // A file is still being read: the copy is without it.
    with_session(id, |s| s.attaching = 1);
    assert!(!app.keep());
    assert_eq!(app.copies(), 1);
    assert_eq!(app.starts_again(), 1);
    assert_eq!(app.subjects(), ["New"]);
    drop(app);

    // A signature is in use as soon as it is stored.
    let app = self::app();
    let init = DraftInit {
        draft_base: json!({"signatureEdit": ""}),
        ..sample_init(A, "imap")
    };
    let id = open_draft(init, None);
    assert!(with_session(id, |s| s.is_signature()).unwrap());
    with_session(id, |s| s.mark_dirty());
    assert!(!app.keep());
    assert_eq!(app.copies(), 0);
    assert!(unsaved(&app).changes, "it is asked about");
}
