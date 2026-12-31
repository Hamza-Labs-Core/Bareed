//! Setting up a Proton address: what was found on this computer decides which
//! form opens, Bridge's certificate is asked about once, and the way from one
//! kind of sign-in to the other never loses what was typed.
use super::*;
use crate::i18n::{test_support::ScopedLang, tr, Lang};

const BRIDGE: &str = "Proton Mail Bridge";
const NATIVE: &str = "Proton Mail";
const TRUST: &str = "Trust Proton Mail Bridge";
const FOUND: &str = "/bridge/cert.pem";
const PEM: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";

fn view() -> View {
    View::new(false, &[])
}
fn found(running: bool, installed: bool, then: &str) -> Value {
    json!({"running":running,"smtpRunning":running,"installed":installed,
        "imapHost":"127.0.0.1","imapPort":"2143","imapTls":"TLS",
        "smtpHost":"127.0.0.1","smtpPort":"2025","smtpTls":"STARTTLS",
        "certificateFile":"","then":then})
}
fn actions(v: &View) -> Vec<String> {
    v.ui.get_form_actions()
        .iter()
        .map(|a| a.to_string())
        .collect()
}
/// Types into the field that edits `key`.
fn fill(v: &mut View, key: &str, value: &str) {
    let i = v.w.setup_keys.iter().position(|k| *k == key).unwrap();
    v.w.edit_field(i, value.into(), &v.ui);
}
fn shown(v: &View, key: &str) -> String {
    val(&v.w.setup_values(), &format!("/{key}"))
}
/// What the window itself holds for the field that edits `key`.
fn on_screen(v: &View, key: &str) -> String {
    let i = v.w.setup_keys.iter().position(|k| *k == key).unwrap();
    v.ui.get_fields().row_data(i).unwrap().value.to_string()
}
fn connects_with(v: &mut View) -> Value {
    v.w.submit("Connect", &v.ui).unwrap().unwrap()["body"].take()
}
/// The Bridge form, with the certificate Bridge left in its own folder.
fn bridge_form_with_a_found_file(v: &mut View) {
    v.w.setup_email = "me@proton.me".into();
    v.w.bridge_detected(Ok(found_file("setup")), &v.ui);
    assert_eq!(v.ui.get_form(), BRIDGE);
    fill(v, "password", "p");
}
fn found_file(then: &str) -> Value {
    let mut there = found(true, true, then);
    there["certificateFile"] = json!(FOUND);
    there
}
fn prompt(v: &View, changed: bool) -> Value {
    let mut config = v.w.setup_values();
    config["provider"] = json!("proton");
    json!({"bridgeCertificatePrompt":{"pem":PEM,"changed":changed,"config":config,
        "sha256":"BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD"}})
}
fn bridge_form(v: &mut View) {
    v.w.setup_email = "me@proton.me".into();
    v.w.bridge_detected(Ok(found(true, true, "setup")), &v.ui);
    assert_eq!(v.ui.get_form(), BRIDGE);
    fill(v, "password", " bridge pass ");
}

#[test]
fn a_proton_address_looks_for_bridge_first() {
    let mut v = view();
    v.command("Add account").unwrap();
    v.w.fields[0].value = " Me@Proton.me ".into();
    let job = v.w.submit("Continue", &v.ui).unwrap().unwrap();
    // Looking for Bridge needs no address.
    assert_eq!(job, json!({"op":"detect-bridge","body":{"then":"setup"}}));
    v.w.bridge_detected(Ok(found(false, false, "setup")), &v.ui);
    assert!(v.w.fields[0].value.eq_ignore_ascii_case("me@proton.me"));
}

#[test]
fn a_running_bridge_opens_its_form_with_what_it_uses() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = view();
    bridge_form(&mut v);
    assert_eq!(shown(&v, "email"), "me@proton.me");
    assert_eq!(
        (shown(&v, "imapPort"), shown(&v, "imapTls")),
        ("2143".into(), "TLS".into())
    );
    assert_eq!(
        (shown(&v, "smtpPort"), shown(&v, "smtpTls")),
        ("2025".into(), "STARTTLS".into())
    );
    assert_eq!(
        actions(&v),
        [
            "Cancel",
            "Back",
            "Choose certificate…",
            "Direct sign-in",
            "Connect"
        ]
    );
    assert!(v.ui.get_form_message().contains("Bridge password"));
    let job = v.w.submit("Connect", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["provider"], "proton");
    assert_eq!(job["body"]["password"], " bridge pass ");
    // No certificate is needed: Bareed finds it, or asks.
    assert!(val(&job, "/body/certificateFile").is_empty());
    // What detection found out is no part of the account.
    assert!(job["body"]["running"].is_null() && job["body"]["then"].is_null());
}

