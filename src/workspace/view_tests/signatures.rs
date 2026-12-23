//! The signatures of an account in Settings, and the way to reply offered first.
use super::*;
use crate::compose_pane::signing;
use crate::signature::Writing;

fn form(v: &mut View) {
    v.w.account_setting("Signature", 0, &v.ui).unwrap();
}
fn labels(v: &View) -> Vec<String> {
    v.w.fields.iter().map(|f| f.label.to_string()).collect()
}
/// Runs what the form asked for, as the app does.
fn save(v: &mut View, job: Value) {
    let done = crate::jobs::execute(&v.store, "a", job).unwrap();
    v.w.account_setting_saved("a", "signature", &done, &v.ui);
    v.w.close_form(&v.ui);
}

#[test]
fn signatures_are_chosen_and_deleted_in_settings() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = parity_view();
    form(&mut v);
    let actions = |v: &View| v.ui.get_form_actions().iter().map(|a| a.to_string()).collect::<Vec<_>>();
    assert_eq!(actions(&v), ["Cancel", "New signature"], "nothing to choose yet");
    v.w.close_form(&v.ui);
    for (name, text) in [("Work", "Sam Lee"), ("Short", "Sam")] {
        save(&mut v, json!({"op":"signature","body":{"save":{"name":name,"text":text}}}));
    }
    form(&mut v);
    assert_eq!(labels(&v), ["New messages", "Replies and forwards", "Edit or delete"]);
    assert_eq!(actions(&v), ["Cancel", "New signature", "Edit", "Delete", "Save"]);
    let ids: Vec<String> = v.w.accounts[0].signature.saved.iter().map(|s| s.id.clone()).collect();
    v.w.fields[1].value = v.w.fields[1].choices.row_data(2).unwrap();
    let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"], json!({"forNew":ids[0],"forReplies":ids[1]}));
    save(&mut v, job);
    assert_eq!(v.w.accounts[0].signature.choices(), (ids[0].clone(), ids[1].clone()));

    // No signature at all is a choice too, whatever a signature is called.
    form(&mut v);
    v.w.fields[0].value = v.w.fields[0].choices.row_data(0).unwrap();
    let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"], json!({"forNew":"","forReplies":ids[1]}));
    v.w.close_form(&v.ui);

    form(&mut v);
    v.w.fields[2].value = v.w.fields[2].choices.row_data(1).unwrap();
    assert_eq!(v.w.submit("Delete", &v.ui).unwrap(), None, "it asks first");
    assert_eq!(v.ui.get_form(), "Delete signature");
    assert!(v.ui.get_status().contains("Short"));
    let job = v.w.submit("Delete", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"], json!({"remove":ids[1]}));
    save(&mut v, job);
    assert_eq!(v.w.accounts[0].signature.choices(), (ids[0].clone(), String::new()));
}

#[test]
fn the_signature_form_is_translated() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let mut v = parity_view();
    save(&mut v, json!({"op":"signature","body":{"save":{"name":"Work","text":"Sam Lee"}}}));
    form(&mut v);
    assert_eq!(labels(&v), ["الرسائل الجديدة", "الردود وإعادة التوجيه", "تحرير أو حذف"]);
    assert_eq!(v.w.fields[0].choices.row_data(0).unwrap(), "بلا توقيع");
    assert_eq!(v.w.fields[0].choices.row_data(1).unwrap(), "\u{2068}Work\u{2069}", "a name is never translated");
}

#[test]
fn the_chosen_way_to_reply_comes_first() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = parity_view();
    assert_eq!(v.tools()[..2], ["Reply", "Reply all"]);
    v.store.set_writing(&Writing { reply_all: true, ..Default::default() }).unwrap();
    signing::set_writing(v.store.writing().unwrap());
    v.w.writing_changed(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.tools()[..2], ["Reply all", "Reply"]);
    assert_eq!(v.w.row_context(0)[..2], ["Reply all", "Reply"]);
    signing::set_writing(Writing::default());
}
