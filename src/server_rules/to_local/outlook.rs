//! Rules from an Outlook rules file (`.rwz`), as Outlook 2002 and later write
//! it: a header, then each rule with its size and its list of parts.
//!
//! A part Bareed can't read has no size of its own, so the rest of its rule
//! is left out with it and named; the next rule is found by the size of this
//! one.
use super::*;

const LONGEST: usize = 100_000;
/// The first version whose text is UTF-16.
const UNICODE: u32 = 1_000_000;
const TO_EXCEPTION: u32 = 0x12C;

struct Bytes<'a>(&'a [u8]);
impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn count(&mut self) -> Option<usize> {
        match self.u16()? {
            u16::MAX => usize::try_from(self.u32()?).ok(),
            n => Some(n.into()),
        }
    }
    fn length(&mut self) -> Option<usize> {
        match self.take(1)?[0] {
            u8::MAX => Some(self.u16()?.into()),
            n => Some(n.into()),
        }
    }
    fn text(&mut self) -> Option<String> {
        let n = self.length()?;
        Some(utf16(self.take(n * 2)?))
    }
    /// Bytes that come after their own size.
    fn blob(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.u32()?).ok()?;
        self.take(n)
    }
}
fn utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// What a part of a rule says beside its kind.
#[derive(Default)]
struct Said {
    texts: Vec<String>,
    numbers: Vec<u32>,
    dates: Vec<(bool, f64)>,
    /// Someone it names has no email address in the file.
    nameless: bool,
}
/// How each value of a part is written: `s` text, `a` single-byte text, `u`
/// number, `b` sized bytes, `g` an identifier, `d` an optional date, `p`
/// people.
fn layout(kind: u32) -> Option<&'static str> {
    Some(match kind {
        0xCD..=0xCF | 0xD7 | 0xE5 | 0xE6 | 0xE8 | 0xF5 => "s",
        0x12F | 0x130 | 0x133 | 0x136 | 0x149 => "s",
        0xCB | 0xCC | 0x12E | 0x13C | 0x144 | 0x147 => "puu",
        0x12C | 0x139 => "bbsu",
        0x64 | 0xD2 | 0xD3 | 0x137 | 0x138 | 0x13E | 0x150 | 0x190 => "u",
        0xD0 | 0x131 => "usu",
        0xE0 => "uu",
        0xE1 => "dd",
        0xEE => "sa",
        0xEF => "g",
        0xF0 => "bs",
        0x14B => "ss",
        0x151 => "us",
        0x153 => "gs",
        _ => return None,
    })
}
/// A person's address, from the properties the file keeps of them.
fn person(block: &[u8], count: usize) -> Option<String> {
    const SMTP: u32 = 0x39FE_001F;
    const EMAIL: u32 = 0x3003_001F;
    let mut found: Option<(bool, String)> = None;
    for one in block.chunks_exact(16).take(count) {
        let number = |at: usize| Some(u32::from_le_bytes(one.get(at..at + 4)?.try_into().ok()?));
        let tag = number(0)?;
        if !matches!(tag, SMTP | EMAIL) {
            continue;
        }
        let text = block.get(usize::try_from(number(8)?).ok()?..)?;
        let end = text.chunks_exact(2).position(|c| c == [0, 0])? * 2;
        let Some(address) = crate::junk::normalize_address(&utf16(&text[..end])) else {
            continue;
        };
        if found.as_ref().is_none_or(|(smtp, _)| !smtp) {
            found = Some((tag == SMTP, address));
        }
    }
    found.map(|(_, address)| address)
}
fn said(bytes: &mut Bytes, kind: u32) -> Option<Said> {
    let mut out = Said::default();
    let times = bytes.u32()?;
    if times == 0 {
        return Some(out);
    }
    let layout = layout(kind)?;
    for _ in 0..times {
        bytes.u32()?;
        for one in layout.chars() {
            match one {
                's' => out.texts.push(bytes.text()?),
                'a' => {
                    let n = bytes.length()?;
                    bytes.take(n)?;
                }
                'u' => out.numbers.push(bytes.u32()?),
                'b' => {
                    bytes.blob()?;
                }
                'g' => {
                    bytes.take(16)?;
                }
                'd' => {
                    let asked = bytes.u32()? != 0;
                    let valid = bytes.u32()? == 0;
                    out.dates.push((asked && valid, bytes.f64()?));
                }
                _ => {
                    for _ in 0..bytes.u32()? {
                        bytes.u32()?;
                        let count = usize::try_from(bytes.u32()?).ok()?;
                        match person(bytes.blob()?, count) {
                            Some(address) => out.texts.push(address),
                            None => out.nameless = true,
                        }
                    }
                }
            }
        }
    }
    Some(out)
}