#[test]
fn a_closed_bridge_can_be_opened_and_looked_for_again() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = view();
    v.w.setup_email = "me@proton.me".into();
    v.w.bridge_detected(Ok(found(false, true, "setup")), &v.ui);
    assert_eq!(v.ui.get_form(), BRIDGE);
    assert_eq!(actions(&v)[3], "Detect Bridge");
    assert!(v.ui.get_form_message().contains("isn't running"));
    fill(&mut v, "password", "typed");
    fill(&mut v, "displayName", "Me");
    let version = v.w.form_version;
    let job = v.w.submit("Detect Bridge", &v.ui).unwrap().unwrap();
    assert_eq!(
        (&job["op"], &job["body"]["then"]),
        (&json!("detect-bridge"), &json!("refresh"))
    );
    let mut now = found(true, true, "refresh");
    now["imapPort"] = json!("3143");
    v.w.bridge_detected(Ok(now), &v.ui);
    // The same form, with what was typed.
    assert_eq!(v.w.form_version, version);
    assert_eq!(shown(&v, "imapPort"), "3143");
    assert_eq!(
        (shown(&v, "password"), shown(&v, "displayName")),
        ("typed".into(), "Me".into())
    );
    assert_eq!(actions(&v)[3], "Direct sign-in");
    assert!(!v.ui.get_form_message().contains("isn't running"));
}

#[test]
fn without_bridge_the_proton_form_says_what_works_today() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = view();
    v.w.setup_email = "me@proton.me".into();
    v.w.bridge_detected(Ok(found(false, false, "setup")), &v.ui);
    assert_eq!(v.ui.get_form(), NATIVE);
    assert_eq!(v.w.fields[0].value, "me@proton.me");
    assert_eq!(
        actions(&v),
        ["Cancel", "Back", "Use Proton Mail Bridge", "Sign in"]
    );
    let note = v.ui.get_form_message();
    assert!(note.contains("paid") && note.contains("Bridge"), "{note}");
    // Detection that fails is no reason to stop here.
    v.w.bridge_detected(Err("failed".into()), &v.ui);
    assert_eq!(v.ui.get_form(), NATIVE);
    v.w.submit("Back", &v.ui).unwrap();
    assert_eq!(v.ui.get_form(), "Add account");
    assert_eq!(v.w.fields[0].value, "me@proton.me");
}

#[test]
fn the_two_proton_forms_lead_to_each_other() {
    let mut v = view();
    v.w.setup_email = "me@proton.me".into();
    v.w.bridge_detected(Ok(found(false, false, "setup")), &v.ui);
    v.w.fields[0].value = "other@proton.me".into();
    let job =
        v.w.submit("Use Proton Mail Bridge", &v.ui)
            .unwrap()
            .unwrap();
    assert_eq!(job["body"], json!({"then":"bridge"}));
    // Asked for by name, it opens even where no Bridge was found.
    v.w.bridge_detected(Ok(found(false, false, "bridge")), &v.ui);
    assert_eq!(v.ui.get_form(), BRIDGE);
    assert_eq!(shown(&v, "email"), "other@proton.me");
    assert_eq!(actions(&v)[3], "Detect Bridge");
    v.w.bridge_detected(Ok(found(true, true, "bridge")), &v.ui);
    assert!(v.w.submit("Direct sign-in", &v.ui).unwrap().is_none());
    assert_eq!(v.ui.get_form(), NATIVE);
    assert_eq!(v.w.fields[0].value, "other@proton.me");
}

