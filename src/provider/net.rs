//! Network plumbing shared by the provider modules: TLS settings, the HTTP
//! agent, connection error classification and public-address checks.
use crate::Result;
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{pem::PemObject, CertificateDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use std::{
    io::{self, Read, Write},
    net::{IpAddr, TcpStream, ToSocketAddrs},
    sync::Arc,
    time::Duration,
};

/// Socket timeout for IMAP and SMTP reads and writes, as the Python helper used.
pub const SOCKET_TIMEOUT: Duration = Duration::from_secs(25);

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// TLS for ordinary mail servers: the Mozilla root store and normal hostname checks.
pub fn public_tls() -> Result<Arc<ClientConfig>> {
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    Ok(Arc::new(
        ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

const BRIDGE_CERT_MISMATCH: &str = "Proton Mail Bridge presented a different certificate. Reconnect the account to check it.";

/// Accepts exactly the certificate the user exported from Proton Mail Bridge.
/// Bridge listens on loopback under names that need not match the
/// certificate, so the pin replaces the hostname check, not the signature check.
#[derive(Debug)]
struct Pinned {
    certs: Vec<CertificateDer<'static>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}
impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if self.certs.iter().any(|c| c.as_ref() == end_entity.as_ref()) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(crate::i18n::tr(BRIDGE_CERT_MISMATCH).into()))
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
/// Accepts any certificate, and keeps it so it can be compared or shown. The
/// server still signs the handshake, which proves that it holds the key.
/// Only for looking: nothing private may be sent over this connection.
#[derive(Debug)]
struct Inspecting {
    shown: Shown,
    provider: Arc<rustls::crypto::CryptoProvider>,
}
/// The certificate a server showed, as DER.
pub type Shown = Arc<std::sync::Mutex<Option<Vec<u8>>>>;
impl ServerCertVerifier for Inspecting {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        *self.shown.lock().unwrap_or_else(|e| e.into_inner()) = Some(end_entity.to_vec());
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.provider.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, cert, dss, known)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.provider.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, dss, known)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
/// TLS that shows which certificate a server on this computer has. What it
/// finds counts only after the connection was made.
pub fn inspecting_tls() -> Result<(Arc<ClientConfig>, Shown)> {
    let (provider, shown) = (provider(), Shown::default());
    let verifier = Inspecting {
        shown: shown.clone(),
        provider: provider.clone(),
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok((Arc::new(config), shown))
}
/// TLS certificate verification or configuration error that cannot recover on
/// automatic retry and requires user action.
#[derive(Debug)]
pub struct CertificateError(pub String);
impl std::fmt::Display for CertificateError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for CertificateError {}

fn is_rustls_certificate_error(e: &rustls::Error) -> bool {
    use rustls::AlertDescription;
    match e {
        rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented => true,
        rustls::Error::AlertReceived(alert) => matches!(
            alert,
            AlertDescription::BadCertificate
                | AlertDescription::UnsupportedCertificate
                | AlertDescription::CertificateRevoked
                | AlertDescription::CertificateExpired
                | AlertDescription::CertificateUnknown
                | AlertDescription::UnknownCA
        ),
        rustls::Error::General(msg) => {
            msg.to_ascii_lowercase().contains("certificate")
                || crate::i18n::tr_every(BRIDGE_CERT_MISMATCH).iter().any(|t| msg == t)
        }
        _ => false,
    }
}

/// True when `error` (or any wrapped cause) is a TLS server certificate
/// verification or certificate configuration failure that should stop delivery
/// for user action rather than silently retrying forever.
pub fn is_certificate_error(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = cur {
        if err.is::<CertificateError>() {
            return true;
        }
        if let Some(r) = err.downcast_ref::<rustls::Error>() {
            if is_rustls_certificate_error(r) {
                return true;
            }
        }
        if let Some(u) = err.downcast_ref::<ureq::Error>() {
            match u {
                ureq::Error::Rustls(r) if is_rustls_certificate_error(r) => return true,
                ureq::Error::Tls(t) if t.to_string().to_ascii_lowercase().contains("certificate") => {
                    return true;
                }
                _ => {}
            }
        }
        if let Some(io) = err.downcast_ref::<io::Error>() {
            if let Some(inner) = io.get_ref() {
                if is_certificate_error(inner) {
                    return true;
                }
            }
        }
        cur = err.source();
    }
    false
}

pub fn pinned_tls(pem: &str) -> Result<Arc<ClientConfig>> {
    let certs = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| CertificateError("The Bridge certificate is not a valid PEM file.".into()))?;
    if certs.is_empty() {
        return Err(Box::new(CertificateError(
            "The Bridge certificate file has no certificate.".into(),
        )));
    }
    let provider = provider();
    Ok(Arc::new(
        ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned { certs, provider }))
            .with_no_client_auth(),
    ))
}

/// The server could not be looked up or reached: no connection, or a
/// network that may come back. Nothing was sent.
#[derive(Debug)]
pub struct Unreachable(pub String);
impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unreachable {}

/// A mail connection that starts in plain text and may be upgraded by STARTTLS.
pub enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}
impl Stream {
    pub fn connect(host: &str, port: u16) -> Result<TcpStream> {
        let mut last = None;
        let addrs = (host, port).to_socket_addrs().map_err(|e| Unreachable(e.to_string()))?;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, SOCKET_TIMEOUT) {
                Ok(s) => {
                    s.set_read_timeout(Some(SOCKET_TIMEOUT))?;
                    s.set_write_timeout(Some(SOCKET_TIMEOUT))?;
                    return Ok(s);
                }
                Err(e) => last = Some(e),
            }
        }
        Err(Box::new(Unreachable(
            last.map(|e| e.to_string()).unwrap_or_else(|| format!("Could not find {host}.")),
        )))
    }
    pub fn tls(tcp: TcpStream, host: &str, config: Arc<ClientConfig>) -> Result<Self> {
        let name = ServerName::try_from(host.to_owned()).map_err(|_| "Invalid server name.")?;
        let mut conn = rustls::ClientConnection::new(config, name)?;
        let mut tcp = tcp;
        // Finish the handshake now so certificate problems surface before login.
        while conn.is_handshaking() {
            conn.complete_io(&mut tcp)?;
        }
        Ok(Stream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))))
    }
    pub fn is_tls(&self) -> bool {
        matches!(self, Stream::Tls(_))
    }
    pub fn into_plain(self) -> Result<TcpStream> {
        match self {
            Stream::Plain(s) => Ok(s),
            Stream::Tls(_) => Err("The connection is already encrypted.".into()),
        }
    }
    pub fn set_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        let tcp = match self {
            Stream::Plain(s) => s,
            Stream::Tls(s) => s.get_mut(),
        };
        tcp.set_read_timeout(Some(timeout))?;
        tcp.set_write_timeout(Some(timeout))?;
        Ok(())
    }
}
impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}
impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// HTTP for Microsoft and autoconfig: no redirects (a token must never follow
/// one), statuses returned rather than raised, bounded time.
pub(crate) fn http_config(seconds: u64, https_only: bool) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    ureq::Agent::config_builder()
        .https_only(https_only)
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(seconds)))
        .user_agent(concat!("Bareed/", env!("CARGO_PKG_VERSION")))
}
pub fn http(seconds: u64, https_only: bool) -> ureq::Agent {
    agent(http_config(seconds, https_only).build())
}
/// Every web connection is made here, so all of them look names up, and
/// report a failed lookup, the same way.
pub fn agent(config: ureq::config::Config) -> ureq::Agent {
    ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        SystemResolver::default(),
    )
}
/// Looks names up through the system. With no connection the system answers
/// with its own error (11001 on Windows, EAI_AGAIN on Linux, EAI_NONAME on
/// macOS), which looks like any other failure: here it is always
/// `HostNotFound`, so callers know that nothing was sent.
#[derive(Debug, Default)]
pub struct SystemResolver(ureq::unversioned::resolver::DefaultResolver);
impl ureq::unversioned::resolver::Resolver for SystemResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        self.0.resolve(uri, config, timeout).map_err(|e| match e {
            ureq::Error::Io(_) => ureq::Error::HostNotFound,
            other => other,
        })
    }
}
/// Resolves through the system, then refuses the whole host if any address
/// is private. The connection uses exactly these addresses, so a second DNS
/// answer can't swap in a private one.
#[derive(Debug, Default)]
struct PublicResolver(SystemResolver);
impl ureq::unversioned::resolver::Resolver for PublicResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let addrs = self.0.resolve(uri, config, timeout)?;
        if addrs.iter().all(|a| is_public(a.ip())) {
            Ok(addrs)
        } else {
            Err(ureq::Error::HostNotFound)
        }
    }
}
/// An HTTPS agent for hosts named by untrusted input (autoconfig): public
/// addresses only, no proxy, and name resolution inside the request timeout.
pub fn public_http(seconds: u64) -> ureq::Agent {
    let config = http_config(seconds, true).proxy(None).build();
    ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        PublicResolver::default(),
    )
}
/// True when a failed request certainly never reached the server, so
/// repeating it cannot duplicate its effect.
pub fn never_sent(error: &ureq::Error) -> bool {
    use std::io::ErrorKind;
    use ureq::{Error, Timeout};
    if let Error::Io(e) = error {
        // These only happen while connecting, before a byte of the request.
        return matches!(
            e.kind(),
            ErrorKind::ConnectionRefused
                | ErrorKind::AddrNotAvailable
                | ErrorKind::NetworkUnreachable
                | ErrorKind::HostUnreachable
        );
    }
    matches!(
        error,
        Error::HostNotFound
            | Error::ConnectionFailed
            | Error::Timeout(Timeout::Resolve | Timeout::Connect)
            | Error::Tls(_)
            | Error::Rustls(_)
            | Error::BadUri(_)
            | Error::RequireHttpsOnly(_)
    )
}

