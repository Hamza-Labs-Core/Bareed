use super::*;
use std::ops::Range;
mod sieve;
#[derive(Clone)]
pub(in crate::workspace) struct Editor {
    account: String,
    before: Value,
    draft: Value,
    kind: String,
    caps: Value,
    bindings: Vec<Binding>,
    contacts: Vec<String>,
    remote: Option<Value>,
}
#[derive(Clone)]
enum Binding {
    Name,
    Graph(String, String),
    Token(Range<usize>, Token),
    Heading,
    Mode(bool, Vec<String>),
    Condition(usize),
    Option(sieve::options::OptionField),
    Add(Vec<(String, String)>),
    Target(Vec<usize>),
}
#[derive(Clone, Copy)]
enum Token {
    Number,
    Quoted,
    Raw,
    Advanced,
    Text,
}
fn friendly(key: &str) -> String {
    match key {
        "valid_notify_method" => "Valid notification method".into(),
        "notify_method_capability" => "Notification capability".into(),
        "valid_ext_list" => "Valid external list".into(),
        "currentdate" => "Current date".into(),
        "hasflag" => "Has flag".into(),
        "mailboxexists" => "Folder exists".into(),
        "spamtest" => "Spam score".into(),
        "virustest" => "Virus score".into(),
        "addheader" => "Add header".into(),
        "deleteheader" => "Remove header".into(),
        "ereject" => "Reject during delivery".into(),
        "set" => "Set variable".into(),
        "fileinto" | "moveToFolder" => "Move to folder".into(),
        "copyToFolder" => "Copy to folder".into(),
        "vacation" => "Auto-reply".into(),
        "addflag" => "Add flag".into(),
        "setflag" => "Set flags".into(),
        "removeflag" => "Remove flag".into(),
        "allof" => "All of".into(),
        "anyof" => "Any of".into(),
        "elsif" => "Otherwise if".into(),
        "fromAddresses" => "From".into(),
        "sentToAddresses" => "Sent to".into(),
        "stopProcessingRules" => "Stop processing rules".into(),
        _ => {
            let mut s = String::new();
            for c in key.chars() {
                if s.is_empty() {
                    s.extend(c.to_uppercase())
                } else if c.is_uppercase() {
                    s.push(' ');
                    s.extend(c.to_lowercase())
                } else {
                    s.push(c)
                }
            }
            s
        }
    }
}
fn rule_choice(ui: &Desktop, key: &str) -> String {
    match key {
        "fyi" => tr(ui, "For your information"),
        "julian" => tr(ui, "Modified Julian day"),
        "iso8601" => "ISO 8601".into(),
        "std11" => "RFC 822".into(),
        _ => tr(ui, &friendly(key)),
    }
}
fn pick_enum(ui: &Desktop, label: &str, options: Vec<String>, value: String) -> Field {
    if options.is_empty() || !options.contains(&value) {
        return pick(label, options, value);
    }
    let pairs: Vec<_> = options
        .into_iter()
        .map(|k| {
            let shown = rule_choice(ui, &k);
            (k, shown)
        })
        .collect();
    choose_mapped_value(label, &pairs, &value)
}
fn pick(label: &str, options: Vec<String>, value: String) -> Field {
    Field {
        choices: model(options.into_iter().map(Into::into).collect()),
        ..field(label, value)
    }
}
fn folders(a: &Account) -> Vec<(String, String)> {
    let mut counts = HashMap::new();
    a.folders
        .iter()
        .filter(|f| !f.3)
        .map(|f| {
            let i = counts.entry(&f.1).or_insert(0);
            *i += 1;
            (
                f.0.clone(),
                if *i == 1 {
                    f.1.clone()
                } else {
                    format!("{} ({i})", f.1)
                },
            )
        })
        .collect()
}
fn graph_text(k: &str, v: &Value, a: &Account) -> String {
    if k.ends_with("Folder") {
        return folders(a)
            .into_iter()
            .find(|(id, _)| id == v)
            .map(|(_, n)| n)
            .unwrap_or_default();
    }
    if k == "withinSizeRange" {
        return format!(
            "{}–{}",
            v["minimumSize"].as_u64().unwrap_or(0),
            v["maximumSize"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_default()
        );
    }
    if let Some(xs) = v.as_array() {
        return xs
            .iter()
            .map(|x| {
                x.as_str()
                    .or_else(|| x["emailAddress"]["address"].as_str())
                    .unwrap_or("")
            })
            .collect::<Vec<_>>()
            .join("; ");
    }
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
fn addresses(k: &str) -> bool {
    matches!(
        k,
        "fromAddresses" | "sentToAddresses" | "forwardTo" | "redirectTo" | "forwardAsAttachmentTo"
    )
}
fn graph_boolean(k: &str) -> bool {
    k.starts_with("is")
        || matches!(
            k,
            "hasAttachments"
                | "sentToMe"
                | "sentCcMe"
                | "sentOnlyToMe"
                | "sentToOrCcMe"
                | "notSentToMe"
                | "delete"
                | "permanentDelete"
                | "stopProcessingRules"
                | "markAsRead"
        )
}
fn graph_options(k: &str, a: &Account) -> Vec<String> {
    if k.ends_with("Folder") {
        return folders(a).into_iter().map(|(_, n)| n).collect();
    }
    let options: &[&str] = match k {
        "importance" | "markImportance" => &["low", "normal", "high"],
        "sensitivity" => &["normal", "personal", "private", "confidential"],
        "messageActionFlag" => &[
            "any",
            "call",
            "doNotForward",
            "followUp",
            "fyi",
            "forward",
            "noResponseNecessary",
            "read",
            "reply",
            "replyToAll",
            "review",
        ],
        _ if graph_boolean(k) => &["true", "false"],
        _ => &[],
    };
    options.iter().map(|s| s.to_string()).collect()
}
fn graph_value(k: &str, s: &str, a: &Account) -> Result<Value> {
    if graph_boolean(k) {
        return Ok(json!(s.parse::<bool>()?));
    }
    if k.ends_with("Folder") {
        return Ok(json!(
            folders(a)
                .into_iter()
                .find(|(_, n)| n == s)
                .ok_or("Choose a folder")?
                .0
        ));
    }
    if k == "withinSizeRange" {
        let (min, max) = s
            .split_once(['–', '-'])
            .ok_or("Enter minimum–maximum in KB")?;
        let mut range = json!({});
        if !min.is_empty() {
            range["minimumSize"] = json!(min.parse::<u32>()?)
        }
        if !max.is_empty() {
            range["maximumSize"] = json!(max.parse::<u32>()?)
        }
        if range["minimumSize"].as_u64() > range["maximumSize"].as_u64()
            && range["maximumSize"].is_number()
        {
            return Err("Check the size range".into());
        }
        return Ok(range);
    }
    if !graph_options(k, a).is_empty() {
        return Ok(json!(s));
    }
    let mut xs = vec![];
    for x in s.split(';').map(str::trim).filter(|x| !x.is_empty()) {
        if addresses(k) {
            if !x.contains('@') || x.contains(char::is_whitespace) {
                return Err("Check the email address".into());
            }
            xs.push(json!({"emailAddress":{"address":x}}))
        } else {
            xs.push(json!(x))
        }
    }
    Ok(Value::Array(xs))
}
pub(super) fn summary(r: &Value, a: &Account, ui: &Desktop) -> String {
    let mut lines = vec![];
    if a.provider == "outlook" {
        for group in ["conditions", "exceptions", "actions"] {
            for (k, v) in r[group].as_object().into_iter().flatten() {
                if v.is_null() || v == false || v.as_array().is_some_and(Vec::is_empty) {
                    continue;
                }
                let value = if graph_fields(group == "actions").contains(&k.as_str()) {
                    let text = graph_text(k, v, a);
                    if !k.ends_with("Folder") && graph_options(k, a).contains(&text) {
                        rule_choice(ui, &text)
                    } else {
                        text
                    }
                } else {
                    v.to_string()
                };
                lines.push(format!(
                    "{} · {}  {}",
                    tr(ui, &friendly(group)),
                    tr(ui, &friendly(k)),
                    value
                ))
            }
        }
    } else if let Ok(ast) = Script::parse(source(r)) {
        for n in &ast.nodes {
            if n.key != "require" {
                lines.push(format!(
                    "{}{}  {}",
                    "  ".repeat(n.depth),
                    if n.advanced {
                        tr(ui, "Advanced")
                    } else {
                        tr(ui, &friendly(&n.key))
                    },
                    ast.args(n).join(" ")
                ))
            }
        }
    }
    lines.join("\n")
}
fn source(r: &Value) -> &str {
    r["script"]
        .as_str()
        .or_else(|| r["Sieve"].as_str())
        .unwrap_or("")
}
impl Editor {
    fn can_check(&self) -> bool {
        self.caps["proton"] == true || self.caps["checkScript"] == true
    }
    fn push(&mut self, fields: &mut Vec<Field>, f: Field, b: Binding) {
        fields.push(f);
        self.bindings.push(b)
    }
    fn graph(&mut self, fields: &mut Vec<Field>, a: &Account, ui: &Desktop) {
        let mut add = vec![];
        for group in ["conditions", "exceptions", "actions"] {
            for &k in graph_fields(group == "actions") {
                let v = &self.draft[group][k];
                let mut title = format!("{} · {}", tr(ui, &friendly(group)), tr(ui, &friendly(k)));
                if k == "withinSizeRange" {
                    title.push_str(&format!(" ({})", tr(ui, "KB")))
                }
                if v.is_null() || v == false || v.as_array().is_some_and(Vec::is_empty) {
                    add.push((group.to_string(), k.to_string()));
                    continue;
                }
                let value = graph_text(k, v, a);
                let mut f = if k.ends_with("Folder") {
                    pick(&title, graph_options(k, a), value)
                } else {
                    pick_enum(ui, &title, graph_options(k, a), value)
                };
                if addresses(k) {
                    f.suggestions = model(self.contacts.iter().map(|x| x.as_str().into()).collect())
                }
                if matches!(k, "categories" | "assignCategories") {
                    f.suggestions = model(
                        a.categories
                            .iter()
                            .map(|c| c.name.as_str().into())
                            .collect(),
                    )
                }
                f.removable = true;
                self.push(fields, f, Binding::Graph(group.into(), k.into()))
            }
        }
        let options = add
            .iter()
            .map(|(g, k)| format!("{} · {}", tr(ui, &friendly(g)), tr(ui, &friendly(k))))
            .collect::<Vec<_>>();
        if let Some(first) = options.first().cloned() {
            self.push(
                fields,
                pick(
                    &tr(ui, "Add condition, exception or action"),
                    options,
                    first,
                ),
                Binding::Add(add),
            )
        }
    }
    fn clear_conflicts(&self, fields: &mut [Field], index: usize, ui: Option<&Desktop>) {
        use slint::Model;
        let Some(Binding::Option(opt)) = self.bindings.get(index) else {
            return;
        };
        if fields[index].value == opt.clear_value() {
            return;
        }
        for (j, (binding, field)) in self.bindings.iter().zip(fields).enumerate() {
            if let Binding::Option(other) = binding {
                if j != index && opt.conflicts(other) && field.value != other.clear_value() {
                    field.value = other.clear_value().into();
                    if let Some(ui) = ui {
                        ui.get_fields().set_row_data(j, field.clone())
                    }
                }
            }
        }
    }
    fn convert_unit(&self, fields: &mut [Field], i: usize) -> Result<Option<usize>> {
        let Binding::Option(opt) = &self.bindings[i] else {
            return Ok(None);
        };
        let Some(old) = &opt.interval_unit else {
            return Ok(None);
        };
        if fields[i].value == old.as_str() {
            return Ok(None);
        }
        let j = self
            .bindings
            .iter()
            .enumerate()
            .skip(i + 1)
            .take_while(|(j, _)| !fields[*j].heading)
            .find_map(|(j, b)| matches!(b, Binding::Token(_, Token::Number)).then_some(j))
            .ok_or("Invalid number")?;
        let amount = number(fields[j].value.as_str()).ok_or("Invalid number")?;
        let days = fields[i]
            .choices
            .iter()
            .next()
            .is_some_and(|v| v == fields[i].value);
        let converted = if days {
            if amount % 86400 != 0 {
                return Err("Interval must be a whole number of days".into());
            }
            amount / 86400
        } else {
            amount
                .checked_mul(86400)
                .filter(|v| *v <= u32::MAX as u64)
                .ok_or("Interval is too large")?
        };
        fields[j].value = converted.to_string().into();
        Ok(Some(j))
    }
    fn collect(&mut self, fields: &[Field], a: &Account, action: &str) -> Result<()> {
        let mut edits = vec![];
        let src = source(&self.draft);
        let parsed_src = if a.provider != "outlook" {
            Some(Script::parse(src)?)
        } else {
            None
        };
        let required = parsed_src
            .as_ref()
            .map(Script::required)
            .unwrap_or_default();
        let variables = required
            .iter()
            .any(|r| r.eq_ignore_ascii_case("variables"));
        let encoded_char = required
            .iter()
            .any(|r| r.eq_ignore_ascii_case("encoded-character"));
        let helper = if variables {
            parsed_src.as_ref().and_then(sieve::helper).map(|(_, s)| s)
        } else {
            None
        };
        let dollar = helper.clone().unwrap_or_else(|| sieve::literal_name(src));
        let mut needs_dollar = false;
        let mut literal = |s: &str, expression: bool, switched_to_literal: bool| {
            if variables && !expression {
                let plain = if switched_to_literal {
                    sieve::shown(s, helper.as_deref())
                } else {
                    s.to_owned()
                };
                let (out, escaped) = sieve::literal(&plain, &dollar, encoded_char);
                if escaped {
                    needs_dollar = true;
                }
                out
            } else {
                s.to_owned()
            }
        };
        let mut controls = fields.to_vec();
        for (i, (b, f)) in self.bindings.iter().zip(fields).enumerate() {
            if let Binding::Option(opt) = b {
                self.convert_unit(&mut controls, i)?;
                if f.value != opt.initial.as_str() {
                    self.clear_conflicts(&mut controls, i, None)
                }
            }
        }
        let fields = controls.as_slice();
        let mut add = None;
        let mut target = 0;
        let mut removed_end = 0;
        let mut remove_condition = None;
        for (i, (b, f)) in self.bindings.iter().zip(fields).enumerate() {
            let (expression, initial_expression, mode_changed) =
                if let Some(Binding::Mode(initial, _)) = self.bindings.get(i + 1) {
                    let mode = &fields[i + 1];
                    let selected = mode.choices.iter().nth(1).is_some_and(|v| v == mode.value);
                    (selected, *initial, selected != *initial)
                } else {
                    (false, false, false)
                };
            let switched_to_literal = mode_changed && initial_expression && !expression;
            let canonical;
            let s = if f.choice_keys.iter().next().is_some() {
                canonical = canonical_field_value(f);
                canonical.as_str()
            } else {
                f.value.as_str()
            };
            let remove = action == format!("Remove {i}");
            match b {
                Binding::Name => {
                    let key = match a.provider.as_str() {
                        "outlook" => "displayName",
                        "proton-native" => "Name",
                        _ => "id",
                    };
                    self.draft[key] = json!(s.trim())
                }
                Binding::Graph(g, k) => {
                    let old = &self.draft[g][k];
                    if remove {
                        if self.before[g][k].is_null() {
                            self.draft[g].as_object_mut().unwrap().remove(k);
                        } else {
                            self.draft[g][k] = if graph_boolean(k) {
                                json!(false)
                            } else if old.is_array() {
                                json!([])
                            } else {
                                Value::Null
                            }
                        }
                    } else if s != graph_text(k, old, a) {
                        self.draft[g][k] = graph_value(k, s, a)?
                    }
                }
                Binding::Condition(index) if remove => remove_condition = Some(*index),
                Binding::Option(opt) if opt.span.start >= removed_end => {
                    if let Some(text) = opt.change(f, mode_changed)? {
                        edits.push((opt.span.clone(), literal(&text, expression, switched_to_literal)))
                    }
                }
                Binding::Token(span, kind) => {
                    if span.start < removed_end || f.heading && !remove {
                        continue;
                    }
                    let original = &source(&self.draft)[span.clone()];
                    if remove {
                        removed_end = span.end;
                        edits.push((span.clone(), String::new()));
                        continue;
                    }
                    let expected = if initial_expression {
                        decode(original)
                    } else {
                        sieve::shown(&decode(original), helper.as_deref())
                    };
                    if matches!(kind, Token::Advanced | Token::Raw) && s == original
                        || !matches!(kind, Token::Advanced | Token::Raw)
                            && !mode_changed
                            && s == expected
                    {
                        continue;
                    }
                    let new = match kind {
                        Token::Number => {
                            number(s).ok_or("Invalid number")?;
                            s.to_string()
                        }
                        Token::Quoted => quote(&literal(s, expression, switched_to_literal)),
                        Token::Text => text_literal(&literal(s, expression, switched_to_literal)),
                        _ => s.to_string(),
                    };
                    edits.push((span.clone(), new))
                }
                Binding::Target(ids) => {
                    target = f
                        .choices
                        .iter()
                        .position(|x| x == s)
                        .and_then(|i| ids.get(i).copied())
                        .unwrap_or(0)
                }
                Binding::Add(opts) if action == "Add" => {
                    add = f
                        .choices
                        .iter()
                        .position(|x| x == s)
                        .and_then(|i| opts.get(i).cloned())
                }
                _ => {}
            }
        }
        if a.provider == "outlook" {
            if let Some((g, k)) = add {
                let options = graph_options(&k, a);
                let value = options.first().map_or_else(
                    || {
                        if k == "withinSizeRange" {
                            "0–".into()
                        } else {
                            String::new()
                        }
                    },
                    Clone::clone,
                );
                self.draft[&g][&k] = if value.is_empty() {
                    json!([""])
                } else {
                    graph_value(&k, &value, a)?
                }
            }
        } else {
            let src = source(&self.draft);
            let mut s = src.to_owned();
            edits.sort_by_key(|(span, _)| (span.start, span.end));
            for (span, text) in edits.iter().rev() {
                s.replace_range(span.clone(), text)
            }
            if let Some(index) = remove_condition {
                s = sieve::remove_test(&s, sieve::remap(src, &s, &edits, index)?)?;
            } else if let Some((_, key)) = add {
                let target = sieve::remap(src, &s, &edits, target)?;
                s = sieve::insert(&s, target, &key, &val(&self.caps, "/sieve"))?;
            } else if let Some((dir, index)) = action
                .split_once(' ')
                .filter(|(d, _)| matches!(*d, "Up" | "Down"))
            {
                let index = sieve::remap(src, &s, &edits, index.parse()?)?;
                s = sieve::reorder(&s, index, dir == "Up")?;
            }
            if needs_dollar && helper.is_none() {
                sieve::define_dollar(&mut s, &dollar)?
            }
            if s != src {
                s = sieve::requirements(s, &val(&self.caps, "/sieve"))?
            }
            self.draft[if a.provider == "proton-native" {
                "Sieve"
            } else {
                "script"
            }] = json!(s)
        }
        Ok(())
    }
}
// Use UTF-8 boundaries for the smallest contiguous changed range within a slice.
fn single_hunk<'a>(
    base: &str,
    next: &'a str,
    base_offset: usize,
) -> Option<(Range<usize>, &'a str)> {
    if base == next {
        return None;
    }
    let start = base
        .chars()
        .zip(next.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    let tail = base[start..]
        .chars()
        .rev()
        .zip(next[start..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    Some((
        base_offset + start..base_offset + base.len() - tail,
        &next[start..next.len() - tail],
    ))
}
fn line_ranges(s: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut pos = 0;
    for line in s.split_inclusive('\n') {
        out.push(pos..pos + line.len());
        pos += line.len();
    }
    out
}
// Compute multiple minimal non-overlapping UTF-8 byte replacement hunks.
fn differences<'a>(base: &str, next: &'a str) -> Vec<(Range<usize>, &'a str)> {
    if base == next {
        return Vec::new();
    }
    let bl = line_ranges(base);
    let nl = line_ranges(next);
    if bl.is_empty() || nl.is_empty() {
        return single_hunk(base, next, 0).into_iter().collect();
    }
    let mut p = 0;
    while p < bl.len() && p < nl.len() && base[bl[p].clone()] == next[nl[p].clone()] {
        p += 1;
    }
    let mut s = 0;
    while p + s < bl.len()
        && p + s < nl.len()
        && base[bl[bl.len() - 1 - s].clone()] == next[nl[nl.len() - 1 - s].clone()]
    {
        s += 1;
    }
    let bm = &bl[p..bl.len() - s];
    let nm = &nl[p..nl.len() - s];
    let b_start = bm
        .first()
        .map(|r| r.start)
        .unwrap_or_else(|| bl.get(p).map_or(base.len(), |r| r.start));
    let b_end = bm.last().map_or(b_start, |r| r.end);
    let n_start = nm
        .first()
        .map(|r| r.start)
        .unwrap_or_else(|| nl.get(p).map_or(next.len(), |r| r.start));
    let n_end = nm.last().map_or(n_start, |r| r.end);
    if bm.is_empty() || nm.is_empty() || bm.len().saturating_mul(nm.len()) > 250_000 {
        return single_hunk(&base[b_start..b_end], &next[n_start..n_end], b_start)
            .into_iter()
            .collect();
    }
    let rows = bm.len() + 1;
    let cols = nm.len() + 1;
    let mut dp = vec![0u32; rows * cols];
    for i in (0..bm.len()).rev() {
        for j in (0..nm.len()).rev() {
            dp[i * cols + j] = if base[bm[i].clone()] == next[nm[j].clone()] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }
    let mut hunks = Vec::new();
    let (mut i, mut j) = (0, 0);
    let mut gap_b = b_start;
    let mut gap_n = n_start;
    while i < bm.len() && j < nm.len() {
        if base[bm[i].clone()] == next[nm[j].clone()] {
            if let Some(h) = single_hunk(&base[gap_b..bm[i].start], &next[gap_n..nm[j].start], gap_b)
            {
                hunks.push(h);
            }
            gap_b = bm[i].end;
            gap_n = nm[j].end;
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    if let Some(h) = single_hunk(&base[gap_b..b_end], &next[gap_n..n_end], gap_b) {
        hunks.push(h);
    }
    hunks
}
fn merge_scripts(base: &str, mine: &str, server: &str) -> Result<String> {
    let local = differences(base, mine);
    let remote = differences(base, server);
    let conflict =
        || Err("The same part changed on the server. Review both versions before saving.".into());
    let mut out = String::with_capacity(server.len().max(mine.len()));
    let mut pos = 0usize;
    let (mut li, mut ri) = (0usize, 0usize);
    while li < local.len() || ri < remote.len() {
        match (local.get(li), remote.get(ri)) {
            (Some((ls, lt)), Some((rs, rt))) => {
                if ls == rs {
                    if lt == rt {
                        out.push_str(&base[pos..ls.start]);
                        out.push_str(lt);
                        pos = ls.end;
                    } else if ls.is_empty() {
                        // Two insertions at the same offset: keep both.
                        out.push_str(&base[pos..ls.start]);
                        out.push_str(rt);
                        out.push_str(lt);
                        pos = ls.end;
                    } else {
                        return conflict();
                    }
                    li += 1;
                    ri += 1;
                } else if ls.end <= rs.start && !(ls.start == rs.start && ls.is_empty()) {
                    out.push_str(&base[pos..ls.start]);
                    out.push_str(lt);
                    pos = ls.end;
                    li += 1;
                } else if rs.end <= ls.start && !(rs.start == ls.start && rs.is_empty()) {
                    out.push_str(&base[pos..rs.start]);
                    out.push_str(rt);
                    pos = rs.end;
                    ri += 1;
                } else if ls.is_empty() && ls.start == rs.start {
                    out.push_str(&base[pos..ls.start]);
                    out.push_str(lt);
                    pos = ls.start;
                    li += 1;
                } else if rs.is_empty() && rs.start == ls.start {
                    out.push_str(&base[pos..rs.start]);
                    out.push_str(rt);
                    pos = rs.start;
                    ri += 1;
                } else {
                    return conflict();
                }
            }
            (Some((ls, lt)), None) => {
                out.push_str(&base[pos..ls.start]);
                out.push_str(lt);
                pos = ls.end;
                li += 1;
            }
            (None, Some((rs, rt))) => {
                out.push_str(&base[pos..rs.start]);
                out.push_str(rt);
                pos = rs.end;
                ri += 1;
            }
            (None, None) => break,
        }
    }
    out.push_str(&base[pos..]);
    Script::parse(&out)?;
    Ok(out)
}
fn reapply(old: &Value, mine: &Value, fresh: &Value) -> Result<Value> {
    let mut merged = fresh.clone();
    for (key, value) in mine.as_object().ok_or("Invalid rule")? {
        if value == &old[key] || value == &fresh[key] {
            continue;
        }
        if matches!(key.as_str(), "conditions" | "actions" | "exceptions") {
            if !merged[key].is_object() {
                merged[key] = json!({})
            }
            for (name, field) in value.as_object().ok_or("Invalid rule field")? {
                if *field != old[key][name] {
                    if fresh[key][name] != old[key][name] && fresh[key][name] != *field {
                        return Err(
                            "The same part changed on the server. Review both versions before saving."
                                .into(),
                        );
                    }
                    merged[key][name] = field.clone()
                }
            }
        } else if matches!(key.as_str(), "script" | "Sieve") && old[key] != fresh[key] {
            let base = old[key].as_str().ok_or("Missing script")?;
            let mine_src = value.as_str().ok_or("Missing script")?;
            let server = fresh[key].as_str().ok_or("Missing script")?;
            merged[key] = json!(merge_scripts(base, mine_src, server)?);
        } else if old[key] != fresh[key] {
            return Err(
                "The same part changed on the server. Review both versions before saving.".into(),
            );
        } else {
            merged[key] = value.clone()
        }
    }
    Ok(merged)
}
impl Workspace {
    pub(crate) fn rule_edited(&mut self, index: i32, ui: &Desktop) -> Option<u64> {
        let i = index as usize;
        self.server
            .editor
            .as_ref()?
            .clear_conflicts(&mut self.fields, i, Some(ui));
        let mut edit_error: Option<String> = None;
        if let Some(e) = self.server.editor.as_mut().filter(|e| i < e.bindings.len()) {
            use slint::Model;
            // Even an initially empty option or number field must keep the Slint
            // model synchronized so subsequent programmatic edits trigger resync.
            if matches!(&e.bindings[i], Binding::Option(opt) if opt.string_field())
                || matches!(&e.bindings[i], Binding::Token(_, Token::Number))
            {
                ui.get_fields().set_row_data(i, self.fields[i].clone());
            }
            // Entering a new interval number adopts the currently selected unit
            // (for example after switching 3600 s to Days and typing 2).
            if matches!(&e.bindings[i], Binding::Token(_, Token::Number)) {
                if let Some(u) = (0..i)
                    .rev()
                    .take_while(|&k| !self.fields[k].heading)
                    .find(|&k| {
                        matches!(
                            &e.bindings[k],
                            Binding::Option(opt) if opt.interval_unit.is_some()
                        )
                    })
                {
                    if let Binding::Option(opt) = &mut e.bindings[u] {
                        opt.interval_unit = Some(self.fields[u].value.to_string());
                    }
                }
            }
            // Switching a field (such as fileinto/mailboxexists Folder) to
            // "Uses variables" clears its ComboBox choices so expressions can be typed.
            if let Binding::Mode(_, saved_choices) = &e.bindings[i] {
                if i > 0 {
                    let uses_vars = self.fields[i]
                        .choices
                        .iter()
                        .nth(1)
                        .is_some_and(|v| v == self.fields[i].value);
                    if uses_vars {
                        if self.fields[i - 1].choices.row_count() > 0 {
                            self.fields[i - 1].choices = Default::default();
                            ui.get_fields().set_row_data(i - 1, self.fields[i - 1].clone());
                        }
                    } else if !saved_choices.is_empty()
                        && self.fields[i - 1].choices.row_count() == 0
                        && !self.fields[i - 1].value.contains("${")
                    {
                        let mut restored = saved_choices.clone();
                        let current = self.fields[i - 1].value.to_string();
                        if !restored.contains(&current) {
                            restored.push(current);
                        }
                        self.fields[i - 1].choices =
                            model(restored.into_iter().map(Into::into).collect());
                        ui.get_fields().set_row_data(i - 1, self.fields[i - 1].clone());
                    }
                }
            }
            match e.convert_unit(&mut self.fields, i) {
                Ok(Some(j)) => {
                    ui.get_fields().set_row_data(j, self.fields[j].clone());
                    if let Binding::Option(opt) = &mut e.bindings[i] {
                        opt.interval_unit = Some(self.fields[i].value.to_string())
                    }
                }
                Ok(None) => {}
                Err(err) => edit_error = Some(tr(ui, &err.to_string())),
            }
        }
        self.server.revision += 1;
        ui.set_rule_error_index(index);
        ui.set_rule_error(edit_error.unwrap_or_default().into());
        Some(self.server.revision)
    }
    pub(crate) fn rule_check(&self, revision: u64, ui: &Desktop) -> Option<Value> {
        if self.server.revision != revision {
            return None;
        }
        let mut e = self.server.editor.clone()?;
        let a = self.accounts.iter().find(|a| a.id == e.account)?;
        if let Err(err) = e.collect(&self.fields, a, "Check") {
            ui.set_rule_error(tr(ui, &err.to_string()).into());
            return None;
        }
        if !e.can_check() {
            return None;
        }
        Some(
            json!({"op":"rule-check","account":e.account,"revision":revision,
            "change":{"kind":"check","patch":e.draft}}),
        )
    }
    pub(crate) fn rule_checked(
        &self,
        revision: Option<u64>,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) {
        if revision != Some(self.server.revision) || self.server.editor.is_none() || ui.get_busy() {
            return;
        }
        let error = result.err().unwrap_or_default();
        if let Some(line) = error
            .split("line ")
            .nth(1)
            .and_then(|v| v.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|s| s.parse::<usize>().ok())
        {
            let e = self.server.editor.as_ref().unwrap();
            let script = source(&e.draft);
            if let Some(i) = e.bindings.iter().position(|b| {
                let at = match b {
                    Binding::Token(span, _) => span.start,
                    Binding::Option(opt) => opt.span.start,
                    _ => return false,
                };
                script[..at].bytes().filter(|b| *b == b'\n').count() + 1 == line
            }) {
                ui.set_rule_error_index(i as i32)
            }
        }
        ui.set_rule_error(error.into());
    }
    pub(in crate::workspace::server) fn edit_server(
        &mut self,
        id: &str,
        action: &str,
        mut before: Value,
        seed: Value,
        ui: &Desktop,
    ) -> Result<()> {
        let data = &self
            .server
            .cache
            .get(id)
            .ok_or("Open Server rules first")?
            .1;
        let rules = data["rules"]
            .as_array()
            .ok_or("Server rules not supported")?;
        let a = self
            .accounts
            .iter()
            .find(|a| a.id == id)
            .ok_or("Account missing")?;
        if a.provider == "proton-native"
            && matches!(action, "Edit" | "Duplicate")
            && !before["Sieve"].is_string()
        {
            return Err(tr(ui, "Proton did not return this filter's Sieve source.").into());
        }
        let mut draft = before.clone();
        let create = matches!(action, "New" | "Duplicate");
        if create {
            if action == "New" {
                draft = match a.provider.as_str() {
                    "outlook" => {
                        json!({"displayName":"","conditions":if seed.is_object(){seed}else{json!({"subjectContains":[""]})},"actions":{"markAsRead":true}})
                    }
                    "proton-native" => json!({"Name":"","Sieve":sieve::initial(&seed)}),
                    _ => json!({"id":"","script":sieve::initial(&seed)}),
                }
            } else {
                let key = match a.provider.as_str() {
                    "outlook" => "displayName",
                    "proton-native" => "Name",
                    _ => "id",
                };
                draft[key] = json!(format!("{} ({})", label(&before), tr(ui, "Copy")));
            }
            if a.provider == "outlook" {
                draft.as_object_mut().unwrap().retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "displayName" | "actions" | "conditions" | "exceptions"
                    )
                });
                draft["sequence"] = json!(
                    rules
                        .iter()
                        .filter_map(|r| r["sequence"].as_u64())
                        .max()
                        .unwrap_or(0)
                        .checked_add(1)
                        .ok_or("Invalid position")?
                );
                draft["isEnabled"] = json!(action == "New");
            }
            before = Value::Null;
        }
        let e = Editor {
            account: id.into(),
            remote: None,
            draft,
            before,
            kind: if create {
                "create"
            } else if action == "Delete" {
                "delete"
            } else {
                "update"
            }
            .into(),
            caps: data["capabilities"].clone(),
            bindings: vec![],
            contacts: data["contacts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
        };
        self.show_server_editor(e, ui)
    }
    pub(super) fn show_rule_conflict(&mut self, account: &str, data: &Value, ui: &Desktop) -> bool {
        let Some(mut preview) = self
            .server
            .editor
            .clone()
            .filter(|e| e.account == account && matches!(e.kind.as_str(), "update" | "create"))
        else {
            return false;
        };
        let Some(a) = self.accounts.iter().find(|a| a.id == account).cloned() else {
            return false;
        };
        let _ = preview.collect(&self.fields, &a, "Check");
        let e = self.server.editor.as_mut().unwrap();
        if e.kind == "create" {
            let msg = tr(
                ui,
                "A rule with this name already exists. Choose another name.",
            );
            ui.set_rule_conflict(msg.clone().into());
            ui.set_rule_conflict_mine("".into());
            ui.set_rule_conflict_server("".into());
            ui.set_rule_error_index(0);
            ui.set_status(msg.into());
            return true;
        }
        let fresh = data["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| rid(r) == rid(&e.before))
            .cloned()
            .unwrap_or(Value::Null);
        let mut changes = Vec::new();
        for key in [
            "displayName",
            "Name",
            "isEnabled",
            "Status",
            "enabled",
            "sequence",
            "Priority",
            "conditions",
            "exceptions",
            "actions",
            "script",
            "Sieve",
        ] {
            let old = &e.before[key];
            let new = &fresh[key];
            if old == new {
                continue;
            }
            if matches!(key, "script" | "Sieve") {
                let a_src = old.as_str().unwrap_or_default();
                let b_src = new.as_str().unwrap_or_default();
                for (span, replacement) in differences(a_src, b_src) {
                    let left = a_src[..span.start].rfind('\n').map_or(0, |i| i + 1);
                    let right = a_src[span.end..]
                        .find('\n')
                        .map_or(a_src.len(), |i| i + span.end);
                    changes.push(format!(
                        "- {}\n+ {}{}{}",
                        &a_src[left..right],
                        &a_src[left..span.start],
                        replacement,
                        &a_src[span.end..right]
                    ));
                }
            } else {
                let name = match key {
                    "displayName" | "Name" => "Rule name",
                    "isEnabled" | "Status" | "enabled" => "Enabled",
                    "sequence" | "Priority" => "Position",
                    _ => &friendly(key),
                };
                changes.push(format!("{}  {} \u{2192} {}", tr(ui, name), old, new));
            }
        }
        let draft_text = if a.provider == "outlook" {
            summary(&preview.draft, &a, ui)
        } else {
            source(&preview.draft).to_owned()
        };
        let server_text = if fresh.is_null() {
            String::new()
        } else if a.provider == "outlook" {
            summary(&fresh, &a, ui)
        } else {
            source(&fresh).to_owned()
        };
        let overlap = !fresh.is_null()
            && !locked(&fresh)
            && reapply(&e.before, &preview.draft, &fresh).is_err();
        let msg = if fresh.is_null() {
            tr(ui, "The rule was deleted on the server.")
        } else if overlap {
            format!(
                "{}\n{}\n{}",
                tr(
                    ui,
                    "The same part changed on the server. Review both versions before saving."
                ),
                tr(ui, "Server changes"),
                crate::bidi::strip_bidi_controls(&changes.join("\n"))
            )
        } else {
            format!(
                "{}\n{}",
                tr(ui, "Server changes"),
                crate::bidi::strip_bidi_controls(&changes.join("\n"))
            )
        };
        if fresh.is_null() || locked(&fresh) {
            ui.set_form_actions(strings(&["Cancel"]));
            ui.set_rule_conflict_mine(draft_text.into());
            ui.set_rule_conflict_server("".into());
        } else if overlap {
            ui.set_form_actions(strings(&["Cancel", "Load server version"]));
            ui.set_rule_conflict_mine(draft_text.into());
            ui.set_rule_conflict_server(server_text.into());
        } else {
            ui.set_form_actions(strings(&[
                "Cancel",
                "Load server version",
                "Reapply my changes",
            ]));
            ui.set_rule_conflict_mine("".into());
            ui.set_rule_conflict_server("".into());
        }
        e.remote = Some(fresh);
        ui.set_rule_conflict(msg.clone().into());
        ui.set_status(msg.into());
        true
    }
    fn show_server_editor(&mut self, mut e: Editor, ui: &Desktop) -> Result<()> {
        let a = self
            .accounts
            .iter()
            .find(|a| a.id == e.account)
            .ok_or("Account missing")?;
        e.bindings.clear();
        let mut fields = vec![];
        if e.kind == "delete" {
            self.dialog(
                ui,
                &format!("{} {}", tr(ui, "Delete server rule?"), label(&e.before)),
                fields,
                None,
                &["Cancel", "Delete"],
            )
        } else {
            if e.kind == "create" || matches!(a.provider.as_str(), "outlook" | "proton-native") {
                e.push(
                    &mut fields,
                    field(&tr(ui, "Rule name"), label(&e.draft)),
                    Binding::Name,
                )
            }
            if a.provider == "outlook" {
                e.graph(&mut fields, a, ui)
            } else {
                e.sieve(&mut fields, a, ui)?
            }
            let buttons: &[&str] = if e.can_check() {
                &["Cancel", "Add", "Test rule", "Check", "Save"]
            } else {
                &["Cancel", "Add", "Test rule", "Save"]
            };
            self.dialog(
                ui,
                &tr(
                    ui,
                    if e.kind == "create" {
                        "New server rule"
                    } else {
                        "Edit server rule"
                    },
                ),
                fields,
                None,
                buttons,
            )
        }
        ui.set_rule_conflict("".into());
        ui.set_rule_conflict_mine("".into());
        ui.set_rule_conflict_server("".into());
        ui.set_rule_error("".into());
        ui.set_rule_error_index(-1);
        self.server.editor = Some(e);
        Ok(())
    }
    pub(in crate::workspace) fn submit_server(
        &mut self,
        action: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        let mut e = self.server.editor.clone().ok_or("Editor closed")?;
        let a = self
            .accounts
            .iter()
            .find(|a| a.id == e.account)
            .ok_or("Account missing")?;
        if e.kind != "delete" {
            e.collect(&self.fields, a, action)?;
            if let Some(fresh) = e.remote.take() {
                if fresh.is_null() || locked(&fresh) {
                    return Err(tr(ui, "Changed elsewhere, reloaded").into());
                }
                if action == "Load server version" {
                    let draft_copy = if a.provider == "outlook" {
                        summary(&e.draft, a, ui)
                    } else {
                        source(&e.draft).to_owned()
                    };
                    e.before = fresh.clone();
                    e.draft = fresh;
                    self.show_server_editor(e, ui)?;
                    let note = tr(
                        ui,
                        "Loaded server version. Your previous draft is shown below to copy.",
                    );
                    ui.set_rule_conflict(note.clone().into());
                    ui.set_rule_conflict_mine(draft_copy.clone().into());
                    ui.set_rule_conflict_server("".into());
                    ui.set_status(format!("{note}\n{draft_copy}").into());
                    return Ok(None);
                }
                if action != "Reapply my changes" {
                    return Err(tr(ui, "Changed elsewhere, reloaded").into());
                }
                match reapply(&e.before, &e.draft, &fresh) {
                    Ok(merged) => {
                        e.draft = merged;
                        e.before = fresh;
                        self.show_server_editor(e, ui)?;
                        return Ok(None);
                    }
                    Err(err) => {
                        let draft_copy = if a.provider == "outlook" {
                            summary(&e.draft, a, ui)
                        } else {
                            source(&e.draft).to_owned()
                        };
                        let server_copy = if a.provider == "outlook" {
                            summary(&fresh, a, ui)
                        } else {
                            source(&fresh).to_owned()
                        };
                        ui.set_form_actions(strings(&["Cancel", "Load server version"]));
                        ui.set_rule_conflict_mine(draft_copy.into());
                        ui.set_rule_conflict_server(server_copy.into());
                        return Err(tr(ui, &err.to_string()).into());
                    }
                }
            }
            if action == "Add"
                || action.starts_with("Remove ")
                || action.starts_with("Up ")
                || action.starts_with("Down ")
            {
                self.show_server_editor(e, ui)?;
                return Ok(None);
            }
            if action == "Test rule" {
                return Ok(Some(
                    json!({"op":"rule-preview","account":e.account,"body":e.draft}),
                ));
            }
            if action == "Check" && e.can_check() {
                return Ok(Some(job(
                    &e.account,
                    json!({"kind":"check","patch":e.draft}),
                )));
            }
            if action != "Save" {
                return Ok(None);
            }
            if label(&e.draft).trim().is_empty() {
                return Err(tr(ui, "Enter a rule name").into());
            }
            if a.provider == "outlook" {
                if !e.draft["actions"].as_object().is_some_and(|o| {
                    o.values().any(|v| {
                        !v.is_null() && v != false && !v.as_array().is_some_and(Vec::is_empty)
                    })
                }) {
                    return Err(tr(ui, "Choose an action").into());
                }
                for group in ["conditions", "exceptions", "actions"] {
                    for (k, v) in e.draft[group].as_object().into_iter().flatten() {
                        if v == &json!([""]) || v == "" {
                            return Err(format!(
                                "{} · {}",
                                tr(ui, "Enter a value"),
                                tr(ui, &friendly(k))
                            )
                            .into());
                        }
                    }
                }
            }
        } else if action != "Delete" {
            return Ok(None);
        }
        let mut patch = e.draft;
        if e.kind == "update" {
            patch
                .as_object_mut()
                .ok_or("Invalid rule")?
                .retain(|k, v| *v != e.before[k] || matches!(k.as_str(), "script" | "Sieve"));
            for group in ["actions", "conditions", "exceptions"] {
                if let Some(o) = patch.get_mut(group).and_then(Value::as_object_mut) {
                    o.retain(|k, v| *v != e.before[group][k])
                }
            }
        }
        Ok(Some(job(
            &e.account,
            json!({"kind":e.kind,"before":e.before,"patch":patch}),
        )))
    }
}

#[cfg(test)]
mod r4_editor {
    use super::*;
    #[test]
    fn r4_reapply_both_append_keeps_server_rule() {
        let old = json!({"script":"keep;"});
        let mine = json!({"script":"keep;\r\nstop;"});
        let fresh = json!({"script":"keep;\r\ndiscard;"});
        let m = reapply(&old, &mine, &fresh).unwrap();
        let s = m["script"].as_str().unwrap();
        assert!(s.contains("discard") && s.contains("stop"), "merged: {s:?}");
    }
    #[test]
    fn round4_repro_reapply_multi_hunk_top_and_bottom() {
        let old = json!({"script":"if header :is \"Subject\" \"old\" {\r\n  keep;\r\n}"});
        let mine = json!({"script":"require \"fileinto\";\r\nif header :is \"Subject\" \"old\" {\r\n  keep;\r\n}\r\nfileinto \"Archive\";"});
        let fresh = json!({"script":"if header :is \"Subject\" \"remote\" {\r\n  keep;\r\n}"});
        let m = reapply(&old, &mine, &fresh).expect("non-overlapping top+bottom vs middle should merge");
        let s = m["script"].as_str().unwrap();
        assert!(s.contains("require \"fileinto\"") && s.contains("\"remote\"") && s.contains("fileinto \"Archive\""), "merged: {s:?}");
    }
    #[test]
    fn round4_repro_reapply_equal_span_conflict_and_identical_ok() {
        let old = json!({"script":"if header :is \"Subject\" \"old\" { keep; }"});
        let mine = json!({"script":"if header :is \"Subject\" \"mine\" { keep; }"});
        let theirs = json!({"script":"if header :is \"Subject\" \"theirs\" { keep; }"});
        assert!(reapply(&old, &mine, &theirs).is_err(), "equal differing span must conflict");
        let same = reapply(&old, &mine, &mine).unwrap();
        assert_eq!(same["script"], mine["script"]);
    }
}
