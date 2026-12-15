//! Regressions for the reading-header review: forged delivery evidence,
//! cards that mixed accounts, and display names that look like addresses.
use super::*;
use crate::pictures::{apply_policy_headers, ReceivingProvider, ReceivingProvider::*};
use serde_json::json;

const HOST: &str = "mx.example.test";
const EDGE: &str =
    "from outside.example.test (outside.example.test [8.8.8.8]) by mx.example.test with ESMTPS id abc; Tue, 1 Dec 2026 10:00:00 +0000";
const FORGED: &str = "boss@example.test";

fn delivered(headers: &[(&str, &str)], provider: ReceivingProvider, host: &str) -> Option<String> {
    let mut m = json!({});
    apply_policy_headers(&mut m, headers.iter().copied());
    delivery(&m, provider, host)
}

#[test]
fn delivery_shows_genuine_envelope_evidence() {
    // Postfix writes the delivery fields above its own Received line.
    assert_eq!(
        delivered(&[("Delivered-To", "alias@example.test"), ("Received", EDGE), ("From", "a@outside.example.test")], Generic, HOST)
            .as_deref(),
        Some("alias@example.test")
    );
    // Gmail and Sendmail name the envelope recipient in the receiving hop.
    let hop = "from outside.example.test (outside.example.test [8.8.8.8]) by mx.google.com with ESMTPS id abc for <alias@example.test> (version=TLS1_3); Tue, 1 Dec 2026 10:00:00 +0000";
    assert_eq!(delivered(&[("Received", hop)], Gmail, "").as_deref(), Some("alias@example.test"));
}

#[test]
fn delivery_ignores_a_by_clause_inside_a_received_comment() {
    // Exim copies the envelope sender, which the sender chooses, into a comment.
    let exim = "from evil.example.test (evil.example.test [8.8.8.8]) by relay.evil.example.test with esmtp (Exim 4.96) (envelope-from <\"x by mx.example.test for boss@example.test y\"@evil.example.test>) id 1abc; Tue, 1 Dec 2026 10:00:00 +0000";
    assert_eq!(delivered(&[("Received", exim)], Generic, HOST), None);
    let comment = "from outside.example.test (outside.example.test [8.8.8.8]) by mx.example.test ( for boss@example.test ) with ESMTP id abc; Tue, 1 Dec 2026 10:00:00 +0000";
    assert_eq!(delivered(&[("Received", comment)], Generic, HOST), None);
    let quoted = "from outside.example.test (outside.example.test [8.8.8.8]) by relay.evil.example.test with ESMTP id \"x by mx.example.test for boss@example.test\"; Tue, 1 Dec 2026 10:00:00 +0000";
    assert_eq!(delivered(&[("Received", quoted)], Generic, HOST), None);
    // Only the clause that follows the receiving host counts, never text after the date.
    let late = "from outside.example.test (outside.example.test [8.8.8.8]) by mx.example.test with ESMTP id abc; Tue, 1 Dec 2026 10:00:00 +0000 for boss@example.test";
    assert_eq!(delivered(&[("Received", late)], Generic, HOST), None);
}

#[test]
fn delivery_ignores_sender_fields_when_no_boundary_was_crossed() {
    let cases: [(ReceivingProvider, &str, &str); 3] = [
        (
            Microsoft,
            "",
            "from DM6PR01MB0001.namprd01.prod.outlook.com (2603:10b6:5:1::1) by BN8PR01MB0002.namprd01.prod.outlook.com (2603:10b6:408:2::2) with Microsoft SMTP Server id 15.20.1; Tue, 1 Dec 2026 10:00:00 +0000",
        ),
        (
            Proton,
            "",
            "from mailout.protonmail.ch (mailout.protonmail.ch [185.70.40.1]) by mail.protonmail.ch with ESMTPS id abc; Tue, 1 Dec 2026 10:00:00 +0000",
        ),
        (
            Generic,
            HOST,
            "from localhost (localhost [127.0.0.1]) by mx.example.test with ESMTP id abc; Tue, 1 Dec 2026 10:00:00 +0000",
        ),
    ];
    for (provider, host, internal) in cases {
        for field in ["Delivered-To", "X-Original-To", "Envelope-To", "X-Forwarded-To"] {
            // The sender wrote everything below the provider's own hops.
            let headers = [("Received", internal), (field, FORGED), ("From", "a@outside.example.test"), ("Subject", "Hi")];
            assert_eq!(delivered(&headers, provider, host), None, "{provider:?} {field}");
        }
        // A provider hop that names a recipient proves nothing without a boundary either.
        let named = internal.replace(" id abc;", " id abc for <boss@example.test>;");
        // Proton's own hop from a public peer is itself the boundary, so it is left out here.
        if named != internal && provider != Proton {
            assert_eq!(delivered(&[("Received", &named), ("From", "a@outside.example.test")], provider, host), None);
        }
    }
}

