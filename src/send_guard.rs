//! Pre-send recipient resolution ("Check names") and risky-send guards for Bareed
//! (`docs/stories/P0-77-check-names-and-risky-reply-warnings.md`, issue #77).
//!
//! Pure, side-effect-free logic shared by the docked/popped-out compose pane and
//! legacy compose modal. Logging obeys `docs/design/local-security.md`: only counts
//! and boolean flags are emitted — never addresses, domains, subjects, or body text.

use crate::avatar;
use crate::i18n;
use crate::pictures::is_shared_mailbox_domain;
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};

/// Default threshold at or above which Bareed warns about a large recipient list.
pub const LARGE_RECIPIENT_THRESHOLD: usize = 10;

/// One candidate returned by local people/sender autocomplete for a typed token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameCandidate {
    pub display_name: String,
    pub email: String,
}

/// Resolution outcome for one raw recipient token during Check Names (`Ctrl+K`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenResolution {
    /// Already a valid `user@domain` address.
    ValidAddress(String),
    /// Resolved unambiguously to a single contact/correspondent.
    Resolved(NameCandidate),
    /// Multiple candidates matched; user must pick one.
    Ambiguous {
        token: String,
        candidates: Vec<NameCandidate>,
    },
    /// No valid address and zero matching candidates.
    Unresolved(String),
}

/// Aggregate result of running Check Names across a recipient field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckNamesResult {
    pub items: Vec<TokenResolution>,
}

impl CheckNamesResult {
    pub fn resolved_count(&self) -> usize {
        self.items
            .iter()
            .filter(|r| matches!(r, TokenResolution::Resolved(_)))
            .count()
    }

    pub fn ambiguous_count(&self) -> usize {
        self.items
            .iter()
            .filter(|r| matches!(r, TokenResolution::Ambiguous { .. }))
            .count()
    }

    pub fn unresolved_count(&self) -> usize {
        self.items
            .iter()
            .filter(|r| matches!(r, TokenResolution::Unresolved(_)))
            .count()
    }
}

/// Resolves raw comma/semicolon-separated recipient tokens using `lookup`
/// (backed by `Store::autocomplete_people` in production).
pub fn check_names<F>(raw: &str, mut lookup: F) -> CheckNamesResult
where
    F: FnMut(&str) -> Vec<NameCandidate>,
{
    let mut items = Vec::new();
    for part in raw.split([',', ';']) {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if looks_like_valid_recipient(token) {
            items.push(TokenResolution::ValidAddress(token.to_owned()));
            continue;
        }
        let mut candidates = lookup(token);
        // Deduplicate by normalized email while preserving order.
        let mut seen = BTreeSet::new();
        candidates.retain(|c| {
            let norm = avatar::normalize_email(&c.email);
            !norm.is_empty() && seen.insert(norm)
        });
        match candidates.len() {
            0 => items.push(TokenResolution::Unresolved(token.to_owned())),
            1 => items.push(TokenResolution::Resolved(candidates.remove(0))),
            _ => {
                // If exactly one candidate's display name or email matches the token
                // case-insensitively, prefer that exact match.
                let needle = token.to_lowercase();
                let exact: Vec<usize> = candidates
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| {
                        c.display_name.trim().to_lowercase() == needle
                            || c.email.trim().to_lowercase() == needle
                    })
                    .map(|(i, _)| i)
                    .collect();
                if exact.len() == 1 {
                    items.push(TokenResolution::Resolved(candidates.remove(exact[0])));
                } else {
                    items.push(TokenResolution::Ambiguous {
                        token: token.to_owned(),
                        candidates,
                    });
                }
            }
        }
    }
    let result = CheckNamesResult { items };
    tracing::info!(
        event = "check_names.run",
        resolved_count = result.resolved_count(),
        ambiguous_count = result.ambiguous_count(),
        unresolved_count = result.unresolved_count(),
    );
    result
}

