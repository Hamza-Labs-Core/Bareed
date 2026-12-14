use super::*;
use crate::provider::{imap, net::Stream};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::io::{BufRead, BufReader, Read, Write};
const LIMIT: usize = 8 * 1024 * 1024;
struct Session {
    io: BufReader<Stream>,
    extensions: String,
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
pub(in crate::provider) fn run(c: &Value, change: &Value) -> Result<Value> {
    let host = val(c, "/imapHost");
    if c["google"] == true
        || matches!(
            host.to_ascii_lowercase().as_str(),
            "imap.gmail.com" | "imap.googlemail.com"
        )
    {
        return Ok(json!({"unsupported":true}));
    }
    let port = 4190;
    #[cfg(test)]
    let port = c["testEnv"]["sievePort"].as_u64().unwrap_or(port as u64) as u16;
    let Ok(tcp) = Stream::connect(&host, port) else {
        return Ok(json!({"unsupported":true}));
    };
    let mut s = Session {
        io: BufReader::new(Stream::Plain(tcp)),
        extensions: String::new(),
    };
    if !s
        .response()?
        .iter()
        .any(|l| l.eq_ignore_ascii_case("\"STARTTLS\""))
    {
        return Ok(json!({"unsupported":true}));
    }
    s.command("STARTTLS")?;
    let tcp = s.io.into_inner().into_plain()?;
    s.io = BufReader::new(Stream::tls(tcp, &host, imap::tls(c)?)?);
    let mut sasl = String::new();
    for line in s.response()? {
        let (key, rest) = string(&line)?;
        match key.to_ascii_uppercase().as_str() {
            "SASL" => sasl = string(rest)?.0.to_ascii_uppercase(),
            "SIEVE" => s.extensions = string(rest)?.0.to_ascii_lowercase(),
            _ => {}
        }
    }
    let user = val(c, "/username");
    let token = val(c, "/oauth/accessToken");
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
        ("PLAIN", format!("\0{user}\0{}", val(c, "/password")))
    } else {
        return Err("No compatible ManageSieve sign-in method".into());
    };
    s.command(&format!(
        "AUTHENTICATE \"{mech}\" \"{}\"",
        STANDARD.encode(auth)
    ))?;
    execute(&mut s, change)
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
        let mut lines = vec![];
        let mut size = 0;
        loop {
            let mut l = self.line()?;
            let mut status = l
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_uppercase();
            if let Some(n) = l
                .strip_suffix('}')
                .and_then(|s| s.rsplit_once('{'))
                .and_then(|(_, n)| n.trim_end_matches('+').parse::<usize>().ok())
            {
                if n > LIMIT {
                    return Err("Script too large".into());
                }
                let mut bytes = vec![0; n];
                self.io.read_exact(&mut bytes)?;
                let tail = self.line()?;
                if l.starts_with('{') {
                    status.clear();
                    l = String::from_utf8(bytes)?;
                    if !tail.is_empty() {
                        l = format!("{} {tail}", quoted(&l)?)
                    }
                } else {
                    l.push_str(&String::from_utf8(bytes)?);
                    l.push_str(&tail)
                }
            }
            match status.as_str() {
                "OK" => return Ok(lines),
                "NO" | "BYE" => return Err(l.into()),
                _ => {}
            }
            size += l.len() + 1;
            if size > LIMIT {
                return Err("ManageSieve response too large".into());
            }
            lines.push(l)
        }
    }
    fn command(&mut self, line: &str) -> Result<Vec<String>> {
        let w = self.io.get_mut();
        write!(w, "{line}\r\n")?;
        w.flush()?;
        self.response()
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
    fn read(&mut self, name: &str, active: bool) -> Result<Value> {
        let mut lines = self.command(&format!("GETSCRIPT {}", quoted(name)?))?;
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
    fn put(&mut self, name: &str, script: &str) -> Result<()> {
        self.check(script)?;
        self.command(&format!(
            "PUTSCRIPT {} {{{}+}}\r\n{script}",
            quoted(name)?,
            script.len()
        ))?;
        Ok(())
    }
}
impl ServerRules for Session {
    fn capabilities(&self) -> Value {
        json!({"sieve":self.extensions,"singleActive":true})
    }
    fn list(&mut self) -> Result<Vec<Value>> {
        self.names()?
            .into_iter()
            .map(|(n, a)| self.read(&n, a))
            .collect()
    }
    fn get(&mut self, id: &str) -> Result<Value> {
        let (_, active) = self
            .names()?
            .into_iter()
            .find(|(n, _)| n == id)
            .ok_or(Changed)?;
        self.read(id, active)
    }
    fn check(&mut self, s: &str) -> Result<()> {
        self.command(&format!("CHECKSCRIPT {{{}+}}\r\n{s}", s.len()))?;
        Ok(())
    }
    fn create(&mut self, r: &Value) -> Result<()> {
        let name = val(r, "/id");
        if self.names()?.iter().any(|(n, _)| n == &name) {
            return Err(Changed.into());
        }
        self.put(&name, &val(r, "/script"))
    }
    fn update(&mut self, old: &Value, patch: &Value) -> Result<()> {
        self.put(
            identity(old),
            patch["script"].as_str().ok_or("Missing script")?,
        )
    }
    fn delete(&mut self, id: &str) -> Result<()> {
        self.command(&format!("DELETESCRIPT {}", quoted(id)?))?;
        Ok(())
    }
    fn reorder(&mut self, _: &str, _: u64) -> Result<()> {
        Err("Only one Sieve script can be active.".into())
    }
    fn set_enabled(&mut self, id: &str, on: bool) -> Result<()> {
        self.command(&format!(
            "SETACTIVE {}",
            if on { quoted(id)? } else { "\"\"".into() }
        ))?;
        Ok(())
    }
}
