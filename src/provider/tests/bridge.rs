//! Finding Proton Mail Bridge on this computer, and trusting its certificate:
//! made-up folders and loopback fixtures, never this machine's own Bridge.
use super::*;
use crate::i18n::{test_support::ScopedLang, Lang};
use crate::provider::bridge::{self, Computer};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
    ServerConfig,
};
use std::{
    ffi::OsString,
    net::TcpListener,
    path::{Path, PathBuf},
};

/// A certificate as Bridge makes them, or one that differs in a detail.
struct Made {
    der: Vec<u8>,
    key: Vec<u8>,
}
impl Made {
    fn new(organization: &str, name: &str, address: &str, until: i32) -> Self {
        let mut params = rcgen::CertificateParams::new(vec![address.to_owned()]).unwrap();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::OrganizationName, organization);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.not_after = rcgen::date_time_ymd(until, 1, 1);
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        Self {
            der: cert.der().to_vec(),
            key: key.serialize_der(),
        }
    }
    fn bridge() -> Self {
        Self::new("Proton AG", "127.0.0.1", "127.0.0.1", 2045)
    }
    fn pem(&self) -> String {
        bridge::certificate_pem(&self.der).unwrap()
    }
    fn shown_with(&self, key: &[u8]) -> Arc<CertifiedKey> {
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec()));
        Arc::new(CertifiedKey::new(
            vec![CertificateDer::from(self.der.clone())],
            rustls::crypto::aws_lc_rs::sign::any_supported_type(&key).unwrap(),
        ))
    }
}

/// A server whose certificate can be replaced, as Bridge's is when it is reset.
#[derive(Debug, Clone)]
struct Shown(Arc<Mutex<Arc<CertifiedKey>>>);
impl ResolvesServerCert for Shown {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.lock().unwrap().clone())
    }
}
struct Running {
    port: u16,
    state: Arc<Mutex<ImapState>>,
    shown: Shown,
}
impl Running {
    fn new(cert: Arc<CertifiedKey>) -> Self {
        let shown = Shown(Arc::new(Mutex::new(cert)));
        let server = ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(shown.clone()));
        let state = Arc::new(Mutex::new(ImapState::default()));
        Self {
            port: imap(Arc::new(server), state.clone()),
            state,
            shown,
        }
    }
    fn signs_in(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .commands
            .iter()
            .any(|c| c.starts_with("LOGIN"))
    }
    /// What the setup form sends, with the certificate field left empty.
    fn form(&self) -> Value {
        json!({"provider":"proton","email":"local@example.test","username":"local","password":"fixture",
               "imapHost":"127.0.0.1","imapPort":self.port.to_string(),"imapTls":"STARTTLS",
               "smtpHost":"127.0.0.1","smtpPort":"1","smtpTls":"STARTTLS","certificateFile":""})
    }
}

fn folder(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in files {
        std::fs::write(dir.path().join(name), bytes).unwrap();
    }
    dir
}
fn computer(folders: &[&Path]) -> Computer {
    Computer {
        folders: folders.iter().map(|p| p.to_path_buf()).collect(),
        ..Default::default()
    }
}
/// A port where nothing listens.
fn closed() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.local_addr().unwrap().port()
}
fn listening() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}
fn mailbox() -> (tempfile::TempDir, crate::store::Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(dir.path()).unwrap();
    (dir, store)
}
fn connect(store: &crate::store::Store, form: &Value) -> Result<Value> {
    crate::jobs::execute(store, "", json!({"op":"account","body":form}))
}