/// Lightweight check for whether a single recipient token already contains a valid
/// `local@domain.tld` email address (bare or inside `Display Name <local@domain.tld>`).
pub fn looks_like_valid_recipient(token: &str) -> bool {
    let addr = extract_email(token);
    let Some((local, domain)) = addr.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !local.contains(char::is_whitespace)
        && !domain.contains(char::is_whitespace)
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn extract_email(token: &str) -> &str {
    let trimmed = token.trim();
    if let Some(start) = trimmed.rfind('<') {
        if let Some(end) = trimmed[start + 1..].find('>') {
            return trimmed[start + 1..start + 1 + end].trim();
        }
    }
    trimmed
}

fn domain_of(addr: &str) -> Option<String> {
    let email = extract_email(addr);
    let (_, dom) = email.split_once('@')?;
    let dom = dom.trim().trim_end_matches('.').to_ascii_lowercase();
    if dom.is_empty() || !dom.contains('.') {
        None
    } else {
        Some(dom)
    }
}

/// Snapshot of a compose session evaluated right before sending or scheduling.
#[derive(Clone, Debug, Default)]
pub struct SendGuardInput {
    pub sender_email: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    /// Newly written body text (excluding quoted original message where possible).
    pub body: String,
    pub attachment_count: usize,
    pub inline_picture_count: usize,
    pub is_reply_all: bool,
}

/// Individual pre-send risk warning surfaced in the inline compose warning panel.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SendWarning {
    ExternalRecipients { count: usize, domains: Vec<String> },
    ReplyAll { recipient_count: usize },
    MissingAttachment,
    LargeRecipientList { recipient_count: usize },
}

/// Complete pre-send guard evaluation with a deterministic fingerprint so clicking
/// "Send anyway" approves only the exact recipient/attachment/warning state shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SendGuardReport {
    pub warnings: Vec<SendWarning>,
    pub fingerprint: u64,
}

impl SendGuardReport {
    pub fn is_empty(&self) -> bool {
        self.warnings.is_empty()
    }

    /// Formats all warnings into localized bullet lines for the inline compose banner.
    pub fn formatted_lines(&self) -> Vec<String> {
        self.warnings.iter().map(format_warning).collect()
    }
}

pub fn format_warning(w: &SendWarning) -> String {
    match w {
        SendWarning::ExternalRecipients { count, domains } => {
            let shown: Vec<&str> = domains.iter().take(3).map(String::as_str).collect();
            let domain_list = if domains.len() > 3 {
                format!("{}, …", shown.join(", "))
            } else {
                shown.join(", ")
            };
            i18n::tr_str("Sending to {0} external recipient(s) ({1})")
                .replace("{0}", &count.to_string())
                .replace("{1}", &domain_list)
        }
        SendWarning::ReplyAll { recipient_count } => {
            i18n::tr_str("Replying to all ({0} recipients)")
                .replace("{0}", &recipient_count.to_string())
        }
        SendWarning::MissingAttachment => {
            i18n::tr("You mentioned an attachment, but no file is attached.").to_owned()
        }
        SendWarning::LargeRecipientList { recipient_count } => {
            i18n::tr_str("Sending to {0} recipients").replace("{0}", &recipient_count.to_string())
        }
    }
}

