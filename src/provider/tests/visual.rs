use super::*;
use crate::server_rules::{available, graph_fields, prefill, preview, Script};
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
        (r#"date :originalzone :is "Date" "weekday" "3""#, true),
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
            preview(
                &json!({"script":format!("require \"variables\"; {script}")}),
                &m
            ),
            Some(want),
            "{script}"
        );
    }
}

#[test]
fn completion_graph_preview() {
    use crate::server_rules::outcome;
    let mail = json!({"ruleMailbox":"user@example.org","internetMessageHeaders":[{"name":"X-Project","value":"apollo"},{"name":"Auto-Submitted","value":"auto-replied"}],"toRecipients":[{"emailAddress":{"address":"USER@example.org"}}],"subject":"hello","ruleHeaders":[["Auto-Submitted","auto-replied"],["X-Project","apollo"]]});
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

fn check_rule(test: &str, m: Value) -> std::result::Result<bool, &'static str> {
    crate::server_rules::outcome(&json!({"script":format!("if {test} {{ keep; }}")}), &m)
}
fn read_review(headers: &str) -> Value {
    mime::read(
        format!("{headers}\r\n\r\nmessage").as_bytes(),
        chrono::Utc::now().fixed_offset(),
    )
}
#[test]
fn review_encoded_header() {
    let encoded = "=?UTF-8?B?2KfZhNio2LHZitiv?=";
    for m in [
        read_review(&format!("Subject: {encoded}")),
        json!({"ruleHeaders":[["Subject",encoded]]}),
    ] {
        assert_eq!(
            check_rule(
                "header :contains \"Subject\" \"\u{627}\u{644}\u{628}\u{631}\u{64a}\u{62f}\"",
                m
            ),
            Ok(true)
        )
    }
}
#[test]
fn review_folded_header() {
    assert_eq!(
        check_rule(
            r#"header :is "X-Label" "a b""#,
            read_review("X-Label: a\r\n b")
        ),
        Ok(true)
    )
}
#[test]
fn review_header_budget() {
    let m = read_review(&format!(
        "Received: {}\r\nDKIM-Signature: {}\r\nARC-Seal: {}\r\nSubject: hello",
        "x".repeat(20000),
        "y".repeat(20000),
        "z".repeat(20000)
    ));
    assert!(
        m["ruleHeaders"].to_string().len() <= 32768,
        "unbounded rule headers"
    );
    assert_eq!(check_rule(r#"header :is "Subject" "hello""#, m), Ok(true));
}
#[test]
fn review_legacy_header() {
    assert_eq!(
        check_rule(
            r#"header :contains "X-Label" "work""#,
            json!({"subject":"a"})
        ),
        Err("server")
    );
}
#[test]
fn review_legacy_exists() {
    assert_eq!(
        check_rule(r#"exists "List-Id""#, json!({"subject":"a"})),
        Err("server")
    );
    assert_eq!(
        check_rule(r#"exists "List-Id""#, json!({"ruleHeaders":[]})),
        Ok(false)
    );
}
#[test]
fn review_literal_variable() {
    assert_eq!(
        check_rule(
            r#"header :is "Subject" "Cost ${x}""#,
            read_review("Subject: Cost ${x}")
        ),
        Ok(true)
    );
}
#[test]
fn review_empty_variable() {
    assert_eq!(
        check_rule(
            r#"header :contains "Subject" "${x}""#,
            read_review("Subject: unrelated")
        ),
        Ok(false)
    );
}
#[test]
fn review_dot() {
    assert_eq!(crate::server_rules::decode("text:\r\n..x\r\n.\r\n"), ".x");
}
#[test]
fn review_quoted_newline() {
    Script::parse("reject \"a\r\nb\";").unwrap();
}
#[test]
fn review_escape() {
    assert_eq!(crate::server_rules::decode(r#""\a""#), "a");
}

#[test]
fn neon_trailing() {
    assert_eq!(
        crate::server_rules::decode("text:\r\nx\r\n\r\n.\r\n"),
        "x\r\n"
    )
}
#[test]
fn neon_lone_quote() {
    assert_eq!(crate::server_rules::decode("\""), "\"")
}
#[test]
fn neon_number() {
    for n in ["10KK", "+100"] {
        assert_eq!(
            check_rule(&format!("size :over {n}"), json!({"size":20000})),
            Err("unsupported"),
            "{n}"
        )
    }
}
fn neon_eval(script: &str, m: Value) -> std::result::Result<bool, &'static str> {
    crate::server_rules::outcome(
        &json!({"script":format!("require \"variables\"; {script}")}),
        &m,
    )
}
#[test]
fn neon_invalid_variable() {
    assert_eq!(
        neon_eval(
            r#"if header :is "Subject" "${100 USD}" {keep;}"#,
            read_review("Subject: ${100 USD}")
        ),
        Ok(true)
    )
}
#[test]
fn neon_flag_variable() {
    assert_eq!(
        neon_eval(
            r#"set "tags" "\\Seen"; if hasflag "TaGs" "\\Seen" {keep;}"#,
            json!({})
        ),
        Ok(true)
    )
}
#[test]
fn neon_multi_flag() {
    assert_eq!(
        neon_eval(
            r#"if hasflag "\\Flagged \\Seen" {keep;}"#,
            json!({"isRead":true})
        ),
        Ok(true)
    )
}
#[test]
fn neon_greedy() {
    assert_eq!(
        neon_eval(
            r#"if string :matches "one-two-three" "*-*" { if string :is "${1}" "one-two" {keep;} }"#,
            json!({})
        ),
        Ok(true)
    )
}
#[test]
fn neon_julian() {
    assert_eq!(
        check_rule(
            r#"date :zone "+0000" :is "Date" "julian" "61383""#,
            read_review("Date: Wed, 09 Dec 2026 09:00:00 +0000")
        ),
        Ok(true)
    )
}
#[test]
fn neon_scores() {
    for k in ["spamtest", "virustest"] {
        assert_eq!(
            check_rule(&format!("{k} :is \"0\""), json!({})),
            Err("server")
        )
    }
}
#[test]
fn neon_percent() {
    assert_eq!(
        check_rule(
            r#"spamtest :percent :is "100""#,
            read_review("X-Spam-Score: 10")
        ),
        Err("unsupported")
    )
}
#[test]
fn neon_modifiers() {
    let errors=[("lowerfirst","FOO","fOO"),("upperfirst","foo","Foo"),("quotewildcard","*?",r#"\\*\\?"#),("quoteregex","a.b",r#"a\\.b"#)].into_iter().filter(|(tag,x,y)|{
        neon_eval(&format!(r#"set :{tag} "x" "{x}"; if string :comparator "i;octet" :is "${{x}}" "{y}" {{ keep; }}"#),json!({}))!=Ok(true)
    }).collect::<Vec<_>>();
    assert!(errors.is_empty(), "{errors:?}");
}
#[test]
fn neon_importance() {
    assert_eq!(
        crate::server_rules::outcome(
            &json!({"conditions":{"importance":"high"}}),
            &json!({"importance":"HIGH"})
        ),
        Ok(true)
    )
}
#[test]
fn neon_graph_absent() {
    let bad = graph_fields(false)
        .iter()
        .copied()
        .filter(|k| k.starts_with("is") || matches!(*k, "sensitivity" | "headerContains"))
        .filter(|k| {
            let v = match *k {
                "sensitivity" => json!("normal"),
                "headerContains" => json!(["Subject"]),
                _ => json!(true),
            };
            crate::server_rules::outcome(
                &json!({"conditions":{(*k):v}}),
                &json!({"subject":"test"}),
            ) != Err("server")
        })
        .collect::<Vec<_>>();
    assert!(bad.is_empty(), "{bad:?}")
}

#[test]
fn repro_partial() {
    let m = json!({"ruleHeaders":[["X-Tag","first"]],"ruleHeadersPartial":true});
    for t in [
        r#"header :is "X-Tag" "second""#,
        r#"header :count "eq" "X-Tag" "1""#,
    ] {
        assert_eq!(check_rule(t, m.clone()), Err("server"), "{t}")
    }
}
#[test]
fn repro_received() {
    assert_eq!(
        check_rule(
            r#"date :is "Received" "year" "2026""#,
            read_review("Received: Tue, 01 Dec 2026 12:34:56 +0000")
        ),
        Err("server")
    )
}
#[test]
fn repro_graph_missing() {
    for c in [
        json!({"hasAttachments":true}),
        json!({"messageActionFlag":"followUp"}),
    ] {
        assert_eq!(
            crate::server_rules::outcome(&json!({"conditions":c}), &json!({})),
            Err("server"),
            "{c}"
        );
    }
}
