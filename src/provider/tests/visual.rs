use super::*;
use crate::server_rules::{available, graph_fields, prefill, preview, Script};
#[test]
fn sieve_corpus() {
    for source in [
        r#"# Fastmail
require ["fileinto","imap4flags"];
if anyof (address :is "from" "boss@example.org", header :contains "Subject" "urgent") { addflag "\\Flagged"; fileinto "Work"; stop; }"#,
        r#"require ["envelope", "fileinto", "mailbox", "copy"];
/* Dovecot */ if envelope :matches "to" "*+*@example.org" { fileinto :copy :create "Lists"; }"#,
        r#"require ["variables", "include", "imap4flags"];
set "label" "Work"; include :personal "shared"; if string :is "${label}" "Work" { setflag ["\\Seen","foo"]; }"#,
        r#"require ["vacation"];
vacation :days 5 :subject "Away" :from "me@example.org" :addresses ["one@x","two@x"] text:
Out of office
.
;"#,
        r#"require ["body", "regex", "date", "relational"];
if not exists "Subject" { discard; } elsif body :regex "sale.*" { if currentdate :is "weekday" "1" { keep; } else { stop; } } else { redirect "a@x"; }"#,
        r#"require ["spamtest","virustest","duplicate","editheader","enotify","reject"];
if anyof (duplicate, spamtest :is "9", virustest :is "5") { addheader "X-Test" "yes"; notify "mailto:a@x"; reject "No"; }"#,
    ] {
        let ast = Script::parse(source).unwrap();
        assert_eq!(ast.generate(), source);
        assert_eq!(Script::parse(&ast.generate()).unwrap(), ast);
        assert_eq!(ast.advanced(), 0, "{source}");
    }
}
#[test]
fn isolated_advanced() {
    let ast =
        Script::parse("if exists \"Subject\" { keep; x-future :foo \"bar\"; stop; }").unwrap();
    assert_eq!(ast.advanced(), 1);
    assert!(ast.nodes.len() >= 4);
}
#[test]
fn gated_actions() {
    assert!(!available("vacation", "fileinto"));
    assert!(available("vacation", "fileinto vacation"));
    assert!(available("discard", ""));
    assert!(!available("addflag", "fileinto"));
}
#[test]
fn graph_schema() {
    for (action,keys) in [(false,"bodyContains bodyOrSubjectContains categories fromAddresses hasAttachments headerContains importance isApprovalRequest isAutomaticForward isAutomaticReply isEncrypted isMeetingRequest isMeetingResponse isNonDeliveryReport isPermissionControlled isReadReceipt isSigned isVoicemail messageActionFlag notSentToMe recipientContains senderContains sensitivity sentCcMe sentOnlyToMe sentToAddresses sentToMe sentToOrCcMe subjectContains withinSizeRange"),(true,"assignCategories copyToFolder delete forwardAsAttachmentTo forwardTo markAsRead markImportance moveToFolder permanentDelete redirectTo stopProcessingRules")]{for key in keys.split_whitespace(){assert!(graph_fields(action).contains(&key),"{key}");}}
}
#[test]
fn from_message() {
    let p = prefill(
        &json!({"from":{"emailAddress":{"address":"me@x"}},"subject":"News","listIdValue":"list.example"}),
    );
    assert_eq!(p["fromAddresses"][0]["emailAddress"]["address"], "me@x");
    assert_eq!(p["subjectContains"][0], "News");
    assert_eq!(p["headerContains"][0], "list.example");
}
#[test]
fn local_match_preview() {
    let r =
        json!({"conditions":{"subjectContains":["news"]},"exceptions":{"senderContains":["spam"]}});
    let m = json!({"subject":"News today","from":{"emailAddress":{"address":"me@x"}}});
    assert_eq!(preview(&r, &m), Some(true));
    assert_eq!(
        preview(
            &r,
            &json!({"subject":"News","from":{"emailAddress":{"address":"spam@x"}}})
        ),
        Some(false)
    );
    assert_eq!(
        preview(
            &json!({"script":"if header :contains \"Subject\" \"news\" { keep; }"}),
            &m
        ),
        Some(true)
    );
    assert_eq!(
        preview(&json!({"script":"if x-new \"foo\" { keep; }"}), &m),
        None
    );
}