#[test]
fn bridge_keeps_its_settings_where_each_system_keeps_them() {
    let vars = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|p| p.0 == name)
                .map(|p| OsString::from(p.1))
        }
    };
    let both = |base: &str| {
        let base = Path::new(base).join("protonmail");
        vec![base.join("bridge-v3"), base.join("bridge")]
    };
    assert_eq!(
        bridge::config_folders("windows", vars(&[("APPDATA", "/roaming")])),
        both("/roaming")
    );
    assert_eq!(
        bridge::config_folders("macos", vars(&[("HOME", "/me")])),
        both("/me/Library/Application Support")
    );
    assert_eq!(
        bridge::config_folders("linux", vars(&[("HOME", "/me")])),
        both("/me/.config")
    );
    assert_eq!(
        bridge::config_folders(
            "linux",
            vars(&[("HOME", "/me"), ("XDG_CONFIG_HOME", "/xdg")])
        ),
        both("/xdg")
    );
    // A relative folder would depend on where Bareed was started.
    assert_eq!(
        bridge::config_folders(
            "linux",
            vars(&[("HOME", "/me"), ("XDG_CONFIG_HOME", "xdg")])
        ),
        both("/me/.config")
    );
    for os in ["windows", "macos", "linux"] {
        assert_eq!(
            bridge::config_folders(os, |_| None),
            Vec::<PathBuf>::new(),
            "{os}"
        );
    }
}

#[test]
fn a_test_never_looks_at_this_machine() {
    let found = bridge::detect(&Computer::this(true));
    assert_eq!(found["running"], false);
    assert_eq!(found["installed"], false);
    assert_eq!(
        (&found["imapPort"], &found["smtpPort"]),
        (&json!("1143"), &json!("1025"))
    );
    assert_eq!(
        (&found["imapTls"], &found["smtpTls"]),
        (&json!("STARTTLS"), &json!("STARTTLS"))
    );
    assert_eq!(found["certificateFile"], "");
}

#[test]
fn a_running_bridge_is_found_on_the_ports_its_settings_name() {
    let (_imap, imap_port) = listening();
    let (_smtp, smtp_port) = listening();
    // Bridge writes every setting as text; numbers and booleans are read too.
    for prefs in [
        json!({"user_port_imap":imap_port.to_string(),"user_port_smtp":smtp_port.to_string(),"user_ssl_imap":"true","user_ssl_smtp":"false"}),
        json!({"user_port_imap":imap_port,"user_port_smtp":smtp_port,"user_ssl_imap":true}),
    ] {
        let dir = folder(&[("prefs.json", prefs.to_string().as_bytes())]);
        let found = bridge::detect(&computer(&[dir.path()]));
        assert_eq!(found["running"], true, "{prefs}");
        assert_eq!(found["smtpRunning"], true);
        assert_eq!(found["installed"], true);
        assert_eq!(found["imapHost"], "127.0.0.1");
        assert_eq!(found["smtpHost"], "127.0.0.1");
        assert_eq!(found["imapPort"], imap_port.to_string());
        assert_eq!(found["smtpPort"], smtp_port.to_string());
        assert_eq!(found["imapTls"], "TLS");
        assert_eq!(found["smtpTls"], "STARTTLS");
    }
}

#[test]
fn a_bridge_that_is_installed_but_closed_is_told_apart() {
    let port = closed();
    let prefs = json!({"user_port_imap":port.to_string()}).to_string();
    let dir = folder(&[("prefs.json", prefs.as_bytes())]);
    let found = bridge::detect(&computer(&[dir.path()]));
    assert_eq!(
        (&found["running"], &found["installed"]),
        (&json!(false), &json!(true))
    );
    // What the settings name is kept, and what they leave out is Bridge's default.
    assert_eq!(found["imapPort"], port.to_string());
    assert_eq!(found["smtpPort"], "1025");
}

#[test]
fn settings_left_by_an_older_bridge_do_not_hide_the_one_that_runs() {
    let prefs = json!({"user_port_imap":closed().to_string()}).to_string();
    let old = folder(&[("prefs.json", prefs.as_bytes())]);
    let (_imap, port) = listening();
    let mut computer = computer(&[old.path()]);
    computer.ports = Some((port, closed()));
    let found = bridge::detect(&computer);
    assert_eq!(found["running"], true);
    assert_eq!(found["smtpRunning"], false);
    assert_eq!(found["imapPort"], port.to_string());
}

