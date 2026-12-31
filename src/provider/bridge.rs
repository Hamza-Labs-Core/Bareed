//! Proton Mail Bridge on this computer: where it listens, and whether the
//! certificate it shows is its own. Nothing here signs in; the password only
//! leaves once the certificate is known.
use super::{imap, net};
use crate::{store::val, Result};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    io::Read,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};

/// Where Bridge listens unless its settings say otherwise.
const PORTS: (u16, u16) = (1143, 1025);
const PROBE: Duration = Duration::from_millis(150);
/// No certificate is larger.
const CERTIFICATE: u64 = 65_536;
const SETTINGS: u64 = 1 << 20;

/// What of this computer is looked at.
#[derive(Clone, Debug, Default)]
pub struct Computer {
    /// Bridge's own folders, the newest version first.
    pub folders: Vec<PathBuf>,
    /// The ports to try where no settings name others.
    pub ports: Option<(u16, u16)>,
    /// The certificates this person's system trusts, as DER.
    pub installed: Vec<Vec<u8>>,
}
impl Computer {
    /// This computer. `certificates` also reads those the system trusts.
    #[cfg(not(test))]
    pub fn this(certificates: bool) -> Self {
        Self {
            // `var_os` by itself takes one lifetime, not any, and doesn't compile here.
            folders: config_folders(std::env::consts::OS, |name| std::env::var_os(name)),
            ports: Some(PORTS),
            installed: if certificates { installed() } else { vec![] },
        }
    }
    /// A test sees the computer it made up, or an empty one: never this one.
    #[cfg(test)]
    pub fn this(_certificates: bool) -> Self {
        PRETENDED.with(|c| c.borrow().clone()).unwrap_or_default()
    }
}

#[cfg(test)]
thread_local! {
    static PRETENDED: std::cell::RefCell<Option<Computer>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub struct Pretending;
#[cfg(test)]
impl Drop for Pretending {
    fn drop(&mut self) {
        PRETENDED.with(|c| c.borrow_mut().take());
    }
}
/// Until the answer is dropped, this thread finds itself on `computer`.
#[cfg(test)]
pub fn pretend(computer: Computer) -> Pretending {
    PRETENDED.with(|c| *c.borrow_mut() = Some(computer));
    Pretending
}

/// The folders Bridge keeps its settings in, whether or not they exist.
pub fn config_folders(os: &str, var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    // A relative folder would depend on where Bareed was started.
    let folder = |name: &str| var(name).map(PathBuf::from).filter(|p| p.has_root());
    let base = match os {
        "windows" => folder("APPDATA"),
        "macos" => folder("HOME").map(|home| home.join("Library").join("Application Support")),
        _ => folder("XDG_CONFIG_HOME").or_else(|| folder("HOME").map(|home| home.join(".config"))),
    };
    base.map(|base| {
        ["bridge-v3", "bridge"]
            .iter()
            .map(|name| base.join("protonmail").join(name))
            .collect()
    })
    .unwrap_or_default()
}

/// A whole file of at most `limit` bytes.
fn read(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

#[derive(Clone, Copy)]
struct Listening {
    imap: u16,
    smtp: u16,
    imap_tls: bool,
    smtp_tls: bool,
}
impl Listening {
    fn on(ports: (u16, u16)) -> Self {
        Self {
            imap: ports.0,
            smtp: ports.1,
            imap_tls: false,
            smtp_tls: false,
        }
    }
    /// The settings in `folder`. Bridge writes every value as text.
    fn named_in(folder: &Path) -> Option<Self> {
        let prefs: Value =
            serde_json::from_slice(&read(&folder.join("prefs.json"), SETTINGS)?).ok()?;
        let port = |key: &str, default: u16| {
            let value = &prefs[key];
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| *n > 0)
                .unwrap_or(default)
        };
        let yes = |key: &str| prefs[key] == true || prefs[key] == "true";
        Some(Self {
            imap: port("user_port_imap", PORTS.0),
            smtp: port("user_port_smtp", PORTS.1),
            imap_tls: yes("user_ssl_imap"),
            smtp_tls: yes("user_ssl_smtp"),
        })
    }
}

/// Whether anything answers on `port` of this computer. Nothing is sent.
fn answers(port: u16) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let found = TcpStream::connect_timeout(&address, PROBE).is_ok();
    tracing::debug!(event = "bridge.probe", port, found, "Looked for Bridge");
    found
}