// Adapted from the public examples, using synthetic addresses.
// https://www.fastmail.help/hc/en-us/articles/360058753794-Sieve-examples
// https://doc.dovecot.org/main/howto/sieve.html
// https://proton.me/support/sieve-advanced-custom-filters
// Generated spam guard: https://www.reddit.com/r/ProtonMail/comments/1vjz2c4/
#[test]
fn completion_real_world_roundtrip() {
    for (name,script) in [
 ("Fastmail",r#"require ["fileinto","copy"];
# domain filing
if address :domain :is "From" "domain.com" { fileinto :copy "INBOX.Folder Name"; }"#),
 ("Pigeonhole",r#"require ["comparator-i;ascii-numeric","relational","fileinto"];
if allof (not header :matches "X-Spam-Score" "-*", /* score */ header :value "ge" :comparator "i;ascii-numeric" "X-Spam-Score" "10") { fileinto "spam"; stop; }"#),
 ("Proton",r#"require ["include","environment","variables","relational","comparator-i;ascii-numeric","fileinto","imap4flags"];
# Generated: skip spam
if allof (environment :matches "vnd.proton.spam-threshold" "*", spamtest :value "ge" :comparator "i;ascii-numeric" "${1}") { return; }
if address :all :comparator "i;unicode-casemap" :contains "From" "store" { addflag "\\Seen"; fileinto "Purchases"; }"#),
 ("Vacation","require [\"vacation\",\"vacation-seconds\"];\r\nvacation :seconds 7200 :subject \"Holiday\" :from \"u@example.org\" :addresses [\"a@x\",\"b@x\"] :mime :handle \"out\" text:\r\nContent-Type: text/plain\r\n\r\n..hello\r\n.\r\n;"),
 ("Nested",r#"require ["include","enotify","variables","mailbox","duplicate","editheader","foreverypart"];
global "result"; include :optional :once :personal "common";
if duplicate :header "message-id" :seconds 90 :last { discard; }
elsif mailboxexists "Shop" { if valid_notify_method "mailto:x@y" { notify :importance "1" :message "New" "mailto:x@y"; } else { keep; } }
else { deleteheader :last :index 1 "X-Old"; stop; }"#)
 ] {
 let ast=Script::parse(script).unwrap(); assert_eq!(ast.generate(),script,"{name}");
 assert_eq!(ast,Script::parse(&ast.generate()).unwrap());
 assert_eq!(ast.advanced(),0,"{name}: recognized nodes should be visual");
 }
}
#[test]
fn completion_local_tests() {
    let m = json!({"from":{"emailAddress":{"name":"Ada","address":"ada@example.org"}},"toRecipients":[{"emailAddress":{"address":"u@test.org"}}],"subject":"News 123","size":5100,"isRead":true,"flag":{"flagStatus":"flagged"},"internetMessageHeaders":[{"name":"X-Score","value":"14"},{"name":"Date","value":"Wed, 09 Dec 2026 09:00:00 +0000"},{"name":"Return-Path","value":"<bounce@mailer.test>"}],"receivedDateTime":"2026-12-09T09:00:00Z","body":{"content":"ready soon"}});
    let cases = [
        (r#"address :domain :is ["From","To"] "example.org""#, true),
        (r#"address :localpart :matches "To" "u*""#, true),
        (r#"envelope :domain :is "from" "mailer.test""#, true),
        (r#"header :matches "subject" "news ???""#, true),
        (r#"header :regex "subject" "^News [0-9]+$""#, true),
        (
            r#"header :comparator "i;octet" :is "subject" "NEWS 123""#,
            false,
        ),
        (
            r#"header :value "ge" :comparator "i;ascii-numeric" "x-score" "10""#,
            true,
        ),
        (r#"exists ["Subject","X-Score"]"#, true),
        (r#"exists "Unknown""#, false),
        (r#"hasflag :is "\\Seen""#, true),
        (r#"hasflag :is "\\Flagged""#, true),
        (r#"date :is "Date" "weekday" "3""#, true),
        (r#"date :zone "+0300" :is "Date" "hour" "12""#, true),
        (r#"string :contains "Apple" "app""#, true),
        (r#"body :matches "*soon""#, true),
        (
            r#"allof (size :over 4K, anyof (not exists "Cc", false))"#,
            true,
        ),
    ];
    let failures = cases
        .iter()
        .filter(|(test, expected)| {
            preview(&json!({"script":format!("if {test} {{ stop; }}")}), &m) != Some(*expected)
        })
        .collect::<Vec<_>>();
    assert!(failures.is_empty(), "{failures:?}");
}
#[test]
fn completion_nested_variables() {
    let m = json!({"subject":"work"});
    for (script, want) in [
        (
            r#"set "tag" "work"; if string :is "${tag}" "home" { keep; }"#,
            false,
        ),
        (
            r#"if true { if header :is "subject" "home" { stop; } }"#,
            false,
        ),
        (
            r#"if header :matches "Subject" "w*" { if string :is "${1}" "ork" { keep; } }"#,
            true,
        ),
    ] {
        assert_eq!(
            preview(&json!({"script":script}), &m),
            Some(want),
            "{script}"
        );
    }
}

#[test]
fn completion_graph_preview() {
    use crate::server_rules::outcome;
    let mail = json!({"ruleMailbox":"user@example.org","toRecipients":[{"emailAddress":{"address":"USER@example.org"}}],"subject":"hello","ruleHeaders":[["Auto-Submitted","auto-replied"],["X-Project","apollo"]]});
    for condition in [
        json!({"sentOnlyToMe":true}),
        json!({"sentToMe":true}),
        json!({"sentToOrCcMe":true}),
        json!({"headerContains":["apollo"]}),
        json!({"isAutomaticReply":true}),
    ] {
        assert_eq!(
            outcome(&json!({"conditions":condition}), &mail),
            Ok(true),
            "{condition}"
        );
    }
    assert_eq!(
        outcome(&json!({"conditions":{"bodyContains":["hello"]}}), &mail),
        Err("body")
    );
    assert_eq!(
        outcome(
            &json!({"conditions":{"bodyOrSubjectContains":["hello"]}}),
            &mail
        ),
        Ok(true)
    );
}