#[test]
fn settings_that_make_no_sense_fall_back_to_the_defaults() {
    let long = format!(
        r#"{{"user_port_imap":"2143","x":"{}"}}"#,
        "a".repeat(2 << 20)
    );
    for prefs in [
        "not json",
        "[]",
        r#"{"user_port_imap":"0","user_port_smtp":"65536"}"#,
        r#"{"user_port_imap":-1,"user_port_smtp":"25x"}"#,
        r#"{"user_port_imap":null,"user_port_smtp":[1]}"#,
        long.as_str(),
    ] {
        let dir = folder(&[("prefs.json", prefs.as_bytes())]);
        let found = bridge::detect(&computer(&[dir.path()]));
        let shown: String = prefs.chars().take(60).collect();
        assert_eq!(found["imapPort"], "1143", "{shown}");
        assert_eq!(found["smtpPort"], "1025", "{shown}");
        assert_eq!(found["imapTls"], "STARTTLS", "{shown}");
    }
}

#[test]
fn only_a_public_certificate_in_bridges_own_folder_is_offered() {
    let made = Made::bridge();
    let good = folder(&[("cert.pem", made.pem().as_bytes())]);
    let binary = folder(&[("cert.cer", &made.der)]);
    let secret = format!(
        "{}-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
        made.pem()
    );
    let bad = folder(&[
        ("cert.pem", secret.as_bytes()),
        ("other.pem", made.pem().as_bytes()),
        ("key.pem", b"-----BEGIN PRIVATE KEY-----"),
    ]);
    let file = |dirs: &[&Path]| val(&bridge::detect(&computer(dirs)), "/certificateFile");
    assert_eq!(
        Path::new(&file(&[good.path()])),
        good.path().join("cert.pem")
    );
    assert_eq!(
        Path::new(&file(&[binary.path()])),
        binary.path().join("cert.cer")
    );
    assert_eq!(file(&[bad.path()]), "");
    // The next folder is looked at when the first has none that will do.
    assert_eq!(
        Path::new(&file(&[bad.path(), good.path()])),
        good.path().join("cert.pem")
    );
}

#[test]
fn a_certificate_is_read_as_text_or_binary_and_never_with_a_key() {
    let made = Made::bridge();
    let pem = bridge::certificate_pem(&made.der).unwrap();
    assert!(
        pem.starts_with("-----BEGIN CERTIFICATE-----\n")
            && pem.ends_with("-----END CERTIFICATE-----\n")
    );
    assert!(pem.lines().all(|l| l.len() <= 64));
    assert_eq!(bridge::certificate_pem(pem.as_bytes()).unwrap(), pem);
    let windows = pem.replace('\n', "\r\n");
    assert_eq!(bridge::certificate_pem(windows.as_bytes()).unwrap(), pem);
    net::pinned_tls(&pem).unwrap();

    let mut trailing = made.der.clone();
    trailing.push(0);
    let broken = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    let with_key = format!("{pem}-----BEGIN EC PRIVATE KEY-----\nAAAA\n");
    for (what, bytes) in [
        ("nothing", Vec::new()),
        ("too much", vec![b' '; 65_537]),
        ("words", b"certificate".to_vec()),
        ("a private key", made.key.clone()),
        ("a certificate and more", trailing),
        ("a PEM block of nonsense", broken.into()),
        ("a certificate with its key", with_key.into()),
    ] {
        assert!(bridge::certificate_pem(&bytes).is_err(), "{what}");
    }
}

#[test]
fn a_fingerprint_reads_as_other_programs_show_it() {
    assert_eq!(
        bridge::fingerprint(b"abc"),
        "BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD"
    );
}