/// True only for addresses on the public internet. Settings lookups may only
/// reach these, so an email domain cannot point Bareed at the local network.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19)))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let s = v6.segments();
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                || (s[0] == 0x0064 && s[1] == 0xff9b))
        }
    }
}

/// The keys a mailto: link may carry to the new message. Anything else,
/// such as `attach`, is dropped: a link in a mail must never pick a file.
const MAILTO_KEYS: &[&str] = &["to", "cc", "bcc", "subject", "body", "in-reply-to"];

pub use crate::rich::MAX_LINK;
/// The longest link the system opens. Windows takes no more than about two
/// thousand characters; the others pass a link on to the browser as it is.
const MAX_OPENED: usize = if cfg!(windows) { 2048 } else { MAX_LINK };

/// Why a link is not opened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refused {
    Unsafe,
    TooLong,
}
impl Refused {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unsafe => crate::i18n::tr("Bareed didn't open this link. It opens only safe web and email addresses."),
            Self::TooLong => crate::i18n::tr("This link is too long for this computer to open from Bareed. Copy it and paste it into your browser."),
        }
    }
}

/// The link Bareed hands to the system for `raw`, a link the user clicked.
pub fn link_allowed(raw: &str) -> std::result::Result<String, Refused> {
    clean_link(raw).and_then(|link| if link.len() > MAX_OPENED { Err(Refused::TooLong) } else { Ok(link) })
}