/// Evaluates all pre-send risk checks at once.
pub fn evaluate_send_warnings(input: &SendGuardInput) -> SendGuardReport {
    let mut warnings = Vec::new();

    // Collect deduplicated normalized recipient emails across To, Cc, and Bcc.
    let mut all_emails: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in input
        .to
        .iter()
        .chain(input.cc.iter())
        .chain(input.bcc.iter())
    {
        let email = avatar::normalize_email(extract_email(raw));
        if !email.is_empty() && seen.insert(email.clone()) {
            all_emails.push(email);
        }
    }
    let total_recipients = all_emails.len();

    // 1. External recipients (only for org/custom domains, never nagging personal webmail).
    let mut has_external = false;
    if let Some(sender_dom) = domain_of(&input.sender_email) {
        if !is_shared_mailbox_domain(&sender_dom) {
            let mut ext_count = 0usize;
            let mut ext_domains = BTreeSet::new();
            for email in &all_emails {
                if let Some(dom) = domain_of(email) {
                    if dom != sender_dom {
                        ext_count += 1;
                        ext_domains.insert(dom);
                    }
                }
            }
            if ext_count > 0 {
                has_external = true;
                warnings.push(SendWarning::ExternalRecipients {
                    count: ext_count,
                    domains: ext_domains.into_iter().collect(),
                });
            }
        }
    }

    // 2. Reply-All to multiple recipients.
    let mut has_reply_all = false;
    if input.is_reply_all && total_recipients >= 2 {
        has_reply_all = true;
        warnings.push(SendWarning::ReplyAll {
            recipient_count: total_recipients,
        });
    }

    // 3. Missing attachment (EN & AR keywords in subject or non-quoted body).
    let mut has_missing_attachment = false;
    if input.attachment_count == 0
        && input.inline_picture_count == 0
        && mentions_attachment(&input.subject, &input.body)
    {
        has_missing_attachment = true;
        warnings.push(SendWarning::MissingAttachment);
    }

    // 4. Large recipient list.
    let mut has_large_list = false;
    if total_recipients >= LARGE_RECIPIENT_THRESHOLD {
        has_large_list = true;
        warnings.push(SendWarning::LargeRecipientList {
            recipient_count: total_recipients,
        });
    }

    let fingerprint = compute_fingerprint(
        &all_emails,
        input.attachment_count,
        input.inline_picture_count,
        &warnings,
    );
    if !warnings.is_empty() {
        tracing::info!(
            event = "send_guard.warned",
            warning_count = warnings.len(),
            external = has_external,
            reply_all = has_reply_all,
            missing_attachment = has_missing_attachment,
            large_list = has_large_list,
        );
    }

    SendGuardReport {
        warnings,
        fingerprint,
    }
}

fn compute_fingerprint(
    all_emails: &[String],
    attachment_count: usize,
    inline_picture_count: usize,
    warnings: &[SendWarning],
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut sorted: Vec<&str> = all_emails.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.hash(&mut hasher);
    attachment_count.hash(&mut hasher);
    inline_picture_count.hash(&mut hasher);
    warnings.hash(&mut hasher);
    hasher.finish()
}

/// Detects English or Arabic attachment mentions in the subject or newly written
/// body text, ignoring quoted reply lines (`> ...`, `On ... wrote:`, `-----Original Message-----`)
/// and URLs (`http://`, `https://`).
pub fn mentions_attachment(subject: &str, body: &str) -> bool {
    if text_mentions_attachment(subject) {
        return true;
    }
    let fresh = strip_quoted_reply(body);
    text_mentions_attachment(&fresh)
}

