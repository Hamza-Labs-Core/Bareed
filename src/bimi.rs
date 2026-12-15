//! BIMI (Brand Indicators for Message Identification) and VMC/CMC verification.
//!
//! Fetches and renders authenticated sender logos strictly per-domain over HTTPS
//! (resolving hostnames via DoH with public-IP enforcement), verifies Mark
//! Certificates (VMC / CMC) and CRL revocation in pure Rust against bundled MVA
//! roots, and caches positive and negative results encrypted in `Store` under
//! HMAC-keyed storage keys.

use crate::pictures::{
    display_name_impersonates, evaluate_auth_with_host, is_hard_junk, is_junk_folder,
    is_public_ip_pub, link_domain_mismatch, policy_input_from_map, split_clauses_raw_pub,
    strip_rfc822_comments_pub, trusted_auth_headers, AuthOutcome, PolicyInput, ReceivingProvider,
};
use crate::store::Store;
use base64::Engine as _;
use flate2::read::GzDecoder;
use rustls_pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use ureq::unversioned::{
    resolver::{ResolvedSocketAddrs, Resolver},
    transport::{DefaultConnector, NextTimeout},
};

pub const MAX_SVG_BYTES: usize = 32 * 1024;
pub const MAX_CERT_BYTES: usize = 32 * 1024;
pub const MAX_CRL_BYTES: usize = 512 * 1024;
pub const MIN_CACHE_TTL_SECS: u64 = 86_400; // 1 day
pub const MAX_CACHE_TTL_SECS: u64 = 30 * 86_400; // 30 days
pub const DEFAULT_NEGATIVE_TTL_SECS: u64 = 86_400; // 1 day
pub const TRANSIENT_BACKOFF_SECS: i64 = 60;
pub const MIN_CRL_TTL_SECS: i64 = 3_600; // 1 hour
pub const MAX_CRL_TTL_SECS: i64 = 7 * 86_400; // 7 days
pub const LOGO_BITMAP_SIZE: u32 = 64;
pub const MAX_CONCURRENT_LOOKUPS: usize = 4;
const MAX_CHAIN_CERTS: usize = 8;
const MAX_SVG_NODES: usize = 2_000;
const MAX_SVG_COORD: f64 = 10_000.0;
pub const MAX_MESSAGE_CACHE: usize = 512;
pub const MAX_DOMAIN_CACHE: usize = 256;
pub const MAX_PENDING_QUEUE: usize = 128;
pub const MAX_CUSTOM_SELECTORS_PER_DOMAIN: usize = 2;

/// OID 1.3.6.1.5.5.7.3.31 (id-kp-BrandIndicatorforMessageIdentification) value bytes.
const BIMI_EKU_OID_BYTES: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x1f];
const LOGOTYPE_EXT_OID: &str = "1.3.6.1.5.5.7.1.12";
const MARK_TYPE_OID: &str = "1.3.6.1.4.1.53087.1.13";
const ORG_NAME_OID: &str = "2.5.4.10";
const SHA256_OID_BYTES: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];

/// Bundled BIMI Mark Verifying Authority (MVA) root CA certificates as published
/// at https://bimigroup.org/vmc-issuers/:
/// - DigiCert Verified Mark Root CA (2019-2049)
/// - Entrust Verified Mark Root Certification Authority - VMCR1 (2021-2040, now Sectigo)
/// - GlobalSign Verified Mark Root R42 (2023-2042)
/// - SSL.com VMC ECC Root CA 2024 (2024-2048)
/// - SSL.com VMC RSA Root CA 2024 (2024-2048)
const BUNDLED_MVA_ROOTS_PEM: &[&str] = &[
    include_str!("bimi_roots/digicert_vmc_root.pem"),
    include_str!("bimi_roots/entrust_vmcr1_root.pem"),
    include_str!("bimi_roots/globalsign_r42_root.pem"),
    include_str!("bimi_roots/sslcom_vmc_ecc_2024.pem"),
    include_str!("bimi_roots/sslcom_vmc_rsa_2024.pem"),
];

const DOH_ENDPOINTS: &[&str] = &[
    "https://cloudflare-dns.com/dns-query",
    "https://dns.google/dns-query",
];

fn trace_log(event: &str, detail: &str) {
    let Ok(path) = std::env::var("BAREED_BIMI_LOG") else {
        return;
    };
    if path.trim().is_empty() {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let ts = now_unix_secs();
        let _ = writeln!(f, "{ts} [bimi] {event}: {detail}");
    }
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn bundled_mva_trust_anchors() -> &'static [TrustAnchor<'static>] {
    static ANCHORS: OnceLock<Vec<TrustAnchor<'static>>> = OnceLock::new();
    ANCHORS
        .get_or_init(|| {
            let mut out = Vec::new();
            for pem in BUNDLED_MVA_ROOTS_PEM {
                for der in decode_pem_certs(pem.as_bytes()) {
                    if let Ok(anchor) = webpki::anchor_from_trusted_cert(&der) {
                        out.push(anchor.to_owned());
                    }
                }
            }
            out
        })
        .as_slice()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxtRecord {
    pub value: String,
    pub ttl: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DnsError {
    NxDomain,
    NoRecords,
    Transient(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
    /// Definitive failure (4xx, oversized, non-HTTPS, invalid URL).
    Permanent(String),
    /// Transient failure (timeout, connection error, 5xx).
    Transient(String),
}

pub trait DnsResolver: Send + Sync {
    fn lookup_txt(&self, name: &str) -> std::result::Result<Vec<TxtRecord>, DnsError>;
    fn lookup_ips(&self, _name: &str) -> std::result::Result<Vec<IpAddr>, DnsError> {
        Err(DnsError::NoRecords)
    }
}

pub trait HttpFetcher: Send + Sync {
    fn get_https(&self, url: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, FetchError>;
    /// Fetches a CRL distribution point (HTTP or HTTPS per RFC 5280, since MVA CRLs
    /// are cryptographically signed by the CA and commonly served over HTTP).
    fn get_crl(&self, url: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, FetchError> {
        self.get_https(url, max_bytes)
    }
}

/// Resolves only the fixed DoH bootstrap endpoints to their canonical anycast IPs
/// so DoH requests themselves never touch plain system DNS while still validating
/// TLS certificates against the endpoint hostname.
#[derive(Debug)]
struct StaticDohEndpointResolver;

impl Resolver for StaticDohEndpointResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        _timeout: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().unwrap_or("");
        let port = uri.port_u16().unwrap_or(443);
        let mut addrs = self.empty();
        if host.eq_ignore_ascii_case("cloudflare-dns.com") {
            addrs.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), port));
            addrs.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 0, 0, 1)), port));
            Ok(addrs)
        } else if host.eq_ignore_ascii_case("dns.google") {
            addrs.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), port));
            addrs.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 4, 4)), port));
            Ok(addrs)
        } else {
            Err(ureq::Error::HostNotFound)
        }
    }
}

/// Pure-Rust DNS-over-HTTPS (RFC 8484 wire format) resolver over `ureq` + `rustls`.
/// Works identically on Windows, macOS and Linux with zero native DNS config quirks,
/// zero async runtime overhead, encrypted queries, and exact authoritative TTLs.
pub struct DohDnsResolver {
    agent: ureq::Agent,
}

impl DohDnsResolver {
    pub fn new() -> Self {
        let cfg = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(5)))
            .build();
        let agent = ureq::Agent::with_parts(cfg, DefaultConnector::default(), StaticDohEndpointResolver);
        Self { agent }
    }

    fn query_wire(&self, name: &str, qtype: u16) -> std::result::Result<Vec<u8>, DnsError> {
        let query = encode_dns_query(name, qtype)
            .map_err(|e| DnsError::Transient(format!("invalid dns name: {e}")))?;
        let mut last_err = String::new();
        for endpoint in DOH_ENDPOINTS {
            match self
                .agent
                .post(*endpoint)
                .header("Content-Type", "application/dns-message")
                .header("Accept", "application/dns-message")
                .send(query.as_slice())
            {
                Ok(mut resp) if resp.status().is_success() => {
                    return resp
                        .body_mut()
                        .with_config()
                        .limit(65_536)
                        .read_to_vec()
                        .map_err(|e| DnsError::Transient(e.to_string()));
                }
                Ok(resp) => {
                    last_err = format!("DoH HTTP {}", resp.status().as_u16());
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }
        Err(DnsError::Transient(last_err))
    }
}

impl DnsResolver for DohDnsResolver {
    fn lookup_txt(&self, name: &str) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        let bytes = self.query_wire(name, 16)?;
        decode_dns_txt_response(&bytes)
    }

    fn lookup_ips(&self, name: &str) -> std::result::Result<Vec<IpAddr>, DnsError> {
        let mut ips = Vec::new();
        let mut saw_error: Option<DnsError> = None;
        for qtype in [1u16, 28u16] {
            match self.query_wire(name, qtype).and_then(|b| decode_dns_ip_response(&b)) {
                Ok(found) => ips.extend(found),
                Err(e) => saw_error = Some(e),
            }
        }
        if !ips.is_empty() {
            Ok(ips)
        } else {
            Err(saw_error.unwrap_or(DnsError::NoRecords))
        }
    }
}

#[cfg(test)]
pub fn encode_dns_txt_query(name: &str) -> std::result::Result<Vec<u8>, String> {
    encode_dns_query(name, 16)
}

pub fn encode_dns_query(name: &str, qtype: u16) -> std::result::Result<Vec<u8>, String> {
    let trimmed = name.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err("empty or overly long DNS name".into());
    }
    let mut pkt = Vec::with_capacity(12 + trimmed.len() + 6);
    // Header: ID=0 (RFC 8484 §4.1), RD=1, QDCOUNT=1
    pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 || !label.is_ascii() {
            return Err("invalid DNS label".into());
        }
        pkt.push(label.len() as u8);
        pkt.extend_from_slice(label.as_bytes());
    }
    pkt.push(0); // root label
    pkt.extend_from_slice(&qtype.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN (1)
    Ok(pkt)
}

fn skip_dns_name(pkt: &[u8], mut offset: usize) -> Option<usize> {
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > 128 || offset >= pkt.len() {
            return None;
        }
        let b = pkt[offset];
        if b == 0 {
            return Some(offset + 1);
        }
        if b & 0xC0 == 0xC0 {
            return (offset + 2 <= pkt.len()).then_some(offset + 2);
        }
        if b & 0xC0 != 0 {
            return None;
        }
        let label_len = b as usize;
        offset = offset.checked_add(1 + label_len)?;
        if offset > pkt.len() {
            return None;
        }
    }
}

pub fn decode_dns_txt_response(pkt: &[u8]) -> std::result::Result<Vec<TxtRecord>, DnsError> {
    if pkt.len() < 12 {
        return Err(DnsError::Transient("truncated DNS header".into()));
    }
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    let rcode = flags & 0x000F;
    if rcode == 3 {
        return Err(DnsError::NxDomain);
    }
    if rcode != 0 {
        return Err(DnsError::Transient(format!("DNS RCODE {rcode}")));
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let mut off = 12usize;
    for _ in 0..qdcount {
        off = skip_dns_name(pkt, off)
            .ok_or_else(|| DnsError::Transient("malformed DNS question".into()))?;
        off = off
            .checked_add(4)
            .filter(|&o| o <= pkt.len())
            .ok_or_else(|| DnsError::Transient("truncated DNS question".into()))?;
    }
    let mut records = Vec::new();
    for _ in 0..ancount {
        off = skip_dns_name(pkt, off)
            .ok_or_else(|| DnsError::Transient("malformed DNS answer name".into()))?;
        if off + 10 > pkt.len() {
            return Err(DnsError::Transient("truncated DNS answer header".into()));
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let rclass = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]);
        let ttl = u32::from_be_bytes([pkt[off + 4], pkt[off + 5], pkt[off + 6], pkt[off + 7]]);
        let rdlength = u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]) as usize;
        off += 10;
        if off + rdlength > pkt.len() {
            return Err(DnsError::Transient("truncated DNS rdata".into()));
        }
        let rdata = &pkt[off..off + rdlength];
        off += rdlength;
        if rtype == 16 && rclass == 1 {
            let mut pos = 0usize;
            let mut joined = Vec::with_capacity(rdlength);
            let mut ok = true;
            while pos < rdata.len() {
                let len = rdata[pos] as usize;
                pos += 1;
                if pos + len > rdata.len() {
                    ok = false;
                    break;
                }
                joined.extend_from_slice(&rdata[pos..pos + len]);
                pos += len;
            }
            if ok {
                if let Ok(s) = String::from_utf8(joined) {
                    records.push(TxtRecord { value: s, ttl });
                }
            }
        }
    }
    if records.is_empty() {
        Err(DnsError::NoRecords)
    } else {
        Ok(records)
    }
}

pub fn decode_dns_ip_response(pkt: &[u8]) -> std::result::Result<Vec<IpAddr>, DnsError> {
    if pkt.len() < 12 {
        return Err(DnsError::Transient("truncated DNS header".into()));
    }
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    let rcode = flags & 0x000F;
    if rcode == 3 {
        return Err(DnsError::NxDomain);
    }
    if rcode != 0 {
        return Err(DnsError::Transient(format!("DNS RCODE {rcode}")));
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let mut off = 12usize;
    for _ in 0..qdcount {
        off = skip_dns_name(pkt, off)
            .ok_or_else(|| DnsError::Transient("malformed DNS question".into()))?;
        off = off
            .checked_add(4)
            .filter(|&o| o <= pkt.len())
            .ok_or_else(|| DnsError::Transient("truncated DNS question".into()))?;
    }
    let mut ips = Vec::new();
    for _ in 0..ancount {
        off = skip_dns_name(pkt, off)
            .ok_or_else(|| DnsError::Transient("malformed DNS answer name".into()))?;
        if off + 10 > pkt.len() {
            return Err(DnsError::Transient("truncated DNS answer header".into()));
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let rclass = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]);
        let rdlength = u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]) as usize;
        off += 10;
        if off + rdlength > pkt.len() {
            return Err(DnsError::Transient("truncated DNS rdata".into()));
        }
        let rdata = &pkt[off..off + rdlength];
        off += rdlength;
        if rclass == 1 && rtype == 1 && rdlength == 4 {
            ips.push(IpAddr::V4(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3])));
        } else if rclass == 1 && rtype == 28 && rdlength == 16 {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(rdata);
            ips.push(IpAddr::V6(Ipv6Addr::from(octets)));
        }
    }
    if ips.is_empty() {
        Err(DnsError::NoRecords)
    } else {
        Ok(ips)
    }
}

/// Resolves logo, certificate, and CRL hostnames strictly through DoH (never
/// plain system DNS) and enforces that EVERY returned IP is globally routable.
struct DohPublicResolver {
    dns: Arc<dyn DnsResolver>,
}

impl std::fmt::Debug for DohPublicResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DohPublicResolver")
    }
}

fn filter_public_ips(ips: &[IpAddr]) -> std::result::Result<Vec<IpAddr>, &'static str> {
    if ips.is_empty() {
        return Err("no addresses resolved");
    }
    // Reject the entire host if ANY resolved address is private/loopback/non-public
    // (same conservative SSRF defense as `pictures::PublicOnly`).
    if ips.iter().any(|ip| !is_public_ip_pub(*ip)) {
        return Err("host resolved to non-public address");
    }
    Ok(ips.to_vec())
}

impl Resolver for DohPublicResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        _timeout: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().ok_or(ureq::Error::HostNotFound)?;
        let default_port = if uri.scheme_str() == Some("http") { 80 } else { 443 };
        let port = uri.port_u16().unwrap_or(default_port);
        let ips = if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
            vec![ip]
        } else {
            self.dns
                .lookup_ips(host)
                .map_err(|_| ureq::Error::HostNotFound)?
        };
        let public_ips = filter_public_ips(&ips).map_err(|_| ureq::Error::HostNotFound)?;
        let mut addrs = self.empty();
        for ip in public_ips {
            if addrs.len() < 16 {
                addrs.push(SocketAddr::new(ip, port));
            }
        }
        if addrs.is_empty() {
            Err(ureq::Error::HostNotFound)
        } else {
            Ok(addrs)
        }
    }
}

/// DoH-resolved, SSRF-safe, cookie-free, identifying-header-free fetcher.
pub struct PublicHttpFetcher {
    agent: ureq::Agent,
}

impl PublicHttpFetcher {
    pub fn new(dns: Arc<dyn DnsResolver>) -> Self {
        let config = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(6)))
            .build();
        let agent = ureq::Agent::with_parts(
            config,
            DefaultConnector::default(),
            DohPublicResolver { dns },
        );
        Self { agent }
    }

    fn fetch_inner(
        &self,
        url: &str,
        max_bytes: usize,
        allow_http: bool,
    ) -> std::result::Result<Vec<u8>, FetchError> {
        let parsed =
            url::Url::parse(url).map_err(|e| FetchError::Permanent(format!("invalid url: {e}")))?;
        let scheme_ok = parsed.scheme() == "https" || (allow_http && parsed.scheme() == "http");
        if !scheme_ok
            || parsed.port().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(FetchError::Permanent(
                "disallowed URL scheme, port, or credentials".into(),
            ));
        }
        let mut resp = match self.agent.get(parsed.as_str()).call() {
            Ok(r) => r,
            Err(ureq::Error::StatusCode(code)) if (400..500).contains(&code) && code != 429 => {
                return Err(FetchError::Permanent(format!("HTTP {code}")));
            }
            Err(e) => return Err(FetchError::Transient(format!("fetch failed: {e}"))),
        };
        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            if (400..500).contains(&status) && status != 429 {
                return Err(FetchError::Permanent(format!("HTTP {status}")));
            }
            return Err(FetchError::Transient(format!("HTTP {status}")));
        }
        let bytes = resp
            .body_mut()
            .with_config()
            .limit((max_bytes + 1) as u64)
            .read_to_vec()
            .map_err(|e| FetchError::Transient(format!("read failed: {e}")))?;
        if bytes.len() > max_bytes {
            return Err(FetchError::Permanent(format!(
                "response exceeded {max_bytes} byte cap"
            )));
        }
        Ok(bytes)
    }
}

