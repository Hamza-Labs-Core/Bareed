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
    Mode(bool),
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
        let variables = a.provider != "outlook"
            && Script::parse(src)?
                .required()
                .iter()
                .any(|r| r.eq_ignore_ascii_case("variables"));
        let helper = if variables {
            sieve::helper(&Script::parse(src)?).map(|(_, s)| s)
        } else {
            None
        };
        let dollar = helper.clone().unwrap_or_else(|| sieve::literal_name(src));
        let mut needs_dollar = false;
        let mut literal = |s: &str, expression: bool| {
            if variables && !expression && s.contains("${") {
                needs_dollar = true;
                sieve::literal(s, &dollar)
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
            let (expression, mode_changed) =
                if let Some(Binding::Mode(initial)) = self.bindings.get(i + 1) {
                    let mode = &fields[i + 1];
                    let selected = mode.choices.iter().nth(1).is_some_and(|v| v == mode.value);
                    (selected, selected != *initial)
                } else {
                    (false, false)
                };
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
                        edits.push((opt.span.clone(), literal(&text, expression)))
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
                    if matches!(kind, Token::Advanced | Token::Raw) && s == original
                        || !matches!(kind, Token::Advanced | Token::Raw)
                            && !mode_changed
                            && s == sieve::shown(&decode(original), helper.as_deref())
                    {
                        continue;
                    }
                    let new = match kind {
                        Token::Number => {
                            number(s).ok_or("Invalid number")?;
                            s.to_string()
                        }
                        Token::Quoted => quote(&literal(s, expression)),
                        Token::Text => text_literal(&literal(s, expression)),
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
// Use UTF-8 boundaries for the smallest contiguous changed range.
fn difference<'a>(base: &str, next: &'a str) -> (Range<usize>, &'a str) {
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
    (start..base.len() - tail, &next[start..next.len() - tail])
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
                    merged[key][name] = field.clone()
                }
            }
        } else if matches!(key.as_str(), "script" | "Sieve") && old[key] != fresh[key] {
            let base = old[key].as_str().ok_or("Missing script")?;
            let mut server = fresh[key].as_str().ok_or("Missing script")?.to_owned();
            let (mut local, replacement) =
                difference(base, value.as_str().ok_or("Missing script")?);
            let (remote, inserted) = difference(base, &server);
            if remote == local {
                local.end = local.start + inserted.len();
            } else if remote.end <= local.start {
                local = local.start - remote.len() + inserted.len()
                    ..local.end - remote.len() + inserted.len();
            } else if local.end > remote.start {
                return Err(
                    "The same part changed on the server. Review both versions before saving."
                        .into(),
                );
            }
            server.replace_range(local, replacement);
            Script::parse(&server)?;
            merged[key] = json!(server);
        } else {
            merged[key] = value.clone()
        }
    }
    Ok(merged)
}
impl Workspace {
    pub(crate) fn rule_edited(&mut self, index: i32, ui: &Desktop) -> Option<u64> {
        self.server
            .editor
            .as_ref()?
            .clear_conflicts(&mut self.fields, index as usize, Some(ui));
        let i = index as usize;
        if let Some(e) = self.server.editor.as_mut().filter(|e| i < e.bindings.len()) {
            use slint::Model;
            // Even an initially empty option must produce a change notification
            // when a mutually exclusive choice later clears its text.
            if matches!(&e.bindings[i], Binding::Option(opt) if opt.string_field()) {
                ui.get_fields().set_row_data(i, self.fields[i].clone());
            }
            if let Ok(Some(j)) = e.convert_unit(&mut self.fields, i) {
                ui.get_fields().set_row_data(j, self.fields[j].clone());
                if let Binding::Option(opt) = &mut e.bindings[i] {
                    opt.interval_unit = Some(self.fields[i].value.to_string())
                }
            }
        }
        self.server.revision += 1;
        ui.set_rule_error_index(index);
        ui.set_rule_error("".into());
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
        let Some(e) = self
            .server
            .editor
            .as_mut()
            .filter(|e| e.account == account && e.kind == "update")
        else {
            return false;
        };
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
                let a = old.as_str().unwrap_or_default();
                let b = new.as_str().unwrap_or_default();
                let (span, replacement) = difference(a, b);
                let left = a[..span.start].rfind('\n').map_or(0, |i| i + 1);
                let right = a[span.end..].find('\n').map_or(a.len(), |i| i + span.end);
                changes.push(format!(
                    "- {}\n+ {}{}{}",
                    &a[left..right],
                    &a[left..span.start],
                    replacement,
                    &a[span.end..right]
                ));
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
        let msg = if fresh.is_null() {
            tr(ui, "The rule was deleted on the server.")
        } else {
            format!(
                "{}\n{}",
                tr(ui, "Server changes"),
                crate::bidi::strip_bidi_controls(&changes.join("\n"))
            )
        };
        if fresh.is_null() || locked(&fresh) {
            ui.set_form_actions(strings(&["Cancel"]));
        } else {
            ui.set_form_actions(strings(&["Cancel", "Reapply my changes"]));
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
                if action != "Reapply my changes" || fresh.is_null() || locked(&fresh) {
                    return Err(tr(ui, "Changed elsewhere, reloaded").into());
                }
                e.draft =
                    reapply(&e.before, &e.draft, &fresh).map_err(|err| tr(ui, &err.to_string()))?;
                e.before = fresh;
                self.show_server_editor(e, ui)?;
                return Ok(None);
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