fn strip_quoted_reply(body: &str) -> String {
    let mut out = String::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('>') {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("-----original message-----")
            || lower.starts_with("________")
            || (lower.starts_with("on ") && lower.ends_with(" wrote:"))
            || (trimmed.starts_with("في ") && trimmed.ends_with(" كتب:"))
        {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn text_mentions_attachment(text: &str) -> bool {
    const EN_WORDS: &[&str] = &[
        "attached",
        "attachment",
        "attachments",
        "attaching",
        "enclosed",
        "enclosing",
    ];
    const EN_PHRASES: &[&str] = &["please find attach", "see attach"];
    const AR_WORDS: &[&str] = &[
        "مرفق",
        "المرفق",
        "مرفقات",
        "المرفقات",
        "مرفقة",
        "مرفقه",
        "أرفقت",
        "ارفقت",
        "بالمرفق",
        "بالمرفقات",
        "مرفقاً",
        "مرفقا",
    ];

    let lower = text.to_lowercase();
    for phrase in EN_PHRASES {
        if lower.contains(phrase) {
            return true;
        }
    }

    for raw_token in lower.split_whitespace() {
        if raw_token.starts_with("http://")
            || raw_token.starts_with("https://")
            || raw_token.starts_with("mailto:")
        {
            continue;
        }
        let word = raw_token.trim_matches(|c: char| !c.is_alphanumeric());
        if EN_WORDS.contains(&word) || AR_WORDS.contains(&word) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_names_resolves_exact_ambiguous_and_unresolved() {
        let res = check_names("sara; alex; unknown; direct@example.com", |q| match q {
            "sara" => vec![NameCandidate {
                display_name: "Sara Ali".into(),
                email: "sara@acme.com".into(),
            }],
            "alex" => vec![
                NameCandidate {
                    display_name: "Alex One".into(),
                    email: "alex1@acme.com".into(),
                },
                NameCandidate {
                    display_name: "Alex Two".into(),
                    email: "alex2@acme.com".into(),
                },
            ],
            _ => Vec::new(),
        });
        assert_eq!(res.resolved_count(), 1);
        assert_eq!(res.ambiguous_count(), 1);
        assert_eq!(res.unresolved_count(), 1);
        assert!(matches!(
            &res.items[3],
            TokenResolution::ValidAddress(a) if a == "direct@example.com"
        ));
    }

    #[test]
    fn external_warning_triggers_for_org_sender_not_personal_webmail() {
        let org = evaluate_send_warnings(&SendGuardInput {
            sender_email: "me@acme.com".into(),
            to: vec!["partner@other.org".into()],
            ..Default::default()
        });
        assert!(org.warnings.iter().any(|w| matches!(
            w,
            SendWarning::ExternalRecipients { count: 1, domains } if domains == &["other.org"]
        )));

        let personal = evaluate_send_warnings(&SendGuardInput {
            sender_email: "me@gmail.com".into(),
            to: vec!["friend@yahoo.com".into()],
            ..Default::default()
        });
        assert!(
            personal.is_empty(),
            "personal webmail senders should not get external-domain nags"
        );
    }

    #[test]
    fn missing_attachment_detects_en_and_ar_and_ignores_quotes_and_urls() {
        assert!(mentions_attachment("", "Please see attached report."));
        assert!(mentions_attachment("", "تجدون المرفق مع هذه الرسالة."));
        assert!(mentions_attachment("Attached invoice", "Thanks"));
        assert!(
            !mentions_attachment("", "Thanks!\n> Please see attached file."),
            "quoted reply lines must not trigger missing-attachment warning"
        );
        assert!(
            !mentions_attachment("", "Check https://example.com/attached-docs"),
            "URLs must not trigger missing-attachment warning"
        );
        let with_file = evaluate_send_warnings(&SendGuardInput {
            sender_email: "me@gmail.com".into(),
            to: vec!["you@gmail.com".into()],
            body: "See attached.".into(),
            attachment_count: 1,
            ..Default::default()
        });
        assert!(with_file.is_empty());
    }

    #[test]
    fn reply_all_large_list_and_fingerprint_change_on_edit() {
        let mut input = SendGuardInput {
            sender_email: "me@gmail.com".into(),
            to: (0..10).map(|i| format!("u{i}@gmail.com")).collect(),
            is_reply_all: true,
            ..Default::default()
        };
        let first = evaluate_send_warnings(&input);
        assert!(first.warnings.contains(&SendWarning::ReplyAll {
            recipient_count: 10
        }));
        assert!(first.warnings.contains(&SendWarning::LargeRecipientList {
            recipient_count: 10
        }));

        input.to.push("u10@gmail.com".into());
        let second = evaluate_send_warnings(&input);
        assert_ne!(
            first.fingerprint, second.fingerprint,
            "adding a recipient must invalidate prior Send-anyway approval"
        );
    }
}