impl HttpFetcher for PublicHttpFetcher {
    fn get_https(&self, url: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, FetchError> {
        self.fetch_inner(url, max_bytes, false)
    }

    fn get_crl(&self, url: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, FetchError> {
        self.fetch_inner(url, max_bytes, true)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BimiRecord {
    pub location: Option<String>,
    pub authority: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MarkKind {
    #[default]
    None,
    Vmc,
    Cmc,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedMark {
    pub kind: MarkKind,
    pub organization: String,
    pub embedded_svg: Option<Vec<u8>>,
    pub logo_matches: bool,
    pub show_checkmark: bool,
    pub not_after: i64,
    pub crl_urls: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct EligibilityInput<'a> {
    pub policy: &'a PolicyInput,
    pub bimi_selector: Option<&'a str>,
    pub bimi_selector_dkim_domains: &'a [String],
    pub show_sender_logos: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EligibleTarget {
    pub from_domain: String,
    pub org_domain: String,
    pub selector: String,
    /// Keyed by exact `from_domain|selector` so subdomains never inherit a
    /// sibling's DMARC enforcement or cached logo/checkmark.
    pub cache_key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BimiStatus {
    Ok,
    None,
    Transient,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedBimi {
    pub status: BimiStatus,
    pub rgba_png: Option<Vec<u8>>,
    pub verified: bool,
    pub mark_kind: MarkKind,
    pub verified_org: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug)]
pub struct RenderedLogo {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Parses `BIMI-Selector: v=BIMI1; s=<selector>;` header into a safe DNS label.
pub fn parse_bimi_selector(header_val: &str) -> Option<String> {
    let mut version_ok = false;
    let mut selector: Option<String> = None;
    for part in header_val.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if key == "v" && val.eq_ignore_ascii_case("BIMI1") {
            version_ok = true;
        } else if key == "s" {
            let clean = val.to_ascii_lowercase();
            if is_valid_dns_label(&clean) {
                selector = Some(clean);
            } else {
                return None;
            }
        }
    }
    if version_ok {
        selector
    } else {
        None
    }
}

/// Parses a `v=BIMI1; l=<https svg url>; a=<https vmc/cmc url>` DNS TXT record.
pub fn parse_bimi_txt(txt: &str) -> Option<BimiRecord> {
    let mut parts = txt.split(';');
    let first = parts.next()?.trim();
    let (vk, vv) = first.split_once('=')?;
    if !vk.trim().eq_ignore_ascii_case("v") || vv.trim() != "BIMI1" {
        return None;
    }
    let mut location: Option<String> = None;
    let mut authority: Option<String> = None;
    let mut saw_l = false;
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "l" => {
                saw_l = true;
                if val.is_empty() {
                    location = None;
                } else if val.len() <= 2048 {
                    let parsed = url::Url::parse(val).ok()?;
                    if parsed.scheme() != "https" {
                        return None;
                    }
                    location = Some(parsed.into());
                } else {
                    return None;
                }
            }
            "a" => {
                if !val.is_empty() && !val.eq_ignore_ascii_case("self") && val.len() <= 2048 {
                    if let Ok(parsed) = url::Url::parse(val) {
                        if parsed.scheme() == "https" {
                            authority = Some(parsed.into());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if !saw_l {
        return None;
    }
    Some(BimiRecord {
        location,
        authority,
    })
}

/// Checks whether a domain's DNS DMARC TXT records enforce `p=quarantine` or
/// `p=reject` (or `sp=` on organizational-domain fallback) at `pct=100`.
pub fn dmarc_enforcing(txt_records: &[TxtRecord], is_subdomain_fallback: bool) -> bool {
    let mut dmarc_records = Vec::new();
    for rec in txt_records {
        let trimmed = rec.value.trim();
        let first = trimmed.split(';').next().unwrap_or("").trim();
        if let Some((k, v)) = first.split_once('=') {
            if k.trim().eq_ignore_ascii_case("v") && v.trim() == "DMARC1" {
                dmarc_records.push(trimmed);
            }
        }
    }
    if dmarc_records.len() != 1 {
        return false;
    }
    let mut p_val: Option<String> = None;
    let mut sp_val: Option<String> = None;
    let mut pct_val: u32 = 100;
    for tag in dmarc_records[0].split(';').skip(1) {
        let Some((k, v)) = tag.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().to_ascii_lowercase();
        match key.as_str() {
            "p" => p_val = Some(val),
            "sp" => sp_val = Some(val),
            "pct" => {
                let Ok(n) = val.parse::<u32>() else {
                    return false;
                };
                pct_val = n;
            }
            _ => {}
        }
    }
    if pct_val != 100 {
        return false;
    }
    let effective = if is_subdomain_fallback {
        sp_val.as_deref().or(p_val.as_deref())
    } else {
        p_val.as_deref()
    };
    matches!(effective, Some("quarantine" | "reject"))
}

fn normalize_domain(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_matches('"')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if cleaned.is_empty() || cleaned.len() > 253 {
        return None;
    }
    if cleaned.parse::<IpAddr>().is_ok() {
        return None;
    }
    let host = url::Host::parse(&cleaned).ok()?;
    let domain = match host {
        url::Host::Domain(d) => d,
        _ => return None,
    };
    if !domain.contains('.') {
        return None;
    }
    if !domain
        .split('.')
        .all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        return None;
    }
    Some(domain)
}

fn organizational_domain(domain: &str) -> Option<String> {
    let norm = normalize_domain(domain)?;
    let org = psl::domain_str(&norm)?;
    if org.is_empty() || !org.contains('.') {
        return None;
    }
    Some(org.to_owned())
}

fn extract_sender_domain(address: &str) -> Option<String> {
    let trimmed = address.trim();
    let (_, domain) = trimmed.rsplit_once('@')?;
    normalize_domain(domain)
}

struct TrustedAuthEvidence {
    dmarc_header_from: String,
    dkim_pass_domains: Vec<String>,
}

/// Extracts exact, unambiguous DMARC `header.from` and passing DKIM `header.d`
/// domains from the receiving provider's trusted `Authentication-Results` headers.
///
/// Rejects:
/// - any non-pass DMARC result (`fail`, `none`, `bestguesspass`, `temperror`, `permerror`)
/// - missing, duplicate, or conflicting `header.from=` values
fn extract_trusted_auth_evidence(policy: &PolicyInput) -> Option<TrustedAuthEvidence> {
    let trusted_host =
        (!policy.trusted_auth_host.is_empty()).then_some(policy.trusted_auth_host.as_str());
    if evaluate_auth_with_host(&policy.auth_headers, policy.provider, trusted_host)
        != AuthOutcome::Pass
    {
        return None;
    }
    let trusted = trusted_auth_headers(&policy.auth_headers, policy.provider, trusted_host);
    if trusted.is_empty() {
        return None;
    }
    let mut dmarc_domain: Option<String> = None;
    let mut dkim_pass_domains: Vec<String> = Vec::new();
    for header in trusted {
        for raw_clause in split_clauses_raw_pub(&header.value) {
            let Some((raw_lhs, raw_rhs)) = raw_clause.split_once('=') else {
                continue;
            };
            let lhs = strip_rfc822_comments_pub(raw_lhs);
            let method = lhs
                .trim()
                .split('/')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let rhs_clean = strip_rfc822_comments_pub(raw_rhs);
            let mut tokens = rhs_clean.split_whitespace();
            let result = tokens
                .next()
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
                .to_ascii_lowercase();
            match method.as_str() {
                "dmarc" => {
                    if result != "pass" {
                        return None;
                    }
                    let mut clause_from: Option<String> = None;
                    for tok in tokens {
                        if let Some((pk, pv)) = tok.split_once('=') {
                            if pk.trim().eq_ignore_ascii_case("header.from") {
                                // Reject duplicate `header.from=` tokens inside one clause.
                                if clause_from.is_some() {
                                    return None;
                                }
                                let dom = normalize_domain(pv)?;
                                clause_from = Some(dom);
                            }
                        }
                    }
                    let dom = clause_from?;
                    if let Some(prev) = &dmarc_domain {
                        if prev != &dom {
                            return None;
                        }
                    } else {
                        dmarc_domain = Some(dom);
                    }
                }
                "dkim" if result == "pass" => {
                    for tok in tokens {
                        if let Some((pk, pv)) = tok.split_once('=') {
                            if pk.trim().eq_ignore_ascii_case("header.d") {
                                if let Some(dom) = normalize_domain(pv) {
                                    if !dkim_pass_domains.contains(&dom) {
                                        dkim_pass_domains.push(dom);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Some(TrustedAuthEvidence {
        dmarc_header_from: dmarc_domain?,
        dkim_pass_domains,
    })
}

/// Evaluates local message-level BIMI eligibility (before DNS lookup).
/// Enforces:
/// - setting ON
/// - not junk, not blocked sender
/// - not suspicious (display-name impersonation, link domain mismatch)
/// - trusted `dmarc=pass` with exact, unambiguous `header.from == from_domain`
/// - `BIMI-Selector` ignored (falls back to `"default"`) unless covered by a
///   passing, aligned DKIM signature (`bimi_selector_dkim_domains` intersects
///   trusted `dkim=pass header.d=` aligned with `org_domain`)
/// - exact `from_domain|selector` cache key
pub fn evaluate_eligibility(input: &EligibilityInput<'_>) -> Option<EligibleTarget> {
    if !input.show_sender_logos {
        return None;
    }
    let p = input.policy;
    if p.sender_blocked {
        trace_log("eligibility", "reject: blocked sender");
        return None;
    }
    let hard_junk = is_junk_folder(&p.folder, &p.folder_role, p.provider)
        || (!p.not_junk_override
            && (is_hard_junk(p.is_junk, &p.folder, &p.folder_role, p.provider, &p.labels)
                || p.spam_flag
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("yes"))
                || p.exchange_scl.is_some_and(|scl| scl >= 5)));
    if hard_junk {
        trace_log("eligibility", "reject: junk");
        return None;
    }
    if display_name_impersonates(&p.from_name, &p.sender) {
        trace_log("eligibility", "reject: display-name impersonation");
        return None;
    }
    if !p.html.is_empty() && link_domain_mismatch(&p.html) {
        trace_log("eligibility", "reject: link domain mismatch");
        return None;
    }
    let from_domain = extract_sender_domain(&p.sender)?;
    let org_domain = organizational_domain(&from_domain)?;
    let evidence = extract_trusted_auth_evidence(p)?;
    // Require exact equality between the message's From domain and the DMARC-passing header.from.
    if evidence.dmarc_header_from != from_domain {
        trace_log(
            "eligibility",
            &format!(
                "reject: header.from mismatch from={from_domain} dmarc={}",
                evidence.dmarc_header_from
            ),
        );
        return None;
    }
    // Always use "default" unless a custom BIMI-Selector is covered by a passing,
    // aligned DKIM signature (prevents unsigned per-recipient tracking beacons).
    let selector = match input.bimi_selector.and_then(parse_bimi_selector) {
        Some(sel) if sel != "default" => {
            let dkim_covered_and_aligned = input.bimi_selector_dkim_domains.iter().any(|d| {
                let Some(norm_d) = normalize_domain(d) else {
                    return false;
                };
                let aligned = norm_d == from_domain
                    || organizational_domain(&norm_d).as_deref() == Some(org_domain.as_str());
                aligned && evidence.dkim_pass_domains.contains(&norm_d)
            });
            if dkim_covered_and_aligned {
                sel
            } else {
                "default".to_owned()
            }
        }
        _ => "default".to_owned(),
    };
    let cache_key = format!("{from_domain}|{selector}");
    Some(EligibleTarget {
        from_domain,
        org_domain,
        selector,
        cache_key,
    })
}

fn strip_css_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("*/") {
            rest = &after[end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn contains_forbidden_url_ref(val: &str) -> bool {
    let no_comments = strip_css_comments(val);
    let lower = no_comments.to_ascii_lowercase();
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.contains("javascript:")
        || compact.contains("vbscript:")
        || compact.contains("data:")
        || compact.contains("http://")
        || compact.contains("https://")
        || compact.contains("file:")
        || compact.contains("ftp:")
        || compact.contains("@import")
        || compact.contains("expression(")
    {
        return true;
    }
    let mut rest = compact.as_str();
    while let Some(idx) = rest.find("url(") {
        let after = &rest[idx + 4..];
        let trimmed = after.trim_start_matches(['\'', '"']);
        if !trimmed.starts_with('#') {
            return true;
        }
        rest = after;
    }
    false
}

fn parse_bounded_svg_length(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let num_part: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | 'e' | 'E'))
        .collect();
    match num_part.parse::<f64>() {
        Ok(n) => n.is_finite() && n.abs() <= MAX_SVG_COORD,
        Err(_) => false,
    }
}

/// Validates that `svg_bytes` conforms to SVG Tiny PS security constraints:
/// - <= 32 KB, valid UTF-8, no DTD/entities/xml-stylesheet
/// - root `<svg>` with required `baseProfile="tiny-ps"`
/// - bounded node count (`<= 2000`) and bounded viewBox/dimensions (`<= 10000`)
/// - rejects `<script>`, `<image>`, `<foreignObject>`, `<pattern>`, `<filter>`,
///   `<mask>`, `<clipPath>`, `<marker>`, `<symbol>`, `<fe*>`, `<a ...>`, animations
/// - rejects all `on*` event handlers and external URLs across all attributes and
///   concatenated `<style>` text nodes (after stripping CSS comments)
pub fn sanitize_svg_tiny_ps(svg_bytes: &[u8]) -> std::result::Result<&str, String> {
    if svg_bytes.is_empty() {
        return Err("empty SVG".into());
    }
    if svg_bytes.len() > MAX_SVG_BYTES {
        return Err(format!("SVG exceeds {MAX_SVG_BYTES} byte cap"));
    }
    let text = std::str::from_utf8(svg_bytes).map_err(|_| "SVG is not valid UTF-8".to_owned())?;
    let lower_raw = text.to_ascii_lowercase();
    if lower_raw.contains("<!doctype")
        || lower_raw.contains("<!entity")
        || lower_raw.contains("<?xml-stylesheet")
    {
        return Err("SVG contains forbidden DTD or processing instruction".into());
    }
    let doc = roxmltree::Document::parse(text).map_err(|e| format!("invalid SVG XML: {e}"))?;
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("svg") {
        return Err("root element is not <svg>".into());
    }
    // Require explicit `baseProfile="tiny-ps"` per SVG Tiny PS profile.
    match root.attribute("baseProfile") {
        Some(profile) if profile.trim().eq_ignore_ascii_case("tiny-ps") => {}
        Some(other) => return Err(format!("unsupported SVG baseProfile: {other}")),
        None => return Err("SVG missing required baseProfile=\"tiny-ps\"".into()),
    }
    if let Some(vb) = root.attribute("viewBox") {
        let nums: Vec<f64> = vb
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f64>().ok())
            .collect();
        if nums.len() != 4 || nums.iter().any(|n| !n.is_finite() || n.abs() > MAX_SVG_COORD) || nums[2] <= 0.0 || nums[3] <= 0.0 {
            return Err("invalid or oversized SVG viewBox".into());
        }
    }
    for dim in ["width", "height"] {
        if let Some(v) = root.attribute(dim) {
            if !parse_bounded_svg_length(v) {
                return Err(format!("invalid or oversized SVG {dim}"));
            }
        }
    }
    let mut node_count = 0usize;
    for node in doc.descendants() {
        node_count += 1;
        if node_count > MAX_SVG_NODES {
            return Err("SVG exceeds node count limit".into());
        }
        if node.is_element() {
            let tag = node.tag_name().name().to_ascii_lowercase();
            if tag.starts_with("fe")
                || matches!(
                    tag.as_str(),
                    "script"
                        | "foreignobject"
                        | "iframe"
                        | "object"
                        | "embed"
                        | "applet"
                        | "audio"
                        | "video"
                        | "canvas"
                        | "image"
                        | "pattern"
                        | "filter"
                        | "mask"
                        | "clippath"
                        | "marker"
                        | "symbol"
                        | "switch"
                        | "a"
                        | "animate"
                        | "animatemotion"
                        | "animatetransform"
                        | "animatecolor"
                        | "set"
                        | "discard"
                        | "handler"
                        | "listener"
                        | "tref"
                        | "cursor"
                        | "font-face-uri"
                )
            {
                return Err(format!("forbidden SVG element <{tag}>"));
            }
            if tag == "style" {
                // Concatenate ALL text children (not just first) so XML comments
                // cannot split `@import` or `url(...)` across sibling text nodes.
                let mut css = String::new();
                for child in node.children() {
                    if child.is_text() {
                        if let Some(t) = child.text() {
                            css.push_str(t);
                        }
                    }
                }
                if contains_forbidden_url_ref(&css) {
                    return Err("forbidden external reference in <style>".into());
                }
            }
            for attr in node.attributes() {
                let name = attr.name().to_ascii_lowercase();
                let val = attr.value().trim();
                if name.starts_with("on") {
                    return Err(format!("forbidden event handler attribute {name}"));
                }
                if matches!(name.as_str(), "filter" | "mask" | "clip-path") {
                    return Err(format!("forbidden rendering attribute {name}"));
                }
                if name == "href" || name.ends_with(":href") {
                    if !val.starts_with('#') {
                        return Err(format!("forbidden external href: {val}"));
                    }
                } else if contains_forbidden_url_ref(val) {
                    return Err(format!("forbidden external reference in attribute {name}"));
                }
            }
        }
    }
    Ok(text)
}

/// Renders a sanitized SVG Tiny PS logo via `resvg` into a square RGBA8 bitmap
/// cropped cleanly to an antialiased circle (like Gmail).
pub fn render_svg_circle(svg_bytes: &[u8], size: u32) -> std::result::Result<RenderedLogo, String> {
    let _ = sanitize_svg_tiny_ps(svg_bytes)?;
    if size == 0 || size > 512 {
        return Err("invalid render size".into());
    }
    let mut opts = resvg::usvg::Options::default();
    opts.resources_dir = None;
    opts.image_href_resolver = resvg::usvg::ImageHrefResolver {
        resolve_data: Box::new(|_, _, _| None),
        resolve_string: Box::new(|_, _| None),
    };
    let tree = resvg::usvg::Tree::from_data(svg_bytes, &opts)
        .map_err(|e| format!("SVG parse failed: {e}"))?;
    let svg_size = tree.size();
    if svg_size.width() <= 0.0 || svg_size.height() <= 0.0 {
        return Err("SVG has zero dimensions".into());
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)
        .ok_or_else(|| "failed to allocate pixmap".to_owned())?;
    pixmap.fill(resvg::tiny_skia::Color::WHITE);

    let target = size as f32;
    let scale = (target / svg_size.width()).min(target / svg_size.height());
    let dx = (target - svg_size.width() * scale) * 0.5;
    let dy = (target - svg_size.height() * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let center = target * 0.5;
    let radius = center;
    let data = pixmap.data();
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5 - center;
            let fy = y as f32 + 0.5 - center;
            let dist = (fx * fx + fy * fy).sqrt();
            let coverage = if dist <= radius - 1.0 {
                1.0
            } else if dist >= radius {
                0.0
            } else {
                radius - dist
            };
            let idx = ((y * size + x) * 4) as usize;
            if coverage <= 0.0 {
                rgba[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let a = data[idx + 3];
            if a == 0 {
                rgba[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let af = a as f32 / 255.0;
            let r = ((data[idx] as f32 / af).round()).clamp(0.0, 255.0) as u8;
            let g = ((data[idx + 1] as f32 / af).round()).clamp(0.0, 255.0) as u8;
            let b = ((data[idx + 2] as f32 / af).round()).clamp(0.0, 255.0) as u8;
            let out_a = ((a as f32 * coverage).round()).clamp(0.0, 255.0) as u8;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = out_a;
        }
    }
    Ok(RenderedLogo {
        width: size,
        height: size,
        rgba,
    })
}

pub fn encode_rendered_png(rendered: &RenderedLogo) -> std::result::Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut buf);
    image::ImageEncoder::write_image(
        encoder,
        &rendered.rgba,
        rendered.width,
        rendered.height,
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(buf)
}

pub fn decode_png_to_slint_image(png_bytes: &[u8]) -> Option<slint::Image> {
    let img = image::load_from_memory(png_bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || w > 512 || h > 512 {
        return None;
    }
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    Some(slint::Image::from_rgba8(buf))
}

fn decode_pem_certs(pem_bytes: &[u8]) -> Vec<CertificateDer<'static>> {
    let Ok(text) = std::str::from_utf8(pem_bytes) else {
        return Vec::new();
    };
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(BEGIN) {
        if out.len() >= MAX_CHAIN_CERTS {
            break;
        }
        let after_begin = &rest[start + BEGIN.len()..];
        let Some(end) = after_begin.find(END) else {
            break;
        };
        let b64: String = after_begin[..end]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(&b64) {
            out.push(CertificateDer::from(der));
        }
        rest = &after_begin[end + END.len()..];
    }
    out
}

fn decode_crl_der(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.first() == Some(&0x30) {
        return Some(raw.to_vec());
    }
    let text = std::str::from_utf8(raw).ok()?;
    const BEGIN: &str = "-----BEGIN X509 CRL-----";
    const END: &str = "-----END X509 CRL-----";
    let start = text.find(BEGIN)?;
    let after = &text[start + BEGIN.len()..];
    let end = after.find(END)?;
    let b64: String = after[..end].chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD.decode(&b64).ok()
}

// Minimal DER TLV reader for RFC 3709 / RFC 9399 Logotype extension parsing.
struct DerTlv<'a> {
    tag: u8,
    value: &'a [u8],
    rest: &'a [u8],
}

fn read_der_tlv(input: &[u8]) -> Option<DerTlv<'_>> {
    let &tag = input.first()?;
    let &len_byte = input.get(1)?;
    let (len, hdr_len) = if len_byte < 0x80 {
        (len_byte as usize, 2usize)
    } else {
        let num_bytes = (len_byte & 0x7F) as usize;
        if num_bytes == 0 || num_bytes > 4 || input.len() < 2 + num_bytes {
            return None;
        }
        let mut l = 0usize;
        for &b in &input[2..2 + num_bytes] {
            l = (l << 8) | (b as usize);
        }
        (l, 2 + num_bytes)
    };
    let end = hdr_len.checked_add(len)?;
    if end > input.len() {
        return None;
    }
    Some(DerTlv {
        tag,
        value: &input[hdr_len..end],
        rest: &input[end..],
    })
}

/// Returns true iff `seq_body` is the contents of a `LogotypeDetails` SEQUENCE:
/// `mediaType IA5String (0x16)`, `logotypeHash SEQUENCE (0x30)`, `logotypeURI SEQUENCE (0x30)`.
fn is_logotype_details_body(seq_body: &[u8]) -> bool {
    let Some(media) = read_der_tlv(seq_body) else {
        return false;
    };
    if media.tag != 0x16 {
        return false;
    }
    let Some(hashes) = read_der_tlv(media.rest) else {
        return false;
    };
    if hashes.tag != 0x30 {
        return false;
    }
    let Some(uris) = read_der_tlv(hashes.rest) else {
        return false;
    };
    uris.tag == 0x30 && uris.rest.is_empty()
}

/// Returns true iff `bytes` is a `SEQUENCE OF LogotypeImage` (each item is a
/// `LogotypeImage` SEQUENCE whose first child is a `LogotypeDetails` SEQUENCE).
fn is_logotype_image_list_body(bytes: &[u8]) -> bool {
    let Some(first_img) = read_der_tlv(bytes) else {
        return false;
    };
    if first_img.tag != 0x30 {
        return false;
    }
    let Some(details) = read_der_tlv(first_img.value) else {
        return false;
    };
    details.tag == 0x30 && is_logotype_details_body(details.value)
}

struct ParsedLogotype {
    sha256_hashes: Vec<[u8; 32]>,
    raw_payload: Vec<u8>,
    svg_bytes: Vec<u8>,
}

/// Parses RFC 3709 / RFC 9399 `LogotypeExtn` (`1.3.6.1.5.5.7.1.12`), accurately
/// handling BOTH RFC 9399 Appendix A IMPLICIT tagging (`direct [0] LogotypeData`
/// where `0xA0` directly holds `image SEQUENCE OF LogotypeImage`) AND EXPLICIT
/// tagging (`0xA0` -> `0x30 LogotypeData` -> `0x30 SEQUENCE OF LogotypeImage`),
/// for single-image and multi-image certificates alike.
fn parse_logotype_extension(ext_der: &[u8]) -> std::result::Result<ParsedLogotype, String> {
    let outer = read_der_tlv(ext_der).ok_or("malformed LogotypeExtn")?;
    if outer.tag != 0x30 {
        return Err("LogotypeExtn is not SEQUENCE".into());
    }
    // Find subjectLogo [2] (0xA2) inside LogotypeExtn
    let mut cur = outer.value;
    let mut subject_logo = None;
    while !cur.is_empty() {
        let tlv = read_der_tlv(cur).ok_or("malformed LogotypeExtn field")?;
        if tlv.tag == 0xA2 {
            subject_logo = Some(tlv.value);
            break;
        }
        cur = tlv.rest;
    }
    let subj = subject_logo.ok_or("missing subjectLogo [2] in logotype extension")?;
    // LogotypeInfo ::= CHOICE { direct [0] LogotypeData, indirect [1] LogotypeReference }
    let info = read_der_tlv(subj).ok_or("malformed LogotypeInfo")?;
    if info.tag != 0xA0 {
        return Err("subjectLogo is not direct [0] LogotypeData".into());
    }

    // Locate `SEQUENCE OF LogotypeImage` inside `direct [0]`:
    // - RFC 9399 IMPLICIT [0]: info.value starts with `0x30` (image SEQUENCE OF LogotypeImage),
    //   whose contents satisfy `is_logotype_image_list_body`.
    // - EXPLICIT [0]: info.value is `0x30` (LogotypeData) wrapping `0x30` (image SEQUENCE OF LogotypeImage).
    let first_field = read_der_tlv(info.value).ok_or("malformed LogotypeData")?;
    let image_list_body = if first_field.tag == 0x30 && is_logotype_image_list_body(first_field.value)
    {
        // RFC 9399 IMPLICIT [0] LogotypeData
        first_field.value
    } else if first_field.tag == 0x30 {
        // Check EXPLICIT [0] LogotypeData wrapper
        let inner = read_der_tlv(first_field.value).ok_or("malformed LogotypeData inner")?;
        if inner.tag == 0x30 && is_logotype_image_list_body(inner.value) {
            inner.value
        } else {
            return Err("no valid LogotypeImage sequence in LogotypeData".into());
        }
    } else {
        return Err("unexpected tag in LogotypeData".into());
    };

    let mut img_cur = image_list_body;
    while !img_cur.is_empty() {
        let img_tlv = read_der_tlv(img_cur).ok_or("malformed LogotypeImage")?;
        img_cur = img_tlv.rest;
        if img_tlv.tag != 0x30 {
            continue;
        }
        let details_tlv = read_der_tlv(img_tlv.value).ok_or("malformed imageDetails")?;
        if details_tlv.tag != 0x30 {
            continue;
        }
        let media_tlv = read_der_tlv(details_tlv.value).ok_or("missing mediaType")?;
        let media = std::str::from_utf8(media_tlv.value).unwrap_or("").trim();
        if !media.eq_ignore_ascii_case("image/svg+xml") {
            continue;
        }
        let hashes_tlv = read_der_tlv(media_tlv.rest).ok_or("missing logotypeHash")?;
        if hashes_tlv.tag != 0x30 {
            return Err("logotypeHash is not SEQUENCE".into());
        }
        let mut sha256_hashes = Vec::new();
        let mut hcur = hashes_tlv.value;
        while !hcur.is_empty() {
            let hav = read_der_tlv(hcur).ok_or("malformed HashAlgAndValue")?;
            hcur = hav.rest;
            if hav.tag != 0x30 {
                continue;
            }
            let alg_seq = read_der_tlv(hav.value).ok_or("malformed hashAlg")?;
            let hash_oct = read_der_tlv(alg_seq.rest).ok_or("malformed hashValue")?;
            if alg_seq.tag == 0x30 && hash_oct.tag == 0x04 {
                if let Some(oid_tlv) = read_der_tlv(alg_seq.value) {
                    if oid_tlv.tag == 0x06
                        && oid_tlv.value == SHA256_OID_BYTES
                        && hash_oct.value.len() == 32
                    {
                        let mut arr = [0u8; 32];
                        arr.copy_from_slice(hash_oct.value);
                        sha256_hashes.push(arr);
                    }
                }
            }
        }
        let uris_tlv = read_der_tlv(hashes_tlv.rest).ok_or("missing logotypeURI")?;
        if uris_tlv.tag != 0x30 {
            return Err("logotypeURI is not SEQUENCE".into());
        }
        let mut ucur = uris_tlv.value;
        while !ucur.is_empty() {
            let uri_tlv = read_der_tlv(ucur).ok_or("malformed logotypeURI entry")?;
            ucur = uri_tlv.rest;
            let Ok(uri_str) = std::str::from_utf8(uri_tlv.value) else {
                continue;
            };
            let uri_str = uri_str.trim();
            if let Some((prefix, b64)) = uri_str.split_once(',') {
                let p_low = prefix.to_ascii_lowercase();
                if p_low.starts_with("data:image/svg+xml") && p_low.ends_with(";base64") {
                    let clean_b64: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
                    let raw_payload = base64::engine::general_purpose::STANDARD
                        .decode(&clean_b64)
                        .map_err(|_| "invalid base64 in logotypeURI")?;
                    if raw_payload.len() > MAX_SVG_BYTES {
                        return Err("embedded logotype exceeds size cap".into());
                    }
                    let svg_bytes = if raw_payload.starts_with(&[0x1f, 0x8b]) {
                        let mut dec = GzDecoder::new(raw_payload.as_slice());
                        let mut out = Vec::new();
                        let mut limited = dec.by_ref().take((MAX_SVG_BYTES + 1) as u64);
                        limited
                            .read_to_end(&mut out)
                            .map_err(|e| format!("gzip decode failed: {e}"))?;
                        if out.len() > MAX_SVG_BYTES {
                            return Err("decompressed cert SVG exceeds 32 KB cap".into());
                        }
                        out
                    } else {
                        raw_payload.clone()
                    };
                    return Ok(ParsedLogotype {
                        sha256_hashes,
                        raw_payload,
                        svg_bytes,
                    });
                }
            }
        }
    }
    Err("no SVG logotype found in certificate".into())
}

fn extract_crl_urls(parsed: &x509_parser::certificate::X509Certificate<'_>) -> Vec<String> {
    let mut urls = Vec::new();
    for ext in parsed.extensions() {
        if let x509_parser::extensions::ParsedExtension::CRLDistributionPoints(dps) =
            ext.parsed_extension()
        {
            for dp in &dps.points {
                if let Some(x509_parser::extensions::DistributionPointName::FullName(names)) =
                    &dp.distribution_point
                {
                    for gn in names {
                        if let x509_parser::extensions::GeneralName::URI(uri) = gn {
                            let u = uri.trim();
                            if (u.starts_with("http://") || u.starts_with("https://"))
                                && u.len() <= 2048
                                && !urls.iter().any(|existing: &String| existing == u)
                            {
                                urls.push(u.to_owned());
                            }
                        }
                    }
                }
            }
        }
    }
    urls
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedCrl {
    crl_der_b64: String,
    expires_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrlCheckOutcome {
    /// CRL verified cryptographically against issuer, within validity, leaf NOT revoked.
    NotRevoked { next_update: i64 },
    /// Leaf serial is revoked in a verified CRL.
    Revoked,
    /// Revocation status could not be determined (missing DP, fetch failed, invalid/expired CRL).
    Unknown,
}

fn check_leaf_crl_revocation(
    store: &Store,
    leaf_der: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    trust_anchors: &[TrustAnchor<'_>],
    crl_urls: &[String],
    http: &dyn HttpFetcher,
    now_secs: i64,
    cancelled: &dyn Fn() -> bool,
) -> CrlCheckOutcome {
    if crl_urls.is_empty() {
        return CrlCheckOutcome::Unknown;
    }
    let Ok(end_entity) = webpki::EndEntityCert::try_from(leaf_der) else {
        return CrlCheckOutcome::Unknown;
    };
    let time = UnixTime::since_unix_epoch(Duration::from_secs(now_secs.max(0) as u64));

    for crl_url in crl_urls.iter().take(2) {
        if cancelled() {
            return CrlCheckOutcome::Unknown;
        }
        // Try encrypted Store CRL cache first.
        let mut crl_der_opt: Option<Vec<u8>> = None;
        if let Ok(Some(val)) = store.get_bimi_crl_cache(crl_url) {
            if let Ok(cached) = serde_json::from_value::<CachedCrl>(val) {
                if cached.expires_at > now_secs {
                    if let Ok(der) =
                        base64::engine::general_purpose::STANDARD.decode(&cached.crl_der_b64)
                    {
                        crl_der_opt = Some(der);
                    }
                }
            }
        }
        let fetched_fresh = crl_der_opt.is_none();
        if crl_der_opt.is_none() {
            let Ok(raw) = http.get_crl(crl_url, MAX_CRL_BYTES) else {
                continue;
            };
            crl_der_opt = decode_crl_der(&raw);
        }
        let Some(crl_der) = crl_der_opt else {
            continue;
        };
        let Ok((_, parsed_crl)) = x509_parser::parse_x509_crl(&crl_der) else {
            continue;
        };
        let next_update = parsed_crl
            .next_update()
            .map(|t| t.timestamp())
            .unwrap_or(now_secs + MIN_CRL_TTL_SECS);

        let Ok(borrowed_crl) = webpki::BorrowedCertRevocationList::from_der(&crl_der) else {
            continue;
        };
        let crl_enum = webpki::CertRevocationList::Borrowed(borrowed_crl);
        let crl_refs = [&crl_enum];
        let Ok(rev_opts) = webpki::RevocationOptionsBuilder::new(&crl_refs) else {
            continue;
        };
        let rev_opts = rev_opts
            .with_depth(webpki::RevocationCheckDepth::EndEntity)
            .with_status_policy(webpki::UnknownStatusPolicy::Deny)
            .with_expiration_policy(webpki::ExpirationPolicy::Enforce)
            .build();

        match end_entity.verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            trust_anchors,
            intermediates,
            time,
            webpki::KeyUsage::required_if_present(BIMI_EKU_OID_BYTES),
            Some(rev_opts),
            None,
        ) {
            Ok(_) => {
                if fetched_fresh {
                    let cache_exp = next_update.clamp(
                        now_secs + MIN_CRL_TTL_SECS,
                        now_secs + MAX_CRL_TTL_SECS,
                    );
                    let entry = CachedCrl {
                        crl_der_b64: base64::engine::general_purpose::STANDARD.encode(&crl_der),
                        expires_at: cache_exp,
                    };
                    if let Ok(v) = serde_json::to_value(entry) {
                        let _ = store.put_bimi_crl_cache(crl_url, &v);
                    }
                }
                return CrlCheckOutcome::NotRevoked { next_update };
            }
            Err(webpki::Error::CertRevoked) => {
                if fetched_fresh {
                    let cache_exp = next_update.clamp(
                        now_secs + MIN_CRL_TTL_SECS,
                        now_secs + MAX_CRL_TTL_SECS,
                    );
                    let entry = CachedCrl {
                        crl_der_b64: base64::engine::general_purpose::STANDARD.encode(&crl_der),
                        expires_at: cache_exp,
                    };
                    if let Ok(v) = serde_json::to_value(entry) {
                        let _ = store.put_bimi_crl_cache(crl_url, &v);
                    }
                }
                return CrlCheckOutcome::Revoked;
            }
            Err(e) => {
                trace_log("crl-verify-err", &format!("{crl_url}: {e:?}"));
                continue;
            }
        }
    }
    CrlCheckOutcome::Unknown
}

/// Pure-Rust VMC / CMC certificate chain validation:
/// - Verifies cryptographic chain to trusted MVA roots via `rustls-webpki`
/// - Checks validity dates (`now_secs`) and records minimum `notAfter` across chain
/// - Requires BIMI EKU `1.3.6.1.5.5.7.3.31` on the leaf
/// - Verifies SAN dNSName covers `domain`
/// - Requires Subject `O=` and explicit `markType` (`1.3.6.1.4.1.53087.1.13`)
/// - Parses RFC 9399 / RFC 3709 Logotype (`1.3.6.1.5.5.7.1.12`), requires a SHA-256
///   `logotypeHash`, validates embedded SVG against hash and Tiny PS rules, and
///   compares against `url_svg`.
///
/// CMC decision (matching current Gmail behaviour):
/// - VMC (`Registered Mark` / `Government Mark`) -> `show_checkmark = true` when logo matches
///   (and CRL revocation check confirms not revoked in `resolve_domain_with`).
/// - CMC (`Prior Use Mark` / `Modified Registered Mark`) -> validated as `MarkKind::Cmc`,
///   authoritative cert SVG respected, `show_checkmark = false`.
pub fn verify_mark_certificate(
    pem_bytes: &[u8],
    domain: &str,
    url_svg: &[u8],
    now_secs: u64,
    trust_anchors: &[TrustAnchor<'_>],
) -> std::result::Result<VerifiedMark, String> {
    if pem_bytes.is_empty() || pem_bytes.len() > MAX_CERT_BYTES {
        return Err("certificate missing or exceeds size cap".into());
    }
    if trust_anchors.is_empty() {
        return Err("no trusted MVA roots configured".into());
    }
    let chain = decode_pem_certs(pem_bytes);
    if chain.is_empty() {
        return Err("no PEM certificates found".into());
    }
    let leaf_der = &chain[0];
    let intermediates = &chain[1..];
    let end_entity = webpki::EndEntityCert::try_from(leaf_der)
        .map_err(|e| format!("invalid leaf certificate: {e:?}"))?;

    let time = UnixTime::since_unix_epoch(Duration::from_secs(now_secs));
    end_entity
        .verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            trust_anchors,
            intermediates,
            time,
            webpki::KeyUsage::required_if_present(BIMI_EKU_OID_BYTES),
            None,
            None,
        )
        .map_err(|e| format!("certificate chain/validity/EKU verification failed: {e:?}"))?;

    let server_name = ServerName::try_from(domain.to_owned())
        .map_err(|_| format!("invalid domain for SAN check: {domain}"))?;
    end_entity
        .verify_is_valid_for_subject_name(&server_name)
        .map_err(|e| format!("certificate SAN does not cover {domain}: {e:?}"))?;

    let (_, parsed) = x509_parser::parse_x509_certificate(leaf_der.as_ref())
        .map_err(|e| format!("x509 parse failed: {e}"))?;

    // Compute minimum `notAfter` across leaf and intermediates so cache expiry never outlives cert.
    let mut min_not_after = parsed.validity().not_after.timestamp();
    for inter in intermediates {
        if let Ok((_, inter_cert)) = x509_parser::parse_x509_certificate(inter.as_ref()) {
            min_not_after = min_not_after.min(inter_cert.validity().not_after.timestamp());
        }
    }

    // Leaf MUST explicitly carry the BIMI Extended Key Usage OID 1.3.6.1.5.5.7.3.31.
    let has_bimi_eku = parsed
        .extended_key_usage()
        .ok()
        .flatten()
        .is_some_and(|eku| {
            eku.value
                .other
                .iter()
                .any(|oid| oid.to_id_string() == "1.3.6.1.5.5.7.3.31")
        });
    if !has_bimi_eku {
        return Err("leaf certificate missing BIMI EKU 1.3.6.1.5.5.7.3.31".into());
    }

    let mut org_name = String::new();
    let mut mark_type_raw: Option<String> = None;
    for rdn in parsed.subject().iter() {
        for attr in rdn.iter() {
            let oid = attr.attr_type().to_id_string();
            if oid == ORG_NAME_OID && org_name.is_empty() {
                if let Ok(s) = attr.as_str() {
                    org_name = s.trim().chars().take(128).collect();
                }
            } else if oid == MARK_TYPE_OID {
                if let Ok(s) = attr.as_str() {
                    mark_type_raw = Some(s.trim().to_owned());
                }
            }
        }
    }
    if org_name.is_empty() {
        return Err("certificate missing Subject Organization (O=)".into());
    }

    // Require explicit `markType` (1.3.6.1.4.1.53087.1.13) per Mark Certificate Guidelines.
    let kind = match mark_type_raw.as_deref().map(|s| s.to_ascii_lowercase()) {
        Some(ref s) if s == "prior use mark" || s == "modified registered mark" => MarkKind::Cmc,
        Some(ref s) if s == "registered mark" || s == "government mark" => MarkKind::Vmc,
        None => return Err("certificate missing required markType (1.3.6.1.4.1.53087.1.13)".into()),
        Some(other) => return Err(format!("unrecognized markType: {other}")),
    };

    let logotype_ext = parsed
        .extensions()
        .iter()
        .find(|ext| ext.oid.to_id_string() == LOGOTYPE_EXT_OID)
        .ok_or("certificate missing RFC 3709 logotype extension")?;
    let logotype = parse_logotype_extension(logotype_ext.value)?;

    // Require a SHA-256 hash in `logotypeHash` (reject missing/weak-only hashes).
    if logotype.sha256_hashes.is_empty() {
        return Err("certificate logotype extension missing required SHA-256 hash".into());
    }

    sanitize_svg_tiny_ps(&logotype.svg_bytes)
        .map_err(|e| format!("embedded cert SVG failed Tiny PS sanitization: {e}"))?;

    let raw_hash: [u8; 32] = Sha256::digest(&logotype.raw_payload).into();
    let svg_hash: [u8; 32] = Sha256::digest(&logotype.svg_bytes).into();
    if !logotype
        .sha256_hashes
        .iter()
        .any(|h| *h == raw_hash || *h == svg_hash)
    {
        return Err("embedded cert SVG does not match cert logotypeHash".into());
    }

    let url_hash: [u8; 32] = Sha256::digest(url_svg).into();
    let logo_matches = url_svg == logotype.svg_bytes.as_slice()
        || logotype.sha256_hashes.iter().any(|h| *h == url_hash);

    let show_checkmark = logo_matches && kind == MarkKind::Vmc;
    let crl_urls = extract_crl_urls(&parsed);

    Ok(VerifiedMark {
        kind,
        organization: org_name,
        embedded_svg: Some(logotype.svg_bytes),
        logo_matches,
        show_checkmark,
        not_after: min_not_after,
        crl_urls,
    })
}

fn clamp_ttl_secs(ttl: u32) -> i64 {
    (ttl as u64).clamp(MIN_CACHE_TTL_SECS, MAX_CACHE_TTL_SECS) as i64
}

fn negative_result(now_secs: i64, ttl: Option<u32>) -> ResolvedBimi {
    let delta = ttl
        .map(clamp_ttl_secs)
        .unwrap_or(DEFAULT_NEGATIVE_TTL_SECS as i64);
    ResolvedBimi {
        status: BimiStatus::None,
        rgba_png: None,
        verified: false,
        mark_kind: MarkKind::None,
        verified_org: String::new(),
        expires_at: now_secs + delta,
    }
}

fn transient_result(now_secs: i64) -> ResolvedBimi {
    ResolvedBimi {
        status: BimiStatus::Transient,
        rgba_png: None,
        verified: false,
        mark_kind: MarkKind::None,
        verified_org: String::new(),
        expires_at: now_secs + TRANSIENT_BACKOFF_SECS,
    }
}

fn load_cached(store: &Store, cache_key: &str, now_secs: i64) -> Option<ResolvedBimi> {
    let raw = store.get_bimi_cache(cache_key).ok()??;
    let entry: ResolvedBimi = serde_json::from_value(raw).ok()?;
    if entry.status != BimiStatus::Transient && entry.expires_at > now_secs {
        Some(entry)
    } else {
        None
    }
}

fn save_cached(store: &Store, cache_key: &str, entry: &ResolvedBimi) {
    if entry.status == BimiStatus::Transient {
        return;
    }
    if let Ok(val) = serde_json::to_value(entry) {
        let _ = store.put_bimi_cache(cache_key, &val);
    }
}

/// Convenience wrapper for tests without custom cancellation/network gate.
#[cfg(test)]
pub fn resolve_domain_with(
    store: &Store,
    target: &EligibleTarget,
    dns: &dyn DnsResolver,
    http: &dyn HttpFetcher,
    trust_anchors: &[TrustAnchor<'_>],
    now_secs: i64,
) -> ResolvedBimi {
    let allow_network = !store.ask_before_pictures().unwrap_or(false);
    resolve_domain_controlled(
        store,
        target,
        dns,
        http,
        trust_anchors,
        now_secs,
        allow_network,
        &|| false,
    )
}

/// Full controlled domain BIMI resolution:
/// 1. Checks encrypted HMAC-keyed RocksDB cache keyed by exact `from_domain|selector`.
/// 2. If `!allow_network` (e.g. "Ask before downloading pictures" is ON), returns
///    `Transient` (no DNS lookup, no HTTPS fetch, no negative cache poisoning).
/// 3. Checks `cancelled()` before EVERY network operation (DMARC DNS, BIMI DNS,
///    SVG fetch, cert fetch, CRL fetch).
/// 4. Verifies exact `from_domain`'s DMARC enforcement (`p=quarantine`/`p=reject`, `pct=100`).
/// 5. Queries BIMI TXT (`<selector>._bimi.<from_domain>`, fallback `default._bimi.<org_domain>`).
/// 6. Fetches SVG (<= 32 KB), sanitizes SVG Tiny PS.
/// 7. If `a=` Mark Certificate URL present, fetches (<= 32 KB), verifies chain/EKU/SAN/
///    markType/logotype, AND verifies CRL revocation (if CRL revoked or undetermined,
///    shows logo without checkmark).
/// 8. Caps `expires_at` at `min(dmarc_ttl_exp, bimi_ttl_exp, cert_not_after, crl_next_update)`.
#[allow(clippy::too_many_arguments)]
pub fn resolve_domain_controlled(
    store: &Store,
    target: &EligibleTarget,
    dns: &dyn DnsResolver,
    http: &dyn HttpFetcher,
    trust_anchors: &[TrustAnchor<'_>],
    now_secs: i64,
    allow_network: bool,
    cancelled: &dyn Fn() -> bool,
) -> ResolvedBimi {
    if let Some(cached) = load_cached(store, &target.cache_key, now_secs) {
        trace_log("cache-hit", &target.cache_key);
        return cached;
    }
    if !allow_network || cancelled() {
        return transient_result(now_secs);
    }

    // 1. Check DMARC enforcement for the EXACT `from_domain` first, falling back to
    //    `org_domain` ONLY when `_dmarc.<from_domain>` has no DMARC record.
    let dmarc_exact_name = format!("_dmarc.{}", target.from_domain);
    let (dmarc_ok, dmarc_ttl) = match dns.lookup_txt(&dmarc_exact_name) {
        Ok(recs) => {
            let has_dmarc = recs.iter().any(|r| {
                r.value
                    .trim()
                    .split(';')
                    .next()
                    .and_then(|s| s.split_once('='))
                    .is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("v") && v.trim() == "DMARC1")
            });
            if has_dmarc {
                (
                    dmarc_enforcing(&recs, false),
                    recs.iter().map(|r| r.ttl).min(),
                )
            } else if target.from_domain != target.org_domain {
                if cancelled() {
                    return transient_result(now_secs);
                }
                let dmarc_org_name = format!("_dmarc.{}", target.org_domain);
                match dns.lookup_txt(&dmarc_org_name) {
                    Ok(org_recs) => (
                        dmarc_enforcing(&org_recs, true),
                        org_recs.iter().map(|r| r.ttl).min(),
                    ),
                    Err(DnsError::Transient(_)) => return transient_result(now_secs),
                    Err(_) => (false, None),
                }
            } else {
                (false, None)
            }
        }
        Err(DnsError::Transient(_)) => {
            trace_log("dns-transient", &dmarc_exact_name);
            return transient_result(now_secs);
        }
        Err(_) if target.from_domain != target.org_domain => {
            if cancelled() {
                return transient_result(now_secs);
            }
            let dmarc_org_name = format!("_dmarc.{}", target.org_domain);
            match dns.lookup_txt(&dmarc_org_name) {
                Ok(recs) => (dmarc_enforcing(&recs, true), recs.iter().map(|r| r.ttl).min()),
                Err(DnsError::Transient(_)) => return transient_result(now_secs),
                Err(_) => (false, None),
            }
        }
        Err(_) => (false, None),
    };
    if !dmarc_ok {
        trace_log("dmarc-not-enforcing", &target.cache_key);
        let neg = negative_result(now_secs, dmarc_ttl);
        if !cancelled() {
            save_cached(store, &target.cache_key, &neg);
        }
        return neg;
    }

    if cancelled() {
        return transient_result(now_secs);
    }

    // 2. Query BIMI TXT record: `<selector>._bimi.<from_domain>`, fallback `default._bimi.<org_domain>`.
    let mut bimi_lookup_domain = target.from_domain.clone();
    let primary_bimi = format!("{}._bimi.{}", target.selector, target.from_domain);
    let bimi_txt = match dns.lookup_txt(&primary_bimi) {
        Ok(recs) => Ok(recs),
        Err(DnsError::Transient(e)) => {
            trace_log("bimi-dns-transient", &format!("{primary_bimi}: {e}"));
            return transient_result(now_secs);
        }
        Err(_) if target.from_domain != target.org_domain || target.selector != "default" => {
            if cancelled() {
                return transient_result(now_secs);
            }
            bimi_lookup_domain = target.org_domain.clone();
            let fallback_bimi = format!("default._bimi.{}", target.org_domain);
            match dns.lookup_txt(&fallback_bimi) {
                Ok(recs) => Ok(recs),
                Err(DnsError::Transient(_)) => return transient_result(now_secs),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    };

    let Ok(bimi_recs) = bimi_txt else {
        trace_log("bimi-dns-none", &target.cache_key);
        let neg = negative_result(now_secs, dmarc_ttl);
        if !cancelled() {
            save_cached(store, &target.cache_key, &neg);
        }
        return neg;
    };

    let mut parsed_bimi: Option<(BimiRecord, u32)> = None;
    for rec in &bimi_recs {
        if let Some(b) = parse_bimi_txt(&rec.value) {
            parsed_bimi = Some((b, rec.ttl));
            break;
        }
    }
    let Some((bimi_rec, bimi_ttl)) = parsed_bimi else {
        let neg = negative_result(now_secs, bimi_recs.iter().map(|r| r.ttl).min());
        if !cancelled() {
            save_cached(store, &target.cache_key, &neg);
        }
        return neg;
    };
    let Some(logo_url) = bimi_rec.location else {
        let neg = negative_result(now_secs, Some(bimi_ttl));
        if !cancelled() {
            save_cached(store, &target.cache_key, &neg);
        }
        return neg;
    };

    if cancelled() {
        return transient_result(now_secs);
    }

    // 3. Fetch SVG logo over HTTPS (<= 32 KB) and validate Tiny PS.
    let url_svg = match http.get_https(&logo_url, MAX_SVG_BYTES) {
        Ok(bytes) => bytes,
        Err(FetchError::Transient(e)) => {
            trace_log("svg-fetch-transient", &format!("{}: {e}", target.cache_key));
            return transient_result(now_secs);
        }
        Err(FetchError::Permanent(e)) => {
            trace_log("svg-fetch-perm", &format!("{}: {e}", target.cache_key));
            let neg = negative_result(now_secs, Some(bimi_ttl));
            if !cancelled() {
                save_cached(store, &target.cache_key, &neg);
            }
            return neg;
        }
    };
    let url_svg_valid = sanitize_svg_tiny_ps(&url_svg).is_ok();

    // 4. Optional VMC / CMC verification (`a=` tag) + CRL revocation check.
    let mut final_svg: Option<Vec<u8>> = if url_svg_valid {
        Some(url_svg.clone())
    } else {
        None
    };
    let mut verified = false;
    let mut mark_kind = MarkKind::None;
    let mut verified_org = String::new();
    let mut expiry_cap: i64 = now_secs + clamp_ttl_secs(bimi_ttl);
    if let Some(dt) = dmarc_ttl {
        expiry_cap = expiry_cap.min(now_secs + clamp_ttl_secs(dt));
    }

    if let Some(cert_url) = bimi_rec.authority.as_deref() {
        if cancelled() {
            return transient_result(now_secs);
        }
        match http.get_https(cert_url, MAX_CERT_BYTES) {
            Ok(pem_bytes) => {
                let vmc_res = verify_mark_certificate(
                    &pem_bytes,
                    &bimi_lookup_domain,
                    &url_svg,
                    now_secs.max(0) as u64,
                    trust_anchors,
                )
                .or_else(|e| {
                    if bimi_lookup_domain != target.org_domain {
                        verify_mark_certificate(
                            &pem_bytes,
                            &target.org_domain,
                            &url_svg,
                            now_secs.max(0) as u64,
                            trust_anchors,
                        )
                    } else {
                        Err(e)
                    }
                });
                match vmc_res {
                    Ok(mark) => {
                        mark_kind = mark.kind;
                        expiry_cap = expiry_cap.min(mark.not_after);
                        if !mark.logo_matches {
                            if let Some(cert_svg) = mark.embedded_svg {
                                final_svg = Some(cert_svg);
                            }
                        }
                        if mark.show_checkmark {
                            // Verify CRL revocation status before awarding checkmark.
                            let chain = decode_pem_certs(&pem_bytes);
                            let crl_outcome = if let Some((leaf, inters)) = chain.split_first() {
                                check_leaf_crl_revocation(
                                    store,
                                    leaf,
                                    inters,
                                    trust_anchors,
                                    &mark.crl_urls,
                                    http,
                                    now_secs,
                                    cancelled,
                                )
                            } else {
                                CrlCheckOutcome::Unknown
                            };
                            match crl_outcome {
                                CrlCheckOutcome::NotRevoked { next_update } => {
                                    verified = true;
                                    verified_org = mark.organization;
                                    expiry_cap = expiry_cap.min(next_update);
                                }
                                CrlCheckOutcome::Revoked => {
                                    verified = false;
                                    trace_log("vmc-revoked", &target.cache_key);
                                }
                                CrlCheckOutcome::Unknown => {
                                    // Revocation status cannot be determined: show logo
                                    // without checkmark and use a short cache TTL so we re-check.
                                    verified = false;
                                    expiry_cap = expiry_cap.min(now_secs + MIN_CRL_TTL_SECS);
                                    trace_log("vmc-crl-unknown", &target.cache_key);
                                }
                            }
                        }
                        trace_log(
                            "vmc-result",
                            &format!(
                                "{} kind={:?} match={} checkmark={}",
                                target.cache_key, mark_kind, mark.logo_matches, verified
                            ),
                        );
                    }
                    Err(e) => {
                        trace_log("vmc-invalid", &format!("{}: {e}", target.cache_key));
                    }
                }
            }
            Err(FetchError::Transient(e)) => {
                // Transient cert fetch failure: still show sanitized URL logo without
                // checkmark, but cap cache TTL to short backoff so cert is retried.
                expiry_cap = expiry_cap.min(now_secs + TRANSIENT_BACKOFF_SECS);
                trace_log("vmc-fetch-transient", &format!("{}: {e}", target.cache_key));
            }
            Err(FetchError::Permanent(e)) => {
                trace_log("vmc-fetch-perm", &format!("{}: {e}", target.cache_key));
            }
        }
    }

    if cancelled() {
        return transient_result(now_secs);
    }

    let Some(svg_to_render) = final_svg else {
        let neg = negative_result(now_secs, Some(bimi_ttl));
        save_cached(store, &target.cache_key, &neg);
        return neg;
    };

    let rendered = match render_svg_circle(&svg_to_render, LOGO_BITMAP_SIZE) {
        Ok(r) => r,
        Err(e) => {
            trace_log("svg-render-fail", &format!("{}: {e}", target.cache_key));
            let neg = negative_result(now_secs, Some(bimi_ttl));
            save_cached(store, &target.cache_key, &neg);
            return neg;
        }
    };
    let png = match encode_rendered_png(&rendered) {
        Ok(p) => p,
        Err(e) => {
            trace_log("png-encode-fail", &format!("{}: {e}", target.cache_key));
            let neg = negative_result(now_secs, Some(bimi_ttl));
            save_cached(store, &target.cache_key, &neg);
            return neg;
        }
    };

    let resolved = ResolvedBimi {
        status: BimiStatus::Ok,
        rgba_png: Some(png),
        verified,
        mark_kind,
        verified_org,
        expires_at: expiry_cap.max(now_secs + 1),
    };
    save_cached(store, &target.cache_key, &resolved);
    trace_log("resolved-ok", &target.cache_key);
    resolved
}

/// Computes 1-2 uppercase initials for the fallback circular avatar,
/// supporting Latin, Arabic, and other Unicode scripts cleanly.
pub fn sender_initials(name: &str, address: &str) -> String {
    let source = name.trim();
    let pick = if !source.is_empty() && !source.contains('@') {
        source
    } else {
        address.trim().split('@').next().unwrap_or("")
    };
    let mut words = pick
        .split(|c: char| c.is_whitespace() || matches!(c, '.' | '_' | '-' | ',' | '<' | '>' | '"'))
        .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()));
    let mut out = String::new();
    if let Some(first) = words.next() {
        for c in first.to_uppercase() {
            out.push(c);
        }
        if let Some(second) = words.next() {
            for c in second.to_uppercase() {
                out.push(c);
            }
        }
    }
    if out.is_empty() {
        "?".to_owned()
    } else {
        out.chars().take(2).collect()
    }
}

/// Deterministic palette index (`0..6`) for initials avatar tinting.
pub fn avatar_hue(key: &str) -> i32 {
    let mut hash: u32 = 2166136261;
    for b in key.trim().to_ascii_lowercase().bytes() {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    (hash % 6) as i32
}

// ---------------------------------------------------------------------------
// Bounded in-memory LRU cache helper (R4)
// ---------------------------------------------------------------------------

struct BoundedMap<K, V> {
    cap: usize,
    order: VecDeque<K>,
    map: HashMap<K, V>,
}

impl<K: Eq + std::hash::Hash + Clone, V> BoundedMap<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            order: VecDeque::new(),
            map: HashMap::new(),
        }
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    fn insert(&mut self, key: K, val: V) {
        if self.map.contains_key(&key) {
            self.map.insert(key, val);
            return;
        }
        while self.map.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, val);
    }

    fn clear(&mut self) {
        self.order.clear();
        self.map.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

// ---------------------------------------------------------------------------
// Background worker with bounded concurrency, per-domain deduplication,
// per-message eligibility verification, cancellation, and quiet UI delivery.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct RowProbe {
    pub account: String,
    pub message_id: String,
    pub folder: String,
    pub folder_role: String,
    pub provider: ReceivingProvider,
    pub sender_address: String,
}

#[derive(Clone, Debug)]
pub struct UiLogoUpdate {
    pub account: String,
    pub message_id: String,
    pub rgba_png: Vec<u8>,
    pub verified: bool,
    pub verified_org: String,
}

#[derive(Clone)]
pub struct CachedUiLogo {
    pub rgba_png: Option<Vec<u8>>,
    pub verified: bool,
    pub verified_org: String,
    pub expires_at: i64,
    pub invalidation_gen: u64,
    pub store_epoch: u64,
}

struct QueueState {
    pending: VecDeque<RowProbe>,
    queued_messages: HashSet<(String, String)>,
    in_flight_domains: HashSet<String>,
    waiting_for_domain: HashMap<String, Vec<RowProbe>>,
    /// Bounds distinct custom DKIM-signed selectors accepted per `from_domain`.
    custom_selectors: HashMap<String, Vec<String>>,
    shutdown: bool,
}

pub struct Worker {
    store: Arc<Store>,
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    message_cache: Arc<RwLock<BoundedMap<(String, String), CachedUiLogo>>>,
    #[cfg_attr(not(test), allow(dead_code))]
    domain_cache: Arc<RwLock<BoundedMap<String, ResolvedBimi>>>,
    /// Monotonic generation bumped ONLY on invalidation / toggle / cancellation
    /// (not per delivery), so out-of-order batches within the same generation
    /// are all applied while stale post-invalidation batches are dropped.
    invalidation_gen: Arc<AtomicU64>,
    enabled: Arc<AtomicBool>,
    #[cfg_attr(not(test), allow(dead_code))]
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Worker {
    pub fn new(
        store: Arc<Store>,
        on_ready: Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
    ) -> Self {
        let dns: Arc<dyn DnsResolver> = Arc::new(DohDnsResolver::new());
        let http: Arc<dyn HttpFetcher> = Arc::new(PublicHttpFetcher::new(dns.clone()));
        Self::with_backends(store, dns, http, on_ready)
    }

    pub fn with_backends(
        store: Arc<Store>,
        dns: Arc<dyn DnsResolver>,
        http: Arc<dyn HttpFetcher>,
        on_ready: Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
    ) -> Self {
        let initial_enabled = store.show_sender_logos().unwrap_or(true);
        let queue = Arc::new((
            Mutex::new(QueueState {
                pending: VecDeque::new(),
                queued_messages: HashSet::new(),
                in_flight_domains: HashSet::new(),
                waiting_for_domain: HashMap::new(),
                custom_selectors: HashMap::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let message_cache = Arc::new(RwLock::new(BoundedMap::new(MAX_MESSAGE_CACHE)));
        let domain_cache = Arc::new(RwLock::new(BoundedMap::new(MAX_DOMAIN_CACHE)));
        let invalidation_gen = Arc::new(AtomicU64::new(0));
        let enabled = Arc::new(AtomicBool::new(initial_enabled));

        let mut threads = Vec::with_capacity(MAX_CONCURRENT_LOOKUPS);
        for _ in 0..MAX_CONCURRENT_LOOKUPS {
            let store = store.clone();
            let dns = dns.clone();
            let http = http.clone();
            let queue = queue.clone();
            let message_cache = message_cache.clone();
            let domain_cache = domain_cache.clone();
            let invalidation_gen = invalidation_gen.clone();
            let enabled = enabled.clone();
            let on_ready = on_ready.clone();
            threads.push(std::thread::spawn(move || {
                Self::worker_loop(
                    store,
                    dns,
                    http,
                    queue,
                    message_cache,
                    domain_cache,
                    invalidation_gen,
                    enabled,
                    on_ready,
                );
            }));
        }

        Self {
            store,
            queue,
            message_cache,
            domain_cache,
            invalidation_gen,
            enabled,
            threads,
        }
    }

    pub fn invalidation_generation(&self) -> u64 {
        self.invalidation_gen.load(Ordering::Acquire)
    }

    /// Synchronous, lock-light lookup for the UI thread (zero disk I/O).
    /// Rejects entries that have expired or whose `store_epoch` / `invalidation_gen`
    /// changed (e.g. message became spam/junk, sender was blocked, or setting toggled).
    pub fn cached_for_message(&self, account: &str, message_id: &str) -> Option<CachedUiLogo> {
        if !self.enabled.load(Ordering::Acquire) {
            return None;
        }
        let gen = self.invalidation_gen.load(Ordering::Acquire);
        let store_epoch = self.store.bimi_state_epoch();
        let now = now_unix_secs();
        let entry = self
            .message_cache
            .read()
            .ok()?
            .get(&(account.to_owned(), message_id.to_owned()))
            .cloned()?;
        if entry.invalidation_gen == gen
            && entry.store_epoch == store_epoch
            && entry.expires_at > now
        {
            Some(entry)
        } else {
            None
        }
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Release);
        self.invalidation_gen.fetch_add(1, Ordering::AcqRel);
        if !on {
            let (lock, _) = &*self.queue;
            if let Ok(mut q) = lock.lock() {
                q.pending.clear();
                q.queued_messages.clear();
                q.waiting_for_domain.clear();
            }
            if let Ok(mut mc) = self.message_cache.write() {
                mc.clear();
            }
        }
    }

    /// Cancels in-flight uncached fetches when "Ask before downloading pictures"
    /// is turned ON, while keeping already-cached logos intact.
    pub fn cancel_inflight_fetches(&self) {
        let (lock, _) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.pending.clear();
            q.queued_messages.clear();
            q.waiting_for_domain.clear();
        }
    }

    /// Clears message-level eligibility cache (e.g. when a sender is blocked/unblocked
    /// or a message is moved to/from Junk) and bumps `invalidation_gen` so in-flight
    /// results from before the change cannot refill the cache or UI.
    pub fn invalidate_messages(&self) {
        self.invalidation_gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut mc) = self.message_cache.write() {
            mc.clear();
        }
        let (lock, _) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.pending.clear();
            q.queued_messages.clear();
            q.waiting_for_domain.clear();
        }
    }

    /// Queues visible rows for background BIMI resolution, deduplicating by message
    /// and bounding queue length (`MAX_PENDING_QUEUE`). Never blocks the UI thread.
    pub fn enqueue(&self, probes: Vec<RowProbe>) {
        if !self.enabled.load(Ordering::Acquire) || probes.is_empty() {
            return;
        }
        let gen = self.invalidation_gen.load(Ordering::Acquire);
        let store_epoch = self.store.bimi_state_epoch();
        let now = now_unix_secs();
        let (lock, cv) = &*self.queue;
        let Ok(mut q) = lock.lock() else { return };
        if q.shutdown {
            return;
        }
        let mut added = false;
        let mc = self.message_cache.read().ok();
        for probe in probes {
            if probe.account.is_empty() || probe.message_id.is_empty() {
                continue;
            }
            let key = (probe.account.clone(), probe.message_id.clone());
            // Skip only if a fresh, valid positive cache entry already exists for this message.
            if mc.as_ref().is_some_and(|m| {
                m.get(&key).is_some_and(|c| {
                    c.invalidation_gen == gen && c.store_epoch == store_epoch && c.expires_at > now
                })
            }) {
                continue;
            }
            if q.queued_messages.contains(&key) {
                continue;
            }
            // Bound pending queue size by dropping oldest pending probe if saturated.
            while q.pending.len() >= MAX_PENDING_QUEUE {
                if let Some(evicted) = q.pending.pop_front() {
                    q.queued_messages.remove(&(evicted.account, evicted.message_id));
                } else {
                    break;
                }
            }
            q.queued_messages.insert(key);
            q.pending.push_back(probe);
            added = true;
        }
        drop(mc);
        if added {
            cv.notify_all();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn worker_loop(
        store: Arc<Store>,
        dns: Arc<dyn DnsResolver>,
        http: Arc<dyn HttpFetcher>,
        queue: Arc<(Mutex<QueueState>, Condvar)>,
        message_cache: Arc<RwLock<BoundedMap<(String, String), CachedUiLogo>>>,
        domain_cache: Arc<RwLock<BoundedMap<String, ResolvedBimi>>>,
        invalidation_gen: Arc<AtomicU64>,
        enabled: Arc<AtomicBool>,
        on_ready: Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
    ) {
        loop {
            let probe = {
                let (lock, cv) = &*queue;
                let mut q = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                while q.pending.is_empty() && !q.shutdown {
                    q = match cv.wait(q) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                }
                if q.shutdown {
                    return;
                }
                q.pending.pop_front()
            };
            let Some(probe) = probe else { continue };
            let msg_key = (probe.account.clone(), probe.message_id.clone());
            // Prune `queued_messages` on dequeue so later auth header arrival or
            // retry is never permanently blocked.
            {
                let (lock, _) = &*queue;
                if let Ok(mut q) = lock.lock() {
                    q.queued_messages.remove(&msg_key);
                }
            }

            let start_gen = invalidation_gen.load(Ordering::Acquire);
            let start_store_epoch = store.bimi_state_epoch();
            let is_cancelled = || {
                !enabled.load(Ordering::Acquire)
                    || !store.show_sender_logos().unwrap_or(false)
                    || invalidation_gen.load(Ordering::Acquire) != start_gen
                    || store.bimi_state_epoch() != start_store_epoch
                    || queue.0.lock().map(|q| q.shutdown).unwrap_or(true)
            };
            if is_cancelled() {
                continue;
            }

            // Evaluate per-message eligibility from the stored record on this background thread.
            // Never cache ineligible results in `message_cache` (R1): Outlook/Graph messages
            // whose `authHeaders` arrive later via `cache_policy_headers` will be probed cleanly.
            let Some(mut target) = Self::probe_eligibility(&store, &probe) else {
                continue;
            };

            // Enforce per-domain bound on distinct custom selectors (P1).
            if target.selector != "default" {
                let (lock, _) = &*queue;
                if let Ok(mut q) = lock.lock() {
                    if q.custom_selectors.len() >= MAX_DOMAIN_CACHE
                        && !q.custom_selectors.contains_key(&target.from_domain)
                    {
                        q.custom_selectors.clear();
                    }
                    let list = q
                        .custom_selectors
                        .entry(target.from_domain.clone())
                        .or_default();
                    if !list.contains(&target.selector) {
                        if list.len() < MAX_CUSTOM_SELECTORS_PER_DOMAIN {
                            list.push(target.selector.clone());
                        } else {
                            target.selector = "default".to_owned();
                            target.cache_key = format!("{}|default", target.from_domain);
                        }
                    }
                }
            }

            let now = now_unix_secs();
            // Fast path: in-memory domain cache hit!
            let mem_hit = domain_cache
                .read()
                .ok()
                .and_then(|dc| dc.get(&target.cache_key).cloned())
                .filter(|r| r.expires_at > now);
            if let Some(resolved) = mem_hit {
                if !is_cancelled() && resolved.status == BimiStatus::Ok {
                    Self::deliver_batch(
                        &message_cache,
                        start_gen,
                        start_store_epoch,
                        &is_cancelled,
                        &on_ready,
                        vec![probe],
                        &resolved,
                    );
                }
                continue;
            }

            // Deduplicate concurrent network lookups per exact `from_domain|selector`.
            let should_fetch = {
                let (lock, _) = &*queue;
                let Ok(mut q) = lock.lock() else { continue };
                if q.in_flight_domains.contains(&target.cache_key) {
                    let waiters = q.waiting_for_domain.entry(target.cache_key.clone()).or_default();
                    if waiters.len() < MAX_PENDING_QUEUE {
                        waiters.push(probe.clone());
                    }
                    false
                } else {
                    q.in_flight_domains.insert(target.cache_key.clone());
                    true
                }
            };
            if !should_fetch {
                continue;
            }

            let allow_network = !store.ask_before_pictures().unwrap_or(false);
            let anchors = bundled_mva_trust_anchors();
            let resolved = resolve_domain_controlled(
                &store,
                &target,
                dns.as_ref(),
                http.as_ref(),
                anchors,
                now,
                allow_network,
                &is_cancelled,
            );
            // Store non-cancelled results (including short-backoff Transient) in bounded domain_cache.
            if !is_cancelled() && (resolved.status != BimiStatus::Transient || allow_network) {
                if let Ok(mut dc) = domain_cache.write() {
                    dc.insert(target.cache_key.clone(), resolved.clone());
                }
            }

            let mut waiters = vec![probe];
            {
                let (lock, _) = &*queue;
                if let Ok(mut q) = lock.lock() {
                    q.in_flight_domains.remove(&target.cache_key);
                    if let Some(extra) = q.waiting_for_domain.remove(&target.cache_key) {
                        waiters.extend(extra);
                    }
                }
            }
            if resolved.status == BimiStatus::Ok {
                Self::deliver_batch(
                    &message_cache,
                    start_gen,
                    start_store_epoch,
                    &is_cancelled,
                    &on_ready,
                    waiters,
                    &resolved,
                );
            }
        }
    }

    fn probe_eligibility(store: &Store, probe: &RowProbe) -> Option<EligibleTarget> {
        let rec = store.record(&probe.account, "Mail", &probe.message_id).ok()?;
        let map = rec.as_object()?;
        let html = map
            .get("pictureHtml")
            .or_else(|| map.get("html"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut policy = policy_input_from_map(
            &probe.account,
            map,
            Some(&probe.folder_role),
            probe.provider,
            html,
        );
        if policy.folder.is_empty() {
            policy.folder = probe.folder.clone();
        }
        if policy.sender.is_empty() {
            policy.sender = probe.sender_address.trim().to_lowercase();
        }
        policy.trusted_auth_host = store
            .trusted_auth_host(&probe.account)
            .ok()
            .flatten()
            .unwrap_or_default();
        if let Ok(senders) = store.junk_senders(&probe.account) {
            policy.sender_blocked = senders.is_blocked(&policy.sender);
        }
        let bimi_selector = map.get("bimiSelector").and_then(|v| v.as_str());
        let dkim_domains: Vec<String> = map
            .get("bimiSelectorDkimDomains")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        evaluate_eligibility(&EligibilityInput {
            policy: &policy,
            bimi_selector,
            bimi_selector_dkim_domains: &dkim_domains,
            show_sender_logos: store.show_sender_logos().unwrap_or(false),
        })
    }

    fn deliver_batch(
        message_cache: &Arc<RwLock<BoundedMap<(String, String), CachedUiLogo>>>,
        start_gen: u64,
        start_store_epoch: u64,
        is_cancelled: &dyn Fn() -> bool,
        on_ready: &Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
        probes: Vec<RowProbe>,
        resolved: &ResolvedBimi,
    ) {
        if is_cancelled() {
            return;
        }
        let Some(png) = &resolved.rgba_png else {
            return;
        };
        let mut updates = Vec::new();
        if let Ok(mut mc) = message_cache.write() {
            if is_cancelled() {
                return;
            }
            for p in probes {
                mc.insert(
                    (p.account.clone(), p.message_id.clone()),
                    CachedUiLogo {
                        rgba_png: Some(png.clone()),
                        verified: resolved.verified,
                        verified_org: resolved.verified_org.clone(),
                        expires_at: resolved.expires_at,
                        invalidation_gen: start_gen,
                        store_epoch: start_store_epoch,
                    },
                );
                updates.push(UiLogoUpdate {
                    account: p.account,
                    message_id: p.message_id,
                    rgba_png: png.clone(),
                    verified: resolved.verified,
                    verified_org: resolved.verified_org.clone(),
                });
            }
        }
        if !updates.is_empty() && !is_cancelled() {
            on_ready(updates, start_gen);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.shutdown = true;
            q.pending.clear();
            q.waiting_for_domain.clear();
            cv.notify_all();
        }
        #[cfg(test)]
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pictures::{AuthHeader, AuthHeaderKind, PolicyInput, ReceivingProvider};
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use rcgen::{
        BasicConstraints, CertificateParams, CertificateRevocationListParams, CrlDistributionPoint,
        CustomExtension, DistinguishedName, DnType, DnValue, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose, RevokedCertParams, SanType, SerialNumber,
    };
    use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const VALID_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><title>Acme</title><rect width="64" height="64" fill="#d92b2b"/><circle cx="32" cy="32" r="18" fill="#ffffff"/></svg>"##;
    const ALT_CERT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><title>Acme Cert</title><rect width="64" height="64" fill="#15803d"/><rect x="16" y="16" width="32" height="32" fill="#ffffff"/></svg>"##;

    struct MockDns {
        records: HashMap<String, std::result::Result<Vec<TxtRecord>, DnsError>>,
        calls: AtomicUsize,
    }
    impl MockDns {
        fn new() -> Self {
            Self {
                records: HashMap::new(),
                calls: AtomicUsize::new(0),
            }
        }
        fn insert(&mut self, name: &str, txt: &str, ttl: u32) {
            self.records
                .entry(name.to_ascii_lowercase())
                .or_insert_with(|| Ok(Vec::new()))
                .as_mut()
                .unwrap()
                .push(TxtRecord {
                    value: txt.to_owned(),
                    ttl,
                });
        }
        fn count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }
    impl DnsResolver for MockDns {
        fn lookup_txt(&self, name: &str) -> std::result::Result<Vec<TxtRecord>, DnsError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match self.records.get(&name.to_ascii_lowercase()) {
                Some(res) => res.clone(),
                None => Err(DnsError::NxDomain),
            }
        }
    }

    struct MockHttpsServer {
        port: u16,
        agent: ureq::Agent,
        fetches: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }
    impl MockHttpsServer {
        fn start(routes: HashMap<String, Vec<u8>>) -> Self {
            let ck = rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
                .unwrap();
            let cert_der = ck.cert.der().clone();
            let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                ck.signing_key.serialize_der(),
            ));
            let server_cfg = Arc::new(
                rustls::ServerConfig::builder_with_provider(Arc::new(
                    rustls::crypto::aws_lc_rs::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
            );
            let client_tls = ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::Rustls)
                .root_certs(ureq::tls::RootCerts::new_with_certs(&[
                    ureq::tls::Certificate::from_der(ck.cert.der().as_ref()).to_owned(),
                ]))
                .build();
            let agent = ureq::Agent::config_builder()
                .tls_config(client_tls)
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(5)))
                .build()
                .new_agent();

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let fetches = Arc::new(AtomicUsize::new(0));
            let fetches_bg = fetches.clone();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let routes = Arc::new(routes);
            let handle = std::thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((tcp, _)) => {
                            let _ = tcp.set_nonblocking(false);
                            let _ = tcp.set_read_timeout(Some(Duration::from_secs(2)));
                            let _ = tcp.set_write_timeout(Some(Duration::from_secs(2)));
                            let Ok(conn) = rustls::ServerConnection::new(server_cfg.clone()) else {
                                continue;
                            };
                            let mut tls = rustls::StreamOwned::new(conn, tcp);
                            let mut buf = [0u8; 4096];
                            let Ok(n) = tls.read(&mut buf) else { continue };
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let path = req
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/");
                            fetches_bg.fetch_add(1, Ordering::SeqCst);
                            if let Some(body) = routes.get(path) {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = tls.write_all(hdr.as_bytes());
                                let _ = tls.write_all(body);
                            } else {
                                let _ = tls.write_all(
                                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                            }
                            let _ = tls.flush();
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                port,
                agent,
                fetches,
                stop,
                handle: Some(handle),
            }
        }
        fn url(&self, path: &str) -> String {
            format!("https://localhost:{}{path}", self.port)
        }
        fn fetch_count(&self) -> usize {
            self.fetches.load(Ordering::SeqCst)
        }
    }
    impl Drop for MockHttpsServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
    impl HttpFetcher for MockHttpsServer {
        fn get_https(&self, url: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, FetchError> {
            let parsed = url::Url::parse(url).map_err(|e| FetchError::Permanent(e.to_string()))?;
            if parsed.scheme() != "https" {
                return Err(FetchError::Permanent("HTTPS required".into()));
            }
            let mut resp = match self.agent.get(url).call() {
                Ok(r) => r,
                Err(ureq::Error::StatusCode(c)) if (400..500).contains(&c) => {
                    return Err(FetchError::Permanent(format!("HTTP {c}")));
                }
                Err(e) => return Err(FetchError::Transient(e.to_string())),
            };
            if !resp.status().is_success() {
                return Err(FetchError::Permanent(format!(
                    "HTTP {}",
                    resp.status().as_u16()
                )));
            }
            let bytes = resp
                .body_mut()
                .with_config()
                .limit((max_bytes + 1) as u64)
                .read_to_vec()
                .map_err(|e| FetchError::Transient(e.to_string()))?;
            if bytes.len() > max_bytes {
                return Err(FetchError::Permanent("Response exceeds size limit".into()));
            }
            Ok(bytes)
        }
    }

    fn der_len(len: usize) -> Vec<u8> {
        if len < 0x80 {
            vec![len as u8]
        } else if len < 0x100 {
            vec![0x81, len as u8]
        } else {
            vec![0x82, (len >> 8) as u8, (len & 0xff) as u8]
        }
    }
    fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 3 + body.len());
        out.push(tag);
        out.extend_from_slice(&der_len(body.len()));
        out.extend_from_slice(body);
        out
    }

    /// Encodes LogotypeExtn strictly per RFC 9399 Appendix A (IMPLICIT tagging on direct [0] LogotypeData).
    fn build_rfc9399_implicit_logotype_ext_der(svg_bytes: &[u8], include_hash: bool) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(svg_bytes).unwrap();
        let gzipped = gz.finish().unwrap();
        let hash = Sha256::digest(&gzipped);
        let data_uri = format!(
            "data:image/svg+xml;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&gzipped)
        );
        let logotype_hash = if include_hash {
            let sha256_oid = der_tlv(0x06, SHA256_OID_BYTES);
            let mut alg_body = sha256_oid;
            alg_body.extend_from_slice(&[0x05, 0x00]);
            let alg_id = der_tlv(0x30, &alg_body);
            let hash_val = der_tlv(0x04, &hash);
            let mut hav_body = alg_id;
            hav_body.extend_from_slice(&hash_val);
            let hav = der_tlv(0x30, &hav_body);
            der_tlv(0x30, &hav)
        } else {
            der_tlv(0x30, &[])
        };
        let media_type = der_tlv(0x16, b"image/svg+xml");
        let uri_ia5 = der_tlv(0x16, data_uri.as_bytes());
        let logotype_uri = der_tlv(0x30, &uri_ia5);
        let mut details_body = media_type;
        details_body.extend_from_slice(&logotype_hash);
        details_body.extend_from_slice(&logotype_uri);
        let image_details = der_tlv(0x30, &details_body);
        let logotype_image = der_tlv(0x30, &image_details);
        let images_seq = der_tlv(0x30, &logotype_image);
        // RFC 9399 IMPLICIT [0] LogotypeData: 0xA0 directly wraps `images_seq`.
        let direct_implicit = der_tlv(0xA0, &images_seq);
        let subject_logo = der_tlv(0xA2, &direct_implicit);
        der_tlv(0x30, &subject_logo)
    }

    struct TestCaFixture {
        root_der: CertificateDer<'static>,
        root_pem: String,
        inter_pem: String,
        inter_params: CertificateParams,
        inter_key: KeyPair,
    }
    impl TestCaFixture {
        fn new(cn_prefix: &str) -> Self {
            let root_key = KeyPair::generate().unwrap();
            let mut root_params = CertificateParams::default();
            root_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            root_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
            let mut rdn = DistinguishedName::new();
            rdn.push(DnType::CommonName, format!("{cn_prefix} Verified Mark Root CA"));
            rdn.push(DnType::OrganizationName, format!("{cn_prefix} Trust"));
            root_params.distinguished_name = rdn;
            root_params.not_before = rcgen::date_time_ymd(2020, 1, 1);
            root_params.not_after = rcgen::date_time_ymd(2040, 1, 1);
            let root_cert = root_params.self_signed(&root_key).unwrap();
            let root_issuer = Issuer::from_params(&root_params, &root_key);

            let inter_key = KeyPair::generate().unwrap();
            let mut inter_params = CertificateParams::default();
            inter_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
            inter_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
            let mut idn = DistinguishedName::new();
            idn.push(
                DnType::CommonName,
                format!("{cn_prefix} Verified Mark Intermediate CA"),
            );
            inter_params.distinguished_name = idn;
            inter_params.not_before = rcgen::date_time_ymd(2020, 1, 1);
            inter_params.not_after = rcgen::date_time_ymd(2035, 1, 1);
            let inter_cert = inter_params.signed_by(&inter_key, &root_issuer).unwrap();

            Self {
                root_der: root_cert.der().clone(),
                root_pem: root_cert.pem(),
                inter_pem: inter_cert.pem(),
                inter_params,
                inter_key,
            }
        }
        fn anchor(&self) -> TrustAnchor<'static> {
            webpki::anchor_from_trusted_cert(&self.root_der)
                .unwrap()
                .to_owned()
        }
        fn issue_leaf_with_crl(
            &self,
            domain: &str,
            org: &str,
            mark_type: &str,
            embedded_svg: &[u8],
            not_before: (i32, u8, u8),
            not_after: (i32, u8, u8),
            serial: u64,
            crl_url: Option<&str>,
        ) -> String {
            let leaf_key = KeyPair::generate().unwrap();
            let mut params = CertificateParams::default();
            params.is_ca = IsCa::NoCa;
            params.serial_number = Some(SerialNumber::from(serial));
            params.subject_alt_names = vec![SanType::DnsName(domain.try_into().unwrap())];
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::Other(vec![
                1, 3, 6, 1, 5, 5, 7, 3, 31,
            ])];
            if let Some(u) = crl_url {
                params.crl_distribution_points = vec![CrlDistributionPoint {
                    uris: vec![u.to_owned()],
                }];
            }
            let mut dn = DistinguishedName::new();
            dn.push(DnType::CommonName, domain);
            dn.push(DnType::OrganizationName, org);
            dn.push(
                DnType::CustomDnType(vec![1, 3, 6, 1, 4, 1, 53087, 1, 13]),
                DnValue::Utf8String(mark_type.to_owned()),
            );
            params.distinguished_name = dn;
            params.not_before = rcgen::date_time_ymd(not_before.0, not_before.1, not_before.2);
            params.not_after = rcgen::date_time_ymd(not_after.0, not_after.1, not_after.2);
            params.custom_extensions = vec![CustomExtension::from_oid_content(
                &[1, 3, 6, 1, 5, 5, 7, 1, 12],
                build_rfc9399_implicit_logotype_ext_der(embedded_svg, true),
            )];
            let inter_issuer = Issuer::from_params(&self.inter_params, &self.inter_key);
            let leaf = params.signed_by(&leaf_key, &inter_issuer).unwrap();
            format!("{}\n{}\n{}", leaf.pem(), self.inter_pem, self.root_pem)
        }
        fn issue_leaf(
            &self,
            domain: &str,
            org: &str,
            mark_type: &str,
            embedded_svg: &[u8],
            not_before: (i32, u8, u8),
            not_after: (i32, u8, u8),
        ) -> String {
            self.issue_leaf_with_crl(
                domain, org, mark_type, embedded_svg, not_before, not_after, 42, None,
            )
        }
        fn sign_crl(
            &self,
            revoked_serials: &[u64],
            this_update: (i32, u8, u8),
            next_update: (i32, u8, u8),
        ) -> Vec<u8> {
            let inter_issuer = Issuer::from_params(&self.inter_params, &self.inter_key);
            let params = CertificateRevocationListParams {
                this_update: rcgen::date_time_ymd(this_update.0, this_update.1, this_update.2),
                next_update: rcgen::date_time_ymd(next_update.0, next_update.1, next_update.2),
                crl_number: SerialNumber::from(1u64),
                issuing_distribution_point: None,
                revoked_certs: revoked_serials
                    .iter()
                    .map(|&s| RevokedCertParams {
                        serial_number: SerialNumber::from(s),
                        revocation_time: rcgen::date_time_ymd(this_update.0, this_update.1, this_update.2),
                        reason_code: None,
                        invalidity_date: None,
                    })
                    .collect(),
                key_identifier_method: rcgen::KeyIdMethod::Sha256,
            };
            params.signed_by(&inter_issuer).unwrap().der().to_vec()
        }
    }

    fn base_policy(sender: &str, dmarc_header: Option<&str>) -> PolicyInput {
        let mut p = PolicyInput {
            account: "acct1".into(),
            sender: sender.into(),
            from_name: "Acme Corp".into(),
            folder: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            has_policy_evidence: true,
            ..Default::default()
        };
        if let Some(val) = dmarc_header {
            p.auth_headers.push(AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: val.into(),
                above_boundary: true,
            });
        }
        p
    }

    #[test]
    fn tdd_dmarc_pass_with_enforcement_shows_logo() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = MockHttpsServer::start(routes);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l={}", server.url("/logo.svg")),
            86400,
        );

        let policy = base_policy(
            "billing@acme.example",
            Some("mx.google.com; spf=pass; dkim=pass; dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=acme.example"),
        );
        let target = evaluate_eligibility(&EligibilityInput {
            policy: &policy,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .expect("authenticated DMARC pass must be eligible");

        let now = 1_765_000_000;
        let res = resolve_domain_with(&store, &target, &dns, &server, &[], now);
        assert_eq!(res.status, BimiStatus::Ok);
        assert!(res.rgba_png.as_ref().is_some_and(|b| !b.is_empty()));
        assert!(!res.verified, "no VMC means logo shown without checkmark");
        assert_eq!(server.fetch_count(), 1);
    }

    #[test]
    fn tdd_ineligible_cases_show_no_logo() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = MockHttpsServer::start(routes);

        let mut dns_none = MockDns::new();
        dns_none.insert("_dmarc.none.example", "v=DMARC1; p=none; pct=100", 86400);
        dns_none.insert(
            "default._bimi.none.example",
            &format!("v=BIMI1; l={}", server.url("/logo.svg")),
            86400,
        );
        let p_none = base_policy(
            "hi@none.example",
            Some("mx.google.com; dmarc=pass header.from=none.example"),
        );
        let target_none = evaluate_eligibility(&EligibilityInput {
            policy: &p_none,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .expect("auth passed; DNS enforces p=none check");
        let res_none =
            resolve_domain_with(&store, &target_none, &dns_none, &server, &[], 1_765_000_000);
        assert_eq!(res_none.status, BimiStatus::None);
        assert!(res_none.rgba_png.is_none());
        assert_eq!(server.fetch_count(), 0);

        assert!(!dmarc_enforcing(
            &[TxtRecord {
                value: "v=DMARC1; p=reject; pct=50".into(),
                ttl: 3600
            }],
            false
        ));

        let p_fail = base_policy(
            "hi@acme.example",
            Some("mx.google.com; dmarc=fail (p=REJECT dis=REJECT) header.from=acme.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_fail,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .is_none());

        let p_missing = base_policy("hi@acme.example", None);
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_missing,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .is_none());

        let p_unaligned = base_policy(
            "spoof@bank.example",
            Some("mx.google.com; dmarc=pass header.from=attacker.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_unaligned,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .is_none());

        let mut p_junk = base_policy(
            "hi@acme.example",
            Some("mx.google.com; dmarc=pass header.from=acme.example"),
        );
        p_junk.is_junk = true;
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_junk,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .is_none());

        let mut p_blocked = base_policy(
            "hi@acme.example",
            Some("mx.google.com; dmarc=pass header.from=acme.example"),
        );
        p_blocked.sender_blocked = true;
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_blocked,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .is_none());

        let p_forged = base_policy(
            "hi@acme.example",
            Some("forged.attacker.test; dmarc=pass header.from=acme.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_forged,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .is_none());
    }

    #[test]
    fn tdd_svg_sanitization_rejects_oversized_script_and_external_refs() {
        assert!(sanitize_svg_tiny_ps(VALID_SVG).is_ok());

        let mut huge = b"<svg xmlns=\"http://www.w3.org/2000/svg\" baseProfile=\"tiny-ps\" viewBox=\"0 0 64 64\">".to_vec();
        huge.resize(MAX_SVG_BYTES + 100, b' ');
        huge.extend_from_slice(b"</svg>");
        assert!(sanitize_svg_tiny_ps(&huge).is_err());

        let with_script = br#"<svg xmlns="http://www.w3.org/2000/svg" baseProfile="tiny-ps"><script>alert(1)</script><rect width="10" height="10"/></svg>"#;
        assert!(sanitize_svg_tiny_ps(with_script).is_err());

        let with_onload = br#"<svg xmlns="http://www.w3.org/2000/svg" baseProfile="tiny-ps" onload="evil()"><rect width="10" height="10"/></svg>"#;
        assert!(sanitize_svg_tiny_ps(with_onload).is_err());

        let with_image = br#"<svg xmlns="http://www.w3.org/2000/svg" baseProfile="tiny-ps"><image href="https://evil.test/track.png" width="10" height="10"/></svg>"#;
        assert!(sanitize_svg_tiny_ps(with_image).is_err());

        let with_ext_url = br#"<svg xmlns="http://www.w3.org/2000/svg" baseProfile="tiny-ps"><rect fill="url(https://evil.test/a.svg#g)" width="10" height="10"/></svg>"#;
        assert!(sanitize_svg_tiny_ps(with_ext_url).is_err());
    }

    #[test]
    fn tdd_cache_hit_and_negative_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = MockHttpsServer::start(routes);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.cached.example", "v=DMARC1; p=quarantine; pct=100", 86400);
        dns.insert(
            "default._bimi.cached.example",
            &format!("v=BIMI1; l={}", server.url("/logo.svg")),
            86400,
        );
        let target = EligibleTarget {
            from_domain: "cached.example".into(),
            org_domain: "cached.example".into(),
            selector: "default".into(),
            cache_key: "cached.example|default".into(),
        };
        let now = 1_765_000_000;
        let r1 = resolve_domain_with(&store, &target, &dns, &server, &[], now);
        assert_eq!(r1.status, BimiStatus::Ok);
        assert_eq!(server.fetch_count(), 1);
        let dns_after_first = dns.count();
        assert!(dns_after_first >= 2);

        let r2 = resolve_domain_with(&store, &target, &dns, &server, &[], now + 60);
        assert_eq!(r2.status, BimiStatus::Ok);
        assert_eq!(server.fetch_count(), 1);
        assert_eq!(dns.count(), dns_after_first);

        let neg_target = EligibleTarget {
            from_domain: "nobimi.example".into(),
            org_domain: "nobimi.example".into(),
            selector: "default".into(),
            cache_key: "nobimi.example|default".into(),
        };
        let mut dns_neg = MockDns::new();
        dns_neg.insert("_dmarc.nobimi.example", "v=DMARC1; p=reject; pct=100", 86400);
        let n1 = resolve_domain_with(&store, &neg_target, &dns_neg, &server, &[], now);
        assert_eq!(n1.status, BimiStatus::None);
        let neg_dns_calls = dns_neg.count();
        assert!(neg_dns_calls >= 2);
        let n2 = resolve_domain_with(&store, &neg_target, &dns_neg, &server, &[], now + 60);
        assert_eq!(n2.status, BimiStatus::None);
        assert_eq!(dns_neg.count(), neg_dns_calls, "negative result must be cached");
    }

    #[test]
    fn tdd_setting_off_performs_zero_lookups() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-setting";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "u@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        // Store a genuine authenticated message that WOULD fetch when setting is ON!
        store
            .ingest(
                acct,
                "m1",
                serde_json::json!({
                    "id": "m1", "folder": "INBOX", "subject": "Statement",
                    "from": { "emailAddress": { "name": "Acme", "address": "hi@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; spf=pass; dkim=pass; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns_inner = MockDns::new();
        dns_inner.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns_inner.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l={}", server.url("/logo.svg")),
            86400,
        );
        let dns = Arc::new(dns_inner);

        assert!(store.show_sender_logos().unwrap(), "default must be ON");
        store.set_show_sender_logos(false).unwrap();
        assert!(!store.show_sender_logos().unwrap());

        let delivered = Arc::new(AtomicUsize::new(0));
        let delivered_bg = delivered.clone();
        let worker = Worker::with_backends(
            store.clone(),
            dns.clone(),
            server.clone(),
            Arc::new(move |u, _| {
                delivered_bg.fetch_add(u.len(), Ordering::SeqCst);
            }),
        );
        let probe = RowProbe {
            account: acct.into(),
            message_id: "m1".into(),
            folder: "INBOX".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "hi@acme.example".into(),
        };
        worker.enqueue(vec![probe.clone()]);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(dns.count(), 0, "setting OFF must perform zero DNS lookups");
        assert_eq!(server.fetch_count(), 0, "setting OFF must perform zero HTTPS fetches");
        assert_eq!(delivered.load(Ordering::SeqCst), 0);

        // Now flip setting ON and verify the SAME stored message triggers lookup & fetch!
        store.set_show_sender_logos(true).unwrap();
        worker.set_enabled(true);
        worker.enqueue(vec![probe]);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if delivered.load(Ordering::SeqCst) > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(dns.count() >= 2, "setting ON must perform DNS lookups for stored message");
        assert_eq!(server.fetch_count(), 1, "setting ON must fetch logo");
        assert_eq!(delivered.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn tdd_vmc_and_cmc_verification_matrix() {
        let ca = TestCaFixture::new("TestMVA");
        let rogue_ca = TestCaFixture::new("RogueUntrusted");
        let anchors = vec![ca.anchor()];
        let now: u64 = 1_765_000_000;
        let valid_from = (2024, 1, 1);
        let valid_to = (2028, 1, 1);

        assert_eq!(bundled_mva_trust_anchors().len(), 5);

        let valid_vmc = ca.issue_leaf(
            "acme.example",
            "Acme Corporation",
            "Registered Mark",
            VALID_SVG,
            valid_from,
            valid_to,
        );
        let res = verify_mark_certificate(
            valid_vmc.as_bytes(),
            "acme.example",
            VALID_SVG,
            now,
            &anchors,
        )
        .expect("valid VMC chain must verify");
        assert_eq!(res.kind, MarkKind::Vmc);
        assert!(res.show_checkmark);
        assert!(res.logo_matches);
        assert_eq!(res.organization, "Acme Corporation");

        let expired_vmc = ca.issue_leaf(
            "acme.example",
            "Acme Corporation",
            "Registered Mark",
            VALID_SVG,
            (2021, 1, 1),
            (2023, 1, 1),
        );
        assert!(verify_mark_certificate(
            expired_vmc.as_bytes(),
            "acme.example",
            VALID_SVG,
            now,
            &anchors,
        )
        .is_err());

        let wrong_domain_vmc = ca.issue_leaf(
            "other.example",
            "Other Corp",
            "Registered Mark",
            VALID_SVG,
            valid_from,
            valid_to,
        );
        assert!(verify_mark_certificate(
            wrong_domain_vmc.as_bytes(),
            "acme.example",
            VALID_SVG,
            now,
            &anchors,
        )
        .is_err());

        let untrusted_vmc = rogue_ca.issue_leaf(
            "acme.example",
            "Acme Corporation",
            "Registered Mark",
            VALID_SVG,
            valid_from,
            valid_to,
        );
        assert!(verify_mark_certificate(
            untrusted_vmc.as_bytes(),
            "acme.example",
            VALID_SVG,
            now,
            &anchors,
        )
        .is_err());

        let mismatch_vmc = ca.issue_leaf(
            "acme.example",
            "Acme Corporation",
            "Registered Mark",
            ALT_CERT_SVG,
            valid_from,
            valid_to,
        );
        let mismatch = verify_mark_certificate(
            mismatch_vmc.as_bytes(),
            "acme.example",
            VALID_SVG,
            now,
            &anchors,
        )
        .expect("valid cert with mismatched URL logo should still return embedded cert SVG");
        assert!(!mismatch.logo_matches);
        assert!(!mismatch.show_checkmark, "hash mismatch must show no checkmark");
        assert_eq!(mismatch.embedded_svg.as_deref(), Some(ALT_CERT_SVG));

        let cmc_pem = ca.issue_leaf(
            "acme.example",
            "Acme Prior Use LLC",
            "Prior Use Mark",
            VALID_SVG,
            valid_from,
            valid_to,
        );
        let cmc = verify_mark_certificate(
            cmc_pem.as_bytes(),
            "acme.example",
            VALID_SVG,
            now,
            &anchors,
        )
        .expect("valid CMC must verify");
        assert_eq!(cmc.kind, MarkKind::Cmc);
        assert!(!cmc.show_checkmark, "current Gmail shows logo for CMC without blue checkmark");
        assert_eq!(cmc.organization, "Acme Prior Use LLC");

        // End-to-end check: mismatch uses certificate logo, not URL logo, and verified=false
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mismatch_vmc2 = ca.issue_leaf(
            "mismatch.example",
            "Mismatch Corp",
            "Registered Mark",
            ALT_CERT_SVG,
            valid_from,
            valid_to,
        );
        let mut routes2 = HashMap::new();
        routes2.insert("/url-logo.svg".into(), VALID_SVG.to_vec());
        routes2.insert("/vmc.pem".into(), mismatch_vmc2.into_bytes());
        let server2 = MockHttpsServer::start(routes2);
        let mut dns2 = MockDns::new();
        dns2.insert("_dmarc.mismatch.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns2.insert(
            "default._bimi.mismatch.example",
            &format!(
                "v=BIMI1; l={}; a={}",
                server2.url("/url-logo.svg"),
                server2.url("/vmc.pem")
            ),
            86400,
        );
        let target = EligibleTarget {
            from_domain: "mismatch.example".into(),
            org_domain: "mismatch.example".into(),
            selector: "default".into(),
            cache_key: "mismatch.example|default".into(),
        };
        let resolved = resolve_domain_with(&store, &target, &dns2, &server2, &anchors, now as i64);
        assert_eq!(resolved.status, BimiStatus::Ok);
        assert!(!resolved.verified, "hash mismatch must not show checkmark");
        let rendered_png = resolved.rgba_png.expect("cert SVG must be rendered");
        let img = image::load_from_memory(&rendered_png).unwrap().to_rgba8();
        let px = img.get_pixel(10, 32);
        assert!(
            px[1] > px[0] + 40,
            "expected green cert SVG pixel, got {:?} (must NOT show red URL SVG)",
            px
        );
    }

    #[test]
    fn tdd_pixel_logo_replaces_initials_in_list_row() {
        // Drives the real Workspace row + apply_bimi_updates and verifies rendered
        // circular bitmap properties and list-row replacement!
        let rendered = render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE)
            .expect("SVG must render to circular RGBA bitmap");
        assert_eq!(rendered.width, LOGO_BITMAP_SIZE);
        assert_eq!(rendered.height, LOGO_BITMAP_SIZE);
        assert_eq!(rendered.rgba[3], 0, "corner must be transparent for circle crop");
        let center_idx = ((32 * LOGO_BITMAP_SIZE + 32) * 4) as usize;
        assert_eq!(rendered.rgba[center_idx + 3], 255, "center must be opaque");
        assert_eq!(sender_initials("Acme Corp", "billing@acme.example"), "AC");

        use crate::{Desktop, Row};
        use slint::Model;
        struct Headless;
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> std::result::Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(slint::platform::software_renderer::MinimalSoftwareWindow::new(
                    slint::platform::software_renderer::RepaintBufferType::ReusedBuffer,
                ))
            }
        }
        let _ = slint::platform::set_platform(Box::new(Headless));
        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let acct = crate::store::Account {
            id: "a1".into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut w = crate::workspace::Workspace::new(reader, vec![acct]).unwrap();
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
            title: "Invoice".into(),
            subtitle: "Acme Corp".into(),
            meta: "10:00".into(),
            unread: true,
            preview: "Ready".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: sender_initials("Acme Corp", "billing@acme.example").into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
        }]));
        w.seed_test_bimi_rows(
            vec![crate::store::Entry {
                id: "row-1".into(),
                title: "Invoice".into(),
                subtitle: "Acme Corp".into(),
                address: "billing@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            }],
            rm.clone(),
            &ui,
        );
        assert!(!rm.row_data(0).unwrap().has_logo);
        let png = encode_rendered_png(&rendered).unwrap();
        w.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a1".into(),
                message_id: "row-1".into(),
                rgba_png: png,
                verified: true,
                verified_org: "Acme Corporation".into(),
            }],
            0,
            &ui,
        );
        let after = rm.row_data(0).unwrap();
        assert!(after.has_logo, "Workspace row must switch to logo");
        assert!(after.verified, "Workspace row must display verified badge");
        assert_eq!(after.verified_org.as_str(), "Acme Corporation");
    }

    #[test]
    fn tdd_dns_wire_roundtrip_and_bimi_selector() {
        assert_eq!(
            parse_bimi_selector("v=BIMI1; s=brand2026;"),
            Some("brand2026".into())
        );
        assert_eq!(parse_bimi_selector("v=BIMI1; s=bad..label;"), None);
        let q = encode_dns_txt_query("default._bimi.example.com").unwrap();
        assert!(q.len() > 12);
        let mut resp = q.clone();
        resp[2] = 0x81;
        resp[3] = 0x80;
        resp[6] = 0x00;
        resp[7] = 0x01;
        resp.extend_from_slice(&[0xC0, 0x0C]);
        resp.extend_from_slice(&16u16.to_be_bytes());
        resp.extend_from_slice(&1u16.to_be_bytes());
        resp.extend_from_slice(&3600u32.to_be_bytes());
        let txt = b"v=BIMI1; l=https://example.com/logo.svg";
        resp.extend_from_slice(&((txt.len() + 1) as u16).to_be_bytes());
        resp.push(txt.len() as u8);
        resp.extend_from_slice(txt);
        let recs = decode_dns_txt_response(&resp).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].ttl, 3600);
        assert_eq!(recs[0].value, "v=BIMI1; l=https://example.com/logo.svg");
    }

    #[test]
    fn bimi_worker_deduplicates_per_domain_and_isolates_spoofed_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-bimi";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "user@gmail.com",
                    "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();

        for i in 0..10 {
            store
                .ingest(
                    acct,
                    &format!("auth-{i}"),
                    serde_json::json!({
                        "id": format!("auth-{i}"),
                        "folder": "INBOX",
                        "subject": format!("Invoice {i}"),
                        "from": { "emailAddress": { "name": "Acme Billing", "address": "billing@acme.example" } },
                        "receivedDateTime": "2026-12-10T10:00:00Z",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                        "authHeaders": [{
                            "kind": "auth",
                            "value": "mx.google.com; spf=pass; dkim=pass; dmarc=pass (p=REJECT) header.from=acme.example",
                            "aboveBoundary": true
                        }]
                    }),
                    &[],
                )
                .unwrap();
        }
        store
            .ingest(
                acct,
                "spoof-1",
                serde_json::json!({
                    "id": "spoof-1",
                    "folder": "INBOX",
                    "subject": "Urgent wire transfer",
                    "from": { "emailAddress": { "name": "Acme Billing", "address": "billing@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:01:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dmarc=fail (p=REJECT dis=REJECT) header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l={}", server.url("/logo.svg")),
            86400,
        );
        let dns = Arc::new(dns);

        let delivered: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let delivered_bg = delivered.clone();
        let worker = Worker::with_backends(
            store,
            dns.clone(),
            server.clone(),
            Arc::new(move |updates, _| {
                let mut g = delivered_bg.lock().unwrap();
                for u in updates {
                    g.push(u.message_id);
                }
            }),
        );

        let mut probes: Vec<RowProbe> = (0..10)
            .map(|i| RowProbe {
                account: acct.into(),
                message_id: format!("auth-{i}"),
                folder: "INBOX".into(),
                folder_role: "inbox".into(),
                provider: ReceivingProvider::Gmail,
                sender_address: "billing@acme.example".into(),
            })
            .collect();
        probes.push(RowProbe {
            account: acct.into(),
            message_id: "spoof-1".into(),
            folder: "INBOX".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "billing@acme.example".into(),
        });

        worker.enqueue(probes.clone());
        worker.enqueue(probes);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if delivered.lock().unwrap().len() >= 10 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(80));

        let ids = delivered.lock().unwrap().clone();
        assert_eq!(ids.len(), 10, "all 10 authenticated rows must receive the logo");
        assert!(
            !ids.contains(&"spoof-1".to_owned()),
            "spoofed message from same domain must NEVER receive the cached logo"
        );
        assert_eq!(
            server.fetch_count(),
            1,
            "10 messages + scroll re-enqueue from same domain must fetch logo exactly ONCE"
        );
    }

    #[test]
    fn bimi_list_row_pixel_test_logo_replaces_initials() {
        use crate::{Desktop, Nav, Row};
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
            Platform, WindowAdapter,
        };
        use slint::ComponentHandle;
        use std::cell::RefCell;

        thread_local! {
            static LAST_WIN: RefCell<Option<std::rc::Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
        }
        struct PixelPlatform;
        impl Platform for PixelPlatform {
            fn create_window_adapter(
                &self,
            ) -> std::result::Result<std::rc::Rc<dyn WindowAdapter>, slint::PlatformError> {
                let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
                LAST_WIN.with(|c| *c.borrow_mut() = Some(win.clone()));
                Ok(win)
            }
        }
        if slint::platform::set_platform(Box::new(PixelPlatform)).is_err() {
            if std::env::var_os("BAREED_PIXEL_SUBPROCESS").is_some() {
                panic!("failed to install PixelPlatform in isolated subprocess");
            }
            let exe = std::env::current_exe().expect("locate test binary");
            let out = std::process::Command::new(exe)
                .arg("--exact")
                .arg("bimi::tests::bimi_list_row_pixel_test_logo_replaces_initials")
                .arg("--nocapture")
                .env("BAREED_PIXEL_SUBPROCESS", "1")
                .output()
                .expect("run isolated pixel test subprocess");
            assert!(
                out.status.success(),
                "isolated pixel test failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        let ui = Desktop::new().unwrap();
        let (w, h) = (1180u32, 740u32);
        let win = LAST_WIN
            .with(|c| c.borrow().clone())
            .expect("PixelPlatform must create MinimalSoftwareWindow");
        win.set_size(slint::PhysicalSize::new(w, h));

        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_account_name("alex@gmail.com".into());
        ui.set_account_provider("Gmail".into());
        ui.set_folders(crate::workspace::model(vec![Nav {
            name: "Inbox".into(),
            icon_index: 0,
        }]));
        ui.set_show_sender_logos(true);
        ui.set_dark(false);
        ui.set_rtl(false);

        let reader = crate::reader::Reader::manual();
        let acct = crate::store::Account {
            id: "a1".into(),
            email: "alex@gmail.com".into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![acct]).unwrap();
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
            title: "Your statement is ready".into(),
            subtitle: "Acme Corp".into(),
            meta: "10:24".into(),
            unread: true,
            preview: "Thank you for your payment.".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: sender_initials("Acme Corp", "billing@acme.example").into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
        }]));
        ws.seed_test_bimi_rows(
            vec![crate::store::Entry {
                id: "m-pixel".into(),
                title: "Your statement is ready".into(),
                subtitle: "Acme Corp".into(),
                address: "billing@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            }],
            rm,
            &ui,
        );
        ui.set_picked(0);
        ui.set_subject("Your statement is ready".into());
        ui.set_sender("Acme Corp".into());
        ui.set_sender_initials("AC".into());
        ui.set_sender_avatar_hue(0);
        ui.set_info("billing@acme.example · Dec 14, 2026".into());
        ui.set_body("Thank you for your payment.".into());
        ui.show().unwrap();

        let render_frame = |win: &std::rc::Rc<MinimalSoftwareWindow>| -> Vec<u8> {
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            win.draw_if_needed(|renderer| {
                renderer.render(&mut buf, w as usize);
            });
            buf.iter()
                .flat_map(|p| [p.red, p.green, p.blue, p.alpha])
                .collect()
        };

        let before = render_frame(&win);
        let count_red_pixels = |rgba: &[u8]| -> usize {
            let mut count = 0usize;
            for y in 80..240u32 {
                for x in 270..620u32 {
                    let i = ((y * w + x) * 4) as usize;
                    if i + 3 < rgba.len() {
                        let (r, g, b) = (rgba[i], rgba[i + 1], rgba[i + 2]);
                        if r > 170 && g < 90 && b < 90 {
                            count += 1;
                        }
                    }
                }
            }
            count
        };
        let count_blue_badge_pixels = |rgba: &[u8]| -> usize {
            let mut count = 0usize;
            for y in 80..240u32 {
                for x in 270..620u32 {
                    let i = ((y * w + x) * 4) as usize;
                    if i + 3 < rgba.len() {
                        let (r, g, b) = (rgba[i], rgba[i + 1], rgba[i + 2]);
                        if b > 180 && r < 90 && g > 70 && g < 170 {
                            count += 1;
                        }
                    }
                }
            }
            count
        };
        assert_eq!(count_red_pixels(&before), 0, "initials avatar must have zero red brand-logo pixels");
        assert_eq!(count_blue_badge_pixels(&before), 0, "unverified row must have zero verified-badge pixels");

        let rendered = render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap();
        let png = encode_rendered_png(&rendered).unwrap();
        // Drive the real Workspace::apply_bimi_updates production path!
        ws.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a1".into(),
                message_id: "m-pixel".into(),
                rgba_png: png,
                verified: true,
                verified_org: "Acme Corporation".into(),
            }],
            0,
            &ui,
        );

        let after = render_frame(&win);
        let red_after = count_red_pixels(&after);
        let blue_after = count_blue_badge_pixels(&after);
        assert!(
            red_after > 100,
            "expected >100 red BIMI logo pixels replacing initials in list row, got {red_after}"
        );
        assert!(
            blue_after > 20,
            "expected >20 blue verified-badge pixels in list row, got {blue_after}"
        );
    }

    // -----------------------------------------------------------------------
    // Review findings verification suite (S1-S3, C1-C2, V1-V2, P1-P4, R1-R4)
    // -----------------------------------------------------------------------

    #[test]
    fn review_s1_subdomain_with_p_none_does_not_inherit_sibling_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ca = TestCaFixture::new("S1MVA");
        let anchors = vec![ca.anchor()];
        let now: i64 = 1_765_000_000;
        let vmc = ca.issue_leaf(
            "secure.acme.example",
            "Acme Secure",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc.into_bytes());
        let server = MockHttpsServer::start(routes);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.secure.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.secure.acme.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/vmc.pem")),
            86400,
        );
        dns.insert("_dmarc.lax.acme.example", "v=DMARC1; p=none; pct=100", 86400);

        let p_secure = base_policy(
            "alerts@secure.acme.example",
            Some("mx.google.com; dmarc=pass header.from=secure.acme.example"),
        );
        let t_secure = evaluate_eligibility(&EligibilityInput {
            policy: &p_secure,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .unwrap();
        let r_secure = resolve_domain_with(&store, &t_secure, &dns, &server, &anchors, now);
        assert_eq!(r_secure.status, BimiStatus::Ok);

        let p_lax = base_policy(
            "promo@lax.acme.example",
            Some("mx.google.com; dmarc=pass header.from=lax.acme.example"),
        );
        let t_lax = evaluate_eligibility(&EligibilityInput {
            policy: &p_lax,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .unwrap();
        let r_lax = resolve_domain_with(&store, &t_lax, &dns, &server, &anchors, now + 10);
        assert_eq!(r_lax.status, BimiStatus::None, "lax.acme.example (p=none) must not inherit sibling logo");
        assert!(!r_lax.verified);
    }

    #[test]
    fn review_s2_dmarc_pass_for_different_from_domain_is_rejected() {
        let p_mismatch = base_policy(
            "billing@example.com",
            Some("mx.google.com; dmarc=pass header.from=other.example.com"),
        );
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_mismatch,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "header.from=other.example.com must not authorize billing@example.com"
        );

        let p_dup = base_policy(
            "billing@example.com",
            Some("mx.google.com; dmarc=pass header.from=other.example.com header.from=example.com"),
        );
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_dup,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "duplicate header.from tokens must be rejected"
        );
    }

    #[test]
    fn review_s3_suspicious_and_late_junk_invalidate_logo() {
        let mut p_imp = base_policy(
            "billing@acme.example",
            Some("mx.google.com; dmarc=pass header.from=acme.example"),
        );
        p_imp.from_name = "PayPal Support <security@paypal.com>".into();
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_imp,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "display-name impersonation must block BIMI logo"
        );

        let mut p_link = base_policy(
            "billing@acme.example",
            Some("mx.google.com; dmarc=pass header.from=acme.example"),
        );
        p_link.html = r#"<a href="https://evil.example/steal">https://acme.example/login</a>"#.into();
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_link,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "link domain mismatch must block BIMI logo"
        );

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-s3";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "u@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-junk-later",
                serde_json::json!({
                    "id": "m-junk-later", "remote": "r1", "folder": "INBOX", "subject": "Hi",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert("default._bimi.acme.example", &format!("v=BIMI1; l={}", server.url("/logo.svg")), 86400);
        let worker = Worker::with_backends(store.clone(), Arc::new(dns), server, Arc::new(|_, _| {}));
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-junk-later".into(),
            folder: "INBOX".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
        }]);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if worker.cached_for_message(acct, "m-junk-later").and_then(|c| c.rgba_png).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(worker.cached_for_message(acct, "m-junk-later").and_then(|c| c.rgba_png).is_some());

        store
            .cache_policy_headers(
                acct,
                "m-junk-later",
                "r1",
                &serde_json::json!({
                    "spamFlag": "YES",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                }),
            )
            .unwrap();
        assert!(
            worker.cached_for_message(acct, "m-junk-later").and_then(|c| c.rgba_png).is_none(),
            "message that became spamFlag=YES must not keep serving cached logo"
        );
    }

    #[test]
    fn review_c1_rfc9399_implicit_logotype_and_negative_certs() {
        let ca = TestCaFixture::new("C1MVA");
        let anchors = vec![ca.anchor()];
        let now: u64 = 1_765_000_000;
        let inter_issuer = Issuer::from_params(&ca.inter_params, &ca.inter_key);

        let leaf_key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::NoCa;
        params.subject_alt_names = vec![SanType::DnsName("rfc9399.example".try_into().unwrap())];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::Other(vec![1, 3, 6, 1, 5, 5, 7, 3, 31])];
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, "rfc9399.example");
        dn.push(DnType::OrganizationName, "RFC9399 Brand Inc");
        dn.push(
            DnType::CustomDnType(vec![1, 3, 6, 1, 4, 1, 53087, 1, 13]),
            DnValue::Utf8String("Registered Mark".into()),
        );
        params.distinguished_name = dn;
        params.not_before = rcgen::date_time_ymd(2024, 1, 1);
        params.not_after = rcgen::date_time_ymd(2028, 1, 1);
        params.custom_extensions = vec![CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 12],
            build_rfc9399_implicit_logotype_ext_der(VALID_SVG, true),
        )];
        let leaf = params.signed_by(&leaf_key, &inter_issuer).unwrap();
        let pem = format!("{}\n{}\n{}", leaf.pem(), ca.inter_pem, ca.root_pem);
        let verified = verify_mark_certificate(pem.as_bytes(), "rfc9399.example", VALID_SVG, now, &anchors)
            .expect("RFC 9399 implicit [0] LogotypeData single-image cert must verify");
        assert!(verified.logo_matches);
        assert_eq!(verified.organization, "RFC9399 Brand Inc");

        // Negative 1: missing markType OID
        let mut p_no_mt = CertificateParams::default();
        p_no_mt.is_ca = IsCa::NoCa;
        p_no_mt.subject_alt_names = vec![SanType::DnsName("rfc9399.example".try_into().unwrap())];
        p_no_mt.extended_key_usages = vec![ExtendedKeyUsagePurpose::Other(vec![1, 3, 6, 1, 5, 5, 7, 3, 31])];
        let mut dn2 = DistinguishedName::new();
        dn2.push(DnType::OrganizationName, "No MarkType Org");
        p_no_mt.distinguished_name = dn2;
        p_no_mt.not_before = rcgen::date_time_ymd(2024, 1, 1);
        p_no_mt.not_after = rcgen::date_time_ymd(2028, 1, 1);
        p_no_mt.custom_extensions = vec![CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 12],
            build_rfc9399_implicit_logotype_ext_der(VALID_SVG, true),
        )];
        let l2 = p_no_mt.signed_by(&KeyPair::generate().unwrap(), &inter_issuer).unwrap();
        let pem2 = format!("{}\n{}\n{}", l2.pem(), ca.inter_pem, ca.root_pem);
        assert!(verify_mark_certificate(pem2.as_bytes(), "rfc9399.example", VALID_SVG, now, &anchors).is_err());

        // Negative 2: missing SHA-256 hash
        let mut p_no_hash = CertificateParams::default();
        p_no_hash.is_ca = IsCa::NoCa;
        p_no_hash.subject_alt_names = vec![SanType::DnsName("rfc9399.example".try_into().unwrap())];
        p_no_hash.extended_key_usages = vec![ExtendedKeyUsagePurpose::Other(vec![1, 3, 6, 1, 5, 5, 7, 3, 31])];
        let mut dn3 = DistinguishedName::new();
        dn3.push(DnType::OrganizationName, "No Hash Org");
        dn3.push(
            DnType::CustomDnType(vec![1, 3, 6, 1, 4, 1, 53087, 1, 13]),
            DnValue::Utf8String("Registered Mark".into()),
        );
        p_no_hash.distinguished_name = dn3;
        p_no_hash.not_before = rcgen::date_time_ymd(2024, 1, 1);
        p_no_hash.not_after = rcgen::date_time_ymd(2028, 1, 1);
        p_no_hash.custom_extensions = vec![CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 12],
            build_rfc9399_implicit_logotype_ext_der(VALID_SVG, false),
        )];
        let l3 = p_no_hash.signed_by(&KeyPair::generate().unwrap(), &inter_issuer).unwrap();
        let pem3 = format!("{}\n{}\n{}", l3.pem(), ca.inter_pem, ca.root_pem);
        assert!(verify_mark_certificate(pem3.as_bytes(), "rfc9399.example", VALID_SVG, now, &anchors).is_err());

        // Negative 3: missing BIMI EKU
        let mut p_no_eku = CertificateParams::default();
        p_no_eku.is_ca = IsCa::NoCa;
        p_no_eku.subject_alt_names = vec![SanType::DnsName("rfc9399.example".try_into().unwrap())];
        let mut dn4 = DistinguishedName::new();
        dn4.push(DnType::OrganizationName, "No EKU Org");
        dn4.push(
            DnType::CustomDnType(vec![1, 3, 6, 1, 4, 1, 53087, 1, 13]),
            DnValue::Utf8String("Registered Mark".into()),
        );
        p_no_eku.distinguished_name = dn4;
        p_no_eku.not_before = rcgen::date_time_ymd(2024, 1, 1);
        p_no_eku.not_after = rcgen::date_time_ymd(2028, 1, 1);
        p_no_eku.custom_extensions = vec![CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 12],
            build_rfc9399_implicit_logotype_ext_der(VALID_SVG, true),
        )];
        let l4 = p_no_eku.signed_by(&KeyPair::generate().unwrap(), &inter_issuer).unwrap();
        let pem4 = format!("{}\n{}\n{}", l4.pem(), ca.inter_pem, ca.root_pem);
        assert!(verify_mark_certificate(pem4.as_bytes(), "rfc9399.example", VALID_SVG, now, &anchors).is_err());
    }

    #[test]
    fn review_c2_expiry_capped_at_cert_not_after() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ca = TestCaFixture::new("C2MVA");
        let anchors = vec![ca.anchor()];
        let vmc = ca.issue_leaf(
            "shortcert.example",
            "Short Cert Inc",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2025, 12, 8),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc.into_bytes());
        let server = MockHttpsServer::start(routes);
        let mut dns = MockDns::new();
        dns.insert("_dmarc.shortcert.example", "v=DMARC1; p=reject; pct=100", 2_592_000);
        dns.insert(
            "default._bimi.shortcert.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/vmc.pem")),
            2_592_000,
        );
        let target = EligibleTarget {
            from_domain: "shortcert.example".into(),
            org_domain: "shortcert.example".into(),
            selector: "default".into(),
            cache_key: "shortcert.example|default".into(),
        };
        let now: i64 = 1_765_065_600; // 2025-12-07T00:00:00Z
        let cert_not_after: i64 = 1_765_152_000; // 2025-12-08T00:00:00Z
        let res = resolve_domain_with(&store, &target, &dns, &server, &anchors, now);
        assert_eq!(res.status, BimiStatus::Ok);
        assert!(
            res.expires_at <= cert_not_after,
            "cache expires_at ({}) must be capped at cert notAfter ({})",
            res.expires_at,
            cert_not_after
        );
    }

    #[test]
    fn review_c2_crl_revoked_and_unreachable_remove_checkmark_valid_crl_allows() {
        let ca = TestCaFixture::new("CrlMVA");
        let anchors = vec![ca.anchor()];
        let now: i64 = 1_765_000_000; // Dec 2025

        // First spin up a placeholder server so we know its port for CRL DP URLs!
        let valid_crl = ca.sign_crl(&[999], (2025, 12, 1), (2025, 12, 20));
        let revoked_crl = ca.sign_crl(&[777], (2025, 12, 1), (2025, 12, 20));

        // 1. Valid CRL (leaf serial 777 NOT revoked) -> checkmark = true!
        let mut routes1 = HashMap::new();
        routes1.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes1.insert("/clean.crl".into(), valid_crl);
        routes1.insert("/revoked.crl".into(), revoked_crl);
        let server1 = MockHttpsServer::start(routes1);

        let vmc_good = ca.issue_leaf_with_crl(
            "goodcrl.example",
            "Good CRL Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            777,
            Some(&server1.url("/clean.crl")),
        );
        let vmc_revoked = ca.issue_leaf_with_crl(
            "revcrl.example",
            "Revoked CRL Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            777,
            Some(&server1.url("/revoked.crl")),
        );
        let vmc_unreachable = ca.issue_leaf_with_crl(
            "deadcrl.example",
            "Unreachable CRL Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            777,
            Some(&server1.url("/missing-404.crl")),
        );
        let mut routes2 = HashMap::new();
        routes2.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes2.insert("/good.pem".into(), vmc_good.into_bytes());
        routes2.insert("/rev.pem".into(), vmc_revoked.into_bytes());
        routes2.insert("/dead.pem".into(), vmc_unreachable.into_bytes());
        let server2 = MockHttpsServer::start(routes2);

        struct DualFetcher<'a>(&'a MockHttpsServer, &'a MockHttpsServer);
        impl HttpFetcher for DualFetcher<'_> {
            fn get_https(&self, url: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes)
                } else {
                    self.1.get_https(url, max_bytes)
                }
            }
        }
        let fetcher = DualFetcher(&server1, &server2);
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();

        let mut dns = MockDns::new();
        for (dom, pem_path) in [
            ("goodcrl.example", "/good.pem"),
            ("revcrl.example", "/rev.pem"),
            ("deadcrl.example", "/dead.pem"),
        ] {
            dns.insert(&format!("_dmarc.{dom}"), "v=DMARC1; p=reject; pct=100", 86400);
            dns.insert(
                &format!("default._bimi.{dom}"),
                &format!("v=BIMI1; l={}; a={}", server2.url("/logo.svg"), server2.url(pem_path)),
                86400,
            );
        }

        let r_good = resolve_domain_with(
            &store,
            &EligibleTarget {
                from_domain: "goodcrl.example".into(),
                org_domain: "goodcrl.example".into(),
                selector: "default".into(),
                cache_key: "goodcrl.example|default".into(),
            },
            &dns,
            &fetcher,
            &anchors,
            now,
        );
        assert_eq!(r_good.status, BimiStatus::Ok);
        assert!(r_good.verified, "valid CRL confirming leaf not revoked must award checkmark");
        assert_eq!(r_good.verified_org, "Good CRL Corp");

        let r_rev = resolve_domain_with(
            &store,
            &EligibleTarget {
                from_domain: "revcrl.example".into(),
                org_domain: "revcrl.example".into(),
                selector: "default".into(),
                cache_key: "revcrl.example|default".into(),
            },
            &dns,
            &fetcher,
            &anchors,
            now,
        );
        assert_eq!(r_rev.status, BimiStatus::Ok, "revoked cert still shows logo");
        assert!(!r_rev.verified, "revoked certificate must NOT show checkmark");

        let r_dead = resolve_domain_with(
            &store,
            &EligibleTarget {
                from_domain: "deadcrl.example".into(),
                org_domain: "deadcrl.example".into(),
                selector: "default".into(),
                cache_key: "deadcrl.example|default".into(),
            },
            &dns,
            &fetcher,
            &anchors,
            now,
        );
        assert_eq!(r_dead.status, BimiStatus::Ok, "unreachable CRL still shows logo");
        assert!(!r_dead.verified, "undetermined revocation status must NOT show checkmark");
    }

    #[test]
    fn review_v1_v2_svg_rejects_pattern_filter_mask_clippath_split_style_missing_profile() {
        let pattern_bomb = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><defs><pattern id="p" patternUnits="userSpaceOnUse" width="50000" height="50000"><rect width="50000" height="50000" fill="#f00"/></pattern></defs><rect width="64" height="64" fill="url(#p)"/></svg>"##;
        assert!(sanitize_svg_tiny_ps(pattern_bomb).is_err(), "pattern must be rejected");

        let with_filter = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><defs><filter id="f"><feGaussianBlur stdDeviation="50"/></filter></defs><rect width="64" height="64" filter="url(#f)"/></svg>"##;
        assert!(sanitize_svg_tiny_ps(with_filter).is_err(), "filter must be rejected");

        let with_mask = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><mask id="m"><rect width="64" height="64" fill="#fff"/></mask><rect width="64" height="64" mask="url(#m)"/></svg>"##;
        assert!(sanitize_svg_tiny_ps(with_mask).is_err(), "mask must be rejected");

        let with_clip = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><clipPath id="c"><circle cx="32" cy="32" r="30"/></clipPath><rect width="64" height="64" clip-path="url(#c)"/></svg>"##;
        assert!(sanitize_svg_tiny_ps(with_clip).is_err(), "clipPath must be rejected");

        let split_style = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><style>rect{fill:#000}<!--split-->@import url(https://evil.test/x.css);</style><rect width="64" height="64"/></svg>"##;
        assert!(sanitize_svg_tiny_ps(split_style).is_err(), "comment-split @import in <style> must be rejected");

        let no_profile = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" fill="#f00"/></svg>"##;
        assert!(sanitize_svg_tiny_ps(no_profile).is_err(), "missing baseProfile=tiny-ps must be rejected");
    }

    #[test]
    fn review_p1_unsigned_bimi_selector_cannot_track_per_recipient() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut routes = HashMap::new();
        routes.insert("/default.svg".into(), VALID_SVG.to_vec());
        routes.insert("/r1.svg".into(), VALID_SVG.to_vec());
        routes.insert("/r2.svg".into(), VALID_SVG.to_vec());
        let server = MockHttpsServer::start(routes);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.track.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert("default._bimi.track.example", &format!("v=BIMI1; l={}", server.url("/default.svg")), 86400);
        dns.insert("recipient1._bimi.track.example", &format!("v=BIMI1; l={}", server.url("/r1.svg")), 86400);
        dns.insert("recipient2._bimi.track.example", &format!("v=BIMI1; l={}", server.url("/r2.svg")), 86400);

        let p = base_policy(
            "news@track.example",
            Some("mx.google.com; dkim=pass header.d=track.example; dmarc=pass header.from=track.example"),
        );
        let t1 = evaluate_eligibility(&EligibilityInput {
            policy: &p,
            bimi_selector: Some("v=BIMI1; s=recipient1;"),
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .unwrap();
        let t2 = evaluate_eligibility(&EligibilityInput {
            policy: &p,
            bimi_selector: Some("v=BIMI1; s=recipient2;"),
            bimi_selector_dkim_domains: &[],
            show_sender_logos: true,
        })
        .unwrap();
        assert_eq!(t1.selector, "default", "unsigned BIMI-Selector must fall back to default");
        assert_eq!(t2.selector, "default", "unsigned BIMI-Selector must fall back to default");
        let now = 1_765_000_000;
        let _ = resolve_domain_with(&store, &t1, &dns, &server, &[], now);
        let _ = resolve_domain_with(&store, &t2, &dns, &server, &[], now + 10);
        assert_eq!(server.fetch_count(), 1, "unsigned per-recipient selectors must not cause 2 fetches");

        // When DKIM-Signature covers bimi-selector with matching passing aligned d=, custom selector IS honored!
        let dkim_doms = vec!["track.example".to_owned()];
        let t_signed = evaluate_eligibility(&EligibilityInput {
            policy: &p,
            bimi_selector: Some("v=BIMI1; s=recipient1;"),
            bimi_selector_dkim_domains: &dkim_doms,
            show_sender_logos: true,
        })
        .unwrap();
        assert_eq!(t_signed.selector, "recipient1");
    }

    #[test]
    fn review_p2_ask_before_pictures_gates_new_fetches_and_doh_filters_private_ips() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = MockHttpsServer::start(routes);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.priv.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert("default._bimi.priv.example", &format!("v=BIMI1; l={}", server.url("/logo.svg")), 86400);
        let target = EligibleTarget {
            from_domain: "priv.example".into(),
            org_domain: "priv.example".into(),
            selector: "default".into(),
            cache_key: "priv.example|default".into(),
        };
        let now = 1_765_000_000;

        // With Ask before downloading pictures ON: uncached domain performs 0 DNS and 0 HTTPS fetches
        store.set_ask_before_pictures(true).unwrap();
        let blocked = resolve_domain_with(&store, &target, &dns, &server, &[], now);
        assert_eq!(blocked.status, BimiStatus::Transient);
        assert_eq!(dns.count(), 0);
        assert_eq!(server.fetch_count(), 0);

        // Turn OFF to populate cache, then turn back ON -> cached logo IS still served with 0 fetches!
        store.set_ask_before_pictures(false).unwrap();
        let fetched = resolve_domain_with(&store, &target, &dns, &server, &[], now);
        assert_eq!(fetched.status, BimiStatus::Ok);
        assert_eq!(server.fetch_count(), 1);
        let dns_before = dns.count();

        store.set_ask_before_pictures(true).unwrap();
        let cached = resolve_domain_with(&store, &target, &dns, &server, &[], now + 30);
        assert_eq!(cached.status, BimiStatus::Ok);
        assert_eq!(server.fetch_count(), 1, "cached logo must not refetch");
        assert_eq!(dns.count(), dns_before, "cached logo must not re-query DNS");

        // DoH A/AAAA decoder + public IP filter
        let q = encode_dns_query("cdn.brand.example", 1).unwrap();
        let mut resp = q.clone();
        resp[2] = 0x81;
        resp[3] = 0x80;
        resp[6] = 0x00;
        resp[7] = 0x01;
        resp.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 93, 184, 216, 34]);
        let ips = decode_dns_ip_response(&resp).unwrap();
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]);
        assert!(filter_public_ips(&ips).is_ok());
        assert!(filter_public_ips(&[IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))]).is_err());
        assert!(filter_public_ips(&[IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))]).is_err());
    }

    #[test]
    fn review_p3_bimi_store_keys_are_hmac_keyed_not_plaintext() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        store
            .put_bimi_cache(
                "secret-bank.example|default",
                &serde_json::json!({"status": "none", "expires_at": 1_900_000_000}),
            )
            .unwrap();
        assert!(store.get_bimi_cache("secret-bank.example|default").unwrap().is_some());
        let raw_keys = store.debug_bimi_raw_keys();
        assert!(!raw_keys.is_empty());
        for k in &raw_keys {
            assert!(
                !String::from_utf8_lossy(k).contains("secret-bank.example"),
                "RocksDB key leaked plaintext sender domain: {:?}",
                String::from_utf8_lossy(k)
            );
        }
    }

    #[test]
    fn review_p4_toggling_setting_off_cancels_inflight_before_https_fetch() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_in_dns = cancelled.clone();
        struct CancellingDns {
            cancel_flag: Arc<AtomicBool>,
            logo_url: String,
        }
        impl DnsResolver for CancellingDns {
            fn lookup_txt(&self, name: &str) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                if name == "_dmarc.cancel.example" {
                    // Simulate user turning setting OFF right after DMARC lookup finishes!
                    self.cancel_flag.store(true, Ordering::SeqCst);
                    Ok(vec![TxtRecord {
                        value: "v=DMARC1; p=reject; pct=100".into(),
                        ttl: 86400,
                    }])
                } else {
                    Ok(vec![TxtRecord {
                        value: format!("v=BIMI1; l={}", self.logo_url),
                        ttl: 86400,
                    }])
                }
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = MockHttpsServer::start(routes);
        let dns = CancellingDns {
            cancel_flag: cancelled_in_dns,
            logo_url: server.url("/logo.svg"),
        };
        let target = EligibleTarget {
            from_domain: "cancel.example".into(),
            org_domain: "cancel.example".into(),
            selector: "default".into(),
            cache_key: "cancel.example|default".into(),
        };
        let res = resolve_domain_controlled(
            &store,
            &target,
            &dns,
            &server,
            &[],
            1_765_000_000,
            true,
            &|| cancelled.load(Ordering::SeqCst),
        );
        assert_eq!(res.status, BimiStatus::Transient);
        assert_eq!(server.fetch_count(), 0, "cancelled lookup must not perform HTTPS fetch");
    }

    #[test]
    fn review_r1_auth_headers_arriving_later_show_logo() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-outlook";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "u@outlook.com", "provider": "outlook",
                    "folders": [["inbox", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-graph-1",
                serde_json::json!({
                    "id": "m-graph-1", "remote": "rem-1", "folder": "inbox", "subject": "Receipt",
                    "from": { "emailAddress": { "name": "Acme", "address": "hi@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();

        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert("default._bimi.acme.example", &format!("v=BIMI1; l={}", server.url("/logo.svg")), 86400);
        let delivered = Arc::new(AtomicUsize::new(0));
        let del_bg = delivered.clone();
        let worker = Worker::with_backends(
            store.clone(),
            Arc::new(dns),
            server,
            Arc::new(move |u, _| {
                del_bg.fetch_add(u.len(), Ordering::SeqCst);
            }),
        );
        let probe = RowProbe {
            account: acct.into(),
            message_id: "m-graph-1".into(),
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Microsoft,
            sender_address: "hi@acme.example".into(),
        };
        worker.enqueue(vec![probe.clone()]);
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(delivered.load(Ordering::SeqCst), 0);

        store
            .cache_policy_headers(
                acct,
                "m-graph-1",
                "rem-1",
                &serde_json::json!({
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "spf=pass; dkim=pass; dmarc=pass action=none header.from=acme.example; compauth=pass reason=100",
                        "aboveBoundary": true
                    }],
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                }),
            )
            .unwrap();

        worker.enqueue(vec![probe]);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if delivered.load(Ordering::SeqCst) > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            delivered.load(Ordering::SeqCst),
            1,
            "Outlook message whose authHeaders arrived later must resolve and display logo"
        );
    }

    #[test]
    fn review_r2_transient_dns_failure_is_not_sticky() {
        struct FlakyDns {
            calls: AtomicUsize,
            logo_url: String,
        }
        impl DnsResolver for FlakyDns {
            fn lookup_txt(&self, name: &str) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return Err(DnsError::Transient("timeout".into()));
                }
                if name == "_dmarc.flaky.example" {
                    Ok(vec![TxtRecord {
                        value: "v=DMARC1; p=reject; pct=100".into(),
                        ttl: 86400,
                    }])
                } else if name == "default._bimi.flaky.example" {
                    Ok(vec![TxtRecord {
                        value: format!("v=BIMI1; l={}", self.logo_url),
                        ttl: 86400,
                    }])
                } else {
                    Err(DnsError::NxDomain)
                }
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let server = MockHttpsServer::start(routes);
        let dns = FlakyDns {
            calls: AtomicUsize::new(0),
            logo_url: server.url("/logo.svg"),
        };
        let target = EligibleTarget {
            from_domain: "flaky.example".into(),
            org_domain: "flaky.example".into(),
            selector: "default".into(),
            cache_key: "flaky.example|default".into(),
        };
        let now = 1_765_000_000;
        let r1 = resolve_domain_with(&store, &target, &dns, &server, &[], now);
        assert_eq!(r1.status, BimiStatus::Transient);
        assert!(
            r1.expires_at - now <= 120,
            "transient DNS failure must not have 1-day sticky expiry (got {}s)",
            r1.expires_at - now
        );
        let r2 = resolve_domain_with(&store, &target, &dns, &server, &[], now + 121);
        assert_eq!(r2.status, BimiStatus::Ok);
    }

    #[test]
    fn review_r3_out_of_order_updates_are_both_applied() {
        use crate::{Desktop, Row};
        use slint::Model;
        struct Headless;
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> std::result::Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(slint::platform::software_renderer::MinimalSoftwareWindow::new(
                    slint::platform::software_renderer::RepaintBufferType::ReusedBuffer,
                ))
            }
        }
        let _ = slint::platform::set_platform(Box::new(Headless));
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let acct = crate::store::Account {
            id: "a1".into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut w = crate::workspace::Workspace::new(reader, vec![acct]).unwrap();
        let rendered = render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap();
        let png = encode_rendered_png(&rendered).unwrap();
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![
            Row {
                title: "One".into(), subtitle: "Alpha".into(), meta: "10:00".into(), unread: true,
                preview: "".into(), count: 1, child: false, expanded: false, chips: crate::workspace::model(vec![]),
                initials: "A".into(), avatar_hue: 0, logo: slint::Image::default(), has_logo: false,
                verified: false, verified_org: "".into(),
            },
            Row {
                title: "Two".into(), subtitle: "Beta".into(), meta: "09:00".into(), unread: false,
                preview: "".into(), count: 1, child: false, expanded: false, chips: crate::workspace::model(vec![]),
                initials: "B".into(), avatar_hue: 1, logo: slint::Image::default(), has_logo: false,
                verified: false, verified_org: "".into(),
            },
        ]));
        w.seed_test_bimi_rows(
            vec![
                crate::store::Entry { id: "m1".into(), title: "One".into(), subtitle: "Alpha".into(), folder: "INBOX".into(), ..Default::default() },
                crate::store::Entry { id: "m2".into(), title: "Two".into(), subtitle: "Beta".into(), folder: "INBOX".into(), ..Default::default() },
            ],
            rm.clone(),
            &ui,
        );
        // Same invalidation generation (0): out-of-order m2 then m1 BOTH apply!
        w.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a1".into(),
                message_id: "m2".into(),
                rgba_png: png.clone(),
                verified: false,
                verified_org: String::new(),
            }],
            0,
            &ui,
        );
        w.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a1".into(),
                message_id: "m1".into(),
                rgba_png: png.clone(),
                verified: false,
                verified_org: String::new(),
            }],
            0,
            &ui,
        );
        assert!(rm.row_data(1).unwrap().has_logo, "row m2 must have logo");
        assert!(rm.row_data(0).unwrap().has_logo, "out-of-order row m1 in same generation must NOT be dropped");

        // Invalidate (simulating blocking a sender): visible rows clear immediately AND stale gen=0 update is dropped!
        w.invalidate_bimi_messages(&ui);
        assert!(!rm.row_data(0).unwrap().has_logo, "invalidation must immediately clear visible row logos");
        assert!(!rm.row_data(1).unwrap().has_logo);
        w.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a1".into(),
                message_id: "m1".into(),
                rgba_png: png,
                verified: true,
                verified_org: "Stale".into(),
            }],
            0,
            &ui,
        );
        assert!(!rm.row_data(0).unwrap().has_logo, "stale pre-invalidation batch must be dropped");
        drop(store);
    }

    #[test]
    fn review_r4_caches_and_queue_stay_bounded() {
        let mut bm: BoundedMap<usize, usize> = BoundedMap::new(MAX_DOMAIN_CACHE);
        for i in 0..(MAX_DOMAIN_CACHE * 3) {
            bm.insert(i, i);
        }
        assert_eq!(bm.len(), MAX_DOMAIN_CACHE);

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let worker = Worker::with_backends(
            store,
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        );
        // Pause worker by disabling? Enqueue a huge burst while enabled and verify queue stays capped.
        let huge_burst: Vec<RowProbe> = (0..(MAX_PENDING_QUEUE * 4))
            .map(|i| RowProbe {
                account: "a1".into(),
                message_id: format!("m-{i}"),
                folder: "INBOX".into(),
                folder_role: "inbox".into(),
                provider: ReceivingProvider::Gmail,
                sender_address: "x@y.example".into(),
            })
            .collect();
        worker.enqueue(huge_burst);
        let q_len = worker.queue.0.lock().unwrap().pending.len();
        assert!(q_len <= MAX_PENDING_QUEUE, "pending queue must stay <= {MAX_PENDING_QUEUE}, got {q_len}");
        assert!(worker.message_cache.read().unwrap().len() <= MAX_MESSAGE_CACHE);
        assert!(worker.domain_cache.read().unwrap().len() <= MAX_DOMAIN_CACHE);
    }
}
