//! Loopback mail and HTTP servers for tests. Nothing here touches the network
//! beyond 127.0.0.1.
use rustls::{
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig, ServerConnection, StreamOwned,
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
};

/// A self-signed certificate like the one Proton Mail Bridge exports.
pub struct Cert {
    pub pem: String,
    pub server: Arc<ServerConfig>,
}
pub fn cert() -> Cert {
    let ck = rcgen::generate_simple_self_signed(vec!["Example Bridge".into(), "localhost".into()]).unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
    let server = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![ck.cert.der().clone()], key)
        .unwrap();
    Cert {
        pem: ck.cert.pem(),
        server: Arc::new(server),
    }
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ServerConnection, TcpStream>>),
}
impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(b),
            Stream::Tls(s) => s.read(b),
        }
    }
}
impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(b),
            Stream::Tls(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}
pub struct Conn {
    r: Option<BufReader<Stream>>,
    tls: Arc<ServerConfig>,
}
impl Conn {
    pub fn line(&mut self) -> Option<String> {
        let mut l = String::new();
        match self.r.as_mut()?.read_line(&mut l) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(l),
        }
    }
    pub fn read_exact(&mut self, n: usize) -> Vec<u8> {
        let mut b = vec![0; n];
        self.r.as_mut().unwrap().read_exact(&mut b).unwrap();
        b
    }
    pub fn send(&mut self, data: &[u8]) {
        let s = self.r.as_mut().unwrap().get_mut();
        let _ = s.write_all(data);
        let _ = s.flush();
    }
    pub fn say(&mut self, line: &str) {
        self.send(format!("{line}\r\n").as_bytes());
    }
    pub fn is_tls(&self) -> bool {
        matches!(self.r.as_ref().map(|r| r.get_ref()), Some(Stream::Tls(_)))
    }
    pub fn secure(&mut self) {
        let Stream::Plain(tcp) = self.r.take().unwrap().into_inner() else { panic!("already TLS") };
        let conn = ServerConnection::new(self.tls.clone()).unwrap();
        self.r = Some(BufReader::new(Stream::Tls(Box::new(StreamOwned::new(conn, tcp)))));
    }
    /// Drops the connection without a reply, like a network failure.
    pub fn drop_connection(&mut self) {
        if let Some(r) = self.r.take() {
            match r.into_inner() {
                Stream::Plain(s) => drop(s.shutdown(std::net::Shutdown::Both)),
                Stream::Tls(s) => drop(s.sock.shutdown(std::net::Shutdown::Both)),
            }
        }
    }
    /// Sends a clean TLS close_notify and closes the socket (triggers clean EOF).
    pub fn close_tls(&mut self) {
        if let Some(r) = self.r.take() {
            match r.into_inner() {
                Stream::Plain(s) => drop(s.shutdown(std::net::Shutdown::Both)),
                Stream::Tls(mut s) => {
                    s.conn.send_close_notify();
                    let _ = s.conn.write_tls(&mut s.sock);
                    let _ = s.sock.flush();
                    drop(s.sock.shutdown(std::net::Shutdown::Both));
                }
            }
        }
    }
}
/// Serves each accepted connection on its own thread; returns the port.
pub fn serve(tls: Arc<ServerConfig>, implicit: bool, handler: impl Fn(Conn) + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let (handler, tls) = (handler.clone(), tls.clone());
            std::thread::spawn(move || {
                let mut c = Conn {
                    r: Some(BufReader::new(Stream::Plain(s))),
                    tls,
                };
                if implicit {
                    c.secure();
                }
                handler(c)
            });
        }
    });
    port
}

