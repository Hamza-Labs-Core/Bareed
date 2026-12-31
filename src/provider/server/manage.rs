use super::*;
use crate::provider::{
    imap,
    net::{Stream, SOCKET_TIMEOUT},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;
const LIMIT: usize = 8 * 1024 * 1024;
const MAX_LITERALS: usize = 512;
const MAX_SCRIPTS: usize = 256;
const OPERATION_TIMEOUT: Duration = Duration::from_secs(30);
struct DeadlineStream {
    inner: Stream,
    deadline: Instant,
}
impl DeadlineStream {
    fn remaining(&mut self) -> io::Result<()> {
        let Some(rem) = self.deadline.checked_duration_since(Instant::now()) else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "ManageSieve operation timed out",
            ));
        };
        self.inner.set_timeout(rem.min(SOCKET_TIMEOUT))
    }
    fn into_inner(self) -> Stream {
        self.inner
    }
}
impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.remaining()?;
        self.inner.read(buf)
    }
}
impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.remaining()?;
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.remaining()?;
        self.inner.flush()
    }
}
struct Session {
    io: BufReader<DeadlineStream>,
    deadline: Instant,
    extensions: String,
    check_script: bool,
}
fn quoted(s: &str) -> Result<String> {
    if s.contains(['\r', '\n', '\0']) || s.is_empty() {
        return Err("Invalid script name".into());
    }
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}
fn string(s: &str) -> Result<(String, &str)> {
    let mut out = String::new();
    let mut escaped = false;
    for (i, c) in s
        .strip_prefix('"')
        .ok_or("Expected Sieve string")?
        .char_indices()
    {
        if escaped {
            out.push(c);
            escaped = false
        } else if c == '\\' {
            escaped = true
        } else if c == '"' {
            return Ok((out, s[i + 2..].trim()));
        } else {
            out.push(c)
        }
    }
    Err("Incomplete Sieve string".into())
}
pub(in crate::provider) fn run(
    c: &mut Value,
    change: &Value,
    io: &mut super::super::Io,
    env: &super::super::Env,
) -> Result<Value> {
    let kind = val(change, "/kind");
    let opened = open_session(c, io, env);
    if no_service(&opened) {
        // The same scripts may be offered over JMAP.
        if let Ok(Some(mut scripts)) = jmap::Jmap::open(c, env).map(|j| j.and_then(|j| j.rules())) {
            return execute(&mut scripts, change);
        }
    }
    let mut s = match opened {
        Ok(Some(s)) => s,
        Ok(None) => return Ok(json!({"unsupported":true})),
        Err(e) if matches!(kind.as_str(), "toggle" | "deactivate-and-delete") => {
            return Ok(not_applied_json(
                json!({"singleActive": true}),
                &e.to_string(),
                false,
            ));
        }
        Err(e) => return Err(e),
    };
    execute(&mut s, change)
}
/// Nothing answers where ManageSieve would be. A failed sign-in is not that.
fn no_service(opened: &Result<Option<Session>>) -> bool {
    match opened {
        Ok(s) => s.is_none(),
        Err(e) => e.is::<crate::provider::net::Unreachable>(),
    }
}
const VACATION_NAME: &str = "Bareed-vacation";
const MARKER: &str = "# Bareed vacation v1 ";
const CONFLICT: &str =
    "Another filter script is in use. Manage vacation replies on your provider's website.";

