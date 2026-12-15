//! Tagged operands belong to the command. Retain original token positions so
//! changing one option never serializes the rest of the user's script.
use super::*;
#[derive(Clone)]
pub(in crate::workspace::server::editor) struct OptionField {
    pub span: Range<usize>,
    pub initial: String,
    pub interval_unit: Option<String>,
    family: Option<(usize, u8)>,
    clear: String,
    tag: String,
    kind: Kind,
    choices: Vec<String>,
}
#[derive(Clone, Copy)]
enum Kind {
    Switch,
    Choice,
    String,
    List,
    Number,
}
impl OptionField {
    pub fn conflicts(&self, other: &Self) -> bool {
        self.family.is_some() && self.family == other.family
    }
    pub fn clear_value(&self) -> &str {
        &self.clear
    }
    pub fn string_field(&self) -> bool {
        matches!(self.kind, Kind::String | Kind::List) && self.choices.is_empty()
    }
    pub fn change(&self, f: &Field, force: bool) -> Result<Option<String>> {
        let value = f.value.as_str();
        if !force && value == self.initial {
            return Ok(None);
        }
        let selected = || {
            f.choices
                .iter()
                .position(|x| x == value)
                .and_then(|i| self.choices.get(i))
                .cloned()
                .ok_or("Invalid option")
        };
        let encoded = match self.kind {
            Kind::Switch | Kind::Choice => selected()?,
            _ if value.is_empty() => std::string::String::new(),
            Kind::String => format!("{} {}", self.tag, quote(value)),
            Kind::Number => {
                if !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("Invalid number".into());
                }
                format!("{} {}", self.tag, value.parse::<u32>()?)
            }
            Kind::List => {
                let items = value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(quote)
                    .collect::<Vec<_>>();
                if items.is_empty() {
                    return Err("Enter a value".into());
                }
                format!("{} [{}]", self.tag, items.join(", "))
            }
        };
        Ok(Some(if self.span.is_empty() && !encoded.is_empty() {
            format!(" {encoded}")
        } else {
            encoded
        }))
    }
}
pub(super) fn render(
    editor: &mut Editor,
    fields: &mut Vec<Field>,
    ui: &Desktop,
    ast: &Script,
    n: &Node,
    indent: &str,
) -> Vec<bool> {
    let caps = val(&editor.caps, "/sieve");
    let proton = editor.caps["proton"] == true;
    let mut used = vec![false; n.args.len()];
    let args = ast.args(n);
    let has = |tag: &str| {
        n.args
            .iter()
            .position(|r| ast.source[r.clone()].eq_ignore_ascii_case(tag))
    };
    let at = n.span.start + n.key.len();
    let mut control = |label: &str, tag: &str, kind: Kind, options: &[&str], gate: &str| {
        let found = if matches!(kind, Kind::Choice) {
            options.iter().find_map(|s| has(s))
        } else {
            has(tag)
        };
        if found.is_none() && !gate.is_empty() && !available(gate, &caps) {
            return;
        }
        let mut span = at..at;
        let mut values = options.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut labels = values
            .iter()
            .map(|s| {
                let text = match s.as_str() {
                    ":is" => "Equals",
                    ":contains" => "Contains",
                    ":matches" => "Wildcard",
                    ":regex" => "Regular expression",
                    ":list" => "In list",
                    ":all" => "Full address",
                    ":user" => "User",
                    ":detail" => "Detail",
                    ":domain" => "Domain",
                    ":localpart" => "Local part",
                    ":personal" => "Personal",
                    ":global" => "Global",
                    "" if label == "Body format" => "Content types",
                    ":under" => "Under",
                    ":over" => "Over",
                    ":text" => "Text",
                    ":raw" => "Raw content",
                    _ => return s.clone(),
                };
                tr(ui, text)
            })
            .collect::<Vec<_>>();
        if matches!(kind, Kind::Switch) {
            values = vec![std::string::String::new(), tag.into()];
            labels = vec![tr(ui, "Off"), tr(ui, "On")]
        }
        if label == "Interval unit" {
            labels = options
                .iter()
                .map(|s| tr(ui, if *s == ":days" { "Days" } else { "Seconds" }))
                .collect()
        }
        let mut initial = if matches!(kind, Kind::Choice | Kind::Switch) || label == "Comparator" {
            labels[0].clone()
        } else {
            std::string::String::new()
        };
        if let Some(i) = found {
            span = n.args[i].clone();
            if matches!(kind, Kind::Choice | Kind::Switch) {
                initial = labels[values
                    .iter()
                    .position(|x| x.eq_ignore_ascii_case(&args[i]))
                    .unwrap()]
                .clone();
            } else {
                let Some(group) = n.operands.iter().find(|r| r.start == i + 1) else {
                    return;
                };
                initial = args[group.clone()].join(", ");
                span.end = n.operand_spans[n.operands.iter().position(|g| g == group).unwrap()].end;
                used[group.clone()].fill(true);
                if !labels.is_empty() && !labels.contains(&initial) {
                    labels.push(initial.clone())
                }
            }
            used[i] = true;
        }
        let family = match label {
            "Body format" | "Content types" => Some((at, 0)),
            "Original zone" | "Time zone" => Some((at, 1)),
            "Lowercase" | "Uppercase" => Some((at, 2)),
            "Lowercase first" | "Uppercase first" => Some((at, 3)),
            "Escape wildcards" | "Escape regular expression" => Some((at, 4)),
            _ => None,
        };
        let clear = values
            .iter()
            .position(|x| x.is_empty())
            .map(|i| labels[i].clone())
            .unwrap_or_default();
        let f = pick(
            &format!("{indent}  {}", tr(ui, label)),
            labels,
            initial.clone(),
        );
        editor.push(
            fields,
            f,
            Binding::Option(OptionField {
                span,
                family,
                interval_unit: (label == "Interval unit").then(|| initial.clone()),
                clear,
                initial,
                kind,
                tag: tag.into(),
                choices: values,
            }),
        )
    };
    use Kind::*;
    let k = n.key.as_str();
    if matches!(
        k,
        "header"
            | "address"
            | "envelope"
            | "date"
            | "currentdate"
            | "body"
            | "string"
            | "hasflag"
            | "spamtest"
            | "virustest"
            | "environment"
            | "notify_method_capability"
            | "deleteheader"
    ) {
        if has(":value").is_none() && has(":count").is_none() {
            let mut types = vec![":is", ":contains", ":matches"];
            for (tag, ext) in [(":regex", "regex"), (":list", "extlists")] {
                if available(ext, &caps) || has(tag).is_some() {
                    types.push(tag)
                }
            }
            control("Match type", "", Choice, &types, "");
        }
        let mut comparators = vec!["i;ascii-casemap", "i;octet"];
        comparators.extend(
            caps.split_whitespace()
                .filter_map(|s| s.strip_prefix("comparator-")),
        );
        control("Comparator", ":comparator", String, &comparators, "");
    }
    if matches!(k, "address" | "envelope") {
        let mut parts = vec![":all", ":localpart", ":domain"];
        if available("subaddress", &caps) || has(":user").is_some() || has(":detail").is_some() {
            parts.extend([":user", ":detail"])
        }
        control("Address part", "", Choice, &parts, "");
    }
    if matches!(k, "header" | "address" | "date" | "deleteheader") {
        let gate = if k == "deleteheader" { "" } else { "index" };
        control("Index", ":index", Number, &[], gate);
        control("Last", ":last", Switch, &[], gate);
    }
    match k {
        "fileinto" | "redirect" => {
            control("Copy", ":copy", Switch, &[], "copy");
            if k == "fileinto" {
                control("Create missing folder", ":create", Switch, &[], "mailbox")
            }
        }
        "size" => control("Match type", "", Choice, &[":over", ":under"], ""),
        "vacation" => {
            let units = if available(":seconds", &caps) || has(":seconds").is_some() {
                vec![":days", ":seconds"]
            } else {
                vec![":days"]
            };
            if has(":days").is_some() || has(":seconds").is_some() {
                control("Interval unit", "", Choice, &units, "");
            } else {
                control("Days", ":days", Number, &[], "")
            }
            control("Subject", ":subject", String, &[], "");
            if !proton {
                control("From", ":from", String, &[], "");
                control("Addresses", ":addresses", List, &[], "");
            }
            control("Handle", ":handle", String, &[], "");
            control("MIME", ":mime", Switch, &[], "");
        }
        "notify" => {
            control("From", ":from", String, &[], "");
            control(
                "Importance",
                ":importance",
                String,
                &["", "1", "2", "3"],
                "",
            );
            control("Options", ":options", List, &[], "");
            control("Message", ":message", String, &[], "");
        }
        "duplicate" => {
            control("Handle", ":handle", String, &[], "");
            control("Header", ":header", String, &[], "");
            control("Unique ID", ":uniqueid", String, &[], "");
            control("Seconds", ":seconds", Number, &[], "");
            control("Last", ":last", Switch, &[], "");
        }
        "date" | "currentdate" => {
            control("Time zone", ":zone", String, &[], "");
            if k == "date" {
                control("Original zone", ":originalzone", Switch, &[], "")
            }
        }
        "body" => {
            control(
                "Body format",
                "",
                Choice,
                if has(":content").is_some() {
                    &["", ":text", ":raw"]
                } else {
                    &[":text", ":raw", ""]
                },
                "",
            );
            control("Content types", ":content", List, &[], "")
        }
        "include" => {
            control("Location", "", Choice, &[":personal", ":global"], "");
            control("Once", ":once", Switch, &[], "");
            control("Optional", ":optional", Switch, &[], "")
        }
        "set" => {
            control(
                "Escape regular expression",
                ":quoteregex",
                Switch,
                &[],
                "regex",
            );
            for (l, t) in [
                ("Lowercase", ":lower"),
                ("Uppercase", ":upper"),
                ("Lowercase first", ":lowerfirst"),
                ("Uppercase first", ":upperfirst"),
                ("Escape wildcards", ":quotewildcard"),
                ("Length", ":length"),
            ] {
                control(l, t, Switch, &[], "")
            }
        }
        "addheader" => control("Last", ":last", Switch, &[], ""),
        "spamtest" => control("Percent", ":percent", Switch, &[], "spamtestplus"),
        _ => {}
    }
    used
}