#[derive(Default)]
pub struct ImapState {
    pub large_inbox: u32,
    pub work_uids: Vec<u32>,
    pub disconnect_at_one: bool,
    pub body_size: Option<u64>,
    /// The RFC822.SIZE a scan is told for these UIDs.
    pub sizes: std::collections::BTreeMap<u32, u64>,
    pub inbox_validity: Option<u64>,
    pub modseq: Option<u64>,
    pub xoauth: Vec<String>,
    pub reject_all: bool,
    pub repeat_challenge: bool,
    pub seen: bool,
    pub login_tls: Option<bool>,
    pub moved_to: Option<String>,
    pub snoozed_folder: bool,
    pub gone: bool,
    pub appended: Vec<u8>,
    /// Copies APPENDed to Sent.
    pub appends: usize,
    /// UIDs a search by Message-ID finds in "Sent Mail": the server's own copy.
    pub sent_copies: Vec<u32>,
    /// The server's own copy shows up only while Bareed saves its one.
    pub late_sent_copy: bool,
    /// The connection drops at APPEND.
    pub drop_at_append: bool,
    /// APPEND to Sent answers with the copy's number (APPENDUID 99 41), and a
    /// search by Message-ID then finds it.
    pub append_uid: bool,
    /// Optional hook called at the start of APPEND (with the state lock dropped).
    pub on_append: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    pub logged_out: bool,
    pub scan_failure: &'static str,
    /// The server acknowledges STORE but forgets the flag.
    pub forget_flags: bool,
    /// More LIST lines after the fixture's own, such as `(\Junk) "/" "Bulk"`.
    pub listed: Vec<String>,
    /// Mailboxes CREATEd, in order; each is listed from then on.
    pub created: Vec<String>,
    /// The personal namespace (prefix, delimiter), offered with NAMESPACE.
    pub namespace: Option<(String, String)>,
    /// CREATE answers NO.
    pub refuse_create: bool,
    /// The tagged answer to CREATE instead of OK, such as `NO [ALREADYEXISTS] ...`.
    pub create_reply: Option<String>,
    /// Tagged answers to successive UID MOVE commands instead of OK, such
    /// as `NO [INUSE] Mailbox busy`; each is used once.
    pub move_replies: std::collections::VecDeque<String>,
    /// Optional partial-success actions paired with the next `move_replies`
    /// entry: `(relocate_server_side, untagged_lines)`. When `relocate_server_side`
    /// is true, moves the invoice to the destination before sending `untagged_lines`
    /// and the tagged error (simulating RFC 6851 §3.3 COPYUID/EXPUNGE/VANISHED then NO).
    pub move_partial: std::collections::VecDeque<(bool, Vec<String>)>,
    /// Every UID MOVE received, as its destination.
    pub moves: Vec<String>,
    /// A MOVE that goes through takes the invoice to its destination.
    pub relocate: bool,
    /// After relocating on UID MOVE, drop the connection before sending OK (lost ack).
    pub drop_after_move: bool,
    /// The invoice is in this folder (UID 12, or `elsewhere_uid`) instead of INBOX (UID 7).
    pub elsewhere: Option<String>,
    /// Optional UID override for `elsewhere` (defaults to 12).
    pub elsewhere_uid: Option<u32>,
    /// Optional UID assigned by the next non-INBOX UID MOVE (also updates `elsewhere_uid`).
    pub next_move_uid: Option<u32>,
    /// The invoice was deleted.
    pub deleted: bool,
    /// More messages: (folder, UID, MIME, INTERNALDATE).
    pub extra: Vec<(String, u32, Vec<u8>, String)>,
    /// Each FETCH answer starts with an unasked one for another message
    /// (UID 99), as servers send for flag changes.
    pub unsolicited: bool,
    /// LIST answers with exactly these lines instead of the fixture's own
    /// (with `listed` and `created`), such as none at all.
    pub list_only: Option<Vec<String>>,
    /// Queued per-call LIST responses (popped one per LIST command when non-empty).
    pub list_replies: std::collections::VecDeque<Vec<String>>,
    /// EXAMINE and SELECT of these folders answer NO.
    pub refuse_open: Vec<String>,
    /// FETCH of headers answers without the headers.
    pub headerless: bool,
    /// FETCH of headers answers without INTERNALDATE for these UIDs.
    pub undated: Vec<u32>,
    /// UID FETCH containing this UID drops the connection immediately (before end-of-folder).
    pub disconnect_on_fetch_uid: Option<u32>,
    /// The tagged answer to opening a folder of `refuse_open`, instead of
    /// `NO [SERVERBUG] ...`.
    pub refuse_open_reply: Option<String>,
    /// The connection drops at a search by Message-ID.
    pub hang_up_on_lookup: bool,
    /// UID SEARCH HEADER Message-ID answers with a malformed/missing SEARCH line.
    pub odd_search: bool,
    /// Tagged answer to UID STORE instead of OK, such as `NO [NOPERM] ...`.
    pub store_reply: Option<String>,
    /// Runs once, before the server answers the first FETCH of whole
    /// messages: a test acts there while a sync waits for mail.
    pub on_body_fetch: Option<Box<dyn FnOnce() + Send>>,
    /// When true, advertises PERMANENTFLAGS (\Seen \Flagged \*) and persists custom keywords.
    pub allow_keywords: bool,
    pub refuse_store: bool,
    pub store_error: Option<&'static str>,
    pub select_error: Option<&'static str>,
    pub vanish_after_store: bool,
    pub readonly: bool,
    pub refuse_select: bool,
    pub selects: usize,
    /// Optional override for the SELECT PERMANENTFLAGS response:
    /// `None` uses `allow_keywords`; `Some(None)` omits PERMANENTFLAGS;
    /// `Some(Some(flags))` sends `* OK [PERMANENTFLAGS (<flags>)]`.
    pub permanent_flags_override: Option<Option<String>>,
    /// When true, `-FLAGS` removes keywords only on exact case match.
    pub exact_remove_case: bool,
    pub keywords: std::collections::BTreeSet<String>,
    pub stored: Vec<String>,
    pub commands: Vec<String>,
    pub bulk_trash: bool,
    pub archive_list: Option<Vec<&'static str>>,
    pub omit_copyuid: bool,
    pub gmail_extension: bool,
    pub omit_gmail_id: bool,
    pub inbox_gone: bool,
    pub archive_missing: bool,
    pub disconnect_archive_search_once: bool,
    pub no_uidplus: bool,
    pub no_move: bool,
    pub expunged: bool,
    pub interrupt_expunge: bool,
    pub deleted_uids: std::collections::BTreeSet<u32>,
}
impl ImapState {
    /// Where the invoice is and its UID there.
    fn invoice(&self) -> Option<(&str, u32)> {
        match (&self.elsewhere, self.deleted) {
            (_, true) => None,
            (Some(f), _) => Some((f.as_str(), self.elsewhere_uid.unwrap_or(12))),
            (None, _) => Some(("INBOX", 7)),
        }
    }
    /// Every message the server has: (folder, UID, MIME, INTERNALDATE).
    pub fn messages(&self) -> Vec<(String, u32, Vec<u8>, String)> {
        let mut out: Vec<_> = self
            .invoice()
            .map(|(f, uid)| (f.to_owned(), uid, INVOICE.to_vec(), INVOICE_DATE.to_owned()))
            .into_iter()
            .collect();
        out.extend(self.extra.iter().cloned());
        // RFC 3501: UIDs in any mailbox are strictly ascending with sequence numbers.
        out.sort_by_key(|(_, uid, _, _)| *uid);
        out
    }
}
pub const INVOICE_DATE: &str = "10-Dec-2026 08:00:00 +0000";
pub const INVOICE: &[u8] = b"From: Bills <bills@example.test>\r\nSubject: Invoice-07.pdf\r\nMessage-ID: <invoice-07@example.test>\r\n\r\nAmount due";
/// One INBOX message (UID 7, UIDVALIDITY 42) and an empty Archive.
pub fn imap(tls: Arc<ServerConfig>, state: Arc<Mutex<ImapState>>) -> u16 {
    serve(tls, false, move |mut c| {
        c.say("* OK local IMAP");
        let mut selected = String::new();
        while let Some(data) = c.line() {
            let parts: Vec<&str> = data.trim().splitn(3, ' ').collect();
            let (tag, cmd, rest) = (parts[0], parts.get(1).copied().unwrap_or("").to_uppercase(), parts.get(2).copied().unwrap_or(""));
            let sub = rest.split(' ').next().unwrap_or("").to_uppercase();
            let mut s = state.lock().unwrap();
            s.commands.push(format!("{cmd} {rest}"));
            let current_flags = |s: &ImapState| -> String {
                let mut list: Vec<String> = vec![];
                if s.seen {
                    list.push(r"\Seen".into());
                }
                for kw in &s.keywords {
                    list.push(kw.clone());
                }
                list.join(" ")
            };
            match (cmd.as_str(), sub.as_str()) {
                ("CAPABILITY", _) => {
                    let mut caps = vec!["IMAP4rev1", "STARTTLS"];
                    if !s.no_uidplus {
                        caps.push("UIDPLUS");
                    }
                    if !s.no_move {
                        caps.push("MOVE");
                    }
                    if s.modseq.is_some() {
                        caps.push("CONDSTORE");
                    }
                    if s.gmail_extension {
                        caps.push("X-GM-EXT-1");
                    }
                    if s.namespace.is_some() {
                        caps.push("NAMESPACE");
                    }
                    c.say(&format!("* CAPABILITY {}", caps.join(" ")));
                }
                ("NAMESPACE", _) => {
                    if let Some((prefix, delim)) = &s.namespace {
                        c.say(&format!(r#"* NAMESPACE (("{prefix}" "{delim}")) NIL NIL"#));
                    }
                }
                ("STARTTLS", _) => {
                    c.say(&format!("{tag} OK begin TLS"));
                    drop(s);
                    c.secure();
                    continue;
                }
                ("AUTHENTICATE", "XOAUTH2") => {
                    assert!(c.is_tls());
                    s.xoauth.push(rest.to_owned());
                    if s.reject_all || s.xoauth.len() == 1 {
                        c.say("+ eyJzdGF0dXMiOiI0MDEifQ==");
                        assert_eq!(c.line().as_deref(), Some("\r\n"));
                        if s.repeat_challenge {
                            c.say("+ again");
                            assert_eq!(c.line().as_deref(), Some("*\r\n"));
                            return;
                        }
                        c.say(&format!("{tag} NO [AUTHENTICATIONFAILED] expired"));
                        continue;
                    }
                }
                ("LOGIN", _) => s.login_tls = Some(c.is_tls()),
                ("LIST", _) if !s.list_replies.is_empty() => {
                    for line in s.list_replies.pop_front().unwrap() {
                        c.say(&format!("* LIST {line}"));
                    }
                }
                ("LIST", _) if s.list_only.is_some() => {
                    for line in s.list_only.clone().unwrap() {
                        c.say(&format!("* LIST {line}"));
                    }
                }
                ("CREATE", _) if rest.contains("Denied") => {
                    c.say(&format!("{tag} NO Cannot create mailbox"));
                    continue;
                }
                ("CREATE", _) if rest.contains("Snoozed") => {
                    if s.snoozed_folder {
                        c.say(&format!("{tag} NO Cannot create mailbox"));
                        continue;
                    }
                    s.snoozed_folder = true;
                }
                ("APPEND", _) => {
                    if let Some(hook) = s.on_append.clone() {
                        drop(s);
                        hook();
                        s = state.lock().unwrap();
                    }
                    if s.drop_at_append {
                        c.drop_connection();
                        return;
                    }
                    assert!(rest.starts_with(r#""Sent Mail" (\Seen) "#));
                    let n = rest.rsplit_once('{').unwrap().1.trim_end_matches('}').parse().unwrap();
                    c.say("+ ready");
                    s.appended = c.read_exact(n);
                    c.line();
                    s.appends += 1;
                    if s.late_sent_copy {
                        s.sent_copies = vec![40, 41];
                        c.say(&format!("{tag} OK [APPENDUID 99 41] saved"));
                        continue;
                    }
                    if s.append_uid {
                        s.sent_copies.push(41);
                        c.say(&format!("{tag} OK [APPENDUID 99 41] saved"));
                        continue;
                    }
                }
                ("LIST", _) => {
                    if s.snoozed_folder {
                        c.say(r#"* LIST (\HasNoChildren) "/" "Folders/Snoozed""#);
                    }
                    if !s.work_uids.is_empty() {
                        c.say(r#"* LIST () "/" "Labels/Work""#);
                    }
                    if s.bulk_trash {
                        c.say(r#"* LIST (\Trash) "/" "Papierkorb""#);
                        c.say(r#"* LIST () "/" "Junk""#);
                        c.say(r#"* LIST () "/" "Labels/Work""#);
                    }
                    c.say(r#"* LIST (\HasNoChildren) "/" "INBOX""#);
                    if let Some(rows) = &s.archive_list {
                        for row in rows {
                            c.say(row);
                        }
                    } else {
                        c.say(r#"* LIST (\HasNoChildren \Archive) "/" "Archive""#);
                    }
                    c.say(r#"* LIST (\Noselect) "/" "Labels""#);
                    for line in &s.listed {
                        c.say(&format!("* LIST {line}"));
                    }
                    let delim = s.namespace.as_ref().map_or("/", |n| n.1.as_str());
                    for name in &s.created {
                        c.say(&format!(r#"* LIST (\HasNoChildren) "{delim}" "{name}""#));
                    }
                }
                ("CREATE", _) if s.refuse_create => {
                    c.say(&format!("{tag} NO [CANNOT] Mailbox can't be created"));
                    continue;
                }
                ("CREATE", _) if s.create_reply.is_some() => {
                    c.say(&format!("{tag} {}", s.create_reply.clone().unwrap()));
                    continue;
                }
                ("CREATE", _) => s.created.push(rest.trim().trim_matches('"').to_owned()),
                ("SELECT" | "EXAMINE", _) if s.refuse_open.iter().any(|f| *f == rest.trim_matches('"')) => {
                    let reply = s.refuse_open_reply.clone().unwrap_or_else(|| "NO [SERVERBUG] Can't open it now".into());
                    c.say(&format!("{tag} {reply}"));
                    continue;
                }
                ("SELECT", _) if !s.scan_failure.is_empty() => {
                    c.say(&format!("{tag} NO Cannot select"));
                    continue;
                }
                ("EXAMINE", _) if rest.contains("Snoozed") && s.scan_failure == "examine" => {
                    c.say(&format!("{tag} NO Not accessible"));
                    continue;
                }
                ("EXAMINE", _) if s.scan_failure == "disconnect" => {
                    c.drop_connection();
                    return;
                }
                ("UID", "SEARCH") if selected == "Folders/Snoozed" && s.scan_failure == "search" => {
                    c.say(&format!("{tag} BAD Search not supported"));
                    continue;
                }
                ("SELECT" | "EXAMINE", _) => {
                    if cmd == "SELECT" {
                        s.selects += 1;
                        if let Some(error) = s.select_error {
                            c.say(&format!("{tag} {error}"));
                            continue;
                        }
                        if s.refuse_select {
                            c.say(&format!("{tag} NO [NOPERM] insufficient rights"));
                            continue;
                        }
                    }
                    if let Some(seq) = s.modseq {
                        assert!(rest.ends_with(" (CONDSTORE)"));
                        c.say(&format!("* OK [HIGHESTMODSEQ {seq}] changes"));
                    }
                    selected = rest.trim_end_matches(" (CONDSTORE)").trim_matches('"').to_owned();
                    let (n, v) = if selected == "INBOX" && s.large_inbox > 0 {
                        (s.large_inbox as usize, s.inbox_validity.unwrap_or(42))
                    } else if selected == "Labels/Work" && !s.work_uids.is_empty() {
                        (s.work_uids.len(), 99)
                    } else {
                        let n = s.messages().iter().filter(|m| m.0 == selected).count();
                        let v = if selected == "INBOX" {
                            s.inbox_validity.unwrap_or(42)
                        } else {
                            99
                        };
                        (n, v)
                    };
                    c.say(&format!("* {n} EXISTS"));
                    c.say(&format!("* OK [UIDVALIDITY {v}] valid"));
                    match &s.permanent_flags_override {
                        _ if cmd == "EXAMINE" => c.say("* OK [PERMANENTFLAGS ()] read only"),
                        Some(None) => {}
                        Some(Some(flags)) => c.say(&format!("* OK [PERMANENTFLAGS ({flags})] custom")),
                        None if s.allow_keywords => {
                            c.say(r"* OK [PERMANENTFLAGS (\Seen \Flagged \*)] keywords allowed");
                        }
                        None => {
                            c.say(r"* OK [PERMANENTFLAGS (\Seen \Flagged)] limited");
                        }
                    }
                }
                ("UID", "SEARCH") if selected == "Sent Mail" && !s.sent_copies.is_empty() => {
                    let uids: Vec<String> = s.sent_copies.iter().map(u32::to_string).collect();
                    c.say(&format!("* SEARCH {}", uids.join(" ")));
                }
                ("UID", "EXPUNGE") if selected == "Sent Mail" => {
                    let gone: u32 = rest.trim_start_matches("EXPUNGE ").parse().unwrap();
                    s.sent_copies.retain(|u| *u != gone);
                }
                ("UID", "EXPUNGE") if selected == "Papierkorb" => {
                    if s.interrupt_expunge {
                        c.drop_connection();
                        return;
                    }
                    if !s.deleted_uids.is_empty() {
                        for uid in rest.trim_start_matches("EXPUNGE ").split(',') {
                            s.deleted_uids.remove(&uid.parse::<u32>().unwrap());
                        }
                    }
                    s.expunged = true;
                }
                ("UID", "SEARCH") if s.hang_up_on_lookup && rest.to_uppercase().contains("HEADER MESSAGE-ID") => return,
                ("UID", "SEARCH") if s.odd_search && rest.to_uppercase().contains("HEADER MESSAGE-ID") => {
                    // Answers OK with no `* SEARCH` line (incomplete/odd search answer).
                }
                ("UID", "SEARCH") if selected == "INBOX" && s.large_inbox > 0 || selected == "Labels/Work" => {
                    let (lo, hi) = rest.split_whitespace().nth(1).unwrap().split_once(':').unwrap_or(("1", "1"));
                    if lo == "1" && s.disconnect_at_one {
                        s.disconnect_at_one = false;
                        c.drop_connection();
                        return;
                    }
                    let ids = (lo.parse::<u32>().unwrap()..=hi.parse::<u32>().unwrap())
                        .map(|n| if selected == "INBOX" { n } else { s.work_uids[n as usize - 1] })
                        .map(|n| n.to_string())
                        .collect::<Vec<_>>();
                    assert!(ids.len() <= 1024);
                    c.say(&format!("* SEARCH {}\r\n{tag} OK completed", ids.join(" ")));
                    continue;
                }
                ("UID", "FETCH") if selected == "INBOX" && s.large_inbox > 0 || selected == "Labels/Work" => {
                    let mut response = String::new();
                    for uid in rest.split_whitespace().nth(1).unwrap().split(',') {
                        let size = s.body_size.map(|n| format!(" RFC822.SIZE {n}")).unwrap_or_default();
                        let body = if rest.contains("BODY.PEEK[]") {
                            let raw = format!("X-Pm-Internal-Id: {uid}\r\nSubject: item {uid}\r\n\r\nbody");
                            format!(" BODY[] {{{}}}\r\n{raw}", raw.len())
                        } else {
                            String::new()
                        };
                        response.push_str(&format!("* {uid} FETCH (UID {uid} FLAGS (){size}{body})\r\n"));
                    }
                    c.say(&format!("{response}{tag} OK completed"));
                    continue;
                }
                ("UID", "SEARCH") if selected == "Papierkorb" => {
                    if !s.deleted_uids.is_empty() {
                        let uids: Vec<String> = s.deleted_uids.iter().map(u32::to_string).collect();
                        c.say(&format!("* SEARCH {}", uids.join(" ")).trim_end());
                    } else {
                        c.say(if s.expunged { "* SEARCH" } else { "* SEARCH 7" });
                    }
                }
                ("UID", "SEARCH") if selected == "[Gmail]/Alle Nachrichten" && s.disconnect_archive_search_once => {
                    s.disconnect_archive_search_once = false;
                    c.drop_connection();
                    return;
                }
                ("UID", "SEARCH") if selected == "[Gmail]/Alle Nachrichten" && !s.archive_missing => {
                    c.say("* SEARCH 12")
                }
                ("UID", "SEARCH") if selected == "INBOX" && !s.inbox_gone
                    && (rest.contains("X-GM-MSGID") || rest.contains("<same@example.test>")) => c.say("* SEARCH 7"),
                ("UID", "SEARCH") => {
                    let upper = rest.to_uppercase();
                    let all = upper.contains("SEARCH ALL");
                    let seq_range: Option<(usize, usize)> = rest
                        .split_whitespace()
                        .nth(1)
                        .and_then(|tok| tok.split_once(':'))
                        .and_then(|(lo, hi)| Some((lo.parse::<usize>().ok()?, hi.parse::<usize>().ok()?)));
                    let uid_filter: Option<Vec<u32>> = upper.find("SEARCH UID ").map(|pos| {
                        rest[pos + "SEARCH UID ".len()..]
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .split(',')
                            .flat_map(|part| {
                                if let Some((a, b)) = part.split_once(':') {
                                    let a = a.parse::<u32>().unwrap_or(0);
                                    let b = b.parse::<u32>().unwrap_or(0);
                                    (a..=b).collect::<Vec<_>>()
                                } else {
                                    part.parse::<u32>().into_iter().collect::<Vec<_>>()
                                }
                            })
                            .collect()
                    });
                    let words = ["TEXT", "SUBJECT", "FROM", "BODY"].iter().any(|key| upper.starts_with(&format!("SEARCH {key} ")));
                    let wanted = rest
                        .split_once('"')
                        .and_then(|(_, t)| t.rsplit_once('"'))
                        .map(|(id, _)| id.to_ascii_lowercase());
                    let uids: Vec<String> = s
                        .messages()
                        .into_iter()
                        .filter(|m| m.0 == selected)
                        .enumerate()
                        .filter(|(idx, m)| {
                            let seq = idx + 1;
                            all
                                || seq_range.is_some_and(|(lo, hi)| (lo..=hi).contains(&seq))
                                || uid_filter.as_ref().is_some_and(|set| set.contains(&m.1))
                                || wanted.as_ref().is_some_and(|w| {
                                    let text = String::from_utf8_lossy(&m.2);
                                    words && text.to_ascii_lowercase().contains(w.as_str()) || text.lines().any(|line| {
                                        line.split_once(':').is_some_and(|(k, v)| {
                                            k.eq_ignore_ascii_case("message-id")
                                                && v.to_ascii_lowercase().contains(w.as_str())
                                        })
                                    })
                                })
                        })
                        .map(|(_, m)| m.1.to_string())
                        .collect();
                    c.say(&format!("* SEARCH {}", uids.join(" ")).trim_end());
                }
                ("UID", "FETCH") if selected == "Papierkorb" && !s.deleted_uids.is_empty() => {
                    for (n, uid) in s.deleted_uids.iter().enumerate() {
                        if rest
                            .split_whitespace()
                            .nth(1)
                            .unwrap()
                            .split(',')
                            .any(|x| x == uid.to_string())
                        {
                            c.say(&format!(r"* {} FETCH (UID {uid} FLAGS (\Deleted))", n + 1));
                        }
                    }
                }
                ("UID", "FETCH") if s.inbox_gone && selected == "INBOX" => (),
                ("UID", "FETCH") if s.gmail_extension && rest == "FETCH 18 (UID X-GM-MSGID)" => {
                    c.say("* 1 FETCH (UID 18 X-GM-MSGID 9876543210123456789)")
                }
                ("UID", "FETCH") if selected == "[Gmail]/Alle Nachrichten" => {
                    c.say(&format!("* 1 FETCH (UID 12 FLAGS ({}))", current_flags(&s)))
                }
                ("UID", "FETCH") if s.gone && selected == "Folders/Snoozed" => (),
                ("UID", "FETCH") if selected == "Folders/Snoozed" && s.messages().iter().all(|m| m.0 != "Folders/Snoozed") => {
                    c.say("* 1 FETCH (UID 12 FLAGS ())");
                }
                ("UID", "FETCH") => {
                    if s.vanish_after_store && (selected == "INBOX" || selected == "Papierkorb") && rest.ends_with("(FLAGS)") {
                        c.say(&format!("{tag} OK gone"));
                        continue;
                    }
                    let set: Vec<u32> = rest.split(' ').nth(1).unwrap_or("").split(',').filter_map(|u| u.parse().ok()).collect();
                    if s.disconnect_on_fetch_uid.is_some_and(|u| set.contains(&u)) {
                        c.drop_connection();
                        return;
                    }
                    let upper = rest.to_uppercase();
                    if s.unsolicited {
                        c.say("* 9 FETCH (UID 99 FLAGS ())");
                    }
                    if upper.contains("BODY.PEEK[]") {
                        if let Some(hook) = s.on_body_fetch.take() {
                            hook();
                        }
                    }
                    let mut msgs = s.messages();
                    if selected == "Papierkorb" && !s.expunged && msgs.iter().all(|m| m.0 != "Papierkorb") {
                        msgs.push(("Papierkorb".into(), 7, INVOICE.to_vec(), INVOICE_DATE.into()));
                    }
                    for (i, (_, uid, raw, date)) in msgs.into_iter().filter(|m| m.0 == selected && set.contains(&m.1)).enumerate() {
                        let flags = if raw == INVOICE { current_flags(&s) } else { String::new() };
                        let n = i + 1;
                        if upper.ends_with("(UID RFC822.SIZE)") {
                            c.say(&format!("* {n} FETCH (UID {uid} RFC822.SIZE {})",s.body_size.unwrap_or(raw.len() as u64)));
                        } else if let Some(range) = upper.split("BODY.PEEK[]<").nth(1) {
                            let (offset,len) = range.split('>').next().unwrap().split_once('.').unwrap();
                            let start = offset.parse::<usize>().unwrap();
                            let data = &raw[start.min(raw.len())..(start + len.parse::<usize>().unwrap()).min(raw.len())];
                            let asked = if upper.contains("INTERNALDATE") { format!("FLAGS ({flags}) INTERNALDATE \"{date}\" ") } else { String::new() };
                            c.say(&format!("* {n} FETCH (UID {uid} {asked}BODY[]<{start}> {{{}}}",data.len()));
                            c.send(data);
                            c.say(")");
                        } else if upper.contains("X-GM-MSGID") && s.gmail_extension && !s.omit_gmail_id {
                            c.say(&format!("* {n} FETCH (UID {uid} X-GM-MSGID 9876543210123456789 FLAGS ({flags}))"));
                        } else if upper.contains("BODY.PEEK[HEADER.FIELDS") {
                            let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |p| p + 2);
                            let fields_spec = upper
                                .split("BODY.PEEK[HEADER.FIELDS (")
                                .nth(1)
                                .and_then(|s| s.split(')').next())
                                .unwrap_or("");
                            let wanted: Vec<&str> = fields_spec.split_whitespace().collect();
                            let mut filtered = Vec::new();
                            let mut keep = false;
                            for line in raw[..end].split(|&b| b == b'\n') {
                                let line = line.strip_suffix(b"\r").unwrap_or(line);
                                if line.is_empty() {
                                    continue;
                                }
                                if matches!(line[0], b' ' | b'\t') {
                                    if keep {
                                        filtered.extend_from_slice(line);
                                        filtered.extend_from_slice(b"\r\n");
                                    }
                                } else {
                                    let name = line
                                        .split(|&b| b == b':')
                                        .next()
                                        .and_then(|n| std::str::from_utf8(n).ok())
                                        .unwrap_or("")
                                        .trim();
                                    keep = wanted.iter().any(|w| w.eq_ignore_ascii_case(name));
                                    if keep {
                                        filtered.extend_from_slice(line);
                                        filtered.extend_from_slice(b"\r\n");
                                    }
                                }
                            }
                            filtered.extend_from_slice(b"\r\n");
                            c.say(&format!(
                                "* {n} FETCH (UID {uid} BODY[HEADER.FIELDS ({fields_spec})] {{{}}}",
                                filtered.len()
                            ));
                            c.send(&filtered);
                            c.say(")");
                        } else if upper.contains("BODY.PEEK[HEADER]") && s.undated.contains(&uid) {
                            let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |p| p + 4);
                            c.say(&format!("* {n} FETCH (UID {uid} BODY[HEADER] {{{end}}}"));
                            c.send(&raw[..end]);
                            c.say(")");
                        } else if upper.contains("BODY.PEEK[HEADER]") && s.headerless {
                            c.say(&format!("* {n} FETCH (UID {uid} INTERNALDATE \"{date}\")"));
                        } else if upper.contains("BODY.PEEK[HEADER]")
                            && !upper.contains("INTERNALDATE")
                            && !upper.contains("FLAGS")
                        {
                            let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |p| p + 4);
                            c.say(&format!("* {n} FETCH (UID {uid} BODY[HEADER] {{{end}}}"));
                            c.send(&raw[..end]);
                            c.say(")");
                        } else if upper.contains("BODY.PEEK[HEADER]") {
                            let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |p| p + 4);
                            let flag_part = if upper.contains("FLAGS") {
                                format!("FLAGS ({flags}) ")
                            } else {
                                String::new()
                            };
                            c.say(&format!("* {n} FETCH (UID {uid} {flag_part}INTERNALDATE \"{date}\" BODY[HEADER] {{{end}}}"));
                            c.send(&raw[..end]);
                            c.say(")");
                        } else if upper.contains("BODY.PEEK[]") {
                            c.say(&format!("* {n} FETCH (UID {uid} FLAGS ({flags}) INTERNALDATE \"{date}\" BODY[] {{{}}}", raw.len()));
                            c.send(&raw);
                            c.say(")");
                        } else {
                            let size = s.sizes.get(&uid).filter(|_| upper.contains("RFC822.SIZE"))
                                .map(|size| format!(" RFC822.SIZE {size}")).unwrap_or_default();
                            let dated = if upper.contains("INTERNALDATE") && !s.undated.contains(&uid) {
                                format!(" INTERNALDATE \"{date}\"")
                            } else {
                                String::new()
                            };
                            c.say(&format!("* {n} FETCH (UID {uid} FLAGS ({flags}){size}{dated})"));
                        }
                    }
                }
                ("UID", "STORE") => {
                    s.stored.push(rest.to_owned());
                    if let Some(reply) = s.store_reply.clone() {
                        c.say(&format!("{tag} {reply}"));
                        continue;
                    }
                    if selected == "Papierkorb" && !s.deleted_uids.is_empty() {
                        for uid in rest.split_whitespace().nth(1).unwrap().split(',') {
                            s.deleted_uids.insert(uid.parse().unwrap());
                        }
                    }
                    if let Some(error) = s.store_error {
                        c.say(&format!("{tag} {error}"));
                        continue;
                    }
                    if s.vanish_after_store {
                        c.say(&format!("{tag} OK gone"));
                        continue;
                    }
                    if s.refuse_store {
                        c.say(&format!("{tag} NO [CANNOT] Keyword length too long"));
                        continue;
                    }
                    if !s.forget_flags {
                        let add = rest.contains("+FLAGS");
                        let flag = rest
                            .split('(')
                            .nth(1)
                            .and_then(|f| f.split(')').next())
                            .unwrap_or("")
                            .trim();
                        if flag.eq_ignore_ascii_case(r"\Seen") {
                            s.seen = add;
                        } else if !flag.is_empty() && s.allow_keywords {
                            if add {
                                s.keywords.insert(flag.to_owned());
                            } else if s.exact_remove_case {
                                s.keywords.remove(flag);
                            } else {
                                s.keywords.retain(|k| !k.eq_ignore_ascii_case(flag));
                            }
                        }
                        let flags = current_flags(&s);
                        let uid = if selected == "[Gmail]/Alle Nachrichten" { 12 } else { s.invoice().map_or(7, |i| i.1) };
                        c.say(&format!("* 1 FETCH (UID {uid} FLAGS ({flags}))"));
                    }
                }
                ("UID", "COPY") if !rest.contains("1:*") && !s.omit_copyuid => {
                    let uid: u32 = rest.split(' ').find_map(|word| word.parse().ok()).unwrap_or(0);
                    c.say(&format!("* OK [COPYUID 99 {uid} {}] copied", uid + 100));
                }
                ("UID", "MOVE") => {
                    let target = rest.rsplit(' ').next().unwrap_or("").trim_matches('"').to_owned();
                    s.moves.push(target.clone());
                    let src_uid = if selected == "[Gmail]/Alle Nachrichten" || (selected == "Folders/Snoozed" && s.elsewhere.is_none()) {
                        12
                    } else {
                        s.invoice().map_or(7, |i| i.1)
                    };
                    if let Some(reply) = s.move_replies.pop_front() {
                        if let Some((relocate_first, untagged)) = s.move_partial.pop_front() {
                            let dst_uid = if relocate_first {
                                let dst_uid = if target == "INBOX" {
                                    s.elsewhere_uid = None;
                                    7
                                } else if let Some(next) = s.next_move_uid.take() {
                                    s.elsewhere_uid = Some(next);
                                    next
                                } else {
                                    s.elsewhere_uid = Some(12);
                                    12
                                };
                                if s.relocate {
                                    s.elsewhere = Some(target.clone()).filter(|t| t != "INBOX");
                                    if target == "INBOX" {
                                        s.gone = true;
                                    }
                                }
                                s.moved_to = Some(target.clone());
                                dst_uid
                            } else if target == "INBOX" {
                                7
                            } else {
                                12
                            };
                            if untagged.is_empty() && relocate_first {
                                let dst_validity = if target == "INBOX" { 42 } else { 99 };
                                c.say(&format!("* OK [COPYUID {dst_validity} {src_uid} {dst_uid}] moved"));
                            } else {
                                for line in untagged {
                                    c.say(&line);
                                }
                            }
                        }
                        c.say(&format!("{tag} {reply}"));
                        continue;
                    }
                    let dst_uid = if target == "INBOX" {
                        s.elsewhere_uid = None;
                        7
                    } else if let Some(next) = s.next_move_uid.take() {
                        s.elsewhere_uid = Some(next);
                        next
                    } else {
                        s.elsewhere_uid = Some(12);
                        12
                    };
                    if s.relocate {
                        s.elsewhere = Some(target.clone()).filter(|t| t != "INBOX");
                    }
                    s.moved_to = Some(target.clone());
                    if s.drop_after_move {
                        s.drop_after_move = false;
                        drop(s);
                        c.drop_connection();
                        return;
                    }
                    if s.disconnect_archive_search_once && selected == "INBOX" {
                        s.inbox_gone = true;
                    } else if selected == "Folders/Snoozed" && s.large_inbox > 0 {
                        s.large_inbox += 1;
                        c.say(&format!("* OK [COPYUID 42 12 {}] moved", s.large_inbox));
                    } else if !s.omit_copyuid {
                        let dst_validity = if target == "INBOX" { 42 } else { 99 };
                        c.say(&format!("* OK [COPYUID {dst_validity} {src_uid} {dst_uid}] moved"));
                    }
                    c.say("* 1 EXPUNGE");
                }
                ("LOGOUT", _) => {
                    s.logged_out = true;
                    c.say("* BYE closing");
                    c.say(&format!("{tag} OK logged out"));
                    return;
                }
                _ => {}
            }
            if cmd == "SELECT" && s.readonly {
                c.say(&format!("{tag} OK [READ-ONLY] selected"));
            } else {
                c.say(&format!("{tag} OK completed"));
            }
        }
    })
}

#[derive(Default)]
pub struct SmtpState {
    pub auth: String,
    pub attempts: Vec<String>,
    pub reject_auth: usize,
    pub login_tls: Option<bool>,
    pub envelope: Vec<String>,
    pub message: Vec<u8>,
    /// Number of DATA payloads accepted by the SMTP server.
    pub submissions: usize,
    /// Optional delay after receiving the DATA payload before sending the reply
    /// (to simulate a stalled acknowledgement past the IPC deadline).
    pub stall_after_data: Option<std::time::Duration>,
    /// Wait before answering MAIL, before the message itself is sent.
    pub stall_at_mail: Option<std::time::Duration>,
    /// Hang up after the message data instead of answering.
    pub drop_after_data: bool,
    pub reject_data: bool,
    /// Permanently reject DATA payloads carrying `Resent-From:` (simulates SMTP
    /// servers that forbid foreign `From:` on `Resent-*` redirects).
    pub reject_resent_data: bool,
    pub defer_once: bool,
    /// Answer the message data with an unexpected positive code.
    pub odd_data_reply: bool,
}
pub fn smtp(tls: Arc<ServerConfig>, state: Arc<Mutex<SmtpState>>) -> u16 {
    serve(tls, false, move |mut c| {
        c.say("220 local SMTP");
        while let Some(data) = c.line() {
            let cmd = data.split_whitespace().next().unwrap_or("").to_uppercase();
            match cmd.as_str() {
                "EHLO" => {
                    c.say("250-localhost");
                    c.say("250-STARTTLS");
                    c.say("250 AUTH PLAIN LOGIN XOAUTH2");
                }
                "STARTTLS" => {
                    c.say("220 begin TLS");
                    c.secure();
                }
                "AUTH" => {
                    let mut s = state.lock().unwrap();
                    s.auth = data.trim().to_owned();
                    s.attempts.push(data.trim().to_owned());
                    s.login_tls = Some(c.is_tls());
                    if s.attempts.len() <= s.reject_auth {
                        c.say("334 eyJzdGF0dXMiOiI0MDEifQ==");
                        assert_eq!(c.line().as_deref(), Some("\r\n"));
                        c.say("535 authentication failed");
                        continue;
                    }
                    c.say("235 authenticated");
                }
                "MAIL" => {
                    let stall = {
                        let mut s = state.lock().unwrap();
                        s.envelope = vec![data.trim().to_owned()];
                        s.stall_at_mail
                    };
                    if let Some(d) = stall {
                        std::thread::sleep(d);
                    }
                    c.say("250 OK");
                }
                "RCPT" => {
                    state.lock().unwrap().envelope.push(data.trim().to_owned());
                    c.say(if data.contains("refused") { "550 no such user" } else { "250 OK" });
                }
                "DATA" => {
                    if std::mem::take(&mut state.lock().unwrap().defer_once) {
                        c.say("451 temporarily unavailable");
                        continue;
                    }
                    c.say("354 send data");
                    let mut body = vec![];
                    while let Some(l) = c.line() {
                        if l == ".\r\n" {
                            break;
                        }
                        body.extend_from_slice(l.as_bytes());
                    }
                    let stall = {
                        let mut s = state.lock().unwrap();
                        s.submissions += 1;
                        s.message = body;
                        if s.drop_after_data {
                            drop(s);
                            c.drop_connection();
                            return;
                        }
                        s.stall_after_data
                    };
                    if let Some(d) = stall {
                        std::thread::sleep(d);
                    }
                    let s = state.lock().unwrap();
                    let is_resent = s.reject_resent_data
                        && String::from_utf8_lossy(&s.message).contains("Resent-From:");
                    c.say(if s.reject_data || is_resent {
                        "554 rejected"
                    } else if s.odd_data_reply {
                        "254 queued somewhere"
                    } else {
                        "250 accepted"
                    });
                }
                "QUIT" => {
                    c.say("221 bye");
                    return;
                }
                _ => c.say("250 OK"),
            }
        }
    })
}

/// One recorded HTTP request.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: String,
    pub body: String,
}
/// A plain HTTP server. The handler returns (status, body); status 0 hangs up.
pub fn http(
    handler: impl Fn(&Request) -> (u16, String) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Request>>>) {
    http_with_headers(move |req| {
        let (status, body) = handler(req);
        (status, vec![], body)
    })
}
/// A plain HTTP server whose handler may also return custom response headers (e.g. `Retry-After`).
pub fn http_with_headers(
    handler: impl Fn(&Request) -> (u16, Vec<(String, String)>, String) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Request>>>) {
    http_bytes(move |req| {
        let (status, headers, body) = handler(req);
        (status, headers, body.into_bytes())
    })
}

/// Also supports binary attachment downloads.
pub fn http_bytes(
    handler: impl Fn(&Request) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Request>>>) {
    let log = Arc::new(Mutex::new(vec![]));
    let seen = log.clone();
    let tls = cert().server;
    let port = serve(tls, false, move |mut c| {
        let Some(first) = c.line() else { return };
        let mut headers = String::new();
        let mut length = 0;
        while let Some(h) = c.line() {
            if h == "\r\n" {
                break;
            }
            if let Some(v) = h.to_lowercase().strip_prefix("content-length:") {
                length = v.trim().parse().unwrap_or(0);
            }
            headers.push_str(&h);
        }
        let body = String::from_utf8_lossy(&c.read_exact(length)).into_owned();
        let mut parts = first.split_whitespace();
        let req = Request {
            method: parts.next().unwrap_or("").into(),
            path: parts.next().unwrap_or("").into(),
            headers,
            body,
        };
        seen.lock().unwrap().push(req.clone());
        let (status, extra_headers, body) = handler(&req);
        if status == 0 {
            c.drop_connection();
            return;
        }
        let mut extra = String::new();
        for (k, v) in extra_headers {
            extra.push_str(&format!("{k}: {v}\r\n"));
        }
        c.send(
            format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        );
        c.send(&body);
    });
    (format!("http://127.0.0.1:{port}"), log)
}

/// One page of `/me/mailFolders/{id}/messages/delta` as Microsoft Graph
/// returns it for an inbox holding a meeting request, a meeting update Graph
/// types only as an eventMessage, an acceptance of the user's own meeting,
/// a cancellation and an ordinary message. Graph annotates only derived
/// types with `@odata.type`, adds an etag to each item and, with `$select`,
/// leaves `meetingMessageType` out. `base` is the fixture server URL.
pub fn graph_invitation_delta(base: &str, received: &str) -> serde_json::Value {
    let who = |name: &str, address: &str| serde_json::json!({"emailAddress":{"name":name,"address":address}});
    let item = |kind: Option<&str>, id: &str, subject: &str, attached: bool| {
        let mut m = serde_json::json!({
            "@odata.etag":"W/\"CQAAABYAAAAiIsqMbYjsT5e/T7KzowPTAAEMTBu8\"",
            "id":id,
            "subject":subject,
            "from":who("Ann Lee","ann@contoso.test"),
            "toRecipients":[who("Me","me@outlook.com")],
            "ccRecipients":[],
            "replyTo":[],
            "body":{"contentType":"html","content":format!("<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\"></head><body><div>{subject}</div></body></html>")},
            "receivedDateTime":received,
            "isRead":false,
            "flag":{"flagStatus":"notFlagged"},
            "categories":[],
            "importance":"normal",
            "hasAttachments":attached,
            "internetMessageId":format!("<{id}@contoso.test>")
        });
        if let Some(kind) = kind {
            m["@odata.type"] = serde_json::json!(kind);
        }
        m
    };
    serde_json::json!({
        "@odata.context":format!("{base}/v1.0/$metadata#Collection(message)"),
        "value":[
            item(Some("#microsoft.graph.eventMessageRequest"),"AAMkAGRequest=","Project sync",false),
            item(Some("#microsoft.graph.eventMessage"),"AAMkAGUpdate=","Updated: Project sync",false),
            item(Some("#microsoft.graph.eventMessageResponse"),"AAMkAGResponse=","Accepted: Design review",false),
            item(Some("#microsoft.graph.eventMessage"),"AAMkAGCancel=","Canceled: Offsite",false),
            item(None,"AAMkAGPlain=","Quarterly report",true)
        ],
        "@odata.deltaLink":format!("{base}/v1.0/me/mailFolders/inbox-id/messages/delta?$deltatoken=LztZwWjo5IivWBhyxw5rAKr")
    })
}