#[test]
fn delivery_stops_at_the_first_message_header() {
    // An ordinary header ends the provider's trace block. A hop below it is the sender's.
    let headers = [
        ("Received", "from localhost (localhost [127.0.0.1]) by mx.example.test with ESMTP id abc"),
        ("Subject", "Hi"),
        ("Delivered-To", FORGED),
        ("Received", EDGE),
    ];
    assert_eq!(delivered(&headers, Generic, HOST), None);
}

#[test]
fn delivery_binds_each_field_to_its_own_hop() {
    let untrusted = "from localhost (localhost [127.0.0.1]) by relay.elsewhere.example.net with ESMTP id abc; Tue, 1 Dec 2026 10:00:00 +0000";
    // A trusted boundary further down must not vouch for a field another host wrote.
    for headers in [
        [("Received", untrusted), ("X-Original-To", FORGED), ("Received", EDGE)],
        [("X-Original-To", FORGED), ("Received", untrusted), ("Received", EDGE)],
    ] {
        assert_eq!(delivered(&headers, Generic, HOST), None);
    }
    let named = untrusted.replace(" id abc;", " id abc for <boss@example.test>;");
    assert_eq!(delivered(&[("Received", &named), ("Received", EDGE)], Generic, HOST), None);
    // The boundary itself has to be the account's own server.
    let foreign = "from outside.example.test (outside.example.test [8.8.8.8]) by relay.elsewhere.example.net with ESMTP id abc for <boss@example.test>; Tue, 1 Dec 2026 10:00:00 +0000";
    assert_eq!(delivered(&[("Delivered-To", FORGED), ("Received", foreign)], Generic, HOST), None);
    assert_eq!(delivered(&[("Delivered-To", FORGED), ("Received", EDGE)], Generic, ""), None);
}

#[test]
fn delivery_prefers_exchange_envelope_recipients_on_microsoft() {
    let edge = "from outside.example.test (outside.example.test [8.8.8.8]) by BN8NAM11FT050.mail.protection.outlook.com (10.13.177.5) with Microsoft SMTP Server id 15.20.1; Tue, 1 Dec 2026 10:00:00 +0000";
    let headers = [
        ("Delivered-To", FORGED),
        ("X-MS-Exchange-Organization-OriginalEnvelopeRecipients", "alias@example.test"),
        ("Received", edge),
    ];
    assert_eq!(delivered(&headers, Microsoft, "").as_deref(), Some("alias@example.test"));
    // Exchange never writes these, so on a Microsoft account they are not evidence.
    assert_eq!(delivered(&[("Delivered-To", FORGED), ("Received", edge)], Microsoft, ""), None);
    // The Exchange field means nothing to another provider.
    let headers = [("X-MS-Exchange-Organization-OriginalEnvelopeRecipients", FORGED), ("Received", EDGE)];
    assert_eq!(delivered(&headers, Generic, HOST), None);
}

#[test]
fn delivery_ignores_x_forwarded_for_and_ambiguous_values() {
    assert_eq!(delivered(&[("X-Forwarded-For", "boss@example.test me@example.test"), ("Received", EDGE)], Generic, HOST), None);
    for value in ["boss@example.test, other@example.test", "boss@example.test other@example.test", "\"a b\"@example.test", "boss@exam\u{202e}ple.test"] {
        assert_eq!(delivered(&[("Delivered-To", value), ("Received", EDGE)], Generic, HOST), None, "{value}");
    }
}

#[test]
fn delivery_ignores_evidence_from_an_older_parser() {
    // Records cached before this parser carry a trace it never checked.
    let old = json!({"deliveryTrace":{"receiver":HOST,"fields":[{"field":"delivered-to","value":FORGED}]}});
    assert_eq!(delivery(&old, Generic, HOST), None);
}

