//! BIMI (Brand Indicators for Message Identification) and VMC/CMC verification.
//!
//! Fetches and renders authenticated sender logos strictly per-domain over HTTPS,
//! verifies Mark Certificates (VMC / CMC) in pure Rust against bundled MVA roots,
//! and caches positive and negative results encrypted in `Store`.

use crate::pictures::{
    evaluate_auth_with_host, is_hard_junk, is_junk_folder, policy_input_from_map,
    public_only_agent, split_clauses_raw_pub, strip_rfc822_comments_pub, trusted_auth_headers,
    AuthOutcome, PolicyInput, ReceivingProvider,
};
use crate::store::Store;
use base64::Engine as _;
use flate2::read::GzDecoder;
use rustls_pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const MAX_SVG_BYTES: usize = 32 * 1024;
pub const MAX_CERT_BYTES: usize = 32 * 1024;
pub const MIN_CACHE_TTL_SECS: u64 = 86_400; // 1 day
pub const MAX_CACHE_TTL_SECS: u64 = 30 * 86_400; // 30 days
pub const DEFAULT_NEGATIVE_TTL_SECS: u64 = 86_400; // 1 day
pub const LOGO_BITMAP_SIZE: u32 = 64;
pub const MAX_CONCURRENT_LOOKUPS: usize = 4;
const MAX_CHAIN_CERTS: usize = 8;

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

pub trait DnsResolver: Send + Sync {
    fn lookup_txt(&self, name: &str) -> std::result::Result<Vec<TxtRecord>, DnsError>;
}