#[test]
fn only_a_certificate_made_by_bridge_counts_among_the_systems_own() {
    let now = 1_798_000_000; // December 2026
    let is = |c: Made| bridge::is_bridge_certificate(&c.der, now);
    assert!(is(Made::bridge()));
    assert!(is(Made::new(
        "Proton AG",
        "Proton Mail Bridge",
        "127.0.0.1",
        2045
    )));
    assert!(
        !is(Made::new("Proton AG", "127.0.0.1", "127.0.0.1", 2025)),
        "expired"
    );
    assert!(
        !is(Made::new("Proton AG", "127.0.0.1", "192.0.2.1", 2045)),
        "another address"
    );
    assert!(
        !is(Made::new("Example Proxy", "127.0.0.1", "127.0.0.1", 2045)),
        "another maker"
    );
    assert!(
        !is(Made::new(
            "Example Proxy",
            "Proton Mail Bridge",
            "127.0.0.1",
            2045
        )),
        "another maker under Bridge's name"
    );
    let mut longer = Made::bridge();
    longer.der.push(0);
    assert!(!is(longer), "a certificate and more");
    assert!(!bridge::is_bridge_certificate(b"nonsense", now));
}

#[test]
fn looking_at_a_certificate_signs_nobody_in() {
    let made = Made::bridge();
    let running = Running::new(made.shown_with(&made.key));
    let config = json!({"provider":"proton","imapHost":"127.0.0.1","imapPort":running.port.to_string(),"imapTls":"STARTTLS","smtpHost":"127.0.0.1"});
    let (events, result) = run_with(json!({"op":"inspect-bridge","config":config}), &[]);
    result.unwrap();
    assert_eq!(events[0]["pem"], made.pem());
    assert!(!running.signs_in());
    // Never another computer.
    let mut away = config;
    away["imapHost"] = json!("192.0.2.1");
    let refused = |lang| {
        let _lang = ScopedLang::new(lang);
        let (_, result) = run_with(json!({"op":"inspect-bridge","config":away}), &[]);
        result.unwrap_err().to_string()
    };
    let english = "Proton Mail Bridge must be on this computer.";
    assert_eq!(refused(Lang::En), english);
    let arabic = refused(Lang::Ar);
    assert_ne!(arabic, english);
    assert!(crate::bidi::has_rtl(&arabic), "{arabic}");
}

#[test]
fn a_server_without_the_certificates_key_is_not_believed() {
    let made = Made::bridge();
    let running = Running::new(made.shown_with(&Made::bridge().key));
    let (_dir, store) = mailbox();
    assert!(connect(&store, &running.form()).is_err());
    assert!(!running.signs_in());
    assert!(store.accounts().unwrap().is_empty());
}

#[test]
fn an_unknown_certificate_is_asked_about_before_the_password_goes_out() {
    let made = Made::bridge();
    let running = Running::new(made.shown_with(&made.key));
    let (_dir, store) = mailbox();
    let mut form = running.form();
    let asked = connect(&store, &form).unwrap();
    let ask = &asked["bridgeCertificatePrompt"];
    assert_eq!(ask["pem"], made.pem());
    assert_eq!(ask["sha256"], bridge::fingerprint(&made.der));
    assert_eq!(ask["changed"], false);
    assert_eq!(ask["config"]["email"], "local@example.test");
    assert!(!running.signs_in());
    assert!(store.accounts().unwrap().is_empty());
    // The answer carries that exact certificate, which is then the only one taken.
    form["certificate"] = ask["pem"].clone();
    let account = val(&connect(&store, &form).unwrap(), "/account");
    assert!(running.signs_in());
    assert_eq!(store.config(&account).unwrap()["certificate"], made.pem());
    // Another certificate meanwhile is a new question, not a sign-in.
    let (_dir, store) = mailbox();
    let other = Made::bridge();
    let running = Running::new(other.shown_with(&other.key));
    let mut form = running.form();
    form["certificate"] = json!(made.pem());
    let asked = connect(&store, &form).unwrap();
    assert_eq!(asked["bridgeCertificatePrompt"]["pem"], other.pem());
    assert_eq!(asked["bridgeCertificatePrompt"]["changed"], true);
    assert!(!running.signs_in());
}