/// A link the user clicked or typed, cleaned, unless it must not be opened.
/// Only http and https links
/// with a host and no password, and mailto: links, pass. The result is the
/// parsed, percent-encoded form, so the system never sees quotes, spaces or
/// anything else the browser's command line could read as an argument.
/// A mailto: link keeps only the keys in `MAILTO_KEYS`, and no line break
/// may start a new header in any of them except the body.
pub fn clean_link(raw: &str) -> std::result::Result<String, Refused> {
    const REFUSED: &[char] = &['"', '<', '>', '\\', '^', '`', '{', '}', '|'];
    let allowed_scheme = raw.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || raw.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || raw.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:"));
    if !allowed_scheme {
        return Err(Refused::Unsafe);
    }
    if raw.len() > MAX_LINK {
        return Err(Refused::TooLong);
    }
    if raw.chars().any(|c| {
        c.is_control() || c.is_whitespace() || REFUSED.contains(&c) || crate::bidi::is_bidi_control(c)
    }) {
        return Err(Refused::Unsafe);
    }
    let url = url::Url::parse(&crate::rich::whole_mailto(raw)).map_err(|_| Refused::Unsafe)?;
    let decoded = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
    let link = match url.scheme() {
        "http" | "https" => {
            if url.host_str().is_none_or(str::is_empty) || !url.username().is_empty() || url.password().is_some() {
                return Err(Refused::Unsafe);
            }
            url.as_str().to_owned()
        }
        "mailto" => {
            let to = url.path();
            if decoded(to).contains(['\r', '\n']) {
                return Err(Refused::Unsafe);
            }
            let mut kept = Vec::new();
            for pair in url.query().unwrap_or("").split('&').filter(|p| !p.is_empty()) {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                let key = decoded(key).to_ascii_lowercase();
                if !MAILTO_KEYS.contains(&key.as_str()) {
                    continue;
                }
                if key != "body" && decoded(value).contains(['\r', '\n']) {
                    return Err(Refused::Unsafe);
                }
                kept.push(pair);
            }
            let mut link = format!("mailto:{to}");
            if !kept.is_empty() {
                link.push('?');
                link.push_str(&kept.join("&"));
            }
            link
        }
        _ => return Err(Refused::Unsafe),
    };
    if link.len() > MAX_LINK { Err(Refused::TooLong) } else { Ok(link) }
}