#[test]
fn a_domain_at_proton_goes_the_same_way() {
    let mut v = view();
    v.w.setup_email = "me@example.org".into();
    let answer =
        |running| json!({"found":false,"proton":true,"bridge":found(running, running, "")});
    v.w.autoconfig_done(Ok(answer(true)), &v.ui);
    assert_eq!(v.ui.get_form(), BRIDGE);
    assert_eq!(shown(&v, "email"), "me@example.org");
    assert_eq!(shown(&v, "imapPort"), "2143");
    v.w.autoconfig_done(Ok(answer(false)), &v.ui);
    assert_eq!(v.ui.get_form(), NATIVE);
    assert_eq!(v.w.fields[0].value, "me@example.org");
}

#[test]
fn advanced_setup_looks_for_bridge_too() {
    let mut v = view();
    v.command("Add account").unwrap();
    v.w.fields[0].value = "me@example.org".into();
    v.w.submit("Advanced setup", &v.ui).unwrap();
    v.w.fields[0].value = BRIDGE.into();
    let job = v.w.submit("Continue", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "detect-bridge");
    assert_eq!(job["body"], json!({"then":"bridge"}));
}

#[test]
fn a_certificate_found_in_bridges_folder_is_shown_but_not_forced() {
    let mut v = view();
    v.w.setup_email = "me@proton.me".into();
    let mut there = found(true, true, "setup");
    there["certificateFile"] = json!("/bridge/cert.pem");
    v.w.bridge_detected(Ok(there), &v.ui);
    assert_eq!(shown(&v, "certificateFile"), "/bridge/cert.pem");
    fill(&mut v, "password", "p");
    // An older Bridge may have left it, so it is one of the places to look.
    let job = v.w.submit("Connect", &v.ui).unwrap().unwrap();
    assert!(val(&job, "/body/certificateFile").is_empty());
    fill(&mut v, "certificateFile", "/me/exported.pem");
    let job = v.w.submit("Connect", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["certificateFile"], "/me/exported.pem");
}

#[test]
fn an_unknown_certificate_is_shown_by_its_fingerprint() {
    for lang in [Lang::En, Lang::Ar] {
        let _lang = ScopedLang::new(lang);
        let mut v = view();
        bridge_form(&mut v);
        let ask = prompt(&v, false);
        v.w.bridge_certificate_prompt(&ask, &v.ui);
        assert_eq!(v.ui.get_form(), TRUST);
        assert_eq!(
            actions(&v),
            ["Cancel", "Choose certificate…", "Trust & Connect"]
        );
        let first = v.ui.get_form_message().to_string();
        assert!(first.contains("BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23"));
        assert!(first.contains("B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD"));
        // A certificate that changed is another matter than a first meeting.
        let ask = prompt(&v, true);
        v.w.bridge_certificate_prompt(&ask, &v.ui);
        assert_ne!(v.ui.get_form_message().to_string(), first);
        assert!(v.ui.get_fields().row_count() == 0);
    }
}

#[test]
fn trusting_connects_at_once_with_that_certificate() {
    let mut v = view();
    bridge_form(&mut v);
    let ask = prompt(&v, false);
    v.w.bridge_certificate_prompt(&ask, &v.ui);
    let job = v.w.submit("Trust & Connect", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "account");
    assert_eq!(job["body"]["certificate"], PEM);
    assert_eq!(job["body"]["password"], " bridge pass ");
    assert_eq!(job["body"]["imapPort"], "2143");
    assert!(val(&job, "/body/certificateFile").is_empty());
    // An error comes back to the filled form, not to the question.
    assert_eq!(v.ui.get_form(), BRIDGE);
    assert_eq!(shown(&v, "password"), " bridge pass ");
    // A file chosen after that replaces it.
    fill(&mut v, "certificateFile", "/me/exported.pem");
    let job = v.w.submit("Connect", &v.ui).unwrap().unwrap();
    assert!(job["body"]["certificate"].is_null());
    assert_eq!(job["body"]["certificateFile"], "/me/exported.pem");
}

