use serde_json::Value;
use unicode_casefold::UnicodeCaseFold;
fn glob(pattern: &str, value: &str) -> bool {
    let p: Vec<_> = pattern.chars().collect();
    let v: Vec<_> = value.chars().collect();
    let (mut i, mut j, mut star, mut retry) = (0, 0, None, 0);
    while j < v.len() {
        if i < p.len() && p[i] == '*' {
            star = Some(i);
            i += 1;
            retry = j;
        } else if i < p.len() && (p[i] == '?' || p[i] == v[j]) {
            i += 1;
            j += 1;
        } else if let Some(s) = star {
            retry += 1;
            j = retry;
            i = s + 1;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}
fn matches(c: &Value, m: &Value) -> bool {
    let pattern: String = c["value"]
        .as_str()
        .unwrap_or("")
        .trim()
        .case_fold()
        .collect();
    let check = |s: &str| {
        let s: String = s.case_fold().collect();
        match c["op"].as_str() {
            Some("wildcard") => glob(&pattern, &s),
            Some("equals") => s == pattern,
            Some("starts with") => s.starts_with(&pattern),
            Some("ends with") => s.ends_with(&pattern),
            Some("contains") => s.contains(&pattern),
            _ => false,
        }
    };
    match c["field"].as_str() {
        Some("conversationId") => m["conversationId"].is_string() && m["conversationId"] == c["value"],
        Some("reference") => ["references", "inReplyTo"].iter().any(|key| {
            crate::store::message_ids(m[*key].as_str().unwrap_or("")).iter().any(|id| id == &pattern)
        }),
        Some("to" | "cc") => m[format!("{}Recipients", c["field"].as_str().unwrap())]
            .as_array()
            .into_iter()
            .flatten()
            .any(|x| {
                check(
                    x.pointer("/emailAddress/address")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
            }),
        Some("category") => m["categories"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|x| check(x.as_str().unwrap_or(""))),
        Some("attachments") => check(if m["hasAttachments"] == true {
            "yes"
        } else {
            "no"
        }),
        Some(k) => check(
            m.pointer(match k {
                "sender" => "/from/emailAddress/address",
                "body" => "/body/content",
                "subject" => "/subject",
                "importance" => "/importance",
                _ => return false,
            })
            .and_then(Value::as_str)
            .unwrap_or(""),
        ),
        None => false,
    }
}
pub fn actions(rules: &[Value], message: &Value) -> Vec<Value> {
    let mut out = vec![];
    for r in rules {
        // Sweep needs the whole folder after sync to determine the newest message.
        if r["enabled"] != true || r["sweep"].is_object() {
            continue;
        }
        let Some(c) = r["conditions"].as_array() else {
            continue;
        };
        if c.is_empty() {
            continue;
        }
        let pass = if r["mode"] == "any" {
            c.iter().any(|v| matches(v, message))
        } else {
            c.iter().all(|v| matches(v, message))
        };
        if pass
            && !r["exceptions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| matches(v, message))
        {
            out.extend(r["actions"].as_array().into_iter().flatten().cloned());
            if r["stop"] == true {
                break;
            }
        }
    }
    out
}