#[test]
fn a_certificate_this_computer_vouches_for_needs_no_question() {
    let made = Made::bridge();
    let dir = folder(&[("cert.pem", made.pem().as_bytes())]);
    let system = Computer {
        installed: vec![Made::bridge().der, made.der.clone()],
        ..Default::default()
    };
    for known in [computer(&[dir.path()]), system] {
        let running = Running::new(made.shown_with(&made.key));
        let _known = bridge::pretend(known);
        let (_dir, store) = mailbox();
        let account = val(&connect(&store, &running.form()).unwrap(), "/account");
        assert_eq!(store.config(&account).unwrap()["certificate"], made.pem());
    }
    // One the system trusts for something else says nothing about Bridge.
    let proxy = Made::new("Example Proxy", "proxy", "127.0.0.1", 2045);
    let running = Running::new(proxy.shown_with(&proxy.key));
    let _known = bridge::pretend(Computer {
        installed: vec![proxy.der.clone()],
        ..Default::default()
    });
    let (_dir, store) = mailbox();
    assert!(connect(&store, &running.form()).unwrap()["bridgeCertificatePrompt"].is_object());
}

#[test]
fn a_chosen_file_is_the_only_certificate_taken() {
    let _lang = ScopedLang::new(Lang::En);
    let made = Made::bridge();
    let dir = folder(&[("exported.cer", &made.der), ("key.der", &made.key)]);
    let running = Running::new(made.shown_with(&made.key));
    let (_dir, store) = mailbox();
    let mut form = running.form();
    form["certificateFile"] = json!(dir.path().join("exported.cer"));
    let account = val(&connect(&store, &form).unwrap(), "/account");
    let saved = store.config(&account).unwrap();
    assert_eq!(saved["certificate"], made.pem());
    // Where the file was is nobody's business afterwards.
    assert!(saved["certificateFile"].is_null());

    form["certificateFile"] = json!(dir.path().join("key.der"));
    assert!(connect(&store, &form).is_err());
    form["certificateFile"] = json!(dir.path().join("missing.pem"));
    assert!(connect(&store, &form).is_err());
    // Bridge shows another one: the file is not swapped for it behind the scenes.
    let other = Made::bridge();
    let running = Running::new(other.shown_with(&other.key));
    let mut form = running.form();
    form["certificateFile"] = json!(dir.path().join("exported.cer"));
    let refused = connect(&store, &form).unwrap_err().to_string();
    assert!(refused.contains("different certificate"), "{refused}");
    assert!(!running.signs_in());
}

#[test]
fn reconnecting_keeps_the_saved_certificate_until_bridge_changes_it() {
    let made = Made::bridge();
    let running = Running::new(made.shown_with(&made.key));
    let (_dir, store) = mailbox();
    let mut form = running.form();
    form["certificate"] = json!(made.pem());
    let account = val(&connect(&store, &form).unwrap(), "/account");

    let mut again = running.form();
    again["expectedAccount"] = json!(account);
    assert_eq!(connect(&store, &again).unwrap()["account"], account);
    assert_eq!(store.config(&account).unwrap()["certificate"], made.pem());

    // Bridge was reset. The mailbox keeps what it has until somebody agrees.
    let new = Made::bridge();
    *running.shown.0.lock().unwrap() = new.shown_with(&new.key);
    let asked = connect(&store, &again).unwrap();
    let ask = &asked["bridgeCertificatePrompt"];
    assert_eq!(
        (&ask["pem"], &ask["changed"]),
        (&json!(new.pem()), &json!(true))
    );
    assert_eq!(store.config(&account).unwrap()["certificate"], made.pem());
    again["certificate"] = ask["pem"].clone();
    assert_eq!(connect(&store, &again).unwrap()["account"], account);
    assert_eq!(store.config(&account).unwrap()["certificate"], new.pem());
}

