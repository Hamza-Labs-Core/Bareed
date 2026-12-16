use super::*;
/// RFC 5229 section 3.1. Backslashes are resolved before variable expansion.
pub(super) fn helper(ast: &Script) -> Option<(usize, String)> {
    let i = *ast.roots.iter().find(|i| ast.nodes[**i].key != "require")?;
    let n = &ast.nodes[i];
    let args = ast.args(n);
    if n.key != "set"
        || args.len() != 2
        || args[1] != "$"
        || !args[0]
            .strip_prefix("bareed_dollar")
            .is_some_and(|s| s.chars().all(|c| c == '_'))
    {
        return None;
    }
    Some((i, args[0].clone()))
}
pub(super) fn shown(value: &str, helper: Option<&str>) -> String {
    if let Some(name) = helper {
        value.replace(&format!("${{{name}}}{{"), "${")
    } else {
        value.into()
    }
}
pub(super) fn literal_name(src: &str) -> String {
    let lower = src.to_ascii_lowercase();
    let longest = lower
        .split("bareed_dollar")
        .skip(1)
        .map(|rest| rest.bytes().take_while(|&c| c == b'_').count() + 1)
        .max()
        .unwrap_or(0);
    format!("bareed_dollar{}", "_".repeat(longest))
}
pub(super) fn literal(value: &str, name: &str, encoded_char: bool) -> (String, bool) {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    let mut escaped = false;
    while let Some((left, right)) = rest.split_once("${") {
        out.push_str(left);
        if encoded_char {
            if let Some((inner, tail)) = right.split_once('}') {
                if crate::server_rules::is_encoded_character(inner) {
                    out.push_str("${");
                    out.push_str(inner);
                    out.push('}');
                    rest = tail;
                    continue;
                }
            }
        }
        out.push_str(&format!("${{{name}}}{{"));
        escaped = true;
        rest = right;
    }
    out.push_str(rest);
    (out, escaped)
}
pub(super) fn has_variable_ref(raw: &str, helper: Option<&str>, encoded_char: bool) -> bool {
    let stripped;
    let mut rest = if let Some(name) = helper {
        stripped = raw.replace(&format!("${{{name}}}{{"), "");
        stripped.as_str()
    } else {
        raw
    };
    while let Some((_, right)) = rest.split_once("${") {
        if encoded_char {
            if let Some((inner, tail)) = right.split_once('}') {
                if crate::server_rules::is_encoded_character(inner) {
                    rest = tail;
                    continue;
                }
            }
        }
        return true;
    }
    false
}
pub(super) fn define_dollar(s: &mut String, name: &str) -> Result<()> {
    let ast = Script::parse(s)?;
    let at = ast
        .roots
        .iter()
        .map(|i| &ast.nodes[*i])
        .find(|n| n.key != "require")
        .map_or(s.len(), |n| n.span.start);
    s.insert_str(at, &format!("set \"{name}\" \"$\";\r\n"));
    Ok(())
}
/// Locate a node after edits by source position. Refuse an ambiguous target.
pub(super) fn remap(
    before: &str,
    after: &str,
    edits: &[(Range<usize>, String)],
    index: usize,
) -> Result<usize> {
    if index == usize::MAX {
        return Ok(index);
    }
    let original = Script::parse(before)?;
    let node = original
        .nodes
        .get(index)
        .ok_or("Select a condition or action")?;
    let mut offset = node.span.start;
    for (span, text) in edits {
        if span.end <= node.span.start {
            offset = offset - span.len() + text.len()
        } else if span.start <= node.span.start {
            return Err("Select a condition or action".into());
        }
    }
    Script::parse(after)?
        .nodes
        .iter()
        .position(|n| n.span.start == offset && n.key == node.key && n.depth == node.depth)
        .ok_or_else(|| "Select a condition or action".into())
}
pub(super) mod options;
const HEADER_CHOICES: &[&str] = &[
    "Subject",
    "From",
    "To",
    "Cc",
    "Reply-To",
    "List-Id",
    "List-Unsubscribe",
    "X-Spam-Flag",
    "X-Spam-Status",
    "Return-Path",
    "Received",
    "Message-ID",
    "Delivered-To",
    "Sender",
];
pub(super) fn requirements(mut s: String, caps: &str) -> Result<String> {
    let ast = Script::parse(&s)?;
    let mut required = ast.required();
    for n in ast.nodes.iter().rev().filter(|n| {
        matches!(
            n.key.as_str(),
            "address" | "header" | "date" | "deleteheader"
        )
    }) {
        let has = |tag: &str| {
            n.args
                .iter()
                .any(|r| ast.source[r.clone()].eq_ignore_ascii_case(tag))
        };
        if has(":last") && !has(":index") {
            s.insert_str(n.span.start + n.key.len(), " :index 1")
        }
    }
    for n in &ast.nodes {
        if n.advanced {
            continue;
        }
        for span in &n.args {
            let tag = ast.source[span.clone()].to_ascii_lowercase();
            let need = match tag.as_str() {
                ":copy" | ":create" | ":regex" => extension(&tag),
                ":seconds" if n.key == "vacation" => "vacation-seconds",
                ":user" | ":detail" => "subaddress",
                ":index" | ":last" if matches!(n.key.as_str(), "header" | "address" | "date") => {
                    "index"
                }
                ":quoteregex" => "regex",
                ":list" => "extlists",
                ":percent" => "spamtestplus",
                _ => continue,
            };
            if available(need, caps) && !required.iter().any(|v| v.eq_ignore_ascii_case(need)) {
                s.insert_str(0, &format!("require {};\r\n", quote(need)));
                required.push(need.to_string())
            }
        }
        for pair in n.args.windows(2) {
            if ast.source[pair[0].clone()].eq_ignore_ascii_case(":comparator") {
                let need = format!("comparator-{}", decode(&ast.source[pair[1].clone()]));
                if available(&need, caps) && !required.iter().any(|v| v.eq_ignore_ascii_case(&need))
                {
                    s.insert_str(0, &format!("require {};\r\n", quote(&need)));
                    required.push(need)
                }
            }
        }
    }
    Ok(s)
}
fn siblings(ast: &Script, i: usize) -> &[usize] {
    let Some(p) = ast.nodes.iter().find(|n| n.children.contains(&i)) else {
        return &ast.roots;
    };
    match p.key.as_str() {
        "if" | "elsif" => &p.children[1..],
        "else" | "allof" | "anyof" => &p.children,
        _ => &[],
    }
}
fn is_helper(ast: &Script, i: usize) -> bool {
    helper(ast).is_some_and(|(id, _)| id == i)
}
fn movable(ast: &Script, i: usize) -> bool {
    let n = &ast.nodes[i];
    !matches!(n.key.as_str(), "require" | "if" | "elsif" | "else")
        && !n.advanced
        && !is_helper(ast, i)
}
pub(super) fn reorder(s: &str, i: usize, up: bool) -> Result<String> {
    let ast = Script::parse(s)?;
    let group = siblings(&ast, i);
    let Some(pos) = group.iter().position(|id| *id == i) else {
        return Ok(s.into());
    };
    let Some(j) = group.get(if up { pos.wrapping_sub(1) } else { pos + 1 }) else {
        return Ok(s.into());
    };
    let (a, b) = (&ast.nodes[i.min(*j)], &ast.nodes[i.max(*j)]);
    let mut out = s.to_owned();
    if movable(&ast, i) && movable(&ast, *j) {
        out.replace_range(b.span.clone(), &s[a.span.clone()]);
        out.replace_range(a.span.clone(), &s[b.span.clone()]);
    }
    Ok(out)
}
pub(super) fn initial(seed: &Value) -> String {
    let mut tests = vec![];
    for (path, test) in [
        (
            "/fromAddresses/0/emailAddress/address",
            "address :is \"From\"",
        ),
        ("/subjectContains/0", "header :contains \"Subject\""),
        ("/headerContains/0", "header :contains \"List-Id\""),
    ] {
        if let Some(s) = seed.pointer(path).and_then(Value::as_str) {
            tests.push(format!("{test} {}", quote(s)))
        }
    }
    if tests.is_empty() {
        tests.push("header :contains \"Subject\" \"\"".into())
    }
    let condition = if tests.len() == 1 {
        tests.remove(0)
    } else {
        format!("allof ({})", tests.join(", "))
    };
    format!("if {condition} {{\r\n  keep;\r\n}}")
}
fn template(k: &str) -> String {
    match k {
        "environment" => r#"environment :is "domain" """#.into(),
        "valid_notify_method" => r#"valid_notify_method "mailto:""#.into(),
        "notify_method_capability" => {
            r#"notify_method_capability :is "mailto:" "online" "yes""#.into()
        }
        "valid_ext_list" => r#"valid_ext_list "urn:addrbook:default""#.into(),
        "global" => r#"global "variable";"#.into(),
        "expire" => "expire \"day\" \"1\";".into(),
        "address" | "envelope" => format!("{k} :is \"From\" \"\""),
        "header" => "header :contains \"Subject\" \"\"".into(),
        "exists" => "exists \"Subject\"".into(),
        "size" => "size :over 1M".into(),
        "allof" | "anyof" => format!("{k} (exists \"Subject\", true)"),
        "not" => "not exists \"Subject\"".into(),
        "body" => "body :contains \"\"".into(),
        "string" => "string :is \"\" \"\"".into(),
        "date" => "date :is \"Date\" \"year\" \"2026\"".into(),
        "currentdate" => "currentdate :is \"weekday\" \"1\"".into(),
        "spamtest" | "virustest" => format!("{k} :is \"5\""),
        "mailboxexists" => "mailboxexists \"INBOX\"".into(),
        "hasflag" => r#"hasflag "\\Seen""#.into(),
        "if" | "elsif" => format!("{k} exists \"Subject\" {{ keep; }}"),
        "else" => "else { keep; }".into(),
        "fileinto" | "redirect" | "reject" | "ereject" | "deleteheader" => format!("{k} \"\";"),
        "vacation" => "vacation :days 7 \"\";".into(),
        "set" => "set \"variable\" \"\";".into(),
        "include" => "include :personal \"\";".into(),
        "addheader" => "addheader \"X-Label\" \"\";".into(),
        "notify" => "notify :message \"\" \"mailto:\";".into(),
        "addflag" | "setflag" | "removeflag" => format!(r#"{k} "\\Seen";"#),
        _ if TESTS.split_whitespace().any(|t| t == k) => k.into(),
        _ => format!("{k};"),
    }
}
pub(super) fn insert(s: &str, target: usize, k: &str, caps: &str) -> Result<String> {
    let ast = Script::parse(s)?;
    let mut out = s.to_owned();
    let n = ast.nodes.get(target);
    let mut text = template(k);
    let mut need = extension(k);
    if matches!(k, ":copy" | ":create") {
        let n = n
            .filter(|n| n.key == "fileinto" || k == ":copy" && n.key == "redirect")
            .ok_or("Choose a folder or redirect action")?;
        if !ast.args(n).iter().any(|x| x == k) {
            out.insert_str(n.span.start + n.key.len(), &format!(" {k}"))
        }
    } else if TESTS.split_whitespace().any(|t| t == k) {
        let n = n.ok_or("Add an If group first")?;
        let test = if matches!(n.key.as_str(), "if" | "elsif" | "not") {
            &ast.nodes[*n.children.first().ok_or("Missing test")?]
        } else {
            n
        };
        if test.key == "true" {
            out.replace_range(test.span.clone(), &text)
        } else if matches!(test.key.as_str(), "allof" | "anyof") {
            out.insert_str(test.span.end - 1, &format!(", {text}"))
        } else if TESTS.split_whitespace().any(|t| t == test.key) {
            out.replace_range(
                test.span.clone(),
                &format!("allof ({}, {text})", &s[test.span.clone()]),
            )
        } else {
            return Err("Select a condition group".into());
        }
    } else {
        if matches!(k, "if" | "elsif" | "else") {
            need = ""
        }
        if matches!(k, "elsif" | "else") {
            let branch = n
                .filter(|n| matches!(n.key.as_str(), "if" | "elsif"))
                .ok_or("Invalid branch position")?;
            let mut next = branch.span.end;
            while let Some(sibling) = ast
                .nodes
                .iter()
                .find(|node| node.depth == branch.depth && node.span.start >= next)
            {
                if sibling.key == "else" {
                    return Err("Invalid branch position".into());
                }
                if sibling.key != "elsif" {
                    break;
                }
                next = sibling.span.end;
            }
        }
        let at = match n {
            Some(group) if matches!(group.key.as_str(), "allof" | "anyof") => {
                ast.nodes
                    .iter()
                    .rev()
                    .find(|p| {
                        matches!(p.key.as_str(), "if" | "elsif")
                            && p.span.start < group.span.start
                            && p.span.end >= group.span.end
                    })
                    .ok_or("Select a condition group")?
                    .span
                    .end
                    - 1
            }
            Some(n)
                if matches!(n.key.as_str(), "if" | "elsif" | "else")
                    && !matches!(k, "elsif" | "else") =>
            {
                n.span.end - 1
            }
            Some(n)
                if matches!(n.key.as_str(), "if" | "elsif") && matches!(k, "elsif" | "else") =>
            {
                n.span.end
            }
            Some(n) if ACTIONS.split_whitespace().any(|a| a == n.key) => n.span.end,
            None if target == usize::MAX => s.len(),
            _ => return Err("Select a condition or action".into()),
        };
        text = format!("\r\n{text}\r\n");
        out.insert_str(at, &text)
    }
    if !need.is_empty() && !ast.required().iter().any(|r| r.eq_ignore_ascii_case(need)) {
        if !available(k, caps) {
            return Err("Unsupported extension".into());
        }
        out.insert_str(0, &format!("require {};\r\n", quote(need)));
        if need == "variables" {
            let parsed = Script::parse(&out)?;
            let encoded_char = parsed
                .required()
                .iter()
                .any(|r| r.eq_ignore_ascii_case("encoded-character"));
            let name = literal_name(&out);
            let mut changed = false;
            for n in parsed.nodes.iter().rev() {
                for span in n.args.iter().rev() {
                    let token = &parsed.source[span.clone()];
                    let value = decode(token);
                    let (escaped_value, did_escape) = literal(&value, &name, encoded_char);
                    if did_escape {
                        out.replace_range(span.clone(), &quote(&escaped_value));
                        changed = true
                    }
                }
            }
            if changed {
                define_dollar(&mut out, &name)?
            }
        }
    }
    Script::parse(&out)?;
    Ok(out)
}
pub(super) fn append_rule(existing: &str, addition: &str, caps: &str) -> Result<String> {
    let sep = if existing.contains("\r\n") { "\r\n" } else { "\n" };
    let added_raw = addition.trim_matches(['\r', '\n']);
    let added = if sep == "\r\n" {
        added_raw.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        added_raw.replace("\r\n", "\n")
    };
    if let Ok(ast) = Script::parse(existing) {
        if let Some(&stop_idx) = ast.roots.iter().find(|&&i| ast.nodes[i].key == "stop") {
            let mut at = ast.nodes[stop_idx].span.start;
            let bytes = existing.as_bytes();
            let mut scan = at;
            while scan > 0 && matches!(bytes[scan - 1], b' ' | b'\t') {
                scan -= 1;
            }
            if scan == 0 || bytes[scan - 1] == b'\n' {
                at = scan;
            }
            let mut out = existing.to_owned();
            let prefix = if at > 0 && !existing[..at].ends_with('\n') {
                sep
            } else {
                ""
            };
            out.insert_str(at, &format!("{prefix}{added}{sep}"));
            return requirements(out, caps);
        }
    }
    let mut out = existing.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(sep);
    }
    out.push_str(&added);
    if existing.ends_with('\n') {
        out.push_str(sep);
    }
    requirements(out, caps)
}
pub(super) fn remove_test(source: &str, index: usize) -> Result<String> {
    let ast = Script::parse(source)?;
    let parent = ast
        .nodes
        .iter()
        .find(|n| n.children.contains(&index))
        .ok_or("Missing condition group")?;
    let node = &ast.nodes[index];
    let mut out = source.to_owned();
    if matches!(parent.key.as_str(), "allof" | "anyof") && parent.children.len() > 1 {
        let at = parent.children.iter().position(|i| *i == index).unwrap();
        let gap = if at == 0 {
            node.span.end..ast.nodes[parent.children[1]].span.start
        } else {
            ast.nodes[parent.children[at - 1]].span.end..node.span.start
        };
        // Use the lexer to skip commas inside comments.
        let comma = crate::server_rules::separator(&source[gap.clone()])? + gap.start;
        if comma > node.span.start {
            out.remove(comma);
            out.replace_range(node.span.clone(), "");
        } else {
            out.replace_range(node.span.clone(), "");
            out.remove(comma);
        }
    } else {
        return Err("Keep at least one condition in this group".into());
    }
    Ok(out)
}
impl Editor {
    pub(super) fn sieve(
        &mut self,
        fields: &mut Vec<Field>,
        a: &Account,
        ui: &Desktop,
    ) -> Result<()> {
        let ast = Script::parse(source(&self.draft))?;
        let caps = val(&self.caps, "/sieve");
        let mut until = 0;
        let mut targets = vec![];
        let mut ids = vec![];
        let mut advanced = ast.advanced();
        let required = ast.required();
        let variables = required
            .iter()
            .any(|s| s.eq_ignore_ascii_case("variables"));
        let encoded_char = required
            .iter()
            .any(|s| s.eq_ignore_ascii_case("encoded-character"));
        let helper = if variables { helper(&ast) } else { None };
        for (i, n) in ast.nodes.iter().enumerate() {
            if n.span.start < until
                || n.key == "require"
                || helper.as_ref().is_some_and(|(id, _)| *id == i)
            {
                continue;
            }
            let indent = "    ".repeat(n.depth.min(8));
            let name = if n.key == "header"
                && ast
                    .args(n)
                    .starts_with(&[":contains".into(), "Subject".into()])
            {
                tr(ui, "Subject contains")
            } else {
                tr(ui, &friendly(&n.key))
            };
            let title = format!("{indent}{}  {name}", i + 1);
            if n.advanced && advanced > 0 {
                let mut f = field(
                    &format!("{indent}{} · {}", tr(ui, "Unsupported command"), n.key),
                    ast.source[n.span.clone()].into(),
                );
                f.advanced = true;
                self.push(fields, f, Binding::Token(n.span.clone(), Token::Advanced));
                until = n.span.end;
                advanced -= 1;
                continue;
            }
            if matches!(
                n.key.as_str(),
                "if" | "elsif" | "else" | "allof" | "anyof" | "fileinto" | "redirect"
            ) {
                targets.push(title.clone());
                ids.push(i)
            }
            let mut h = field(&title, String::new());
            h.heading = true;
            let group = siblings(&ast, i);
            h.draggable = movable(&ast, i)
                && group.contains(&i)
                && group.iter().filter(|j| movable(&ast, **j)).count() > 1;
            h.node_index = i as i32;
            let action = ACTIONS.split_whitespace().any(|k| k == n.key);
            let condition = TESTS.split_whitespace().any(|k| k == n.key) && n.key != "true";
            let removable_condition = condition
                && ast
                    .nodes
                    .iter()
                    .find(|p| p.children.contains(&i))
                    .is_some_and(|p| {
                        matches!(p.key.as_str(), "allof" | "anyof") && p.children.len() > 1
                    });
            h.removable = action || removable_condition;
            self.push(
                fields,
                h,
                if action {
                    Binding::Token(n.span.clone(), Token::Raw)
                } else if condition {
                    Binding::Condition(i)
                } else {
                    Binding::Heading
                },
            );
            let used = options::render(self, fields, ui, &ast, n, &indent);
            let mut tag = String::new();
            for (j, r) in n.args.iter().enumerate() {
                if used[j] {
                    continue;
                }
                let raw = &ast.source[r.clone()];
                let value = decode(raw);
                let mut choices = vec![];
                let kind = if raw.starts_with(':') {
                    tag = raw.to_ascii_lowercase();
                    let tags: &[&str] = match tag.as_str() {
                        ":is" | ":contains" | ":matches" | ":regex" => {
                            &[":is", ":contains", ":matches", ":regex"]
                        }
                        ":over" | ":under" => &[":over", ":under"],
                        ":personal" | ":global" => &[":personal", ":global"],
                        ":all" | ":domain" | ":localpart" => &[":all", ":domain", ":localpart"],
                        _ => continue,
                    };
                    choices = tags
                        .iter()
                        .filter(|k| {
                            **k != ":regex" || available(":regex", &caps) || raw == ":regex"
                        })
                        .map(|s| s.to_string())
                        .collect();
                    Token::Raw
                } else if raw
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("text:"))
                {
                    Token::Text
                } else if raw.starts_with('"') {
                    Token::Quoted
                } else {
                    Token::Number
                };
                let last = j + 1 == n.args.len();
                let op_idx = n.operands.iter().position(|r| r.contains(&j));
                let op_len = n.operands.len();
                let key_operand = n.operands.last().is_some_and(|r| r.contains(&j));
                let label = if raw.starts_with(':') {
                    "Match type"
                } else if n.key == "vacation" && !last {
                    "Interval"
                } else if n.key == "vacation" && last {
                    "Message"
                } else if tag.starts_with(':')
                    && !matches!(
                        tag.as_str(),
                        ":is" | ":matches" | ":regex" | ":contains" | ":copy" | ":create"
                    )
                {
                    &tag[1..]
                } else if n.key == "set" && !last {
                    "Variable"
                } else if n.key == "date" && op_len >= 3 && op_idx == Some(op_len - 3)
                    || n.key == "exists"
                    || n.key == "addheader" && op_len >= 2 && op_idx == Some(op_len - 2)
                {
                    "Header"
                } else if matches!(n.key.as_str(), "date" | "currentdate")
                    && op_len >= 2
                    && op_idx == Some(op_len - 2)
                {
                    choices = [
                        "year", "month", "day", "date", "julian", "hour", "minute", "second",
                        "time", "iso8601", "std11", "zone", "weekday",
                    ]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                    "Date part"
                } else if n.key == "fileinto" || n.key == "mailboxexists" {
                    "Folder"
                } else if n.key == "redirect" {
                    "Address"
                } else if n.key.ends_with("flag") {
                    "Flag"
                } else if key_operand && matches!(n.key.as_str(), "address" | "envelope") {
                    "Address"
                } else if !key_operand
                    && matches!(n.key.as_str(), "address" | "header" | "envelope")
                {
                    "Header"
                } else {
                    "Value"
                };
                let mut editable_choices = false;
                if label == "Header" {
                    choices = if n.key == "envelope" {
                        vec!["from".into(), "to".into()]
                    } else {
                        HEADER_CHOICES.iter().map(|s| (*s).to_owned()).collect()
                    };
                    editable_choices = true;
                }
                if matches!(n.key.as_str(), "fileinto" | "mailboxexists") && key_operand {
                    choices = a
                        .folders
                        .iter()
                        .filter(|f| !f.3)
                        .map(|f| f.1.clone())
                        .collect();
                    if !choices.contains(&value) {
                        choices.push(value.clone())
                    }
                }
                let title = format!("{indent}  {}", tr(ui, label));
                let mut f = if label == "Date part" {
                    pick_enum(ui, &title, choices, value)
                } else {
                    pick(&title, choices, value)
                };
                f.editable_choices = editable_choices;
                f.multiline = matches!(kind, Token::Text) || label == "Message";
                if matches!(n.key.as_str(), "redirect" | "address" | "envelope") && key_operand {
                    f.suggestions = model(self.contacts.iter().map(|s| s.as_str().into()).collect())
                }
                self.push(fields, f, Binding::Token(r.clone(), kind));
                tag.clear()
            }
        }
        if variables {
            let name = helper.as_ref().map(|(_, s)| s.as_str());
            let mut controls = Vec::new();
            let mut bindings = Vec::new();
            for (mut field, mut binding) in fields.drain(..).zip(self.bindings.drain(..)) {
                let editable = match &binding {
                    Binding::Token(_, Token::Text | Token::Quoted) => true,
                    Binding::Option(opt) => opt.string_field(),
                    _ => false,
                };
                let mut mode = None;
                if editable {
                    let raw = field.value.to_string();
                    let expression = has_variable_ref(&raw, name, encoded_char);
                    let display = if expression {
                        raw.clone()
                    } else {
                        shown(&raw, name)
                    };
                    if let Binding::Option(opt) = &mut binding {
                        opt.initial = display.clone()
                    }
                    let saved_choices = if field.editable_choices {
                        Vec::new()
                    } else {
                        field
                            .choices
                            .iter()
                            .map(|s| s.to_string())
                            .collect::<Vec<_>>()
                    };
                    if !field.editable_choices && (expression || display != raw) {
                        field.choices = Default::default()
                    }
                    field.value = display.into();
                    let labels = vec![tr(ui, "Literal text"), tr(ui, "Uses variables")];
                    mode = Some((
                        pick(
                            &tr(ui, "Field content"),
                            labels.clone(),
                            labels[expression as usize].clone(),
                        ),
                        Binding::Mode(expression, saved_choices),
                    ));
                }
                controls.push(field);
                bindings.push(binding);
                if let Some((field, binding)) = mode {
                    controls.push(field);
                    bindings.push(binding)
                }
            }
            *fields = controls;
            self.bindings = bindings;
        }
        targets.push(tr(ui, "End of script"));
        ids.push(usize::MAX);
        self.push(
            fields,
            pick(&tr(ui, "Add to"), targets.clone(), targets[0].clone()),
            Binding::Target(ids),
        );
        let mut options = vec![];
        let mut keys = vec![];
        for (group, items) in [
            ("Conditions", TESTS),
            ("Actions", ACTIONS),
            ("Group", "if elsif else"),
        ] {
            for key in items.split_whitespace().filter(|k| available(k, &caps)) {
                if self.caps["proton"] == true && matches!(key, "global" | "include") {
                    continue;
                }
                options.push(format!(
                    "{} · {}",
                    tr(ui, group),
                    tr(
                        ui,
                        &match key {
                            ":copy" => "Copy a message".into(),
                            ":create" => "Create missing folder".into(),
                            _ => friendly(key),
                        }
                    )
                ));
                keys.push((group.to_owned(), key.to_owned()))
            }
        }
        self.push(
            fields,
            pick(
                &tr(ui, "Add condition or action"),
                options.clone(),
                options[0].clone(),
            ),
            Binding::Add(keys),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn server_rules_reorder_siblings_only() {
        let source = "if allof (true, /* second */ false) { keep; stop; }";
        let swapped = reorder(source, 2, false).unwrap();
        assert_eq!(
            swapped,
            "if allof (false, /* second */ true) { keep; stop; }"
        );
        assert_eq!(
            reorder(&swapped, 4, false).unwrap(),
            "if allof (false, /* second */ true) { stop; keep; }"
        );
        assert_eq!(reorder(source, 4, true).unwrap(), source);
    }
    #[test]
    fn server_rules_add_require_once_and_preserve_comments() {
        let script = "# before\nif header :is \"From\" \"hello\" { /* keep */ stop; }";
        let once = insert(script, 0, "fileinto", "fileinto").unwrap();
        let twice = insert(&once, 1, "fileinto", "fileinto").unwrap();
        assert_eq!(twice.matches("require").count(), 1);
        assert_eq!(twice.matches("fileinto \"\";").count(), 2);
        assert!(twice.contains("/* keep */"));
        assert!(insert(script, 0, "vacation", "fileinto").is_err());
        assert!(Script::parse(&twice).is_ok());
    }
    #[test]
    fn server_rules_remove_condition_keeps_neighboring_comments() {
        let src = "if allof (true /* , */, false) { keep; }";
        assert_eq!(
            remove_test(src, 2).unwrap(),
            "if allof ( /* , */ false) { keep; }"
        );
    }
}

#[cfg(test)]
#[test]
fn neon_initial() {
    let source = initial(&json!({"subjectContains":["line1\nline2"]}));
    Script::parse(&source).unwrap();
    assert!(source.contains("text:\r\nline1\r\nline2\r\n.\r\n"));
}

#[cfg(test)]
#[test]
fn neon_prefill() {
    let s = initial(&json!({"subjectContains":["Cost ${x}"]}));
    let updated = insert(&s, 0, "set", "variables").unwrap();
    assert_eq!(
        outcome(
            &json!({"script":updated}),
            &json!({"ruleHeaders":[["Subject","Cost 5"]]})
        ),
        Ok(false),
        "{updated}"
    );
}

#[cfg(test)]
#[test]
fn repro_action_added_to_condition_group_stays_conditional() {
    // "Add to" lists allof/anyof groups. Adding an action there must not
    // produce an unconditional top-level action.
    let src = "if allof (header :contains \"Subject\" \"spam\", true) { keep; }";
    let ast = Script::parse(src).unwrap();
    let group = ast.nodes.iter().position(|n| n.key == "allof").unwrap();
    let out = insert(src, group, "discard", "").unwrap();
    let parsed = Script::parse(&out).unwrap();
    let unconditional = parsed
        .roots
        .iter()
        .any(|i| parsed.nodes[*i].key == "discard");
    assert!(!unconditional, "discard became unconditional:\n{out}");
}

#[cfg(test)]
mod r4 {
    use super::*;
    #[test]
    fn r4_encoded_character_survives_adding_variables() {
        let src = "require \"encoded-character\";\r\nif header :is \"Subject\" \"Price ${hex:24}5\" { keep; }";
        let out = insert(src, usize::MAX, "set", "variables encoded-character").unwrap();
        assert!(!out.contains("{hex:24}") || out.contains("\"Price ${hex:24}5\""), "encoded character neutralized:\n{out}");
    }
    #[test]
    fn r4_preview_encoded_character_not_definite_false() {
        let src = "require \"encoded-character\";\r\nif header :is \"Subject\" \"Price ${hex:24}5\" { keep; }";
        assert_eq!(
            outcome(&json!({"script":src}), &json!({"ruleHeaders":[["Subject","Price $5"]]})),
            Ok(true)
        );
    }
    #[test]
    fn r4_preview_ascii_casemap_is_ascii_only() {
        // RFC 4790 i;ascii-casemap folds ASCII only, so a server never matches here.
        let src = "if header :contains \"Subject\" \"\u{c9}T\u{c9}\" { keep; }";
        assert_ne!(
            outcome(&json!({"script":src}), &json!({"ruleHeaders":[["Subject","\u{e9}t\u{e9}"]]})),
            Ok(true)
        );
    }
    #[test]
    fn r4_nested_mixed_action_insert_stays_in_branch() {
        let src = "if anyof (not allof (exists \"A\", exists \"B\"), header :is \"C\" \"d\") { keep; } elsif true { stop; }";
        let ast = Script::parse(src).unwrap();
        let group = ast.nodes.iter().position(|n| n.key == "allof").unwrap();
        let out = insert(src, group, "discard", "").unwrap();
        let p = Script::parse(&out).unwrap();
        let first = &p.nodes[p.roots[0]];
        assert!(first.children.iter().any(|c| p.nodes[*c].key == "discard"), "{out}");
    }
    #[test]
    fn r4_preview_date_without_zone_uses_server_local_zone() {
        // RFC 5260: without :zone/:originalzone the server's local zone applies.
        let src = "require \"date\";\r\nif date :is \"Date\" \"hour\" \"09\" { keep; }";
        assert_eq!(
            outcome(&json!({"script":src}), &json!({"ruleHeaders":[["Date","Mon, 14 Dec 2026 09:30:00 +0000"]]})),
            Err("server")
        );
    }
    #[test]
    fn r4_variables_in_regex_preserved_on_insert() {
        let src = "require \"regex\";\r\nif header :regex \"Subject\" \"^a${1}$\" { keep; }";
        let out = insert(src, usize::MAX, "set", "variables regex").unwrap();
        assert_eq!(
            outcome(&json!({"script":out}), &json!({"ruleHeaders":[["Subject","a${1}"]]})),
            outcome(&json!({"script":src}), &json!({"ruleHeaders":[["Subject","a${1}"]]})),
            "{out}"
        );
    }
    #[test]
    fn round4_repro_reorder_does_not_swap_hidden_helper() {
        let src = "require \"variables\";\r\nset \"bareed_dollar\" \"$\";\r\nkeep;\r\nstop;";
        let ast = Script::parse(src).unwrap();
        let keep_idx = ast.nodes.iter().position(|n| n.key == "keep").unwrap();
        let out = reorder(src, keep_idx, true).unwrap();
        assert_eq!(out, src, "moving first rule up swapped hidden helper:\n{out}");
    }
}
#[cfg(test)]
mod repro_insert {
    use super::*;
    #[test]
    fn repro_groups() {
        for group in ["allof", "anyof"] {
            for key in ["discard", "redirect", "fileinto"] {
                let s = format!("if {group} (exists \"Subject\", true) {{keep;}}");
                let result = insert(&s, 1, key, "fileinto").unwrap();
                let ast = Script::parse(&result).unwrap();
                assert!(
                    !ast.roots.iter().any(|i| ast.nodes[*i].key == key),
                    "{result}"
                );
            }
        }
    }
    #[test]
    fn repro_invalid_branch() {
        for src in [
            "else {stop;}",
            "keep; elsif true {keep;}",
            "if true {keep;} else {stop;} else {keep;}",
            "if true {else {keep;}}",
        ] {
            assert!(Script::parse(src).is_err(), "accepted {src}")
        }
    }
    #[test]
    fn repro_insert_branch() {
        for k in ["else", "elsif"] {
            for (s, i) in [
                ("keep;", usize::MAX),
                ("keep;", 0),
                ("if true {keep;} else {stop;}", 0),
            ] {
                assert!(insert(s, i, k, "").is_err(), "{k} accepted at {i}");
            }
        }
    }
    #[test]
    fn repro_escaped_variable() {
        let result = insert(
            r#"if header :is "Subject" "Cost $\{x}" {keep;}"#,
            0,
            "set",
            "variables",
        )
        .unwrap();
        assert_eq!(
            outcome(
                &json!({"script":result}),
                &json!({"ruleHeaders":[["Subject","Cost ${x}"]]})
            ),
            Ok(true),
            "{result}"
        );
    }
    #[test]
    fn r7_append_rule_inserts_before_last_top_level_stop() {
        let base = "if header :is \"Subject\" \"first\" { keep; stop; }\nstop;\n";
        let added = r#"if header :contains "Subject" "second" { keep; }"#;
        let out = append_rule(base, added, "").unwrap();
        let ast = Script::parse(&out).unwrap();
        let added_pos = out.find("\"second\"").expect("added rule missing");
        let last_stop = ast
            .roots
            .iter()
            .rev()
            .find(|&&i| ast.nodes[i].key == "stop")
            .map(|&i| ast.nodes[i].span.start)
            .expect("top-level stop missing");
        assert!(
            added_pos < last_stop,
            "appended rule must come before top-level stop:\n{out}"
        );
        // Verify the appended rule actually executes (not dead code after stop;).
        assert_eq!(
            outcome(
                &json!({"script": out}),
                &json!({"ruleHeaders": [["Subject", "second"]]})
            ),
            Ok(true),
            "appended rule before stop must match:\n{out}"
        );
    }
}