#[test]
fn trusting_a_new_certificate_keeps_the_mailbox_being_reconnected() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = view();
    v.store
        .save_config(
            "b",
            &json!({"id":"b","email":"me@pm.me","provider":"proton","imapHost":"127.0.0.1"}),
        )
        .unwrap();
    v.command("Accounts").unwrap();
    v.run(Lane::List);
    let i = v.w.entries.iter().position(|e| e.id == "b").unwrap();
    v.w.pick(i, &v.ui).unwrap();
    v.command("Reconnect").unwrap();
    assert_eq!(v.ui.get_form(), BRIDGE);
    // A mailbox stays with the way it signs in.
    assert_eq!(actions(&v)[3], "Detect Bridge");
    fill(&mut v, "password", "p");
    v.w.submit("Detect Bridge", &v.ui).unwrap().unwrap();
    v.w.bridge_detected(Ok(found(true, true, "refresh")), &v.ui);
    assert_eq!(actions(&v)[3], "Detect Bridge");
    let ask = prompt(&v, true);
    v.w.bridge_certificate_prompt(&ask, &v.ui);
    let job = v.w.submit("Trust & Connect", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["expectedAccount"], "b");
    assert_eq!(v.w.reconnect_account.as_deref(), Some("b"));
    assert!(v.ui.get_form_title().contains("Reconnect"));
}

#[test]
fn a_picked_file_goes_into_the_form_it_was_picked_for() {
    let mut v = view();
    bridge_form(&mut v);
    let version = v.w.form_version;
    v.w.bridge_certificate_picked(version, "/me/cert.pem", &v.ui);
    assert_eq!(shown(&v, "certificateFile"), "/me/cert.pem");
    assert_eq!(shown(&v, "password"), " bridge pass ");
    // From the question it leads back to the form.
    let ask = prompt(&v, false);
    v.w.bridge_certificate_prompt(&ask, &v.ui);
    let version = v.w.form_version;
    v.w.bridge_certificate_picked(version, "/me/other.cer", &v.ui);
    assert_eq!(v.ui.get_form(), BRIDGE);
    let job = v.w.submit("Connect", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["certificateFile"], "/me/other.cer");
    assert_eq!(job["body"]["password"], " bridge pass ");
    assert!(job["body"]["certificate"].is_null());
    // Too late: another form is open now.
    v.w.submit("Cancel", &v.ui).unwrap();
    v.command("Add account").unwrap();
    v.w.bridge_certificate_picked(version, "/me/late.pem", &v.ui);
    assert_eq!(v.ui.get_form(), "Add account");
    assert!(v.w.fields.iter().all(|f| f.value.is_empty()));
}

#[test]
fn what_bareed_fills_in_is_on_the_screen() {
    let mut v = view();
    bridge_form(&mut v);
    let version = v.w.form_version;
    v.w.bridge_certificate_picked(version, "/me/cert.pem", &v.ui);
    assert_eq!(on_screen(&v, "certificateFile"), "/me/cert.pem");
    // From the question about a certificate, with the password as it was.
    let ask = prompt(&v, false);
    v.w.bridge_certificate_prompt(&ask, &v.ui);
    let version = v.w.form_version;
    v.w.bridge_certificate_picked(version, "/me/other.cer", &v.ui);
    assert_eq!(on_screen(&v, "certificateFile"), "/me/other.cer");
    assert_eq!(on_screen(&v, "password"), " bridge pass ");

    let mut v = view();
    bridge_form(&mut v);
    let ask = prompt(&v, false);
    v.w.bridge_certificate_prompt(&ask, &v.ui);
    v.w.submit("Trust & Connect", &v.ui).unwrap().unwrap();
    assert_eq!(on_screen(&v, "password"), " bridge pass ");

    let mut v = view();
    bridge_form(&mut v);
    let mut now = found_file("refresh");
    now["imapPort"] = json!("3143");
    now["smtpPort"] = json!("3025");
    v.w.bridge_detected(Ok(now), &v.ui);
    assert_eq!(on_screen(&v, "imapPort"), "3143");
    assert_eq!(on_screen(&v, "smtpPort"), "3025");
    assert_eq!(on_screen(&v, "certificateFile"), FOUND);

    let mut v = view();
    v.w.setup_email = "me@proton.me".into();
    v.w.bridge_detected(Ok(found(false, false, "setup")), &v.ui);
    v.w.submit("Back", &v.ui).unwrap();
    assert_eq!(v.ui.get_form(), "Add account");
    assert_eq!(v.ui.get_fields().row_data(0).unwrap().value, "me@proton.me");
}

