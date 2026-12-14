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