/// Opens a link from a message or the compose form with `open` (the
/// browser or mail app), after `link_allowed` cleans it. Nothing else may
/// hand a link from mail to the system.
pub fn open_link(raw: &str, open: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    let link = link_allowed(raw).map_err(Refused::message)?;
    open(&link)
}

/// Opens a web page in the user's browser.
pub fn open_browser(url: &str) -> Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        // Shell extensions invoked by ShellExecuteW may rely on COM.
        let initialized = unsafe {
            CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32)
        };
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide("open").as_ptr(),
                wide(url).as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if matches!(initialized, 0 | 1) {
            unsafe { CoUninitialize() };
        }
        if result as isize <= 32 {
            return Err("Could not open your web browser.".into());
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::process::{Command, Stdio};
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        // Our stdin and stdout carry the provider protocol: the opener must
        // not read from or print into them.
        let mut child = Command::new(opener)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // This is the opener worker, independent of the loopback listener.
        if !child.wait()?.success() {
            return Err("Could not open your web browser.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{clean_link, is_certificate_error, is_public, link_allowed, open_link, CertificateError, Refused, MAX_LINK, MAX_OPENED};

    #[test]
    fn only_clean_web_and_mail_links_reach_the_system() {
        for bad in [
            "", "file:///C:/x", "//host/share", r"\\host\share", r"http://\\host\s", "ms-msdt:/id x",
            r"search-ms:query=a&crumb=location:\\h\s", "javascript:alert(1)", "data:text/html,x", r"C:\x.bin",
            "https://a.test/\" --flag=x", "https://a.test/a b", "https://a.test/\r\nx", "https://a.test/\u{202E}x",
            "https://a.test/`x`", "https://a.test/{x}", "https://a.test/a|b", "https://a.test/a^b", "https://a.test/<x>",
            "https://user:pw@a.test/", "https://user@a.test/", "https://", "--version", "https",
            "mailto:a@b.test?subject=x%0d%0aBcc:z@y.test", "mailto:a@b.test%0aBcc:z@y.test", "mailto:a@b.test?cc=x%0Ay",
        ] {
            assert_eq!(link_allowed(bad), Err(Refused::Unsafe), "{bad:?}");
            assert!(open_link(bad, |_| panic!("opened")).is_err(), "{bad:?}");
        }
        for (raw, clean) in [
            ("https://example.com/a%20b?q=%221%22", "https://example.com/a%20b?q=%221%22"),
            ("HTTPS://EXAMPLE.com", "https://example.com/"),
            ("http://b\u{fc}cher.example/\u{e9}", "http://xn--bcher-kva.example/%C3%A9"),
            ("http://[::1]:8080/x#y", "http://[::1]:8080/x#y"),
            ("mailto:a@b.test?subject=hi", "mailto:a@b.test?subject=hi"),
            ("mailto:a@b.test?body=one%0D%0Atwo&CC=c@d.test", "mailto:a@b.test?body=one%0D%0Atwo&CC=c@d.test"),
            // Keys that name a file or a header of the sender's choosing are dropped.
            ("mailto:a@b.test?attach=C:/secret.txt", "mailto:a@b.test"),
            ("mailto:a@b.test?%61ttachment=/etc/passwd&subject=hi&X-Y=1", "mailto:a@b.test?subject=hi"),
            // A number sign someone forgot to encode takes nothing with it.
            ("mailto:a@b.test?subject=Ticket%20#12&body=a#b", "mailto:a@b.test?subject=Ticket%20%2312&body=a%23b"),
            ("MAILTO:a@b.test?subject=#1&attach=x", "mailto:a@b.test?subject=%231"),
        ] {
            let mut opened = None;
            open_link(raw, |url| {
                opened = Some(url.to_owned());
                Ok(())
            })
            .unwrap();
            assert_eq!(opened.as_deref(), Some(clean), "{raw:?}");
            assert_eq!(link_allowed(clean).as_deref(), Ok(clean), "cleaning twice changes nothing");
        }
        // As a message's link arrives: encoded once by the sanitiser, then cleaned.
        let link = crate::rich::url("https://example.com/a b?q=\"1\"").unwrap();
        assert_eq!(link_allowed(&link).as_deref(), Ok("https://example.com/a%20b?q=%221%22"));
    }

    #[test]
    fn a_long_link_opens_where_the_system_can_and_is_called_long_elsewhere() {
        let of = |length: usize| format!("https://a.test/{}", "x".repeat(length - 15));
        assert_eq!(link_allowed(&of(MAX_OPENED)), Ok(of(MAX_OPENED)));
        assert_eq!(link_allowed(&of(MAX_OPENED + 1)), Err(Refused::TooLong));
        assert_eq!(MAX_OPENED, if cfg!(windows) { 2048 } else { 32 * 1024 });
        // The page a link was written for may be opened elsewhere.
        assert_eq!(clean_link(&of(MAX_LINK)), Ok(of(MAX_LINK)));
        assert_eq!(clean_link(&of(MAX_LINK + 1)), Err(Refused::TooLong));
        // Encoding makes it longer.
        assert_eq!(clean_link(&format!("https://a.test/{}", "\u{e9}".repeat(10_000))), Err(Refused::TooLong));
        // Long or not, what is unsafe is called so.
        assert_eq!(link_allowed(&format!("file:///{}", "x".repeat(3000))), Err(Refused::Unsafe));
        assert_eq!(clean_link(&format!("file:///{}", "x".repeat(MAX_LINK + 100))), Err(Refused::Unsafe));
        assert_eq!(link_allowed(&format!("file:///{}", "x".repeat(MAX_LINK + 100))), Err(Refused::Unsafe));
        assert_eq!(clean_link(&format!("javascript:{}", "x".repeat(MAX_LINK + 100))), Err(Refused::Unsafe));
        let said = open_link(&of(MAX_OPENED + 1), |_| panic!("opened")).unwrap_err().to_string();
        assert!(said.contains("too long"), "{said}");
    }
    #[test]
    fn only_public_addresses_pass() {
        for ip in ["127.0.0.1", "10.1.2.3", "192.168.1.1", "172.16.0.1", "169.254.1.1", "100.64.0.1", "0.0.0.0", "::1", "fe80::1", "fd00::1", "::ffff:127.0.0.1", "2001:db8::1"] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn another_bridge_certificate_is_a_certificate_error_in_every_language() {
        use crate::i18n::{test_support::ScopedLang, Lang};
        use rustls::client::danger::ServerCertVerifier;
        let english = "Proton Mail Bridge presented a different certificate. Reconnect the account to check it.";
        let pinned = super::Pinned { certs: vec![], provider: super::provider() };
        for lang in [Lang::En, Lang::Ar] {
            let error = {
                let _lang = ScopedLang::new(lang);
                pinned
                    .verify_server_cert(
                        &rustls::pki_types::CertificateDer::from(vec![1, 2, 3]),
                        &[],
                        &rustls::pki_types::ServerName::try_from("localhost").unwrap(),
                        &[],
                        rustls::pki_types::UnixTime::now(),
                    )
                    .unwrap_err()
            };
            let rustls::Error::General(text) = &error else { panic!("{error}") };
            assert_eq!(text == english, lang == Lang::En, "{text}");
            // It may be judged after the language was changed.
            for judge in [Lang::En, Lang::Ar] {
                let _lang = ScopedLang::new(judge);
                assert!(is_certificate_error(&error), "{lang:?} {judge:?}");
                let wrapped = std::io::Error::new(std::io::ErrorKind::InvalidData, error.clone());
                assert!(is_certificate_error(&wrapped), "{lang:?} {judge:?}");
            }
        }
    }

    #[test]
    fn classifies_tls_certificate_errors_distinct_from_transient_io() {
        let unknown_issuer = rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        assert!(is_certificate_error(&unknown_issuer));
        let wrapped = std::io::Error::new(std::io::ErrorKind::InvalidData, unknown_issuer);
        assert!(is_certificate_error(&wrapped));
        let mismatch = rustls::Error::General(
            "Proton Mail Bridge presented a different certificate. Reconnect the account to check it.".into(),
        );
        assert!(is_certificate_error(&mismatch));
        assert!(is_certificate_error(&rustls::Error::NoCertificatesPresented));
        assert!(is_certificate_error(&rustls::Error::AlertReceived(
            rustls::AlertDescription::BadCertificate
        )));
        assert!(is_certificate_error(&CertificateError("bad pem".into())));

        let transient = std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out");
        assert!(!is_certificate_error(&transient));
        let reset = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset");
        assert!(!is_certificate_error(&reset));
    }
}