#[test]
fn choosing_the_file_bareed_found_makes_it_binding() {
    let mut v = view();
    bridge_form_with_a_found_file(&mut v);
    // Only found: one of the places to look.
    assert!(connects_with(&mut v)["certificateFile"].is_null());
    let version = v.w.form_version;
    v.w.bridge_certificate_picked(version, FOUND, &v.ui);
    assert_eq!(connects_with(&mut v)["certificateFile"], FOUND);
    // Looking for Bridge again does not undo the choice.
    let mut elsewhere = found_file("refresh");
    elsewhere["certificateFile"] = json!("/bridge-v3/cert.pem");
    for again in [found_file("refresh"), elsewhere] {
        v.w.bridge_detected(Ok(again), &v.ui);
        assert_eq!(shown(&v, "certificateFile"), FOUND);
        assert_eq!(connects_with(&mut v)["certificateFile"], FOUND);
    }

    // Chosen instead of trusting what Bridge shows, or after trusting it.
    for trusted_first in [false, true] {
        let mut v = view();
        bridge_form_with_a_found_file(&mut v);
        let ask = prompt(&v, false);
        v.w.bridge_certificate_prompt(&ask, &v.ui);
        if trusted_first {
            let job = v.w.submit("Trust & Connect", &v.ui).unwrap().unwrap();
            assert_eq!(job["body"]["certificate"], PEM);
        }
        let version = v.w.form_version;
        v.w.bridge_certificate_picked(version, FOUND, &v.ui);
        let body = connects_with(&mut v);
        assert_eq!(body["certificateFile"], FOUND, "{trusted_first}");
        assert!(body["certificate"].is_null(), "{trusted_first}");
    }
}

#[test]
fn a_typed_certificate_file_counts_as_chosen_until_it_is_cleared() {
    let mut v = view();
    bridge_form_with_a_found_file(&mut v);
    fill(&mut v, "certificateFile", FOUND);
    assert_eq!(connects_with(&mut v)["certificateFile"], FOUND);
    for nothing in ["", "   "] {
        fill(&mut v, "certificateFile", "/me/exported.pem");
        fill(&mut v, "certificateFile", nothing);
        assert!(connects_with(&mut v)["certificateFile"].is_null());
        // With the choice gone, what is found next is filled in again.
        v.w.bridge_detected(Ok(found_file("refresh")), &v.ui);
        assert_eq!(shown(&v, "certificateFile"), FOUND);
        assert!(connects_with(&mut v)["certificateFile"].is_null());
    }
}

#[test]
fn a_closed_question_forgets_the_password() {
    let mut v = view();
    bridge_form(&mut v);
    let ask = prompt(&v, false);
    v.w.bridge_certificate_prompt(&ask, &v.ui);
    v.w.submit("Cancel", &v.ui).unwrap();
    assert!(v.ui.get_form().is_empty());
    assert!(v.w.bridge_prompt.is_null());
    assert!(!v.w.setup.to_string().contains("bridge pass"));
}

#[test]
fn a_refusal_by_proton_points_to_bridge_and_keeps_the_address() {
    let refused = crate::provider::proton::REFUSED;
    for lang in [Lang::En, Lang::Ar] {
        let _lang = ScopedLang::new(lang);
        let mut v = view();
        v.w.setup_email = "me@proton.me".into();
        v.w.bridge_detected(Ok(found(false, false, "setup")), &v.ui);
        v.w.fields[1].value = "secret".into();
        assert!(!v.w.proton_refused("Wrong password", &v.ui));
        assert!(v.w.proton_refused(&crate::i18n::tr_str(refused), &v.ui));
        assert_eq!(v.ui.get_form(), NATIVE);
        assert_eq!(v.w.fields[0].value, "me@proton.me");
        assert!(actions(&v).iter().any(|a| a == "Use Proton Mail Bridge"));
        assert_eq!(v.ui.get_form_focus_target(), "Use Proton Mail Bridge");
        assert!(v.ui.get_form_focus_tick() > 0);
        assert!(v.ui.get_form_message().contains("Bridge"));
        if lang == Lang::Ar {
            assert_ne!(tr(refused), refused);
        }
        // Another form does not take the answer.
        v.w.submit("Cancel", &v.ui).unwrap();
        assert!(!v.w.proton_refused(&crate::i18n::tr_str(refused), &v.ui));
    }
}