#[test]
fn names_that_look_like_another_address_are_not_shown() {
    let real = "attacker@evil.example.test";
    for name in [
        "ceo@company.example.test",
        "CEO <ceo@company.example.test>",
        "ceo\u{200b}@company.example.test",
        "ceo\u{ff20}company.example.test",
        "ceo\u{fe6b}company.example.test",
        "\u{202e}ceo@company.example.test",
    ] {
        let p = person(name, real);
        assert_eq!(p.name, "", "{name:?} must fall back to the real address");
        assert_eq!(p.address, crate::bidi::safe_address(real));
    }
    // A name that only repeats the address adds nothing, whatever its case.
    assert_eq!(person("Ann@X.Test", "ann@x.test").name, "");
    assert_eq!(person(" ann@x.test ", "ANN@x.test").name, "");
    // An ordinary name is isolated so it cannot reorder the address beside it.
    assert_eq!(person("Ann", "ann@x.test").name, crate::bidi::safe_identity("Ann"));
    assert_eq!(person("\u{202e}Ann", "ann@x.test").name, crate::bidi::safe_identity("Ann"));
}

fn mail(subject: &str, from: &str, at: &str) -> Value {
    json!({"folder":"Inbox","subject":subject,"isRead":true,"categories":[],
        "from":{"emailAddress":{"name":"Sam","address":from}},
        "toRecipients":[{"emailAddress":{"name":"Me","address":"me@example.test"}}],
        "body":{"content":subject},"receivedDateTime":at,"internetMessageId":format!("<{subject}@example.test>")})
}

fn two_accounts() -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    for (id, email) in [("a", "me@example.test"), ("b", "other@example.test")] {
        store
            .save_config(id, &json!({"id":id,"email":email,"provider":"imap","imapHost":"mx.example.test",
                "folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]}))
            .unwrap();
    }
    (tmp, store)
}

#[test]
fn card_stays_inside_the_account_it_was_opened_from() {
    let (_tmp, store) = two_accounts();
    let addr = "sam@example.test";
    store.ingest("a", "one", mail("Lunch", addr, "2026-12-01T10:00:00Z"), &[]).unwrap();
    let mut secret = mail("Payroll", addr, "2026-12-05T10:00:00Z");
    secret["attachments"] = json!([{"id":"f","name":"salaries.pdf","contentBytes":"YWJj"}]);
    // The other account's newest mail from this sender passed authentication.
    secret["authHeaders"] = json!([{"kind":"auth","value":"mx.example.test; dmarc=pass header.from=example.test","aboveBoundary":true}]);
    secret["policyEvidenceVersion"] = json!(crate::pictures::POLICY_EVIDENCE_VERSION);
    store.ingest("b", "two", secret, &[]).unwrap();
    let card = lookup(&store, "a", addr).unwrap();
    assert_eq!(card.count, 1, "the count must match a search of this account");
    let titles: Vec<_> = card.messages.iter().map(|m| val(m, "/title")).collect();
    assert_eq!(titles, ["Lunch"]);
    assert!(card.messages.iter().chain(&card.files).all(|v| v["account"] == "a"));
    assert!(card.files.is_empty(), "another account's attachment leaked: {:?}", card.files);
    assert!(card.last.starts_with("2026-12-01"));
    assert_eq!(card.auth, 0, "another account's pass must not vouch for this one");
    assert_eq!(card.account, "a");
}

#[test]
fn card_files_skip_messages_with_only_inline_pictures() {
    let (_tmp, store) = two_accounts();
    let addr = "sam@example.test";
    let mut real = mail("Report", addr, "2026-11-01T10:00:00Z");
    real["attachments"] = json!([{"id":"f","name":"report.pdf","contentBytes":"YWJj"}]);
    store.ingest("a", "real", real, &[]).unwrap();
    for n in 1..=6 {
        let mut logo = mail(&format!("Note {n}"), addr, &format!("2026-12-{n:02}T10:00:00Z"));
        logo["attachments"] = json!([{"id":"l","name":"logo.png","contentBytes":"YWJj","isInline":true,"contentId":"<logo>"}]);
        store.ingest("a", &format!("logo{n}"), logo, &[]).unwrap();
    }
    let card = lookup(&store, "a", addr).unwrap();
    let names: Vec<_> = card.files.iter().map(|f| val(f, "/name")).collect();
    assert_eq!(names, ["report.pdf"], "signature logos must not hide a real file");
    assert_eq!(card.count, 7);
}
