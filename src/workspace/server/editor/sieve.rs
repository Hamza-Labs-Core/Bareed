use super::*;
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
        "vacation" => {
            "vacation :days 7 :subject \"Away\" :from \"\" :addresses [\"\"] \"\";".into()
        }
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
    let mut out = ast.generate();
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
        let at = match n {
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
            _ => s.len(),
        };
        text = format!("\r\n{text}\r\n");
        out.insert_str(at, &text)
    }
    if !need.is_empty() && !ast.required().iter().any(|r| r.eq_ignore_ascii_case(need)) {
        if !available(k, caps) {
            return Err("Unsupported extension".into());
        }
        out.insert_str(0, &format!("require {};\r\n", quote(need)))
    }
    Ok(out)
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
        out.replace_range(node.span.clone(), "true");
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
        for (i, n) in ast.nodes.iter().enumerate() {
            if n.span.start < until || n.key == "require" {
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
                let mut f = multiline_field(
                    &format!("{indent}{} · {}", tr(ui, "Advanced"), n.key),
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
            let action = ACTIONS.split_whitespace().any(|k| k == n.key);
            let condition = TESTS.split_whitespace().any(|k| k == n.key) && n.key != "true";
            h.removable = action || condition;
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
            let mut tag = String::new();
            for (j, r) in n.args.iter().enumerate() {
                let raw = &ast.source[r.clone()];
                let value = decode(raw);
                let mut choices = vec![];
                let kind = if raw.starts_with(':') {
                    tag = raw.into();
                    let tags: &[&str] = match raw {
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
                } else if raw.starts_with("text:") {
                    Token::Text
                } else if raw.starts_with('"') {
                    Token::Quoted
                } else {
                    Token::Number
                };
                let last = j + 1 == n.args.len();
                let label = if raw.starts_with(':') {
                    "Match type"
                } else if n.key == "vacation" && last {
                    "Message"
                } else if tag.starts_with(':')
                    && !matches!(
                        tag.as_str(),
                        ":is" | ":matches" | ":regex" | ":contains" | ":copy" | ":create"
                    )
                {
                    &tag[1..]
                } else if n.key == "fileinto" {
                    "Folder"
                } else if n.key == "redirect" {
                    "Address"
                } else if n.key.ends_with("flag") {
                    "Flag"
                } else if !last && matches!(n.key.as_str(), "address" | "header" | "envelope") {
                    "Header"
                } else {
                    "Value"
                };
                if n.key == "fileinto" && last {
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
                let mut f = pick(&format!("{indent}  {}", tr(ui, label)), choices, value);
                f.multiline = matches!(kind, Token::Text) || label == "Message";
                if matches!(n.key.as_str(), "redirect" | "address" | "envelope") && last {
                    f.suggestions = model(self.contacts.iter().map(|s| s.as_str().into()).collect())
                }
                self.push(fields, f, Binding::Token(r.clone(), kind));
                tag.clear()
            }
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
            ("Options", ":copy :create"),
        ] {
            for key in items.split_whitespace().filter(|k| available(k, &caps)) {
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