pub trait HttpFetcher: Send + Sync {
    fn get_https(&self, url: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, String>;
}

/// Pure-Rust DNS-over-HTTPS (RFC 8484 wire format) resolver over `ureq` + `rustls`.
/// Works identically on Windows, macOS and Linux with zero native DNS config quirks,
/// zero async runtime overhead, encrypted queries, and exact authoritative TTLs.
pub struct DohDnsResolver {
    agent: ureq::Agent,
}

impl DohDnsResolver {
    pub fn new() -> Self {
        Self {
            agent: public_only_agent(Duration::from_secs(5)),
        }
    }
}

impl DnsResolver for DohDnsResolver {
    fn lookup_txt(&self, name: &str) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        let query = encode_dns_txt_query(name)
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
                    let bytes = resp
                        .body_mut()
                        .with_config()
                        .limit(65_536)
                        .read_to_vec()
                        .map_err(|e| DnsError::Transient(e.to_string()))?;
                    return decode_dns_txt_response(&bytes);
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

pub fn encode_dns_txt_query(name: &str) -> std::result::Result<Vec<u8>, String> {
    let trimmed = name.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err("empty or overly long DNS name".into());
    }
    let mut pkt = Vec::with_capacity(12 + trimmed.len() + 6);
    // Header: ID=0 (RFC 8484 §4.1 recommends 0 for HTTP caching), RD=1, QDCOUNT=1
    pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 || !label.is_ascii() {
            return Err("invalid DNS label".into());
        }
        pkt.push(label.len() as u8);
        pkt.extend_from_slice(label.as_bytes());
    }
    pkt.push(0); // root label
    pkt.extend_from_slice(&16u16.to_be_bytes()); // QTYPE = TXT (16)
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
            // Compression pointer: 2 bytes terminate this name occurrence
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
            // TXT rdata is one or more <character-string> chunks concatenated.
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

/// HTTPS-only, SSRF-safe, cookie-free, identifying-header-free fetcher.
pub struct PublicHttpFetcher {
    agent: ureq::Agent,
}

impl PublicHttpFetcher {
    pub fn new() -> Self {
        Self {
            agent: public_only_agent(Duration::from_secs(6)),
        }
    }
}

impl HttpFetcher for PublicHttpFetcher {
    fn get_https(&self, url: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, String> {
        let parsed = url::Url::parse(url).map_err(|e| format!("invalid url: {e}"))?;
        if parsed.scheme() != "https"
            || parsed.port().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err("HTTPS-only URL without credentials or custom port required".into());
        }
        let mut resp = self
            .agent
            .get(parsed.as_str())
            .call()
            .map_err(|e| format!("fetch failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status().as_u16()));
        }
        let bytes = resp
            .body_mut()
            .with_config()
            .limit((max_bytes + 1) as u64)
            .read_to_vec()
            .map_err(|e| format!("read failed: {e}"))?;
        if bytes.len() > max_bytes {
            return Err(format!("response exceeded {max_bytes} byte cap"));
        }
        Ok(bytes)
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
}

#[derive(Clone, Debug)]
pub struct EligibilityInput<'a> {
    pub policy: &'a PolicyInput,
    pub bimi_selector: Option<&'a str>,
    pub show_sender_logos: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EligibleTarget {
    pub from_domain: String,
    pub org_domain: String,
    pub selector: String,
    pub cache_key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BimiStatus {
    Ok,
    None,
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
                    // Explicit empty l= is an opt-out ("decline to participate").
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
    // RFC 7489 §6.6.3: multiple DMARC records at one name invalidate DMARC.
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
    if cleaned.parse::<std::net::IpAddr>().is_ok() {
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

/// Extracts the aligned `header.from` domain from trusted `Authentication-Results`
/// headers, requiring explicit `dmarc=pass` with zero conflicting DMARC failures
/// or ambiguous/missing `header.from`.
fn extract_trusted_dmarc_pass_domain(policy: &PolicyInput) -> Option<String> {
    let trusted_host = (!policy.trusted_auth_host.is_empty()).then_some(policy.trusted_auth_host.as_str());
    // Step 1: Must pass picture-policy's authoritative provider evaluation.
    if evaluate_auth_with_host(&policy.auth_headers, policy.provider, trusted_host)
        != AuthOutcome::Pass
    {
        return None;
    }
    // Step 2: Inspect the exact same trusted headers selected by provider/boundary rules.
    let trusted = trusted_auth_headers(&policy.auth_headers, policy.provider, trusted_host);
    if trusted.is_empty() {
        return None;
    }
    let mut passing_domains: Vec<String> = Vec::new();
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
            if method != "dmarc" {
                continue;
            }
            let rhs_clean = strip_rfc822_comments_pub(raw_rhs);
            let mut tokens = rhs_clean.split_whitespace();
            let result = tokens
                .next()
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
                .to_ascii_lowercase();
            // Any non-pass DMARC result in a trusted header (fail, none, bestguesspass,
            // temperror, permerror) immediately disqualifies BIMI.
            if result != "pass" {
                return None;
            }
            let mut header_from: Option<String> = None;
            for tok in tokens {
                if let Some((pk, pv)) = tok.split_once('=') {
                    if pk.trim().eq_ignore_ascii_case("header.from") {
                        let dom = normalize_domain(pv)?;
                        header_from = Some(dom);
                    }
                }
            }
            // Require explicit `header.from=` so alignment is unambiguous.
            let dom = header_from?;
            passing_domains.push(dom);
        }
    }
    let first = passing_domains.first()?.clone();
    let first_org = organizational_domain(&first)?;
    // If multiple trusted headers exist, all passing DMARC domains must agree.
    if passing_domains
        .iter()
        .any(|d| organizational_domain(d).as_deref() != Some(first_org.as_str()))
    {
        return None;
    }
    Some(first)
}

/// Evaluates local message-level BIMI eligibility (before DNS lookup).
/// Enforces: setting ON, not junk, not blocked sender, trusted DMARC pass,
/// From domain aligned with DMARC-passing domain, valid organizational domain.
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
    let from_domain = extract_sender_domain(&p.sender)?;
    let org_domain = organizational_domain(&from_domain)?;
    let dmarc_domain = extract_trusted_dmarc_pass_domain(p)?;
    let dmarc_org = organizational_domain(&dmarc_domain)?;
    if dmarc_org != org_domain {
        trace_log(
            "eligibility",
            &format!("reject: unaligned from={from_domain} dmarc={dmarc_domain}"),
        );
        return None;
    }
    let selector = input
        .bimi_selector
        .and_then(parse_bimi_selector)
        .unwrap_or_else(|| "default".to_owned());
    let cache_key = format!("{org_domain}|{selector}");
    Some(EligibleTarget {
        from_domain,
        org_domain,
        selector,
        cache_key,
    })
}

fn contains_forbidden_url_ref(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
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
    // Check every `url(...)` occurrence: only internal `#id` fragment refs allowed.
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

/// Validates that `svg_bytes` conforms to SVG Tiny PS security constraints:
/// <= 32 KB, UTF-8, no DTD/entities, no `<script>`, no event handlers (`on*`),
/// no external references, no `<image>` raster images, no `<foreignObject>`,
/// no animations or links.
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
    if let Some(profile) = root.attribute("baseProfile") {
        if !profile.trim().eq_ignore_ascii_case("tiny-ps") {
            return Err(format!("unsupported SVG baseProfile: {profile}"));
        }
    }
    for node in doc.descendants() {
        if node.is_element() {
            let tag = node.tag_name().name().to_ascii_lowercase();
            if matches!(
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
                    | "feimage"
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
            ) {
                return Err(format!("forbidden SVG element <{tag}>"));
            }
            if tag == "style" {
                if let Some(css) = node.text() {
                    if contains_forbidden_url_ref(css) {
                        return Err("forbidden external reference in <style>".into());
                    }
                }
            }
            for attr in node.attributes() {
                let name = attr.name().to_ascii_lowercase();
                let val = attr.value().trim();
                if name.starts_with("on") {
                    return Err(format!("forbidden event handler attribute {name}"));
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
    // Defense-in-depth: forbid any image href resolution inside usvg.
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
    // White circle backing so dark transparent SVGs stay crisp in dark themes.
    pixmap.fill(resvg::tiny_skia::Color::WHITE);

    let target = size as f32;
    let scale = (target / svg_size.width()).min(target / svg_size.height());
    let dx = (target - svg_size.width() * scale) * 0.5;
    let dy = (target - svg_size.height() * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // Unpremultiply and apply smooth antialiased circular crop.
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

struct ParsedLogotype {
    sha256_hashes: Vec<[u8; 32]>,
    raw_payload: Vec<u8>,
    svg_bytes: Vec<u8>,
}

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
    // Handle both EXPLICIT (0xA0 -> 0x30 -> fields) and IMPLICIT (0xA0 -> fields) tagging.
    let logotype_data_body = if let Some(inner) = read_der_tlv(info.value) {
        if inner.tag == 0x30 && inner.rest.is_empty() {
            // Could be LogotypeData SEQUENCE wrapping image SEQUENCE OF, or directly image SEQUENCE OF
            if let Some(inner2) = read_der_tlv(inner.value) {
                if inner2.tag == 0x30 && inner2.rest.is_empty() {
                    // Check if inner2 contains LogotypeImage (SEQUENCE { LogotypeDetails ... })
                    if let Some(maybe_details) = read_der_tlv(inner2.value) {
                        if maybe_details.tag == 0x30 {
                            // inner was LogotypeData, inner2 is image SEQUENCE OF LogotypeImage
                            inner2.value
                        } else {
                            inner.value
                        }
                    } else {
                        inner.value
                    }
                } else {
                    inner.value
                }
            } else {
                inner.value
            }
        } else {
            info.value
        }
    } else {
        return Err("malformed LogotypeData".into());
    };

    // Walk LogotypeImage elements inside SEQUENCE OF LogotypeImage
    let mut img_cur = logotype_data_body;
    while !img_cur.is_empty() {
        let img_tlv = read_der_tlv(img_cur).ok_or("malformed LogotypeImage")?;
        img_cur = img_tlv.rest;
        if img_tlv.tag != 0x30 {
            continue;
        }
        // LogotypeImage ::= SEQUENCE { imageDetails LogotypeDetails, imageInfo OPTIONAL }
        let details_tlv = read_der_tlv(img_tlv.value).ok_or("malformed imageDetails")?;
        if details_tlv.tag != 0x30 {
            continue;
        }
        // LogotypeDetails ::= SEQUENCE { mediaType IA5String, logotypeHash SEQ OF, logotypeURI SEQ OF }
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

/// Pure-Rust VMC / CMC certificate chain validation:
/// - Verifies cryptographic chain to trusted MVA roots via `rustls-webpki`
/// - Checks validity dates (`now_secs`)
/// - Requires BIMI EKU `1.3.6.1.5.5.7.3.31`
/// - Verifies SAN dNSName covers `domain`
/// - Parses Subject `O=` and `markType` (`1.3.6.1.4.1.53087.1.13`)
/// - Parses RFC 3709 Logotype (`1.3.6.1.5.5.7.1.12`), validates embedded SVG
///   against the cert's hash and SVG Tiny PS rules, and checks match against `url_svg`.
///
/// CMC decision (matching current Gmail behaviour):
/// - VMC (`Registered Mark` / `Government Mark`) -> `show_checkmark = true` when logo matches.
/// - CMC (`Prior Use Mark` / `Modified Registered Mark`) -> validated as `MarkKind::Cmc`,
///   authoritative cert SVG respected, `show_checkmark = false` (Gmail reserves the blue
///   checkmark for VMCs only and displays CMC logos without a checkmark).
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

    let kind = match mark_type_raw.as_deref().map(|s| s.to_ascii_lowercase()) {
        Some(ref s) if s == "prior use mark" || s == "modified registered mark" => MarkKind::Cmc,
        Some(ref s) if s == "registered mark" || s == "government mark" => MarkKind::Vmc,
        None => MarkKind::Vmc, // Legacy VMC issued under dedicated MVA root + BIMI EKU
        Some(other) => return Err(format!("unrecognized markType: {other}")),
    };

    let logotype_ext = parsed
        .extensions()
        .iter()
        .find(|ext| ext.oid.to_id_string() == LOGOTYPE_EXT_OID)
        .ok_or("certificate missing RFC 3709 logotype extension")?;
    let logotype = parse_logotype_extension(logotype_ext.value)?;

    // Sanitize the embedded SVG from the certificate.
    sanitize_svg_tiny_ps(&logotype.svg_bytes)
        .map_err(|e| format!("embedded cert SVG failed Tiny PS sanitization: {e}"))?;

    // Verify embedded payload matches the certificate's declared SHA-256 logotypeHash.
    if !logotype.sha256_hashes.is_empty() {
        let raw_hash: [u8; 32] = Sha256::digest(&logotype.raw_payload).into();
        let svg_hash: [u8; 32] = Sha256::digest(&logotype.svg_bytes).into();
        if !logotype
            .sha256_hashes
            .iter()
            .any(|h| *h == raw_hash || *h == svg_hash)
        {
            return Err("embedded cert SVG does not match cert logotypeHash".into());
        }
    }

    // Compare fetched URL SVG against the certificate's embedded SVG / hash.
    let url_hash: [u8; 32] = Sha256::digest(url_svg).into();
    let logo_matches = url_svg == logotype.svg_bytes.as_slice()
        || logotype.sha256_hashes.iter().any(|h| *h == url_hash);

    // Checkmark ONLY when valid VMC AND URL logo matches the cert logo.
    // On mismatch, caller renders the embedded cert SVG instead of the URL SVG, with no checkmark.
    let show_checkmark = logo_matches && kind == MarkKind::Vmc;

    Ok(VerifiedMark {
        kind,
        organization: org_name,
        embedded_svg: Some(logotype.svg_bytes),
        logo_matches,
        show_checkmark,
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

fn load_cached(store: &Store, cache_key: &str, now_secs: i64) -> Option<ResolvedBimi> {
    let raw = store.get_bimi_cache(cache_key).ok()??;
    let entry: ResolvedBimi = serde_json::from_value(raw).ok()?;
    if entry.expires_at > now_secs {
        Some(entry)
    } else {
        None
    }
}

fn save_cached(store: &Store, cache_key: &str, entry: &ResolvedBimi) {
    if let Ok(val) = serde_json::to_value(entry) {
        let _ = store.put_bimi_cache(cache_key, &val);
    }
}

/// Resolves BIMI for an already-eligible domain:
/// 1. Checks encrypted RocksDB per-domain cache first (positive & negative).
/// 2. Verifies DNS DMARC enforcement (`p=quarantine`/`p=reject`, `pct=100`).
/// 3. Queries DNS BIMI TXT (`<selector>._bimi.<from_domain>`, falling back to
///    `default._bimi.<org_domain>`).
/// 4. Fetches SVG logo over HTTPS (<= 32 KB), sanitizes SVG Tiny PS.
/// 5. If `a=` Mark Certificate URL is present, fetches (<= 32 KB) and verifies
///    VMC/CMC chain; if logo hash mismatches, uses the sanitized cert SVG with
///    no checkmark.
/// 6. Renders circular bitmap via `resvg`, caches encrypted in `Store`.
pub fn resolve_domain_with(
    store: &Store,
    target: &EligibleTarget,
    dns: &dyn DnsResolver,
    http: &dyn HttpFetcher,
    trust_anchors: &[TrustAnchor<'_>],
    now_secs: i64,
) -> ResolvedBimi {
    if let Some(cached) = load_cached(store, &target.cache_key, now_secs) {
        trace_log("cache-hit", &target.cache_key);
        return cached;
    }

    // 1. Check DMARC enforcement in DNS (exact domain first, then org domain fallback).
    let dmarc_exact_name = format!("_dmarc.{}", target.from_domain);
    let (dmarc_ok, dmarc_ttl) = match dns.lookup_txt(&dmarc_exact_name) {
        Ok(recs) => (
            dmarc_enforcing(&recs, false),
            recs.iter().map(|r| r.ttl).min(),
        ),
        Err(DnsError::Transient(_)) => {
            // Do not negatively cache transient network/DNS errors for a full day.
            trace_log("dns-transient", &dmarc_exact_name);
            return negative_result(now_secs, None);
        }
        Err(_) if target.from_domain != target.org_domain => {
            let dmarc_org_name = format!("_dmarc.{}", target.org_domain);
            match dns.lookup_txt(&dmarc_org_name) {
                Ok(recs) => (dmarc_enforcing(&recs, true), recs.iter().map(|r| r.ttl).min()),
                Err(DnsError::Transient(_)) => return negative_result(now_secs, None),
                Err(_) => (false, None),
            }
        }
        Err(_) => (false, None),
    };
    if !dmarc_ok {
        trace_log("dmarc-not-enforcing", &target.cache_key);
        let neg = negative_result(now_secs, dmarc_ttl);
        save_cached(store, &target.cache_key, &neg);
        return neg;
    }

    // 2. Query BIMI TXT record: `<selector>._bimi.<from_domain>`, fallback `default._bimi.<org_domain>`.
    let mut bimi_lookup_domain = target.from_domain.clone();
    let primary_bimi = format!("{}._bimi.{}", target.selector, target.from_domain);
    let bimi_txt = match dns.lookup_txt(&primary_bimi) {
        Ok(recs) => Ok(recs),
        Err(DnsError::Transient(e)) => {
            trace_log("bimi-dns-transient", &format!("{primary_bimi}: {e}"));
            return negative_result(now_secs, None);
        }
        Err(_) if target.from_domain != target.org_domain || target.selector != "default" => {
            bimi_lookup_domain = target.org_domain.clone();
            let fallback_bimi = format!("default._bimi.{}", target.org_domain);
            match dns.lookup_txt(&fallback_bimi) {
                Ok(recs) => Ok(recs),
                Err(DnsError::Transient(_)) => return negative_result(now_secs, None),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    };

    let Ok(bimi_recs) = bimi_txt else {
        trace_log("bimi-dns-none", &target.cache_key);
        let neg = negative_result(now_secs, dmarc_ttl);
        save_cached(store, &target.cache_key, &neg);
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
        save_cached(store, &target.cache_key, &neg);
        return neg;
    };
    let Some(logo_url) = bimi_rec.location else {
        // Explicit decline (`l=` empty)
        let neg = negative_result(now_secs, Some(bimi_ttl));
        save_cached(store, &target.cache_key, &neg);
        return neg;
    };

    // 3. Fetch SVG logo over HTTPS (<= 32 KB) and validate Tiny PS.
    let url_svg = match http.get_https(&logo_url, MAX_SVG_BYTES) {
        Ok(bytes) => bytes,
        Err(e) => {
            trace_log("svg-fetch-fail", &format!("{}: {e}", target.cache_key));
            let neg = negative_result(now_secs, Some(bimi_ttl));
            save_cached(store, &target.cache_key, &neg);
            return neg;
        }
    };
    let url_svg_valid = sanitize_svg_tiny_ps(&url_svg).is_ok();

    // 4. Optional VMC / CMC verification (`a=` tag).
    let mut final_svg: Option<Vec<u8>> = if url_svg_valid {
        Some(url_svg.clone())
    } else {
        None
    };
    let mut verified = false;
    let mut mark_kind = MarkKind::None;
    let mut verified_org = String::new();

    if let Some(cert_url) = bimi_rec.authority.as_deref() {
        match http.get_https(cert_url, MAX_CERT_BYTES) {
            Ok(pem_bytes) => {
                // Check SAN against the domain that published the BIMI record (or org_domain).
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
                        verified = mark.show_checkmark;
                        if mark.show_checkmark {
                            verified_org = mark.organization;
                        }
                        if !mark.logo_matches {
                            // Hash mismatch: NO checkmark, show the logo from the certificate
                            // instead of the mismatched URL logo.
                            if let Some(cert_svg) = mark.embedded_svg {
                                final_svg = Some(cert_svg);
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
            Err(e) => {
                trace_log("vmc-fetch-fail", &format!("{}: {e}", target.cache_key));
            }
        }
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
        expires_at: now_secs + clamp_ttl_secs(bimi_ttl),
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
// Background worker with bounded concurrency, per-domain deduplication,
// per-message eligibility verification, and quiet UI delivery.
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
}

struct QueueState {
    pending: VecDeque<RowProbe>,
    queued_messages: HashSet<(String, String)>,
    in_flight_domains: HashSet<String>,
    waiting_for_domain: HashMap<String, Vec<RowProbe>>,
    shutdown: bool,
}

pub struct Worker {
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    /// Per-(account, message_id) resolved logo ready for synchronous UI reads
    /// (populated off-thread only after per-message eligibility + domain lookup pass).
    message_cache: Arc<RwLock<HashMap<(String, String), CachedUiLogo>>>,
    revision: Arc<AtomicU64>,
    enabled: Arc<AtomicBool>,
    #[cfg_attr(not(test), allow(dead_code))]
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Worker {
    pub fn new(
        store: Arc<Store>,
        on_ready: Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
    ) -> Self {
        Self::with_backends(
            store,
            Arc::new(DohDnsResolver::new()),
            Arc::new(PublicHttpFetcher::new()),
            on_ready,
        )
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
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let message_cache: Arc<RwLock<HashMap<(String, String), CachedUiLogo>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let domain_cache: Arc<RwLock<HashMap<String, ResolvedBimi>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let revision = Arc::new(AtomicU64::new(0));
        let enabled = Arc::new(AtomicBool::new(initial_enabled));

        let mut threads = Vec::with_capacity(MAX_CONCURRENT_LOOKUPS);
        for _ in 0..MAX_CONCURRENT_LOOKUPS {
            let store = store.clone();
            let dns = dns.clone();
            let http = http.clone();
            let queue = queue.clone();
            let message_cache = message_cache.clone();
            let domain_cache = domain_cache.clone();
            let revision = revision.clone();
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
                    revision,
                    enabled,
                    on_ready,
                );
            }));
        }

        Self {
            queue,
            message_cache,
            revision,
            enabled,
            threads,
        }
    }

    /// Synchronous, lock-light lookup for the UI thread (zero disk I/O).
    pub fn cached_for_message(&self, account: &str, message_id: &str) -> Option<CachedUiLogo> {
        if !self.enabled.load(Ordering::Acquire) {
            return None;
        }
        self.message_cache
            .read()
            .ok()?
            .get(&(account.to_owned(), message_id.to_owned()))
            .cloned()
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Release);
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
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    /// Clears message-level eligibility cache (e.g. when a sender is blocked/unblocked
    /// or a message is moved to/from Junk) without discarding domain cache.
    pub fn invalidate_messages(&self) {
        if let Ok(mut mc) = self.message_cache.write() {
            mc.clear();
        }
        let (lock, _) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.queued_messages.clear();
        }
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    /// Queues visible rows for background BIMI resolution, deduplicating by message
    /// and per domain. Never blocks the UI thread.
    pub fn enqueue(&self, probes: Vec<RowProbe>) {
        if !self.enabled.load(Ordering::Acquire) || probes.is_empty() {
            return;
        }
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
            if mc.as_ref().is_some_and(|m| m.contains_key(&key)) {
                continue;
            }
            if q.queued_messages.insert(key) {
                q.pending.push_back(probe);
                added = true;
            }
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
        message_cache: Arc<RwLock<HashMap<(String, String), CachedUiLogo>>>,
        domain_cache: Arc<RwLock<HashMap<String, ResolvedBimi>>>,
        revision: Arc<AtomicU64>,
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
            if !enabled.load(Ordering::Acquire) || !store.show_sender_logos().unwrap_or(false) {
                continue;
            }

            // Evaluate per-message eligibility from the stored record on this background thread.
            let target = Self::probe_eligibility(&store, &probe);
            let Some(target) = target else {
                if let Ok(mut mc) = message_cache.write() {
                    mc.insert(
                        (probe.account.clone(), probe.message_id.clone()),
                        CachedUiLogo {
                            rgba_png: None,
                            verified: false,
                            verified_org: String::new(),
                        },
                    );
                }
                continue;
            };

            let now = now_unix_secs();
            // Fast path: in-memory domain cache hit!
            let mem_hit = domain_cache
                .read()
                .ok()
                .and_then(|dc| dc.get(&target.cache_key).cloned())
                .filter(|r| r.expires_at > now);
            if let Some(resolved) = mem_hit {
                Self::deliver_batch(&message_cache, &revision, &enabled, &on_ready, vec![probe], &resolved);
                continue;
            }

            // Deduplicate concurrent network lookups per domain cache_key.
            let should_fetch = {
                let (lock, _) = &*queue;
                let Ok(mut q) = lock.lock() else { continue };
                if q.in_flight_domains.contains(&target.cache_key) {
                    q.waiting_for_domain
                        .entry(target.cache_key.clone())
                        .or_default()
                        .push(probe.clone());
                    false
                } else {
                    q.in_flight_domains.insert(target.cache_key.clone());
                    true
                }
            };
            if !should_fetch {
                continue;
            }

            let anchors = bundled_mva_trust_anchors();
            let resolved = resolve_domain_with(
                &store,
                &target,
                dns.as_ref(),
                http.as_ref(),
                anchors,
                now,
            );
            if let Ok(mut dc) = domain_cache.write() {
                dc.insert(target.cache_key.clone(), resolved.clone());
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
            Self::deliver_batch(&message_cache, &revision, &enabled, &on_ready, waiters, &resolved);
        }
    }

    fn probe_eligibility(store: &Store, probe: &RowProbe) -> Option<EligibleTarget> {
        let rec = store.record(&probe.account, "Mail", &probe.message_id).ok()?;
        let map = rec.as_object()?;
        let mut policy = policy_input_from_map(
            &probe.account,
            map,
            Some(&probe.folder_role),
            probe.provider,
            "",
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
        evaluate_eligibility(&EligibilityInput {
            policy: &policy,
            bimi_selector,
            show_sender_logos: store.show_sender_logos().unwrap_or(false),
        })
    }

    fn deliver_batch(
        message_cache: &Arc<RwLock<HashMap<(String, String), CachedUiLogo>>>,
        revision: &Arc<AtomicU64>,
        enabled: &Arc<AtomicBool>,
        on_ready: &Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
        probes: Vec<RowProbe>,
        resolved: &ResolvedBimi,
    ) {
        if !enabled.load(Ordering::Acquire) {
            return;
        }
        let mut updates = Vec::new();
        if let Ok(mut mc) = message_cache.write() {
            for p in probes {
                mc.insert(
                    (p.account.clone(), p.message_id.clone()),
                    CachedUiLogo {
                        rgba_png: resolved.rgba_png.clone(),
                        verified: resolved.verified,
                        verified_org: resolved.verified_org.clone(),
                    },
                );
                if let Some(png) = &resolved.rgba_png {
                    updates.push(UiLogoUpdate {
                        account: p.account,
                        message_id: p.message_id,
                        rgba_png: png.clone(),
                        verified: resolved.verified,
                        verified_org: resolved.verified_org.clone(),
                    });
                }
            }
        }
        if !updates.is_empty() {
            let rev = revision.fetch_add(1, Ordering::AcqRel) + 1;
            on_ready(updates, rev);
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
        // Only join worker threads in tests; never block the UI thread at app
        // shutdown waiting for an in-flight DNS or HTTPS lookup to time out.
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
        BasicConstraints, CertificateParams, CustomExtension, DistinguishedName, DnType,
        DnValue, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType,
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

    /// Real local HTTPS server using rcgen + rustls so tests exercise real TLS
    /// without ever touching the external network.
    struct MockHttpsServer {
        port: u16,
        agent: ureq::Agent,
        fetches: Arc<AtomicUsize>,
        stop: Arc<std::sync::atomic::AtomicBool>,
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
                .timeout_global(Some(std::time::Duration::from_secs(5)))
                .build()
                .new_agent();

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let fetches = Arc::new(AtomicUsize::new(0));
            let fetches_bg = fetches.clone();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_bg = stop.clone();
            let routes = Arc::new(routes);
            let handle = std::thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((tcp, _)) => {
                            let _ = tcp.set_nonblocking(false);
                            let _ = tcp.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                            let _ = tcp.set_write_timeout(Some(std::time::Duration::from_secs(2)));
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
                            std::thread::sleep(std::time::Duration::from_millis(10));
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
        fn get_https(&self, url: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, String> {
            let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
            if parsed.scheme() != "https" {
                return Err("HTTPS required".into());
            }
            let mut resp = self.agent.get(url).call().map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status().as_u16()));
            }
            let bytes = resp
                .body_mut()
                .with_config()
                .limit((max_bytes + 1) as u64)
                .read_to_vec()
                .map_err(|e| e.to_string())?;
            if bytes.len() > max_bytes {
                return Err("Response exceeds size limit".into());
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
    fn build_logotype_ext_der(svg_bytes: &[u8]) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(svg_bytes).unwrap();
        let gzipped = gz.finish().unwrap();
        let hash = Sha256::digest(&gzipped);
        let data_uri = format!(
            "data:image/svg+xml;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&gzipped)
        );
        let sha256_oid = der_tlv(0x06, SHA256_OID_BYTES);
        let mut alg_body = sha256_oid;
        alg_body.extend_from_slice(&[0x05, 0x00]);
        let alg_id = der_tlv(0x30, &alg_body);
        let hash_val = der_tlv(0x04, &hash);
        let mut hav_body = alg_id;
        hav_body.extend_from_slice(&hash_val);
        let hash_alg_and_val = der_tlv(0x30, &hav_body);
        let logotype_hash = der_tlv(0x30, &hash_alg_and_val);
        let media_type = der_tlv(0x16, b"image/svg+xml");
        let uri_ia5 = der_tlv(0x16, data_uri.as_bytes());
        let logotype_uri = der_tlv(0x30, &uri_ia5);
        let mut details_body = media_type;
        details_body.extend_from_slice(&logotype_hash);
        details_body.extend_from_slice(&logotype_uri);
        let image_details = der_tlv(0x30, &details_body);
        let logotype_image = der_tlv(0x30, &image_details);
        let images_seq = der_tlv(0x30, &logotype_image);
        let logotype_data = der_tlv(0x30, &images_seq);
        let direct = der_tlv(0xA0, &logotype_data);
        let subject_logo = der_tlv(0xA2, &direct);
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
        fn issue_leaf(
            &self,
            domain: &str,
            org: &str,
            mark_type: &str,
            embedded_svg: &[u8],
            not_before: (i32, u8, u8),
            not_after: (i32, u8, u8),
        ) -> String {
            let leaf_key = KeyPair::generate().unwrap();
            let mut params = CertificateParams::default();
            params.is_ca = IsCa::NoCa;
            params.subject_alt_names = vec![SanType::DnsName(domain.try_into().unwrap())];
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::Other(vec![
                1, 3, 6, 1, 5, 5, 7, 3, 31,
            ])];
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
                build_logotype_ext_der(embedded_svg),
            )];
            let inter_issuer = Issuer::from_params(&self.inter_params, &self.inter_key);
            let leaf = params.signed_by(&leaf_key, &inter_issuer).unwrap();
            format!("{}\n{}\n{}", leaf.pem(), self.inter_pem, self.root_pem)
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

        // 1. p=none in DNS DMARC -> no logo and no logo fetch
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
            show_sender_logos: true,
        })
        .expect("auth passed; DNS enforces p=none check");
        let res_none = resolve_domain_with(&store, &target_none, &dns_none, &server, &[], 1_765_000_000);
        assert_eq!(res_none.status, BimiStatus::None);
        assert!(res_none.rgba_png.is_none());
        assert_eq!(server.fetch_count(), 0);

        // 1b. pct=50 -> not full enforcement -> no logo
        assert!(!dmarc_enforcing(
            &[TxtRecord {
                value: "v=DMARC1; p=reject; pct=50".into(),
                ttl: 3600
            }],
            false
        ));

        // 2. Auth fail -> ineligible
        let p_fail = base_policy(
            "hi@acme.example",
            Some("mx.google.com; dmarc=fail (p=REJECT dis=REJECT) header.from=acme.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_fail,
            bimi_selector: None,
            show_sender_logos: true,
        })
        .is_none());

        // 3. Missing auth -> ineligible
        let p_missing = base_policy("hi@acme.example", None);
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_missing,
            bimi_selector: None,
            show_sender_logos: true,
        })
        .is_none());

        // 4. Unaligned From -> ineligible
        let p_unaligned = base_policy(
            "spoof@bank.example",
            Some("mx.google.com; dmarc=pass header.from=attacker.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_unaligned,
            bimi_selector: None,
            show_sender_logos: true,
        })
        .is_none());

        // 5. Junk -> ineligible
        let mut p_junk = base_policy(
            "hi@acme.example",
            Some("mx.google.com; dmarc=pass header.from=acme.example"),
        );
        p_junk.is_junk = true;
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_junk,
            bimi_selector: None,
            show_sender_logos: true,
        })
        .is_none());

        // 6. Blocked sender -> ineligible
        let mut p_blocked = base_policy(
            "hi@acme.example",
            Some("mx.google.com; dmarc=pass header.from=acme.example"),
        );
        p_blocked.sender_blocked = true;
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_blocked,
            bimi_selector: None,
            show_sender_logos: true,
        })
        .is_none());

        // 7. Untrusted authserv-id -> ineligible
        let p_forged = base_policy(
            "hi@acme.example",
            Some("forged.attacker.test; dmarc=pass header.from=acme.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_forged,
            bimi_selector: None,
            show_sender_logos: true,
        })
        .is_none());
    }

    #[test]
    fn tdd_svg_sanitization_rejects_oversized_script_and_external_refs() {
        assert!(sanitize_svg_tiny_ps(VALID_SVG).is_ok());

        let mut huge = b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\">".to_vec();
        huge.resize(MAX_SVG_BYTES + 100, b' ');
        huge.extend_from_slice(b"</svg>");
        assert!(sanitize_svg_tiny_ps(&huge).is_err());

        let with_script = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script><rect width="10" height="10"/></svg>"#;
        assert!(sanitize_svg_tiny_ps(with_script).is_err());

        let with_onload = br#"<svg xmlns="http://www.w3.org/2000/svg" onload="evil()"><rect width="10" height="10"/></svg>"#;
        assert!(sanitize_svg_tiny_ps(with_onload).is_err());

        let with_image = br#"<svg xmlns="http://www.w3.org/2000/svg"><image href="https://evil.test/track.png" width="10" height="10"/></svg>"#;
        assert!(sanitize_svg_tiny_ps(with_image).is_err());

        let with_ext_url = br#"<svg xmlns="http://www.w3.org/2000/svg"><rect fill="url(https://evil.test/a.svg#g)" width="10" height="10"/></svg>"#;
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
        assert!(store.show_sender_logos().unwrap(), "default must be ON");
        store.set_show_sender_logos(false).unwrap();
        assert!(!store.show_sender_logos().unwrap());

        let dns = Arc::new(MockDns::new());
        let server = Arc::new(MockHttpsServer::start(HashMap::new()));
        let delivered = Arc::new(AtomicUsize::new(0));
        let delivered_bg = delivered.clone();
        let worker = Worker::with_backends(
            store,
            dns.clone(),
            server.clone(),
            Arc::new(move |u, _| {
                delivered_bg.fetch_add(u.len(), Ordering::SeqCst);
            }),
        );
        worker.enqueue(vec![RowProbe {
            account: "acct1".into(),
            message_id: "m1".into(),
            folder: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "hi@acme.example".into(),
        }]);
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(dns.count(), 0, "setting OFF must perform zero DNS lookups");
        assert_eq!(server.fetch_count(), 0, "setting OFF must perform zero HTTPS fetches");
        assert_eq!(delivered.load(Ordering::SeqCst), 0);

        let p = base_policy(
            "hi@acme.example",
            Some("mx.google.com; dmarc=pass header.from=acme.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p,
            bimi_selector: None,
            show_sender_logos: false,
        })
        .is_none());
    }

    #[test]
    fn tdd_vmc_and_cmc_verification_matrix() {
        let ca = TestCaFixture::new("TestMVA");
        let rogue_ca = TestCaFixture::new("RogueUntrusted");
        let anchors = vec![ca.anchor()];
        let now: u64 = 1_765_000_000;
        let valid_from = (2024, 1, 1);
        let valid_to = (2028, 1, 1);

        // Bundled official MVA roots parse cleanly (5 published roots)
        assert_eq!(bundled_mva_trust_anchors().len(), 5);

        // 1. Valid VMC chain -> shows checkmark + verified org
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

        // 2. Expired certificate -> fails verification -> no checkmark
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

        // 3. Wrong domain -> fails verification -> no checkmark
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

        // 4. Untrusted root -> fails verification -> no checkmark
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

        // 5. Logo hash mismatch -> NO checkmark AND returns embedded cert logo instead of URL logo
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

        // 6. CMC (Prior Use Mark) -> valid MarkKind::Cmc, NO checkmark (matching current Gmail)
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
        let rendered = render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE)
            .expect("SVG must render to circular RGBA bitmap");
        assert_eq!(rendered.width, LOGO_BITMAP_SIZE);
        assert_eq!(rendered.height, LOGO_BITMAP_SIZE);
        assert_eq!(rendered.rgba[3], 0, "corner must be transparent for circle crop");
        let center_idx = ((32 * LOGO_BITMAP_SIZE + 32) * 4) as usize;
        assert_eq!(rendered.rgba[center_idx + 3], 255, "center must be opaque");
        assert_eq!(sender_initials("Acme Corp", "billing@acme.example"), "AC");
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
        // Build a synthetic RFC 1035 TXT response with compression pointer 0xC0 0x0C
        let mut resp = q.clone();
        resp[2] = 0x81;
        resp[3] = 0x80; // standard response, no error
        resp[6] = 0x00;
        resp[7] = 0x01; // ANCOUNT = 1
        resp.extend_from_slice(&[0xC0, 0x0C]); // pointer to question name
        resp.extend_from_slice(&16u16.to_be_bytes()); // TXT
        resp.extend_from_slice(&1u16.to_be_bytes()); // IN
        resp.extend_from_slice(&3600u32.to_be_bytes()); // TTL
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

        // Store 10 authenticated messages from acme.example + 1 spoofed message from acme.example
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

        // Enqueue twice (simulating scrolling back and forth)
        worker.enqueue(probes.clone());
        worker.enqueue(probes);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if delivered.lock().unwrap().len() >= 10
                && worker.cached_for_message(acct, "spoof-1").is_some()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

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
        use slint::{ComponentHandle, Model};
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
        ui.set_rows(slint::ModelRc::from(rm.clone()));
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

        // 1. Capture frame BEFORE BIMI logo arrives (initials avatar only)
        let before = render_frame(&win);
        // Count red pixels (#d92b2b: R > 170, G < 90, B < 90) in the list-row band (x: 270..620, y: 80..240)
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
        // Count blue verified-checkmark pixels (#1a73e8: B > 180, R < 90, G > 70 && G < 170) in list row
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
        let red_before = count_red_pixels(&before);
        let blue_before = count_blue_badge_pixels(&before);
        assert_eq!(red_before, 0, "initials avatar must have zero red brand-logo pixels");
        assert_eq!(blue_before, 0, "unverified row must have zero verified-badge pixels");

        // 2. Render VALID_SVG (#d92b2b red ring with white circle) and install quietly via VecModel::set_row_data
        let rendered = render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap();
        let png = encode_rendered_png(&rendered).unwrap();
        let slint_img = decode_png_to_slint_image(&png).unwrap();

        let mut updated = rm.row_data(0).unwrap();
        updated.logo = slint_img.clone();
        updated.has_logo = true;
        updated.verified = true;
        updated.verified_org = "Acme Corporation".into();
        rm.set_row_data(0, updated);

        ui.set_sender_logo(slint_img);
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ui.set_sender_verified_org("Acme Corporation".into());

        // 3. Capture frame AFTER BIMI logo replaces initials in list row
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
}