/// What Outlook calls a part Bareed leaves out.
pub fn label(kind: u32) -> &'static str {
    match kind {
        0xCB => "Outlook: from people",
        0xCC => "Outlook: sent to people",
        0xD0 => "Outlook: flagged for action",
        0xD4 | 0xD5 => "Outlook: meeting sent to me",
        0xDC => "Outlook: automatic replies",
        0xDF | 0xE4 | 0xF4 => "Outlook: uses a form",
        0xE0 => "Outlook: size range",
        0xE1 => "Outlook: received dates",
        0xE8 => "Outlook: words in the message header",
        0xEE => "Outlook: through an account",
        0xF0 => "Outlook: sender in an address book",
        0xF5 | 0xF7 => "Outlook: from RSS feeds",
        0x12E | 0x144 | 0x147 => "Outlook: forward to people",
        0x12F | 0x146 => "Outlook: reply with a template",
        0x130 => "Outlook: alert text",
        0x136 => "Outlook: sound file",
        0x138 => "Outlook: set sensitivity",
        0x13A | 0x13B => "Outlook: notify when read or delivered",
        0x13C => "Outlook: copy the message to people",
        0x13E => "Outlook: delay delivery",
        0x148 => "Outlook: print",
        0x149 | 0x14B | 0x13F => "Outlook: run an app or script",
        0x151 => "Outlook: follow-up date",
        0x152 => "Outlook: clear categories",
        0x153 => "Outlook: retention policy",
        0x190 => "Outlook: rule for sent mail",
        _ => "Outlook: another option",
    }
}

fn level(names: &[&str], said: &Said) -> Option<String> {
    let at = usize::try_from(*said.numbers.first()?).ok()?;
    names.get(at).map(|s| (*s).to_owned())
}
/// The conditions a part is: every group must hold, by any one of its own.
/// Empty when Bareed rules can't say it.
fn conditions(kind: u32, said: &Said, own: &str) -> Vec<Vec<Value>> {
    let own = [own.to_owned()];
    let texts: Vec<String> = said
        .texts
        .iter()
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .collect();
    let one = match kind {
        0xC8 => each(&["to"], "equals", &own),
        0xC9 => each(&["sent only to me"], "equals", &own),
        0xE2 => each(&["cc"], "equals", &own),
        0xE3 => each(&["to", "cc"], "equals", &own),
        0xCB => each(&["sender"], "equals", &texts),
        0xCC => each(&["to", "cc"], "equals", &texts),
        0xCD => each(&["subject"], "contains", &texts),
        0xCE => each(&["body"], "contains", &texts),
        0xCF => each(&["subject", "body"], "contains", &texts),
        0xE5 => each(&["to", "cc"], "contains", &texts),
        0xE6 => each(&["sender"], "contains", &texts),
        0xD7 => each(&["category"], "equals", &categories(said)),
        0xF6 => vec![cond("category", "wildcard", "*")],
        0xDE => vec![cond("attachments", "equals", "yes")],
        0xF1 => vec![cond("meeting request", "equals", "yes")],
        0xD2 => level(&["low", "normal", "high"], said)
            .map(|v| cond("importance", "equals", &v))
            .into_iter()
            .collect(),
        0xD3 => level(&["normal", "personal", "private", "confidential"], said)
            .map(|v| cond("sensitivity", "equals", &v))
            .into_iter()
            .collect(),
        0xE0 => {
            // Outlook keeps kilobytes, and 0 for no limit.
            let bound = |at: usize, field: &str| {
                let kb = said.numbers.get(at).copied().filter(|n| *n > 0)?;
                Some(vec![cond(
                    field,
                    "equals",
                    &(u64::from(kb) * 1024).to_string(),
                )])
            };
            return [bound(0, "size at least"), bound(1, "size at most")]
                .into_iter()
                .flatten()
                .collect();
        }
        0xE1 => dates(said).into_iter().collect(),
        _ => vec![],
    };
    if one.is_empty() {
        vec![]
    } else {
        vec![one]
    }
}
fn categories(said: &Said) -> Vec<String> {
    said.texts
        .iter()
        .flat_map(|s| s.split(';'))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}