fn vacation_script(setting: &Value) -> Result<String> {
    use crate::{autoreply, i18n::tr};
    let message = val(setting, "/internalReplyMessage");
    if message.trim().is_empty() {
        return Err(tr("Write the automatic reply.").into());
    }
    let scheduled = setting["status"] == "scheduled";
    let mut script = format!("{MARKER}{}\r\n", STANDARD.encode(setting.to_string()));
    if scheduled {
        let (start, end) = autoreply::interval(setting)?;
        let iso =
            |t: chrono::DateTime<chrono::Utc>| t.format("%Y-%m-%dT%H:%M:%S+00:00").to_string();
        script.push_str(&format!("require [\"vacation\", \"date\", \"relational\"];\r\nif allof (currentdate :zone \"+0000\" :value \"ge\" \"iso8601\" \"{}\", currentdate :zone \"+0000\" :value \"lt\" \"iso8601\" \"{}\") {{\r\n",iso(start),iso(end)));
    } else {
        script.push_str("require \"vacation\";\r\n");
    }
    // MIME base64 cannot terminate the Sieve literal, even for a line containing just a dot.
    script.push_str("vacation :days 1 :mime text:\r\nContent-Type: text/html; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
    for chunk in STANDARD
        .encode(autoreply::html(&message))
        .as_bytes()
        .chunks(76)
    {
        script.push_str(&String::from_utf8_lossy(chunk));
        script.push_str("\r\n");
    }
    script.push_str(".\r\n;\r\n");
    if scheduled {
        script.push_str("}\r\n");
    }
    Ok(script)
}

fn read_vacation(script: &str) -> Result<Value> {
    let conflict = crate::i18n::tr(CONFLICT);
    let setting: Value = script
        .lines()
        .next()
        .and_then(|l| l.strip_prefix(MARKER))
        .and_then(|s| STANDARD.decode(s).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or(conflict)?;
    if vacation_script(&setting)? != script {
        return Err(conflict.into());
    }
    Ok(setting)
}

pub(in crate::provider) fn vacation(
    c: &mut Value,
    change: Option<&Value>,
    io: &mut super::super::Io,
    env: &super::super::Env,
) -> Result<Value> {
    use crate::{autoreply, i18n::tr};
    let unavailable = tr(autoreply::NOT_AVAILABLE);
    let opened = open_session(c, io, env);
    if no_service(&opened) {
        if let Some(setting) = jmap::vacation(c, change, env)? {
            return Ok(setting);
        }
    }
    let mut session = opened.map_err(|_| unavailable)?.ok_or(unavailable)?;
    let supports = |ext: &str| session.extensions.split_whitespace().any(|e| e == ext);
    if !supports("vacation") {
        return Err(unavailable.into());
    }
    let schedule = supports("date") && supports("relational");
    let names = session.names()?;
    if names
        .iter()
        .any(|(name, active)| *active && name != VACATION_NAME)
    {
        return Err(tr(CONFLICT).into());
    }
    let active = names
        .iter()
        .find(|(name, _)| name == VACATION_NAME)
        .map(|(_, on)| *on);
    let mut current = json!({"status":"disabled","mailboxTimeZone":"UTC"});
    if let Some(on) = active {
        let existing = session.read(VACATION_NAME, on, LIMIT)?;
        current = read_vacation(&val(&existing, "/script"))?;
        if !on {
            current["status"] = json!("disabled");
        }
    }
    if let Some(change) = change {
        if change["status"] == "disabled" {
            if active == Some(true) {
                session.set_enabled(VACATION_NAME, false)?;
            }
            if active.is_some() {
                session.delete(VACATION_NAME)?;
            }
            current = json!({"status":"disabled","mailboxTimeZone":"UTC"});
        } else {
            if change["status"] == "scheduled" && !schedule {
                return Err(
                    tr("This server supports automatic replies without a schedule only.").into(),
                );
            }
            current = json!({"status":change["status"],"mailboxTimeZone":"UTC",
                "internalReplyMessage":change.get("internalReplyMessage").unwrap_or(&current["internalReplyMessage"]),
                "scheduledStartDateTime":change["scheduledStartDateTime"],"scheduledEndDateTime":change["scheduledEndDateTime"]});
            session.put(VACATION_NAME, &vacation_script(&current)?)?;
            if active != Some(true) {
                session.set_enabled(VACATION_NAME, true)?;
            }
        }
        tracing::info!(
            event = "vacation.sieve.saved",
            enabled = current["status"] != "disabled"
        );
    }
    current["canSchedule"] = json!(schedule);
    Ok(current)
}

#[test]
fn vacation_round_trip_refuses_modified_scripts() {
    let setting = json!({"status":"scheduled","internalReplyMessage":"**Away**\r\n.\r\nstop;",
        "scheduledStartDateTime":{"dateTime":"2027-01-01T00:00:00","timeZone":"UTC"},
        "scheduledEndDateTime":{"dateTime":"2027-01-03T00:00:00","timeZone":"UTC"}});
    let script = vacation_script(&setting).unwrap();
    assert!(script.contains("currentdate") && !script.contains("stop;"));
    assert_eq!(read_vacation(&script).unwrap(), setting);
    assert!(read_vacation(&(script + "stop;")).is_err());
}

fn open_session(
    c: &mut Value,
    io: &mut super::super::Io,
    env: &super::super::Env,
) -> Result<Option<Session>> {
    use super::super::oauth;
    let host = val(c, "/imapHost");
    if c["google"] == true
        || matches!(
            host.to_ascii_lowercase().as_str(),
            "imap.gmail.com" | "imap.googlemail.com"
        )
    {
        return Ok(None);
    }
    if (c["oauth"]["expiresAt"].is_number() || c["oauth"]["refreshToken"].is_string())
        && !oauth::usable(&c["oauth"])
    {
        io.refresh(c, false, |config| {
            let refresh = config["oauth"]["refreshToken"]
                .as_str()
                .ok_or("Missing refresh token")?;
            // Use only the issuer configured for this account. Never send an
            // arbitrary IMAP credential to the Microsoft or Google endpoints.
            let endpoint = config["oauth"]["tokenEndpoint"]
                .as_str()
                .ok_or("Missing OAuth token endpoint")?;
            let client = config["clientId"].as_str().ok_or("Missing client ID")?;
            let token = oauth::exchange(
                env,
                endpoint,
                "IMAP",
                "Reconnect this account",
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                    ("client_id", client),
                ],
            )?;
            let prev_scope = config["oauth"]["scope"].as_str();
            let mut fresh = oauth::credentials_with_scope(&token, Some(refresh), prev_scope)?;
            fresh["tokenEndpoint"] = json!(endpoint);
            Ok(fresh)
        })?;
    }
    let port = 4190;
    #[cfg(test)]
    let port = c["testEnv"]["sievePort"].as_u64().unwrap_or(port as u64) as u16;
    let mut connection = Stream::connect(&host, port);
    for delay in [100, 300] {
        if connection.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(delay));
        connection = Stream::connect(&host, port);
    }
    let tcp = connection.map_err(|e| -> Box<dyn std::error::Error> {
        if c["provider"] == "proton" {
            "Manage filters in Proton".into()
        } else {
            e
        }
    })?;
    let timeout = OPERATION_TIMEOUT;
    #[cfg(test)]
    let timeout = c["testEnv"]["sieveTimeoutMs"]
        .as_u64()
        .map(Duration::from_millis)
        .unwrap_or(timeout);
    let deadline = Instant::now() + timeout;
    let mut s = Session {
        io: BufReader::new(DeadlineStream {
            inner: Stream::Plain(tcp),
            deadline,
        }),
        deadline,
        extensions: String::new(),
        check_script: false,
    };
    if !s
        .response()?
        .iter()
        .any(|l| l.eq_ignore_ascii_case("\"STARTTLS\""))
    {
        return Ok(None);
    }
    if !s.io.buffer().is_empty() {
        return Err("Unexpected data before STARTTLS".into());
    }
    s.command("STARTTLS")?;
    if !s.io.buffer().is_empty() {
        return Err("Unexpected data before STARTTLS".into());
    }
    let tcp = s.io.into_inner().into_inner().into_plain()?;
    let Some(rem) = s.deadline.checked_duration_since(Instant::now()) else {
        return Err("ManageSieve operation timed out".into());
    };
    tcp.set_read_timeout(Some(rem.min(SOCKET_TIMEOUT)))?;
    tcp.set_write_timeout(Some(rem.min(SOCKET_TIMEOUT)))?;
    s.io = BufReader::new(DeadlineStream {
        inner: Stream::tls(tcp, &host, imap::tls(c)?)?,
        deadline: s.deadline,
    });
    let mut sasl = String::new();
    for line in s.response()? {
        let (key, rest) = string(&line)?;
        match key.to_ascii_uppercase().as_str() {
            "VERSION" => s.check_script = true,
            "SASL" => sasl = string(rest)?.0.to_ascii_uppercase(),
            "SIEVE" => s.extensions = string(rest)?.0.to_ascii_lowercase(),
            _ => {}
        }
    }
    let user = val(c, "/username");
    let token = c["oauth"]["accessToken"].as_str().unwrap_or_default();
    let supports = |m: &str| sasl.split_whitespace().any(|x| x == m);
    let (mech, auth) = if !token.is_empty() && supports("XOAUTH2") {
        (
            "XOAUTH2",
            format!("user={user}\x01auth=Bearer {token}\x01\x01"),
        )
    } else if !token.is_empty() && supports("OAUTHBEARER") {
        (
            "OAUTHBEARER",
            format!(
                "n,a={},\x01auth=Bearer {token}\x01\x01",
                user.replace('=', "=3D").replace(',', "=2C")
            ),
        )
    } else if supports("PLAIN") && c["password"].is_string() {
        (
            "PLAIN",
            format!("\0{user}\0{}", c["password"].as_str().unwrap_or_default()),
        )
    } else {
        return Err("No compatible ManageSieve sign-in method".into());
    };
    {
        let auth = Zeroizing::new(auth);
        let encoded = Zeroizing::new(STANDARD.encode(auth.as_bytes()));
        let w = s.io.get_mut();
        write!(w, "AUTHENTICATE \"{mech}\" ")?;
        if encoded.len() > 1024 {
            write!(w, "{{{}+}}\r\n{}\r\n", encoded.len(), encoded.as_str())?;
        } else {
            write!(w, "\"{}\"\r\n", encoded.as_str())?;
        }
        w.flush()?;
    }
    s.responses(true)?;
    Ok(Some(s))
}
impl Session {
    fn line(&mut self) -> Result<String> {
        let mut l = String::new();
        self.io.by_ref().take(65536).read_line(&mut l)?;
        Ok(l.strip_suffix("\r\n")
            .ok_or("Incomplete ManageSieve response")?
            .to_owned())
    }
    fn response(&mut self) -> Result<Vec<String>> {
        self.responses_capped(false, LIMIT)
    }
    fn responses(&mut self, auth: bool) -> Result<Vec<String>> {
        self.responses_capped(auth, LIMIT)
    }
    fn responses_capped(&mut self, auth: bool, budget: usize) -> Result<Vec<String>> {
        let cap = budget.min(LIMIT);
        let mut lines = vec![];
        let mut size = 0usize;
        let mut literals = 0usize;
        loop {
            let mut cur = self.line()?;
            let mut status = cur
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_uppercase();
            let mut built = String::new();
            // Canonicalize each literal to a single quoted token linearly so
            // chained literals stay O(N) and bounded. Preserve literal bodies
            // beginning with quotes without interpreting their contents.
            while let Some((prefix, len)) = cur
                .strip_suffix('}')
                .and_then(|v| v.rsplit_once('{'))
                .filter(|(p, _)| (built.is_empty() && p.is_empty()) || p.ends_with(' '))
                .and_then(|(p, n)| {
                    n.trim_end_matches('+')
                        .parse::<usize>()
                        .ok()
                        .map(|len| (p, len))
                })
            {
                literals += 1;
                if literals > MAX_LITERALS {
                    return Err("Too many ManageSieve literals".into());
                }
                let needed = size
                    .saturating_add(built.len())
                    .saturating_add(prefix.len())
                    .saturating_add(len)
                    .saturating_add(2);
                if len > cap || needed > cap {
                    return Err("Script too large".into());
                }
                if built.is_empty() && prefix.is_empty() {
                    status.clear()
                }
                let mut bytes = vec![0; len];
                self.io.read_exact(&mut bytes)?;
                let value = String::from_utf8(bytes)?;
                built.push_str(prefix);
                built.push('"');
                for ch in value.chars() {
                    if ch == '\\' || ch == '"' {
                        built.push('\\');
                    }
                    built.push(ch);
                }
                built.push('"');
                if size.saturating_add(built.len()) > cap {
                    return Err("Script too large".into());
                }
                cur = self.line()?;
            }
            built.push_str(&cur);
            match status.as_str() {
                "OK" => return Ok(lines),
                "NO" => return Err(ExplicitNo(built).into()),
                "BYE" => return Err(built.into()),
                _ => {}
            }
            if auth {
                let w = self.io.get_mut();
                w.write_all(b"\"*\"\r\n")?;
                w.flush()?;
                return Err("ManageSieve authentication failed".into());
            }
            size = size.saturating_add(built.len()).saturating_add(1);
            if size > cap {
                return Err("ManageSieve response too large".into());
            }
            lines.push(built)
        }
    }
    fn command(&mut self, line: &str) -> Result<Vec<String>> {
        self.command_capped(line, LIMIT)
    }
    fn command_capped(&mut self, line: &str, budget: usize) -> Result<Vec<String>> {
        let w = self.io.get_mut();
        write!(w, "{line}\r\n")?;
        w.flush()?;
        self.responses_capped(false, budget)
    }
    fn names(&mut self) -> Result<Vec<(String, bool)>> {
        self.command("LISTSCRIPTS")?
            .iter()
            .map(|l| {
                let (name, rest) = string(l)?;
                Ok((name, rest.eq_ignore_ascii_case("ACTIVE")))
            })
            .collect()
    }
    fn read(&mut self, name: &str, active: bool, budget: usize) -> Result<Value> {
        let mut lines = self.command_capped(&format!("GETSCRIPT {}", quoted(name)?), budget)?;
        let script = lines.pop().ok_or("Missing script")?;
        let script = if script.starts_with('"') {
            string(&script)?.0
        } else {
            script
        };
        Ok(
            json!({"script":script,"id":name,"enabled":active,"structured":crate::server_rules::Script::parse(&script).is_ok()}),
        )
    }
    fn write_mutation(&mut self, id: &str, activating: bool, cmd: &str) -> Result<()> {
        let w = self.io.get_mut();
        if let Err(e) = write!(w, "{cmd}\r\n").and_then(|_| w.flush()) {
            return Err(OutcomeUnknown {
                id: id.to_owned(),
                activating,
                error: e.to_string(),
            }
            .into());
        }
        match self.responses_capped(false, LIMIT) {
            Ok(_) => Ok(()),
            Err(e) if e.is::<ExplicitNo>() => Err(e),
            Err(e) => Err(OutcomeUnknown {
                id: id.to_owned(),
                activating,
                error: e.to_string(),
            }
            .into()),
        }
    }
    fn put(&mut self, name: &str, script: &str) -> Result<()> {
        self.check(script)
            .map_err(|e| -> Box<dyn std::error::Error> { PreWriteError(e).into() })?;
        let q = quoted(name)
            .map_err(|e| -> Box<dyn std::error::Error> { PreWriteError(e).into() })?;
        let cmd = format!("PUTSCRIPT {q} {{{}+}}\r\n{script}", script.len());
        self.write_mutation(name, false, &cmd)
    }
}
impl ServerRules for Session {
    fn capabilities(&self) -> Value {
        json!({"sieve":self.extensions,"singleActive":true,"checkScript":self.check_script})
    }
    fn list(&mut self) -> Result<Vec<Value>> {
        let names = self.names()?;
        if names.len() > MAX_SCRIPTS {
            return Err("Too many Sieve scripts".into());
        }
        let mut out = Vec::with_capacity(names.len());
        let mut remaining = LIMIT;
        for (n, a) in names {
            let item = self.read(&n, a, remaining)?;
            let used = item["script"].as_str().map_or(0, str::len).saturating_add(n.len());
            if used > remaining {
                return Err("ManageSieve response too large".into());
            }
            remaining -= used;
            out.push(item);
        }
        Ok(out)
    }
    fn get(&mut self, id: &str) -> Result<Value> {
        let (_, active) = self
            .names()?
            .into_iter()
            .find(|(n, _)| n == id)
            .ok_or(Changed)?;
        self.read(id, active, LIMIT)
    }
    fn check(&mut self, s: &str) -> Result<()> {
        if !self.check_script {
            return Ok(());
        }
        self.command(&format!("CHECKSCRIPT {{{}+}}\r\n{s}", s.len()))?;
        Ok(())
    }
    fn create(&mut self, r: &Value) -> Result<Option<String>> {
        let name = val(r, "/id");
        if self
            .names()
            .map_err(|e| -> Box<dyn std::error::Error> { PreWriteError(e).into() })?
            .iter()
            .any(|(n, _)| n == &name)
        {
            return Err(Changed.into());
        }
        self.put(&name, &val(r, "/script"))?;
        Ok((!name.is_empty()).then_some(name))
    }
    fn update(&mut self, old: &Value, patch: &Value) -> Result<()> {
        let script = patch["script"]
            .as_str()
            .ok_or_else(|| PreWriteError("Missing script".into()))?;
        self.put(identity(old), script)
    }
    fn delete(&mut self, id: &str) -> Result<()> {
        let q = quoted(id)
            .map_err(|e| -> Box<dyn std::error::Error> { PreWriteError(e).into() })?;
        let cmd = format!("DELETESCRIPT {q}");
        self.write_mutation(id, false, &cmd)
    }
    fn reorder(&mut self, _: &str, _: u64) -> Result<()> {
        Err("Only one Sieve script can be active.".into())
    }
    fn set_enabled(&mut self, id: &str, on: bool) -> Result<()> {
        let cmd = if !on {
            // Never send SETACTIVE "" unless `id` is actually the currently active script.
            let is_active = self
                .names()
                .map_err(|e| -> Box<dyn std::error::Error> { PreWriteError(e).into() })?
                .into_iter()
                .any(|(n, a)| n == id && a);
            if !is_active {
                return Ok(());
            }
            "SETACTIVE \"\"".to_owned()
        } else {
            let q = quoted(id)
                .map_err(|e| -> Box<dyn std::error::Error> { PreWriteError(e).into() })?;
            format!("SETACTIVE {q}")
        };
        self.write_mutation(id, on, &cmd)
    }
    fn active_id(&mut self) -> Result<Option<String>> {
        Ok(self
            .names()?
            .into_iter()
            .find(|(_, active)| *active)
            .map(|(name, _)| name))
    }
}