#[test]
fn a_certificate_that_replaces_a_known_one_is_always_asked_about() {
    let (old, new) = (Made::bridge(), Made::bridge());
    let dir = folder(&[("cert.pem", new.pem().as_bytes())]);
    // Everything on this computer vouches for the new certificate.
    let _known = bridge::pretend(Computer {
        folders: vec![dir.path().to_path_buf()],
        installed: vec![new.der.clone()],
        ..Default::default()
    });
    let changed = |answer: &Value| {
        let ask = &answer["bridgeCertificatePrompt"];
        assert_eq!(ask["pem"], new.pem(), "{answer}");
        assert_eq!(ask["changed"], true);
    };

    // Agreed to a moment ago, for an account that is not there yet.
    let running = Running::new(new.shown_with(&new.key));
    let (_dir, store) = mailbox();
    let mut form = running.form();
    form["certificate"] = json!(old.pem());
    changed(&connect(&store, &form).unwrap());
    assert!(!running.signs_in());
    assert!(store.accounts().unwrap().is_empty());

    // Saved with the account.
    let running = Running::new(old.shown_with(&old.key));
    let mut form = running.form();
    form["certificate"] = json!(old.pem());
    let account = val(&connect(&store, &form).unwrap(), "/account");
    *running.shown.0.lock().unwrap() = new.shown_with(&new.key);
    running.state.lock().unwrap().commands.clear();
    let mut again = running.form();
    again["expectedAccount"] = json!(account);
    let answer = connect(&store, &again).unwrap();
    changed(&answer);
    assert!(!running.signs_in());
    assert_eq!(store.config(&account).unwrap()["certificate"], old.pem());

    again["certificate"] = answer["bridgeCertificatePrompt"]["pem"].clone();
    assert_eq!(connect(&store, &again).unwrap()["account"], account);
    assert_eq!(store.config(&account).unwrap()["certificate"], new.pem());
}

#[test]
fn a_certificate_just_agreed_to_is_not_swapped_for_the_saved_one() {
    let (old, new) = (Made::bridge(), Made::bridge());
    let running = Running::new(old.shown_with(&old.key));
    let (_dir, store) = mailbox();
    let mut form = running.form();
    form["certificate"] = json!(old.pem());
    let account = val(&connect(&store, &form).unwrap(), "/account");

    // The person agreed to the new certificate, and Bridge shows the old again.
    running.state.lock().unwrap().commands.clear();
    let mut again = running.form();
    again["expectedAccount"] = json!(account);
    again["certificate"] = json!(new.pem());
    let answer = connect(&store, &again).unwrap();
    let ask = &answer["bridgeCertificatePrompt"];
    assert_eq!(ask["pem"], old.pem(), "{answer}");
    assert_eq!(ask["changed"], true);
    assert!(!running.signs_in());
    assert_eq!(store.config(&account).unwrap()["certificate"], old.pem());
}

#[test]
fn a_closed_bridge_is_named_instead_of_a_socket_error() {
    let _lang = ScopedLang::new(Lang::En);
    let (_dir, store) = mailbox();
    let form = json!({"provider":"proton","email":"local@example.test","username":"local","password":"fixture",
        "imapHost":"127.0.0.1","imapPort":closed().to_string(),"imapTls":"STARTTLS",
        "smtpHost":"127.0.0.1","smtpPort":"1","smtpTls":"STARTTLS"});
    let error = connect(&store, &form).unwrap_err().to_string();
    assert!(error.contains("Open Proton Mail Bridge"), "{error}");
}

#[test]
fn detection_is_a_job_that_answers_with_what_it_was_asked_for() {
    let (_imap, port) = listening();
    let _known = bridge::pretend(Computer {
        ports: Some((port, closed())),
        ..Default::default()
    });
    let (_dir, store) = mailbox();
    let found = crate::jobs::execute(
        &store,
        "",
        json!({"op":"detect-bridge","body":{"then":"setup"}}),
    )
    .unwrap();
    assert_eq!(found["running"], true);
    assert_eq!(found["imapPort"], port.to_string());
    assert_eq!(found["then"], "setup");
}