/// Whole days inside the range, so no more mail is taken than Outlook takes.
fn dates(said: &Said) -> Option<Value> {
    let zero = chrono::NaiveDate::from_ymd_opt(1899, 12, 30)?;
    let day = |at: f64| {
        (0.0..200_000.0)
            .contains(&at)
            .then(|| zero.checked_add_days(chrono::Days::new(at as u64)))
            .flatten()
    };
    let (after, before) = (said.dates.first()?, said.dates.get(1)?);
    if !after.0 && !before.0 {
        return None;
    }
    let start = if after.0 {
        day(after.1.ceil())?
    } else {
        chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?
    };
    let end = if before.0 {
        day(before.1.ceil() - 1.0)?
    } else {
        chrono::NaiveDate::from_ymd_opt(2199, 12, 31)?
    };
    (start <= end).then(|| cond("received between", "equals", &format!("{start}..{end}")))
}
/// Outlook names a folder without the ones it is in.
fn folder<'a>(cx: &'a Context, name: &str) -> Option<&'a Folder> {
    if name.is_empty() {
        return None;
    }
    by_path(cx, name).or_else(|| {
        let mut found = cx.folders.iter().filter(|f| {
            f.name
                .rsplit('/')
                .next()
                .is_some_and(|last| last.trim().eq_ignore_ascii_case(name))
        });
        let one = found.next()?;
        found.next().is_none().then_some(one)
    })
}
fn action(kind: u32, said: &Said, cx: &Context, d: &mut Draft) {
    let first = said.texts.first().map(|s| s.trim()).unwrap_or_default();
    let missed = |value: &str| gap("unavailable", "", label(kind), value);
    match kind {
        0x12C | 0x139 => match folder(cx, first) {
            Some(f) if kind == 0x12C => {
                d.moved = true;
                d.actions.push(move_to(cx, f));
            }
            Some(f) => d.actions.push(json!({"type":"copy","value":f.id})),
            None => d.gaps.push(gap("folder", "", "", first)),
        },
        0x12D | 0x14A => match by_role(cx, "trash") {
            Some(f) => {
                let mut to_trash = move_to(cx, f);
                if kind == 0x14A {
                    to_trash["purgeAfterMove"] = json!(true);
                }
                d.actions.push(to_trash);
            }
            None => d.gaps.push(gap("folder", "", "", "")),
        },
        0x12E | 0x144 | 0x147 => {
            if said.nameless || said.texts.is_empty() {
                d.gaps.push(missed(""));
            }
            if !said.texts.is_empty() {
                let how = match kind {
                    0x12E => "forward",
                    0x144 => "redirect",
                    _ => "forward as file",
                };
                d.actions
                    .push(json!({"type":how,"value":said.texts.join(", ")}));
            }
        }
        0x130 | 0x14F => {
            d.actions.push(act("show alert"));
            if !first.is_empty() {
                d.gaps.push(missed(first));
            }
        }
        0x136 => {
            d.actions.push(act("play sound"));
            d.gaps.push(missed(""));
        }
        0x131 | 0x150 => d.actions.push(act("flag")),
        0x151 => {
            d.actions.push(act("flag"));
            d.gaps.push(missed(""));
        }
        0x132 => d.actions.push(act("unflag")),
        0x133 => {
            for category in categories(said) {
                d.actions
                    .push(json!({"type":"categorize","value":category}));
            }
        }
        0x137 => match level(&["low", "normal", "high"], said) {
            Some(v) => d.actions.push(json!({"type":"set importance","value":v})),
            None => d.gaps.push(missed("")),
        },
        0x142 => d.stop = true,
        0x14C => d.actions.push(act("mark read")),
        _ => d.gaps.push(missed("")),
    }
}
/// One part of a rule. None when the file can't be read past it.
fn part(bytes: &mut Bytes, own: &str, cx: &Context, d: &mut Draft) -> Option<()> {
    match bytes.u16()? {
        0xFFFF => {
            bytes.u16()?;
            let n = bytes.u16()?;
            (bytes.take(n.into())? == b"CRuleElement").then_some(())?;
        }
        0x8001 => {}
        _ => return None,
    }
    let written = bytes.u32()?;
    let exception = (0x1F4..0x258).contains(&written);
    let kind = if exception {
        written - TO_EXCEPTION
    } else {
        written
    };
    let Some(said) = said(bytes, kind) else {
        d.lossy = true;
        d.gaps.push(gap("unavailable", "", label(kind), ""));
        return None;
    };
    match kind {
        // What it runs on: arriving mail is what Bareed rules run on, and
        // they always run on this computer only.
        0x64 | 0xEF => {}
        0x190 => {
            if said.numbers.first().is_none_or(|flags| flags & 1 == 0) {
                d.lossy = true;
                d.gaps.push(gap("unavailable", "", label(kind), ""));
            }
        }
        0xC8..=0xFF => {
            // "Not in the To box" is an exception for being in it.
            let (kind, exception) = match kind {
                0xCA => (0xC8, !exception),
                _ => (kind, exception),
            };
            let groups = conditions(kind, &said, own);
            let value = said.texts.join("; ");
            if groups.is_empty() || (exception && (groups.len() > 1 || said.nameless)) {
                d.lossy = true;
                d.gaps.push(gap("unavailable", "", label(kind), &value));
                return Some(());
            }
            if said.nameless {
                d.inexact = true;
                d.gaps.push(gap("unavailable", "", label(kind), ""));
            }
            for found in groups {
                if exception {
                    d.exceptions.extend(found);
                } else {
                    d.groups
                        .push((found, gap("combine", "", label(kind), &value)));
                }
            }
        }
        _ => action(kind, &said, cx, d),
    }
    Some(())
}