/// Whether Bridge is here and runs, and the server settings it uses. The keys
/// are those of the setup form.
pub fn detect(computer: &Computer) -> Value {
    let named = computer
        .folders
        .iter()
        .filter_map(|folder| Listening::named_in(folder));
    // An older Bridge leaves its settings behind, so the defaults count too.
    let places: Vec<Listening> = named.chain(computer.ports.map(Listening::on)).collect();
    let running = places.iter().find(|place| answers(place.imap)).copied();
    let place = running
        .or_else(|| places.first().copied())
        .unwrap_or_else(|| Listening::on(PORTS));
    let smtp_running = running.is_some() && answers(place.smtp);
    let installed = computer.folders.iter().any(|folder| folder.is_dir());
    let file = certificate_files(computer).next().map(|found| found.0);
    tracing::info!(
        event = "bridge.detect",
        installed,
        running = running.is_some(),
        smtp_running,
        imap_port = place.imap,
        smtp_port = place.smtp,
        certificate_file = file.is_some(),
        "Looked for Proton Mail Bridge"
    );
    let tls = |on: bool| if on { "TLS" } else { "STARTTLS" };
    json!({
        "running": running.is_some(),
        "smtpRunning": smtp_running,
        "installed": installed,
        "imapHost": "127.0.0.1",
        "imapPort": place.imap.to_string(),
        "imapTls": tls(place.imap_tls),
        "smtpHost": "127.0.0.1",
        "smtpPort": place.smtp.to_string(),
        "smtpTls": tls(place.smtp_tls),
        "certificateFile": file.map(|path| path.display().to_string()).unwrap_or_default(),
    })
}

/// The usable certificates in Bridge's own folders. Folders that others put
/// files in, such as Downloads, are never looked at.
fn certificate_files(computer: &Computer) -> impl Iterator<Item = (PathBuf, String)> + '_ {
    computer
        .folders
        .iter()
        .flat_map(|folder| ["cert.pem", "cert.cer"].map(|name| folder.join(name)))
        .filter_map(|path| {
            let pem = certificate_pem(&read(&path, CERTIFICATE)?).ok()?;
            Some((path, pem))
        })
}

/// The public certificate in a file somebody exported, text or binary, as PEM.
pub fn certificate_pem(bytes: &[u8]) -> Result<String> {
    let unusable = || {
        crate::i18n::tr("Choose the certificate exported from Bridge (a .pem, .cer or .crt file).")
    };
    if bytes.is_empty() || bytes.len() as u64 > CERTIFICATE {
        return Err(unusable().into());
    }
    let has = |text: &str| bytes.windows(text.len()).any(|w| w == text.as_bytes());
    if has("PRIVATE KEY") {
        return Err(crate::i18n::tr("Select only the public Bridge certificate.").into());
    }
    let certificates = if has("-----BEGIN ") {
        ders(bytes).ok_or_else(unusable)?
    } else {
        vec![bytes.to_vec()]
    };
    let whole = |der: &Vec<u8>| {
        x509_parser::parse_x509_certificate(der).is_ok_and(|(rest, _)| rest.is_empty())
    };
    if certificates.is_empty() || !certificates.iter().all(whole) {
        return Err(unusable().into());
    }
    Ok(certificates.iter().map(|der| pem(der)).collect())
}
fn ders(pem: &[u8]) -> Option<Vec<Vec<u8>>> {
    CertificateDer::pem_slice_iter(pem)
        .map(|c| c.ok().map(|c| c.to_vec()))
        .collect()
}
fn pem(der: &[u8]) -> String {
    use base64::Engine;
    let text = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in text.as_bytes().chunks(64) {
        out.extend(line.iter().map(|b| *b as char));
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}
/// SHA-256 of a certificate, written the way other programs show it.
pub fn fingerprint(der: &[u8]) -> String {
    let bytes: Vec<String> = Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    bytes.join(":")
}

/// Whether Bridge made this certificate for this computer. Only used to tell
/// Bridge's certificates from the rest of those the system already trusts.
pub fn is_bridge_certificate(der: &[u8], now: i64) -> bool {
    use x509_parser::prelude::GeneralName;
    let Ok((rest, cert)) = x509_parser::parse_x509_certificate(der) else {
        return false;
    };
    let subject = cert.subject();
    let by_proton = subject
        .iter_organization()
        .any(|o| o.as_str() == Ok("Proton AG"));
    let current = (cert.validity().not_before.timestamp()..=cert.validity().not_after.timestamp())
        .contains(&now);
    let here = cert
        .subject_alternative_name()
        .ok()
        .flatten()
        .is_some_and(|names| {
            names
                .value
                .general_names
                .iter()
                .any(|n| matches!(n, GeneralName::IPAddress(ip) if *ip == [127, 0, 0, 1]))
        });
    rest.is_empty() && by_proton && current && here && subject.as_raw() == cert.issuer().as_raw()
}

/// The certificates this person's system trusts. Bridge puts its own there
/// when it is asked to; no administrator is needed for that store.
#[cfg(all(windows, not(test)))]
fn installed() -> Vec<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CertCloseStore, CertEnumCertificatesInStore, CertOpenSystemStoreW,
    };
    let name: Vec<u16> = "ROOT\0".encode_utf16().collect();
    let mut found = Vec::new();
    // SAFETY: `name` ends in a zero. Each entry is copied while it is current:
    // the next call frees it, and the last one leaves none to free.
    unsafe {
        let store = CertOpenSystemStoreW(0, name.as_ptr());
        if store.is_null() {
            tracing::warn!(
                event = "bridge.certificate.system",
                "Could not read the certificates this system trusts"
            );
            return found;
        }
        let mut entry = std::ptr::null_mut();
        loop {
            entry = CertEnumCertificatesInStore(store, entry);
            if entry.is_null() {
                break;
            }
            let (bytes, length) = ((*entry).pbCertEncoded, (*entry).cbCertEncoded);
            if !bytes.is_null() && u64::from(length) <= CERTIFICATE {
                found.push(std::slice::from_raw_parts(bytes, length as usize).to_vec());
            }
        }
        CertCloseStore(store, 0);
    }
    found
}
/// Elsewhere Bridge's certificate is found in its folder or asked about.
#[cfg(all(not(windows), not(test)))]
fn installed() -> Vec<Vec<u8>> {
    vec![]
}