/// The rules in the file. None when it is no Outlook rules file, or one of an
/// Outlook older than 2002.
pub fn read(file: &[u8], own: &str, cx: &Context) -> Option<Vec<Copy>> {
    let mut bytes = Bytes(file);
    let stamp = bytes.u32()?;
    if !(UNICODE..0x0100_0000).contains(&stamp) {
        return None;
    }
    for _ in 0..9 {
        bytes.u32()?;
    }
    bytes.blob()?;
    let count = bytes.count()?;
    let mut out = vec![];
    let mut lost_stop = false;
    for _ in 0..count.min(LONGEST) {
        let Some((mut c, wanted_active_stop)) = rule(&mut bytes, own, cx) else {
            // The rules after it can't be found either.
            let mut d = Draft::default();
            d.gaps.push(gap("file", "", "", ""));
            out.push(d.finish("", false, String::new(), String::new(), cx));
            break;
        };
        if lost_stop && c.rule.is_object() && c.rule["enabled"] == true {
            c.add_gap(gap("stopped", "", "", ""));
        }
        if wanted_active_stop
            && (c.rule.is_null() || !c.gaps.is_empty() || c.rule["enabled"] != true)
        {
            lost_stop = true;
        }
        out.push(c);
    }
    Some(out)
}
fn rule(bytes: &mut Bytes, own: &str, cx: &Context) -> Option<(Copy, bool)> {
    if bytes.u32()? & 0x00FF_FFFF < UNICODE {
        return None;
    }
    let name = bytes.text()?;
    let on = bytes.u32()? != 0;
    for _ in 0..4 {
        bytes.u32()?;
    }
    let mut body = Bytes(bytes.blob()?);
    let mut d = Draft::default();
    let mut truncated = false;
    if !body.0.is_empty() {
        let count = body.count()?;
        for n in 1..=count {
            if part(&mut body, own, cx, &mut d).is_none() {
                // The parts after it are not read (and could contain 0x142 Stop).
                truncated = true;
                if n < count || d.gaps.is_empty() {
                    d.lossy = true;
                    d.gaps.push(gap("unavailable", "", label(0), ""));
                }
                break;
            }
        }
    }
    let wanted_active_stop = on && (d.stop || truncated);
    Some((
        d.finish(name.trim(), on, String::new(), String::new(), cx),
        wanted_active_stop,
    ))
}