/// The certificate the server in `config` shows, once it has proven that it
/// holds the key to it. Connects as mail does, but never signs in.
pub fn inspect(config: &Value) -> Result<Value> {
    imap::on_this_computer(config)?;
    let (tls, shown) = net::inspecting_tls()?;
    let connection = imap::Imap::connect(
        &val(config, "/imapHost"),
        imap::port(config, "imapPort")?,
        &val(config, "/imapTls"),
        tls,
    )
    .map_err(|e| {
        if e.is::<net::Unreachable>() {
            closed().into()
        } else {
            e
        }
    })?;
    connection.logout();
    let der = shown
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .ok_or_else(|| crate::i18n::tr("The incoming mail server refused the connection."))?;
    Ok(json!({"pem": pem(&der)}))
}
fn closed() -> &'static str {
    crate::i18n::tr("Bareed can't reach Bridge on this computer. Open Proton Mail Bridge, check the server settings it shows, then try again.")
}

/// Makes sure `config` holds the certificate to accept before any password is
/// sent. The answer is a question for the person when nothing here vouches for
/// the certificate that `look` finds.
pub fn settle(
    config: &mut Value,
    saved: Option<&str>,
    computer: impl FnOnce() -> Computer,
    look: impl FnOnce(&Value) -> Result<Value>,
) -> Result<Option<Value>> {
    let file = val(config, "/certificateFile").trim().to_owned();
    // Where the file was is not part of the account.
    crate::store::remove_field(config, "certificateFile");
    if !file.is_empty() {
        let bytes = read(Path::new(&file), CERTIFICATE).ok_or_else(|| {
            crate::i18n::tr(
                "Choose the certificate exported from Bridge (a .pem, .cer or .crt file).",
            )
        })?;
        config["certificate"] = json!(certificate_pem(&bytes)?);
        tracing::info!(
            event = "bridge.certificate.pin",
            source = "file",
            "Using the chosen Bridge certificate"
        );
        return Ok(None);
    }
    let agreed = val(config, "/certificate");
    let mut server = json!({"provider":"proton"});
    for key in ["imapHost", "imapPort", "imapTls", "smtpHost"] {
        server[key] = config[key].clone();
    }
    let shown = val(&look(&server)?, "/pem");
    let der = ders(shown.as_bytes())
        .and_then(|mut all| all.pop())
        .ok_or("The Bridge certificate is not a valid PEM file.")?;
    let same = |pem: &str| ders(pem.as_bytes()).is_some_and(|all| all.contains(&der));
    // Only the latest certificate somebody relied on counts. If another takes
    // its place, only they can say whether that is right, whatever else
    // vouches for it.
    let source = if !agreed.is_empty() {
        same(&agreed).then_some("confirmed")
    } else if let Some(saved) = saved {
        same(saved).then_some("saved")
    } else {
        let computer = computer();
        if certificate_files(&computer).any(|(_, pem)| same(&pem)) {
            Some("folder")
        } else if computer.installed.contains(&der)
            && is_bridge_certificate(&der, chrono::Utc::now().timestamp())
        {
            Some("system")
        } else {
            None
        }
    };
    let sha256 = fingerprint(&der);
    if let Some(source) = source {
        // The first bytes tell two certificates apart in a log, no more.
        tracing::info!(
            event = "bridge.certificate.pin",
            source,
            fingerprint = &sha256[..11],
            "Recognized the Bridge certificate"
        );
        config["certificate"] = json!(shown);
        return Ok(None);
    }
    let changed = saved.is_some() || !agreed.is_empty();
    tracing::warn!(
        event = "bridge.certificate.ask",
        changed,
        fingerprint = &sha256[..11],
        "Asking about an unknown Bridge certificate"
    );
    Ok(Some(json!({"bridgeCertificatePrompt":{
        "pem": shown,
        "sha256": sha256,
        "changed": changed,
        "config": config,
    }})))
}
