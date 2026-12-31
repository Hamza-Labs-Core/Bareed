//! BIMI (Brand Indicators for Message Identification) and VMC/CMC verification.
//!
//! Fetches and renders authenticated sender logos strictly per-domain over HTTPS
//! (resolving hostnames via the OS DNS resolver by default, or opt-in
//! Cloudflare/Google DoH, with `PublicOnly` public-IP enforcement), verifies
//! Mark Certificates (VMC / CMC) and CRL revocation in pure Rust against bundled
//! MVA roots, and caches positive and negative results encrypted in `Store` under
//! HMAC-keyed storage keys.

use crate::pictures::{
    is_message_on_hold, is_public_routable_ip, judge_pictures, org_identity, policy_input_from_map,
    split_clauses_raw_pub, strip_rfc822_comments_pub, trusted_auth_headers, Decision, PolicyInput,
    ReceivingProvider,
};
use crate::store::Store;
use base64::Engine as _;
use flate2::read::GzDecoder;
use rustls_pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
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
const MAX_SVG_USE_ELEMENTS: usize = 64;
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
/// OID 1.3.14.3.2.26 (id-sha1) value bytes (used by RFC 3709 DigiCert/Entrust VMCs
/// for the self-consistency hash over the `data:` SVG already signed inside the cert).
const SHA1_OID_BYTES: &[u8] = &[0x2b, 0x0e, 0x03, 0x02, 0x1a];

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
    Cancelled,
    Transient(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
    /// Definitive failure (4xx, oversized, non-HTTPS, invalid URL).
    Permanent(String),
    /// Transient failure (timeout, connection error, 5xx, cancelled).
    Transient(String),
}

pub trait DnsResolver: Send + Sync {
    fn lookup_txt(
        &self,
        name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<TxtRecord>, DnsError>;
    fn lookup_ips(
        &self,
        _name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<IpAddr>, DnsError> {
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        Err(DnsError::NoRecords)
    }
}

pub trait HttpFetcher: Send + Sync {
    fn get_https(
        &self,
        url: &str,
        max_bytes: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<u8>, FetchError>;
    /// Fetches a CRL distribution point (HTTP or HTTPS per RFC 5280, since MVA CRLs
    /// are cryptographically signed by the CA and commonly served over HTTP).
    fn get_crl(
        &self,
        url: &str,
        max_bytes: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<u8>, FetchError> {
        self.get_https(url, max_bytes, cancelled)
    }
}

/// Resolves only the fixed DoH bootstrap endpoints to their canonical anycast IPs
/// so opt-in DoH requests never touch plain system DNS while still validating
/// TLS certificates against the endpoint hostname. Note: this direct anycast
/// connection bypasses any configured system proxy (disclosed in Settings).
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

/// Abstraction for sending RFC 8484 DNS-over-HTTPS wire queries so tests can
/// deterministically verify cancellation inside fallback and A/AAAA loops.
pub trait DohTransport: Send + Sync {
    fn post_dns(&self, endpoint: &str, wire_query: &[u8]) -> std::result::Result<Vec<u8>, String>;
}

struct UreqDohTransport {
    agent: ureq::Agent,
}

impl UreqDohTransport {
    fn new() -> Self {
        let cfg = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(5)))
            .build();
        let agent =
            ureq::Agent::with_parts(cfg, DefaultConnector::default(), StaticDohEndpointResolver);
        Self { agent }
    }
}

impl DohTransport for UreqDohTransport {
    fn post_dns(&self, endpoint: &str, wire_query: &[u8]) -> std::result::Result<Vec<u8>, String> {
        match self
            .agent
            .post(endpoint)
            .header("Content-Type", "application/dns-message")
            .header("Accept", "application/dns-message")
            .send(wire_query)
        {
            Ok(mut resp) if resp.status().is_success() => resp
                .body_mut()
                .with_config()
                .limit(65_536)
                .read_to_vec()
                .map_err(|e| e.to_string()),
            Ok(resp) => Err(format!("DoH HTTP {}", resp.status().as_u16())),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Opt-in pure-Rust DNS-over-HTTPS (RFC 8484 wire format) resolver querying
/// Cloudflare (`1.1.1.1`) first and Google (`8.8.8.8`) only if Cloudflare fails,
/// directly over `ureq` + `rustls`. Off by default; enabled only via Settings.
///
/// Cancellation is checked immediately before each endpoint query and between
/// A and AAAA queries; it does not abort an already in-flight HTTPS request
/// until that request finishes or times out (5s global timeout).
pub struct DohDnsResolver {
    transport: Arc<dyn DohTransport>,
}

impl DohDnsResolver {
    pub fn new() -> Self {
        Self {
            transport: Arc::new(UreqDohTransport::new()),
        }
    }

    #[cfg(test)]
    pub fn with_transport(transport: Arc<dyn DohTransport>) -> Self {
        Self { transport }
    }

    fn query_wire(
        &self,
        name: &str,
        qtype: u16,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<u8>, DnsError> {
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        let query = encode_dns_query(name, qtype)
            .map_err(|e| DnsError::Transient(format!("invalid dns name: {e}")))?;
        let mut last_err = String::new();
        for endpoint in DOH_ENDPOINTS {
            if cancelled() {
                return Err(DnsError::Cancelled);
            }
            match self.transport.post_dns(endpoint, query.as_slice()) {
                Ok(bytes) => return Ok(bytes),
                Err(e) => {
                    last_err = e;
                }
            }
        }
        Err(DnsError::Transient(last_err))
    }
}

impl DnsResolver for DohDnsResolver {
    fn lookup_txt(
        &self,
        name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        let bytes = self.query_wire(name, 16, cancelled)?;
        decode_dns_txt_response(&bytes)
    }

    fn lookup_ips(
        &self,
        name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<IpAddr>, DnsError> {
        let mut ips = Vec::new();
        let mut saw_error: Option<DnsError> = None;
        for qtype in [1u16, 28u16] {
            if cancelled() {
                return Err(DnsError::Cancelled);
            }
            match self.query_wire(name, qtype, cancelled) {
                Ok(bytes) => match decode_dns_ip_response(&bytes) {
                    Ok(found) => ips.extend(found),
                    Err(e) => saw_error = Some(e),
                },
                Err(DnsError::Cancelled) => return Err(DnsError::Cancelled),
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

const DNS_TYPE_MX: u16 = 15;
#[cfg(any(target_os = "macos", test))]
const K_DNS_SERVICE_FLAGS_MORE_COMING: u32 = 0x1;
#[cfg(any(target_os = "macos", test))]
const K_DNS_SERVICE_FLAGS_ADD: u32 = 0x2;
#[cfg(any(target_os = "macos", test))]
const K_DNS_SERVICE_FLAGS_RETURN_INTERMEDIATES: u32 = 0x1000;
#[cfg(any(target_os = "macos", test))]
const K_DNS_SERVICE_FLAGS_TIMEOUT: u32 = 0x10000;
#[cfg(any(target_os = "macos", test))]
const MACOS_DNS_SD_QUERY_FLAGS: u32 =
    K_DNS_SERVICE_FLAGS_RETURN_INTERMEDIATES | K_DNS_SERVICE_FLAGS_TIMEOUT;
#[cfg(any(target_os = "macos", test))]
const K_DNS_SERVICE_TYPE_TXT: u16 = 16;
#[cfg(any(target_os = "macos", test))]
const K_DNS_SERVICE_ERR_NO_SUCH_NAME: i32 = -65538;
#[cfg(any(target_os = "macos", test))]
const K_DNS_SERVICE_ERR_NO_SUCH_RECORD: i32 = -65554;

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct DnsSdQueryState {
    /// The query is for mail servers (MX) instead of text.
    mx: bool,
    records: Vec<TxtRecord>,
    no_such_name: bool,
    transient_err: Option<i32>,
    done: bool,
}

#[cfg(any(target_os = "macos", test))]
impl DnsSdQueryState {
    fn rrtype(&self) -> u16 {
        if self.mx {
            DNS_TYPE_MX
        } else {
            K_DNS_SERVICE_TYPE_TXT
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn dns_sd_handle_reply(
    st: &mut DnsSdQueryState,
    flags: u32,
    error_code: i32,
    rrtype: u16,
    rdata: &[u8],
    ttl: u32,
) {
    if error_code == K_DNS_SERVICE_ERR_NO_SUCH_NAME {
        st.no_such_name = true;
        st.done = true;
        return;
    }
    if error_code == K_DNS_SERVICE_ERR_NO_SUCH_RECORD {
        st.done = true;
        return;
    }
    if error_code != 0 {
        st.transient_err = Some(error_code);
        st.done = true;
        return;
    }
    // With `kDNSServiceFlagsReturnIntermediates`, mDNSResponder delivers
    // intermediate records such as CNAME (`rrtype == 5`) before the final
    // answer or negative response. Ignore every rrtype that was not asked for
    // so CNAMEs never terminate the query prematurely.
    if rrtype != st.rrtype() {
        return;
    }
    if st.mx {
        if (flags & K_DNS_SERVICE_FLAGS_ADD) != 0 {
            if let Some(value) = read_dns_mx(rdata, 0, rdata.len()) {
                st.records.push(TxtRecord { value, ttl });
            }
        }
    } else if (flags & K_DNS_SERVICE_FLAGS_ADD) != 0 && !rdata.is_empty() {
        let mut joined = String::new();
        let mut pos = 0usize;
        while pos < rdata.len() {
            let chunk_len = rdata[pos] as usize;
            pos += 1;
            if pos + chunk_len > rdata.len() {
                break;
            }
            joined.push_str(&String::from_utf8_lossy(&rdata[pos..pos + chunk_len]));
            pos += chunk_len;
        }
        if !joined.is_empty() {
            st.records.push(TxtRecord { value: joined, ttl });
        }
    }
    if (flags & K_DNS_SERVICE_FLAGS_MORE_COMING) == 0 {
        st.done = true;
    }
}

#[cfg(test)]
thread_local! {
    static DNS_SD_SLICE_CONVERSIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(target_os = "macos", test))]
unsafe extern "C" fn dns_sd_reply_cb(
    _sd_ref: *mut std::os::raw::c_void,
    flags: u32,
    _interface_index: u32,
    error_code: i32,
    _fullname: *const std::os::raw::c_char,
    rrtype: u16,
    _rrclass: u16,
    rdlen: u16,
    rdata: *const std::os::raw::c_void,
    ttl: u32,
    context: *mut std::os::raw::c_void,
) {
    if context.is_null() {
        return;
    }
    let st = unsafe { &mut *(context as *mut DnsSdQueryState) };
    // Handle nonzero error codes FIRST so `from_raw_parts` is NEVER called on
    // error replies, replies of another type, or non-ADD replies.
    if error_code != 0 {
        dns_sd_handle_reply(st, flags, error_code, rrtype, &[], ttl);
        return;
    }
    if rrtype != st.rrtype() {
        return;
    }
    let raw = if (flags & K_DNS_SERVICE_FLAGS_ADD) != 0 && !rdata.is_null() && rdlen > 0 {
        #[cfg(test)]
        DNS_SD_SLICE_CONVERSIONS.with(|c| c.set(c.get() + 1));
        unsafe { std::slice::from_raw_parts(rdata.cast::<u8>(), rdlen as usize) }
    } else {
        &[]
    };
    dns_sd_handle_reply(st, flags, 0, rrtype, raw, ttl);
}

#[cfg(any(target_os = "macos", test))]
fn dns_sd_finalize(state: DnsSdQueryState) -> std::result::Result<Vec<TxtRecord>, DnsError> {
    if let Some(code) = state.transient_err {
        return Err(DnsError::Transient(format!(
            "DNSServiceQueryRecord error ({code})"
        )));
    }
    if !state.records.is_empty() {
        Ok(state.records)
    } else if state.no_such_name {
        Err(DnsError::NxDomain)
    } else {
        Err(DnsError::NoRecords)
    }
}

#[cfg(any(target_os = "linux", test))]
const LINUX_RESOLV_CLEANUP_SYMS: &[(&[u8], &str)] = &[
    (b"__res_ndestroy\0", "__res_ndestroy"),
    (b"res_ndestroy\0", "res_ndestroy"),
    (b"__res_nclose\0", "__res_nclose"),
    (b"res_nclose\0", "res_nclose"),
];

/// Default OS DNS resolver: performs DMARC/BIMI TXT lookups through the OS
/// resolver (`DnsQuery_W` on Windows, inheriting Windows encrypted DNS/DoH;
/// `DNSServiceQueryRecord` via macOS `mDNSResponder`, inheriting macOS encrypted
/// DNS and VPN split-DNS with 50ms poll cancellation; per-call reentrant
/// `res_nsend` via `dlsym` on Linux, decoding the wire DNS RCODE directly with
/// zero global lock and zero `h_errno` reads) and A/AAAA lookups through
/// `ToSocketAddrs` (`getaddrinfo`). Never silently falls back to DoH.
///
/// Cancellation is checked immediately before issuing the OS resolver call (and
/// every 50ms during macOS `DNSServiceQueryRecord` polling); on Windows and Linux
/// it cannot interrupt an already-blocked `DnsQuery_W`, `res_nsend`, or
/// `getaddrinfo` call until the OS returns.
pub struct SystemDnsResolver;

impl SystemDnsResolver {
    fn validate_dns_name(name: &str) -> std::result::Result<String, DnsError> {
        let trimmed = name.trim().trim_end_matches('.');
        if trimmed.is_empty()
            || trimmed.len() > 253
            || !trimmed.is_ascii()
            || trimmed.contains('\0')
            || !trimmed
                .split('.')
                .all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        {
            return Err(DnsError::Transient("invalid DNS name".into()));
        }
        Ok(trimmed.to_owned())
    }

    /// The mail servers of `name`, each as `10 mail.example.org`.
    pub fn lookup_mx(
        name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        let clean = Self::validate_dns_name(name)?;
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        Self::os_lookup(&clean, DNS_TYPE_MX, cancelled)
    }

    /// Text (16) or mail server (15) records, the latter in their text form.
    #[cfg(windows)]
    fn os_lookup(
        name: &str,
        qtype: u16,
        _cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        const DNS_TYPE_TEXT: u16 = 16;
        const DNS_QUERY_STANDARD: u32 = 0;
        const DNS_FREE_RECORD_LIST: i32 = 1;
        const DNSREC_SECTION_MASK: u32 = 0x3;
        const DNSREC_ANSWER: u32 = 1;
        const ERROR_SUCCESS: u32 = 0;
        const DNS_ERROR_RCODE_NAME_ERROR: u32 = 9003;
        const DNS_INFO_NO_RECORDS: u32 = 9501;

        #[repr(C)]
        struct DnsTxtDataW {
            string_count: u32,
            string_array: [*mut u16; 1],
        }
        #[repr(C)]
        struct DnsMxDataW {
            exchange: *mut u16,
            preference: u16,
            pad: u16,
        }
        #[repr(C)]
        struct DnsRecordW {
            next: *mut DnsRecordW,
            name: *mut u16,
            record_type: u16,
            data_length: u16,
            flags: u32,
            ttl: u32,
            reserved: u32,
            data: DnsTxtDataW,
        }
        #[link(name = "dnsapi")]
        unsafe extern "system" {
            fn DnsQuery_W(
                pszname: *const u16,
                wtype: u16,
                options: u32,
                pextra: *mut std::ffi::c_void,
                ppqueryresults: *mut *mut DnsRecordW,
                preserved: *mut *mut std::ffi::c_void,
            ) -> u32;
            fn DnsFree(pdata: *const std::ffi::c_void, freetype: i32);
        }
        struct RecordGuard(*mut DnsRecordW);
        impl Drop for RecordGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { DnsFree(self.0.cast(), DNS_FREE_RECORD_LIST) };
                }
            }
        }

        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut head: *mut DnsRecordW = std::ptr::null_mut();
        let status = unsafe {
            DnsQuery_W(
                wide.as_ptr(),
                qtype,
                DNS_QUERY_STANDARD,
                std::ptr::null_mut(),
                &mut head,
                std::ptr::null_mut(),
            )
        };
        let _guard = RecordGuard(head);
        match status {
            ERROR_SUCCESS => {}
            DNS_ERROR_RCODE_NAME_ERROR => return Err(DnsError::NxDomain),
            DNS_INFO_NO_RECORDS => return Err(DnsError::NoRecords),
            other => return Err(DnsError::Transient(format!("DnsQuery_W error {other}"))),
        }

        let mut records = Vec::new();
        let mut cur = head;
        while !cur.is_null() {
            // Read fields via raw pointers only — never create `&DnsRecordW`, whose
            // provenance would not cover trailing elements of the flexible `string_array`.
            let record_type = unsafe { std::ptr::addr_of!((*cur).record_type).read() };
            let flags = unsafe { std::ptr::addr_of!((*cur).flags).read() };
            let ttl = unsafe { std::ptr::addr_of!((*cur).ttl).read() };
            let next = unsafe { std::ptr::addr_of!((*cur).next).read() };
            let section = flags & DNSREC_SECTION_MASK;
            let answers = record_type == qtype && (section == DNSREC_ANSWER || section == 0);
            if answers && record_type == DNS_TYPE_MX {
                // A record of this type carries `DnsMxDataW` where text records
                // carry `DnsTxtDataW`.
                let mx = unsafe { std::ptr::addr_of!((*cur).data) }.cast::<DnsMxDataW>();
                let host = unsafe { std::ptr::addr_of!((*mx).exchange).read() };
                let preference = unsafe { std::ptr::addr_of!((*mx).preference).read() };
                if !host.is_null() {
                    let mut len = 0usize;
                    let host = unsafe {
                        while len < 256 && *host.add(len) != 0 {
                            len += 1;
                        }
                        String::from_utf16_lossy(std::slice::from_raw_parts(host, len))
                    };
                    records.push(TxtRecord { value: format!("{preference} {host}"), ttl });
                }
            } else if answers && record_type == DNS_TYPE_TEXT {
                let count =
                    (unsafe { std::ptr::addr_of!((*cur).data.string_count).read() } as usize)
                        .min(256);
                let arr_ptr =
                    unsafe { std::ptr::addr_of!((*cur).data.string_array) }.cast::<*mut u16>();
                let mut joined = String::new();
                for i in 0..count {
                    let s_ptr = unsafe { *arr_ptr.add(i) };
                    if s_ptr.is_null() {
                        continue;
                    }
                    let mut len = 0usize;
                    unsafe {
                        while len < 8192 && *s_ptr.add(len) != 0 {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(s_ptr, len);
                        joined.push_str(&String::from_utf16_lossy(slice));
                    }
                }
                records.push(TxtRecord { value: joined, ttl });
            }
            cur = next;
        }
        if records.is_empty() {
            Err(DnsError::NoRecords)
        } else {
            Ok(records)
        }
    }

    #[cfg(target_os = "macos")]
    fn os_lookup(
        name: &str,
        qtype: u16,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        use std::ffi::CString;
        use std::os::raw::{c_char, c_int, c_void};

        // Use macOS's native `<dns_sd.h>` (`libSystem`) `DNSServiceQueryRecord`:
        // - Opaque handle allocated & freed by `libSystem` (zero manual struct layout guesses).
        // - Routes through macOS `mDNSResponder` (honours encrypted DNS profiles & VPN split-DNS).
        // - Passes `kDNSServiceFlagsReturnIntermediates | kDNSServiceFlagsTimeout` so negative
        //   answers (NXDOMAIN / NODATA) are delivered immediately instead of timing out after 5 s.
        // - Fully thread-safe across all 4 BIMI worker threads, zero `h_errno` usage, and
        //   cancellable every 50ms via `poll` on `DNSServiceRefSockFD`.
        const K_DNS_SERVICE_CLASS_IN: u16 = 1;

        type QueryReplyFn = unsafe extern "C" fn(
            sd_ref: *mut c_void,
            flags: u32,
            interface_index: u32,
            error_code: i32,
            fullname: *const c_char,
            rrtype: u16,
            rrclass: u16,
            rdlen: u16,
            rdata: *const c_void,
            ttl: u32,
            context: *mut c_void,
        );

        unsafe extern "C" {
            fn DNSServiceQueryRecord(
                sd_ref: *mut *mut c_void,
                flags: u32,
                interface_index: u32,
                fullname: *const c_char,
                rrtype: u16,
                rrclass: u16,
                callback: Option<QueryReplyFn>,
                context: *mut c_void,
            ) -> i32;
            fn DNSServiceRefSockFD(sd_ref: *mut c_void) -> c_int;
            fn DNSServiceProcessResult(sd_ref: *mut c_void) -> i32;
            fn DNSServiceRefDeallocate(sd_ref: *mut c_void);
        }

        struct StateBoxGuard(*mut DnsSdQueryState);
        impl Drop for StateBoxGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        drop(Box::from_raw(self.0));
                    }
                }
            }
        }

        struct SdRefGuard(*mut c_void);
        impl Drop for SdRefGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { DNSServiceRefDeallocate(self.0) };
                }
            }
        }

        let c_name =
            CString::new(name).map_err(|_| DnsError::Transient("invalid DNS name".into()))?;
        let state_ptr: *mut DnsSdQueryState = Box::into_raw(Box::new(DnsSdQueryState {
            mx: qtype == DNS_TYPE_MX,
            ..Default::default()
        }));
        // Declared before `sd_guard` so `sd_guard` ALWAYS runs `DNSServiceRefDeallocate`
        // before `StateBoxGuard` reclaims and frees `state_ptr`, even on early return.
        let mut state_guard = StateBoxGuard(state_ptr);
        let mut sd_ref: *mut c_void = std::ptr::null_mut();
        let err = unsafe {
            DNSServiceQueryRecord(
                &mut sd_ref,
                MACOS_DNS_SD_QUERY_FLAGS,
                0,
                c_name.as_ptr(),
                qtype,
                K_DNS_SERVICE_CLASS_IN,
                Some(dns_sd_reply_cb),
                state_ptr.cast::<c_void>(),
            )
        };
        if err != 0 || sd_ref.is_null() {
            return Err(DnsError::Transient(format!(
                "DNSServiceQueryRecord failed ({err})"
            )));
        }
        let sd_guard = SdRefGuard(sd_ref);
        let fd = unsafe { DNSServiceRefSockFD(sd_ref) };
        if fd < 0 {
            return Err(DnsError::Transient("DNSServiceRefSockFD invalid".into()));
        }

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !unsafe { (*state_ptr).done } {
            if cancelled() {
                return Err(DnsError::Cancelled);
            }
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return Err(DnsError::Transient("DNSServiceQueryRecord timed out".into()));
            };
            let wait_ms = rem.as_millis().min(50) as c_int;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ret = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(DnsError::Transient(format!("dns_sd poll failed: {err}")));
            }
            if ret > 0 {
                if (pfd.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0 {
                    let proc_err = unsafe { DNSServiceProcessResult(sd_ref) };
                    if proc_err != 0 {
                        return Err(DnsError::Transient(format!(
                            "DNSServiceProcessResult failed ({proc_err})"
                        )));
                    }
                }
            }
        }

        // Deallocate `sd_ref` before reclaiming `state_ptr` so no callback can alias it.
        drop(sd_guard);
        let owned_ptr = std::mem::replace(&mut state_guard.0, std::ptr::null_mut());
        let state = unsafe { *Box::from_raw(owned_ptr) };
        dns_sd_finalize(state)
    }

    #[cfg(target_os = "linux")]
    fn os_lookup(
        name: &str,
        qtype: u16,
        _cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        use std::os::raw::{c_int, c_void};

        type ResNinitFn = unsafe extern "C" fn(*mut c_void) -> c_int;
        type ResNsendFn =
            unsafe extern "C" fn(*mut c_void, *const u8, c_int, *mut u8, c_int) -> c_int;
        type ResNcloseFn = unsafe extern "C" fn(*mut c_void);

        struct LinuxResolvSyms {
            ninit: ResNinitFn,
            nsend: ResNsendFn,
            nclose: ResNcloseFn,
        }

        // Resolve via `dlsym` once per process so the binary links and runs cleanly on
        // BOTH glibc < 2.34 (symbols in `libresolv.so.2` under `__res_*`) and glibc >= 2.34
        // (default `res_nsend` in `libc.so.6` where `__res_nsend` is compat-versioned).
        // Prefer `__res_ndestroy` then `res_ndestroy`, falling back to `__res_nclose` /
        // `res_nclose` (which closes sockets and releases refcounted `resolv_conf` state).
        static SYMS: OnceLock<Option<LinuxResolvSyms>> = OnceLock::new();
        let syms = SYMS
            .get_or_init(|| unsafe {
                let find = |h: *mut c_void, names: &[&[u8]]| -> *mut c_void {
                    for &sym in names {
                        let p = libc::dlsym(h, sym.as_ptr().cast());
                        if !p.is_null() {
                            return p;
                        }
                    }
                    std::ptr::null_mut()
                };
                let find_named = |h: *mut c_void,
                                  names: &[(&[u8], &'static str)]|
                 -> (*mut c_void, &'static str) {
                    for &(sym, label) in names {
                        let p = libc::dlsym(h, sym.as_ptr().cast());
                        if !p.is_null() {
                            return (p, label);
                        }
                    }
                    (std::ptr::null_mut(), "")
                };
                let mut ninit = find(libc::RTLD_DEFAULT, &[b"__res_ninit\0", b"res_ninit\0"]);
                let mut nsend = find(libc::RTLD_DEFAULT, &[b"res_nsend\0", b"__res_nsend\0"]);
                let (mut nclose, mut nclose_name) =
                    find_named(libc::RTLD_DEFAULT, LINUX_RESOLV_CLEANUP_SYMS);
                if ninit.is_null() || nsend.is_null() || nclose.is_null() {
                    let lib = libc::dlopen(
                        b"libresolv.so.2\0".as_ptr().cast(),
                        libc::RTLD_LAZY | libc::RTLD_GLOBAL,
                    );
                    if !lib.is_null() {
                        if ninit.is_null() {
                            ninit = find(lib, &[b"__res_ninit\0", b"res_ninit\0"]);
                        }
                        if nsend.is_null() {
                            nsend = find(lib, &[b"res_nsend\0", b"__res_nsend\0"]);
                        }
                        if nclose.is_null() {
                            (nclose, nclose_name) = find_named(lib, LINUX_RESOLV_CLEANUP_SYMS);
                        }
                    }
                }
                if ninit.is_null() || nsend.is_null() || nclose.is_null() {
                    return None;
                }
                trace_log(
                    "linux-resolv",
                    &format!("selected cleanup symbol={nclose_name}"),
                );
                Some(LinuxResolvSyms {
                    ninit: std::mem::transmute::<*mut c_void, ResNinitFn>(ninit),
                    nsend: std::mem::transmute::<*mut c_void, ResNsendFn>(nsend),
                    nclose: std::mem::transmute::<*mut c_void, ResNcloseFn>(nclose),
                })
            })
            .as_ref()
            .ok_or_else(|| {
                DnsError::Transient("libresolv reentrant symbols unavailable".into())
            })?;

        struct ResStateGuard {
            buf: Box<[u64; 128]>,
            nclose: ResNcloseFn,
        }
        impl Drop for ResStateGuard {
            fn drop(&mut self) {
                unsafe { (self.nclose)(self.buf.as_mut_ptr().cast::<c_void>()) };
            }
        }

        let query = encode_dns_query(name, qtype).map_err(DnsError::Transient)?;
        let mut state_buf = Box::new([0u64; 128]);
        if unsafe { (syms.ninit)(state_buf.as_mut_ptr().cast::<c_void>()) } != 0 {
            return Err(DnsError::Transient("res_ninit failed".into()));
        }
        let mut guard = ResStateGuard {
            buf: state_buf,
            nclose: syms.nclose,
        };
        let mut buf = vec![0u8; 4096];
        let n = unsafe {
            (syms.nsend)(
                guard.buf.as_mut_ptr().cast::<c_void>(),
                query.as_ptr(),
                query.len() as c_int,
                buf.as_mut_ptr(),
                buf.len() as c_int,
            )
        };
        if n < 12 {
            return Err(DnsError::Transient(format!("res_nsend failed (n={n})")));
        }
        let len = n as usize;
        if len > buf.len() || (buf[2] & 0x02) != 0 {
            return Err(DnsError::Transient("truncated DNS response".into()));
        }
        if qtype == DNS_TYPE_MX {
            decode_dns_mx_response(&buf[..len])
        } else {
            decode_dns_txt_response(&buf[..len])
        }
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    fn os_lookup(
        _name: &str,
        _qtype: u16,
        _cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        Err(DnsError::Transient(
            "system DNS lookup is not supported on this OS".into(),
        ))
    }
}

impl DnsResolver for SystemDnsResolver {
    fn lookup_txt(
        &self,
        name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        let clean = Self::validate_dns_name(name)?;
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        Self::os_lookup(&clean, 16, cancelled)
    }

    fn lookup_ips(
        &self,
        name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<IpAddr>, DnsError> {
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        let clean = Self::validate_dns_name(name)?;
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        let addrs = (clean.as_str(), 0u16)
            .to_socket_addrs()
            .map_err(|e| DnsError::Transient(format!("system DNS lookup failed: {e}")))?;
        let mut ips = Vec::new();
        for addr in addrs {
            if !ips.contains(&addr.ip()) {
                ips.push(addr.ip());
            }
        }
        if ips.is_empty() {
            Err(DnsError::NoRecords)
        } else {
            Ok(ips)
        }
    }
}

/// Live-configured resolver: uses `SystemDnsResolver` by default and switches to
/// `DohDnsResolver` (Cloudflare first, Google fallback) ONLY when the opt-in
/// `bimi_use_doh` setting is enabled.
pub struct ConfiguredDnsResolver {
    store: Arc<Store>,
    system: Arc<dyn DnsResolver>,
    doh: OnceLock<Arc<dyn DnsResolver>>,
}

impl ConfiguredDnsResolver {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            system: Arc::new(SystemDnsResolver),
            doh: OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub fn with_resolvers(
        store: Arc<Store>,
        system: Arc<dyn DnsResolver>,
        doh: Arc<dyn DnsResolver>,
    ) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(doh);
        Self {
            store,
            system,
            doh: cell,
        }
    }
}

impl DnsResolver for ConfiguredDnsResolver {
    fn lookup_txt(
        &self,
        name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        if self.store.bimi_use_doh().unwrap_or(false) {
            self.doh
                .get_or_init(|| Arc::new(DohDnsResolver::new()))
                .lookup_txt(name, cancelled)
        } else {
            self.system.lookup_txt(name, cancelled)
        }
    }

    fn lookup_ips(
        &self,
        name: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<IpAddr>, DnsError> {
        if cancelled() {
            return Err(DnsError::Cancelled);
        }
        if self.store.bimi_use_doh().unwrap_or(false) {
            self.doh
                .get_or_init(|| Arc::new(DohDnsResolver::new()))
                .lookup_ips(name, cancelled)
        } else {
            self.system.lookup_ips(name, cancelled)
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

/// The mail server record in `start..end`. Its name may point elsewhere in the
/// packet, but what is written here must fill the record exactly.
fn read_dns_mx(pkt: &[u8], start: usize, end: usize) -> Option<String> {
    let record = pkt.get(..end)?;
    let rank = record.get(start..)?.get(..2)?;
    let rank = u16::from_be_bytes([rank[0], rank[1]]);
    let mut labels: Vec<String> = Vec::new();
    let mut at = start.checked_add(2)?;
    // Up to the first pointer the name is in the record, then in the packet.
    let mut readable = record;
    let mut jumped = false;
    // A pointer that leads back to itself ends here.
    for _ in 0..128 {
        let length = *readable.get(at)? as usize;
        let after = at.checked_add(1)?;
        if length == 0 {
            if !jumped && after != end {
                return None;
            }
            return (!labels.is_empty()).then(|| format!("{rank} {}", labels.join(".")));
        }
        if length & 0xC0 == 0xC0 {
            let low = *readable.get(after)? as usize;
            if !jumped && after.checked_add(1)? != end {
                return None;
            }
            at = (length & 0x3F) << 8 | low;
            readable = pkt;
            jumped = true;
            continue;
        }
        if length & 0xC0 != 0 {
            return None;
        }
        let next = after.checked_add(length)?;
        let label = readable.get(after..next)?;
        labels.push(std::str::from_utf8(label).ok()?.to_owned());
        at = next;
    }
    None
}

pub fn decode_dns_txt_response(pkt: &[u8]) -> std::result::Result<Vec<TxtRecord>, DnsError> {
    decode_dns_records(pkt, 16)
}
/// The mail servers in an answer, each as `10 mail.example.org`.
#[cfg(any(target_os = "linux", test))]
fn decode_dns_mx_response(pkt: &[u8]) -> std::result::Result<Vec<TxtRecord>, DnsError> {
    decode_dns_records(pkt, DNS_TYPE_MX)
}
fn decode_dns_records(pkt: &[u8], wanted: u16) -> std::result::Result<Vec<TxtRecord>, DnsError> {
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
        if rtype != wanted || rclass != 1 {
            continue;
        }
        if rtype == DNS_TYPE_MX {
            if let Some(value) = read_dns_mx(pkt, off - rdlength, off) {
                records.push(TxtRecord { value, ttl });
            }
        } else {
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

// Thread-local cancellation hook so synchronous `ureq::Resolver::resolve`
// callbacks immediately honour in-flight cancellation (e.g. when Ask turns ON).
thread_local! {
    static ACTIVE_CANCEL_FN: Cell<Option<*const dyn Fn() -> bool>> = const { Cell::new(None) };
}

fn current_cancelled() -> bool {
    ACTIVE_CANCEL_FN.with(|slot| match slot.get() {
        Some(ptr) => unsafe { (&*ptr)() },
        None => false,
    })
}

fn with_cancel_scope<R>(cancelled: &dyn Fn() -> bool, work: impl FnOnce() -> R) -> R {
    struct Reset(Option<*const dyn Fn() -> bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE_CANCEL_FN.with(|slot| slot.set(self.0));
        }
    }
    // Erase lifetime strictly within this stack frame; `Reset` restores prior state on exit/unwind.
    let raw: *const dyn Fn() -> bool = unsafe { std::mem::transmute(cancelled) };
    let prev = ACTIVE_CANCEL_FN.with(|slot| slot.replace(Some(raw)));
    let _reset = Reset(prev);
    work()
}

/// Resolves logo, certificate, and CRL hostnames via the active `DnsResolver`
/// (system DNS by default, or opt-in DoH) and enforces the full `PublicOnly`
/// public-address filter on every resolved address of target hosts while
/// allowing a configured OS/user proxy host to resolve through the OS resolver.
struct PublicDnsResolver {
    dns: Arc<dyn DnsResolver>,
}

impl std::fmt::Debug for PublicDnsResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PublicDnsResolver")
    }
}

fn filter_public_ips(ips: &[IpAddr]) -> std::result::Result<Vec<IpAddr>, &'static str> {
    if ips.is_empty() {
        return Err("no addresses resolved");
    }
    // Reject the entire host if ANY resolved address is non-public (full `pictures::PublicOnly` rules).
    if ips.iter().any(|ip| !is_public_routable_ip(*ip)) {
        return Err("host resolved to non-public address");
    }
    Ok(ips.to_vec())
}

impl Resolver for PublicDnsResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        if current_cancelled() {
            return Err(ureq::Error::HostNotFound);
        }
        // When connecting to the user/OS-configured HTTP(S) proxy itself, resolve
        // via the OS resolver so local or LAN corporate proxies remain reachable.
        if config.proxy().is_some_and(|p| p.uri() == uri) {
            return crate::provider::net::SystemResolver::default().resolve(uri, config, timeout);
        }
        let host = uri.host().ok_or(ureq::Error::HostNotFound)?;
        let default_port = if uri.scheme_str() == Some("http") { 80 } else { 443 };
        let port = uri.port_u16().unwrap_or(default_port);
        let ips = if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
            vec![ip]
        } else {
            self.dns
                .lookup_ips(host, &current_cancelled)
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

/// Parses Windows `ProxyServer` registry value (`host:port` or
/// `http=host:port;https=host:port;...`) into a proxy URI suitable for `ureq::Proxy`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn parse_windows_proxy_server(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chosen = if trimmed.contains('=') {
        let mut https_val = None;
        let mut http_val = None;
        for part in trimmed.split(';') {
            if let Some((k, v)) = part.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                if val.is_empty() {
                    continue;
                }
                if key == "https" && https_val.is_none() {
                    https_val = Some(val);
                } else if key == "http" && http_val.is_none() {
                    http_val = Some(val);
                }
            }
        }
        https_val.or(http_val)?
    } else {
        trimmed
    };
    if chosen.contains("://") {
        Some(chosen.to_owned())
    } else {
        Some(format!("http://{chosen}"))
    }
}

#[cfg(windows)]
fn read_windows_system_proxy() -> Option<ureq::Proxy> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_DWORD, REG_SZ,
    };
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if rc != 0 || hkey.is_null() {
        return None;
    }
    struct KeyGuard(HKEY);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }
    let _guard = KeyGuard(hkey);

    let enable_name: Vec<u16> = "ProxyEnable".encode_utf16().chain(std::iter::once(0)).collect();
    let mut val_type: u32 = 0;
    let mut enabled: u32 = 0;
    let mut data_len: u32 = std::mem::size_of::<u32>() as u32;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            enable_name.as_ptr(),
            std::ptr::null_mut(),
            &mut val_type,
            (&mut enabled as *mut u32).cast::<u8>(),
            &mut data_len,
        )
    };
    if rc != 0 || val_type != REG_DWORD || enabled == 0 {
        return None;
    }

    let server_name: Vec<u16> = "ProxyServer".encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 512];
    let mut byte_len: u32 = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            server_name.as_ptr(),
            std::ptr::null_mut(),
            &mut val_type,
            buf.as_mut_ptr().cast::<u8>(),
            &mut byte_len,
        )
    };
    if rc != 0 || val_type != REG_SZ || byte_len < 2 {
        return None;
    }
    let u16_len = (byte_len as usize / 2).min(buf.len());
    let end = buf[..u16_len]
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(u16_len);
    let raw = String::from_utf16_lossy(&buf[..end]);
    let uri = parse_windows_proxy_server(&raw)?;
    ureq::Proxy::new(&uri).ok()
}

/// Resolves user/OS proxy configuration (environment variables on all platforms,
/// plus Windows Internet Settings registry when no env proxy is set).
fn resolve_system_proxy() -> Option<ureq::Proxy> {
    if let Some(proxy) = ureq::Proxy::try_from_env() {
        return Some(proxy);
    }
    #[cfg(windows)]
    {
        read_windows_system_proxy()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// SSRF-safe, cookie-free, identifying-header-free fetcher that honours OS/user
/// proxy configuration and enforces `PublicOnly` public-address filtering on
/// every target host (both direct and proxied — when a proxy is configured,
/// target hostnames are resolved through `dns.lookup_ips` and filtered with
/// `filter_public_ips` BEFORE sending any request to the proxy).
///
/// Known proxy limitation (DNS re-resolution TOCTOU): over an HTTP `CONNECT`
/// proxy the proxy itself resolves the target hostname again when opening the
/// upstream tunnel, so pre-resolution cannot prevent a malicious authoritative
/// DNS server from returning a public IP on the client's lookup and a private IP
/// on the proxy's second lookup. Direct connections are immune because
/// `PublicDnsResolver` binds the verified socket addresses directly into `ureq`.
///
/// Cancellation is checked immediately before DNS pre-resolution and before
/// `call()`; an already-active socket read runs until completion or timeout (6s).
pub struct PublicHttpFetcher {
    agent: ureq::Agent,
    dns: Arc<dyn DnsResolver>,
    has_proxy: bool,
}

impl PublicHttpFetcher {
    pub fn new(dns: Arc<dyn DnsResolver>) -> Self {
        Self::with_proxy(dns, resolve_system_proxy())
    }

    fn with_proxy(dns: Arc<dyn DnsResolver>, proxy: Option<ureq::Proxy>) -> Self {
        let has_proxy = proxy.is_some();
        let config = ureq::Agent::config_builder()
            .proxy(proxy)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(6)))
            .build();
        let agent = ureq::Agent::with_parts(
            config,
            DefaultConnector::default(),
            PublicDnsResolver { dns: dns.clone() },
        );
        Self {
            agent,
            dns,
            has_proxy,
        }
    }

    #[cfg(test)]
    pub fn with_proxy_and_dns(dns: Arc<dyn DnsResolver>, proxy: Option<ureq::Proxy>) -> Self {
        Self::with_proxy(dns, proxy)
    }

    fn fetch_inner(
        &self,
        url: &str,
        max_bytes: usize,
        allow_http: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<u8>, FetchError> {
        if cancelled() {
            return Err(FetchError::Transient("cancelled".into()));
        }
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
        // Reject private/non-public IP literals and local hostnames upfront so even
        // a proxied request cannot be abused to reach loopback or internal addresses.
        let Some(host) = parsed.host_str() else {
            return Err(FetchError::Permanent("missing host".into()));
        };
        let host_clean = host.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
        if let Ok(ip) = host_clean.parse::<IpAddr>() {
            if !is_public_routable_ip(ip) {
                return Err(FetchError::Permanent("disallowed non-public IP host".into()));
            }
        } else {
            if host_clean == "localhost"
                || host_clean.ends_with(".localhost")
                || host_clean.ends_with(".local")
                || host_clean.ends_with(".internal")
            {
                return Err(FetchError::Permanent("disallowed local host".into()));
            }
            // When an HTTP(S) proxy is configured, ureq sends the target hostname
            // directly to the proxy (CONNECT) without invoking PublicDnsResolver
            // for the target host. Pre-resolve and enforce PublicOnly here so a
            // configured proxy can never be abused for blind SSRF.
            if self.has_proxy {
                if cancelled() {
                    return Err(FetchError::Transient("cancelled".into()));
                }
                let ips = match self.dns.lookup_ips(&host_clean, cancelled) {
                    Ok(ips) => ips,
                    Err(DnsError::Cancelled) => {
                        return Err(FetchError::Transient("cancelled".into()));
                    }
                    Err(DnsError::NxDomain | DnsError::NoRecords) => {
                        return Err(FetchError::Permanent("target host not found".into()));
                    }
                    Err(DnsError::Transient(e)) => {
                        return Err(FetchError::Transient(format!("target DNS failed: {e}")));
                    }
                };
                if let Err(reason) = filter_public_ips(&ips) {
                    return Err(FetchError::Permanent(reason.into()));
                }
            }
        }
        if cancelled() {
            return Err(FetchError::Transient("cancelled".into()));
        }
        let mut resp = match with_cancel_scope(cancelled, || self.agent.get(parsed.as_str()).call()) {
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
    fn get_https(
        &self,
        url: &str,
        max_bytes: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<u8>, FetchError> {
        self.fetch_inner(url, max_bytes, false, cancelled)
    }

    fn get_crl(
        &self,
        url: &str,
        max_bytes: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<u8>, FetchError> {
        self.fetch_inner(url, max_bytes, true, cancelled)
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
    #[cfg_attr(not(test), allow(dead_code))]
    pub logo_matches: bool,
    pub show_checkmark: bool,
    pub not_after: i64,
    pub crl_urls: Vec<String>,
}

/// Metadata from a `DKIM-Signature` header whose `h=` list covers `bimi-selector`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DkimSignatureCoverage {
    pub domain: String,
    pub selector: Option<String>,
    pub b_prefix: Option<String>,
}

#[derive(Clone, Debug)]
pub struct EligibilityInput<'a> {
    pub policy: &'a PolicyInput,
    pub bimi_selector: Option<&'a str>,
    pub bimi_selector_dkim_domains: &'a [String],
    pub bimi_selector_dkim_signatures: &'a [DkimSignatureCoverage],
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

#[derive(Clone, Debug)]
struct DkimAuthResult {
    passed: bool,
    domain: Option<String>,
    selector: Option<String>,
    b_prefix: Option<String>,
}

struct TrustedAuthEvidence {
    dmarc_header_from: String,
    dkim_results: Vec<DkimAuthResult>,
}

fn b_prefix_matches(sig_b: &str, auth_b: &str) -> bool {
    let a: String = sig_b.chars().filter(|c| !c.is_whitespace()).collect();
    let b: String = auth_b
        .trim_matches('"')
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let min_len = a.len().min(b.len());
    min_len >= 6 && a.as_bytes()[..min_len] == b.as_bytes()[..min_len]
}

fn dkim_signature_passed(
    sig_domain: &str,
    sig_selector: Option<&str>,
    sig_b_prefix: Option<&str>,
    results: &[DkimAuthResult],
) -> bool {
    let matching_domain: Vec<&DkimAuthResult> = results
        .iter()
        .filter(|r| r.domain.as_deref() == Some(sig_domain))
        .collect();
    if matching_domain.is_empty() {
        return false;
    }
    // Preferred binding: when both the DKIM-Signature `b=` prefix and at least one
    // `Authentication-Results` `header.b=` for this `d=` are present, bind directly
    // via `header.b` (and `header.s` if present) so a failing signature can never
    // piggyback on another passing signature for the same `d=`.
    if let Some(sb) = sig_b_prefix.filter(|s| s.len() >= 6) {
        let has_auth_b = matching_domain.iter().any(|r| {
            r.b_prefix
                .as_deref()
                .is_some_and(|ab| ab.trim_matches('"').len() >= 6)
        });
        if has_auth_b {
            let mut matched_pass = false;
            let mut matched_fail = false;
            for r in &matching_domain {
                let Some(ab) = r.b_prefix.as_deref() else {
                    continue;
                };
                if !b_prefix_matches(sb, ab) {
                    continue;
                }
                if let (Some(ss), Some(rs)) = (sig_selector, r.selector.as_deref()) {
                    if !ss.eq_ignore_ascii_case(rs) {
                        continue;
                    }
                }
                if r.passed {
                    matched_pass = true;
                } else {
                    matched_fail = true;
                }
            }
            return matched_pass && !matched_fail;
        }
    }
    // Fallback when `header.b=` is absent: require that at least one signature for
    // `d=` passed AND every DKIM result for `d=` (and any domainless DKIM failure)
    // passed, so a failing signature for `d=` can never authorize a custom selector.
    let any_pass = matching_domain.iter().any(|r| r.passed);
    let any_fail_for_domain = matching_domain.iter().any(|r| !r.passed);
    let any_domainless_fail = results.iter().any(|r| !r.passed && r.domain.is_none());
    any_pass && !any_fail_for_domain && !any_domainless_fail
}

/// Extracts exact, unambiguous DMARC `header.from` and all DKIM results from
/// the receiving provider's trusted, strictly above-boundary `Authentication-Results`
/// headers.
///
/// Rejects:
/// - missing above-boundary trusted `Authentication-Results` headers (including Gmail)
/// - any non-pass DMARC result (`fail`, `none`, `bestguesspass`, `temperror`, `permerror`)
/// - missing, duplicate, or conflicting `header.from=` values
fn extract_trusted_auth_evidence(policy: &PolicyInput) -> Option<TrustedAuthEvidence> {
    let trusted_host =
        (!policy.trusted_auth_host.is_empty()).then_some(policy.trusted_auth_host.as_str());
    let trusted = trusted_auth_headers(&policy.auth_headers, policy.provider, trusted_host);
    if trusted.is_empty() {
        return None;
    }
    let mut dmarc_domain: Option<String> = None;
    let mut dkim_results: Vec<DkimAuthResult> = Vec::new();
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
                "dkim" => {
                    let mut header_d: Option<String> = None;
                    let mut header_i_dom: Option<String> = None;
                    let mut header_s: Option<String> = None;
                    let mut header_b: Option<String> = None;
                    for tok in tokens {
                        if let Some((pk, pv)) = tok.split_once('=') {
                            let pk_low = pk.trim().to_ascii_lowercase();
                            let pv_clean = pv.trim().trim_matches('"');
                            if pk_low == "header.d" && header_d.is_none() {
                                header_d = normalize_domain(pv_clean);
                            } else if pk_low == "header.i" && header_i_dom.is_none() {
                                if let Some((_, dom_part)) = pv_clean.rsplit_once('@') {
                                    header_i_dom = normalize_domain(dom_part);
                                }
                            } else if pk_low == "header.s" && header_s.is_none() {
                                let clean = pv_clean.to_ascii_lowercase();
                                if !clean.is_empty() && clean.len() <= 63 {
                                    header_s = Some(clean);
                                }
                            } else if pk_low == "header.b" && header_b.is_none() {
                                let clean: String = pv_clean
                                    .chars()
                                    .filter(|c| !c.is_whitespace())
                                    .take(16)
                                    .collect();
                                if !clean.is_empty() {
                                    header_b = Some(clean);
                                }
                            }
                        }
                    }
                    dkim_results.push(DkimAuthResult {
                        passed: result == "pass",
                        domain: header_d.or(header_i_dom),
                        selector: header_s,
                        b_prefix: header_b,
                    });
                }
                _ => {}
            }
        }
    }
    Some(TrustedAuthEvidence {
        dmarc_header_from: dmarc_domain?,
        dkim_results,
    })
}

/// Evaluates local message-level BIMI eligibility (before DNS lookup).
/// Enforces:
/// - setting ON
/// - not on hold awaiting policy headers ([`is_message_on_hold`])
/// - `pictures::judge_pictures(&bimi_policy, |_, _| false)` (with `ask_before_downloading`
///   and `once` forced false, and strictly above-boundary `Authentication-Results`) returns
///   `Decision::Allow` — reusing the single suspicious/junk/blocked/picture_blocked/
///   ForeignTenant/link-mismatch policy (including the signed brand click-tracking exception)
/// - `verdict.authorship.signed_domain()` is `Some` (rejects `PathOnly`, `ForeignTenant`,
///   `Failed`, `Unknown`, and forged below-boundary headers)
/// - strictly above-boundary trusted `dmarc=pass` with exact `header.from == from_domain`
/// - for subdomains (`from_domain != org_domain`), forces org-level lookup (`default` selector
///   on `org_domain`) so per-recipient subdomains never emit sender-chosen DNS names
/// - for org-domain mail, custom `BIMI-Selector` is honored only when covered by a DKIM
///   signature that itself passed and is aligned with `signed_domain`
pub fn evaluate_eligibility(input: &EligibilityInput<'_>) -> Option<EligibleTarget> {
    if !input.show_sender_logos {
        return None;
    }
    let p = input.policy;
    if is_message_on_hold(p) {
        trace_log("eligibility", "reject: message on hold awaiting policy headers");
        return None;
    }

    // Require Authentication-Results strictly above the first external Received
    // boundary for every provider (including Gmail), force Ask/one-time-grant off
    // so only positive safety/trust rules apply, and delegate all suspicious/junk/
    // picture-block/authorship checks to `pictures::judge_pictures`.
    let mut bimi_policy = p.clone();
    bimi_policy.auth_headers.retain(|h| h.above_boundary);
    bimi_policy.ask_before_downloading = false;
    bimi_policy.once = false;

    let judgement = judge_pictures(&bimi_policy, |_, _| false);
    if judgement.decision != Decision::Allow {
        trace_log(
            "eligibility",
            &format!("reject: judge_pictures={:?}", judgement.decision),
        );
        return None;
    }
    let Some(signed_dom) = judgement.authorship.signed_domain() else {
        trace_log(
            "eligibility",
            &format!("reject: authorship not signed ({:?})", judgement.authorship),
        );
        return None;
    };

    let from_domain = extract_sender_domain(&p.sender)?;
    let org_domain = organizational_domain(&from_domain)?;
    let evidence = extract_trusted_auth_evidence(&bimi_policy)?;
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

    // Per-recipient subdomain beacon protection: when `from_domain != org_domain`,
    // never look up subdomain DNS names or sender-chosen selectors — look up ONLY
    // `_dmarc.<org_domain>` and `default._bimi.<org_domain>`.
    // Include the lookup mode (`|org` vs `|sub`) in `cache_key` so org-domain mail
    // (evaluated against DMARC `p=`) and subdomain mail (evaluated against DMARC
    // `sp=` falling back to `p=`) NEVER share a disk cache, in-memory cache, or
    // in-flight deduplication slot.
    let (selector, cache_key) = if from_domain != org_domain {
        ("default".to_owned(), format!("{org_domain}|default|sub"))
    } else {
        let sel = match input.bimi_selector.and_then(parse_bimi_selector) {
            Some(sel) if sel != "default" => {
                let dkim_covered_and_passed = if !input.bimi_selector_dkim_signatures.is_empty() {
                    input.bimi_selector_dkim_signatures.iter().any(|sig| {
                        let Some(norm_d) = normalize_domain(&sig.domain) else {
                            return false;
                        };
                        org_identity(&norm_d) == signed_dom
                            && dkim_signature_passed(
                                &norm_d,
                                sig.selector.as_deref(),
                                sig.b_prefix.as_deref(),
                                &evidence.dkim_results,
                            )
                    })
                } else {
                    input.bimi_selector_dkim_domains.iter().any(|d| {
                        let Some(norm_d) = normalize_domain(d) else {
                            return false;
                        };
                        org_identity(&norm_d) == signed_dom
                            && dkim_signature_passed(&norm_d, None, None, &evidence.dkim_results)
                    })
                };
                if dkim_covered_and_passed {
                    sel
                } else {
                    "default".to_owned()
                }
            }
            _ => "default".to_owned(),
        };
        let key = format!("{org_domain}|{sel}|org");
        (sel, key)
    };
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
    let mut use_count = 0usize;
    let mut id_map: HashMap<&str, roxmltree::Node<'_, '_>> = HashMap::new();
    let mut use_nodes: Vec<roxmltree::Node<'_, '_>> = Vec::new();
    for node in doc.descendants() {
        node_count += 1;
        if node_count > MAX_SVG_NODES {
            return Err("SVG exceeds node count limit".into());
        }
        if node.is_element() {
            if let Some(id) = node.attribute("id") {
                if !id.is_empty() && id_map.insert(id, node).is_some() {
                    return Err(format!("duplicate SVG id \"{id}\""));
                }
            }
            let tag = node.tag_name().name().to_ascii_lowercase();
            if tag == "use" {
                use_count += 1;
                if use_count > MAX_SVG_USE_ELEMENTS {
                    return Err(format!(
                        "SVG exceeds <use> element cap ({MAX_SVG_USE_ELEMENTS})"
                    ));
                }
                use_nodes.push(node);
            }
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
    // Reject any nested `<use>` (direct `<use>`-to-`<use>`, lexical nesting, or
    // `<use>` targeting a subtree containing `<use>`) to prevent exponential
    // billion-laughs expansion during `usvg` tree construction.
    for use_node in use_nodes {
        if use_node
            .ancestors()
            .skip(1)
            .any(|a| a.is_element() && a.tag_name().name().eq_ignore_ascii_case("use"))
        {
            return Err("nested <use> element is forbidden".into());
        }
        for attr in use_node.attributes() {
            let name = attr.name().to_ascii_lowercase();
            if name == "href" || name.ends_with(":href") {
                if let Some(target_id) = attr.value().trim().strip_prefix('#') {
                    if let Some(target) = id_map.get(target_id) {
                        if target.descendants().any(|d| {
                            d.is_element() && d.tag_name().name().eq_ignore_ascii_case("use")
                        }) {
                            return Err("nested <use> reference is forbidden".into());
                        }
                    }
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

#[cfg(test)]
thread_local! {
    static PNG_DECODE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub fn png_decode_count() -> usize {
    PNG_DECODE_CALLS.with(|c| c.get())
}

pub fn decode_png_to_slint_image(png_bytes: &[u8]) -> Option<slint::Image> {
    #[cfg(test)]
    PNG_DECODE_CALLS.with(|c| c.set(c.get() + 1));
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

/// Pure-Rust FIPS 180-4 SHA-1 used ONLY to verify RFC 3709 `logotypeHash`
/// self-consistency on `data:` SVGs already embedded inside MVA-signed X.509
/// certificates (live DigiCert/Entrust/GlobalSign VMCs emit SHA-1 here while the
/// certificate itself is signed with SHA-256).
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

struct ParsedLogotype {
    sha256_hashes: Vec<[u8; 32]>,
    sha1_hashes: Vec<[u8; 20]>,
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
        let mut sha1_hashes = Vec::new();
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
                    } else if oid_tlv.tag == 0x06
                        && oid_tlv.value == SHA1_OID_BYTES
                        && hash_oct.value.len() == 20
                    {
                        let mut arr = [0u8; 20];
                        arr.copy_from_slice(hash_oct.value);
                        sha1_hashes.push(arr);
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
                        sha1_hashes,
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
            if cancelled() {
                return CrlCheckOutcome::Unknown;
            }
            let Ok(raw) = http.get_crl(crl_url, MAX_CRL_BYTES, cancelled) else {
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
///   `logotypeHash`, validates embedded SVG against hash and Tiny PS rules.
///   Production BIMI resolution NEVER fetches `l=` (preventing per-recipient read
///   beacons) and passes `expected_svg = None`, rendering only the SVG embedded
///   inside the verified Mark Certificate.
///
/// CMC decision (matching current Gmail behaviour):
/// - VMC (`Registered Mark` / `Government Mark`) -> `show_checkmark = true` when logo matches
///   (and CRL revocation check confirms not revoked in `resolve_domain_controlled`).
/// - CMC (`Prior Use Mark` / `Modified Registered Mark`) -> validated as `MarkKind::Cmc`,
///   authoritative cert SVG rendered, `show_checkmark = false`.
pub fn verify_mark_certificate(
    pem_bytes: &[u8],
    domain: &str,
    expected_svg: Option<&[u8]>,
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

    // Require a verified `logotypeHash` entry: prefer SHA-256 whenever present;
    // fall back to RFC 3709 SHA-1 only when SHA-256 is absent (production DigiCert,
    // Entrust, and GlobalSign VMCs still emit SHA-1 in `logotypeHash` while the
    // embedded `data:` SVG itself is covered by the CA's SHA-256 X.509 signature).
    if logotype.sha256_hashes.is_empty() && logotype.sha1_hashes.is_empty() {
        return Err("certificate logotype extension missing required hash".into());
    }

    sanitize_svg_tiny_ps(&logotype.svg_bytes)
        .map_err(|e| format!("embedded cert SVG failed Tiny PS sanitization: {e}"))?;

    if !logotype.sha256_hashes.is_empty() {
        let raw_hash: [u8; 32] = Sha256::digest(&logotype.raw_payload).into();
        let svg_hash: [u8; 32] = Sha256::digest(&logotype.svg_bytes).into();
        if !logotype
            .sha256_hashes
            .iter()
            .any(|h| *h == raw_hash || *h == svg_hash)
        {
            return Err("embedded cert SVG does not match cert SHA-256 logotypeHash".into());
        }
    } else {
        let raw_hash = sha1_digest(&logotype.raw_payload);
        let svg_hash = sha1_digest(&logotype.svg_bytes);
        if !logotype
            .sha1_hashes
            .iter()
            .any(|h| *h == raw_hash || *h == svg_hash)
        {
            return Err("embedded cert SVG does not match cert SHA-1 logotypeHash".into());
        }
    }

    let logo_matches = match expected_svg {
        Some(url_svg) => {
            let url_sha256: [u8; 32] = Sha256::digest(url_svg).into();
            url_svg == logotype.svg_bytes.as_slice()
                || logotype.sha256_hashes.iter().any(|h| *h == url_sha256)
                || (!logotype.sha1_hashes.is_empty()
                    && logotype
                        .sha1_hashes
                        .iter()
                        .any(|h| *h == sha1_digest(url_svg)))
        }
        None => true,
    };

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

/// The verified-only rule for avatar slots: logo bytes only for a fresh `Ok`
/// result whose mark earned the checkmark (`verified`, a VMC with a clean CRL).
fn verified_logo_png(resolved: &ResolvedBimi, now_secs: i64) -> Option<Vec<u8>> {
    if resolved.status != BimiStatus::Ok || !resolved.verified || resolved.expires_at <= now_secs {
        return None;
    }
    resolved.rgba_png.clone().filter(|png| !png.is_empty())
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
/// Still respects live `store.ask_before_pictures()` changes mid-lookup.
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
        &|| store.ask_before_pictures().unwrap_or(false),
    )
}

/// Full controlled domain BIMI resolution:
/// 1. Checks encrypted HMAC-keyed RocksDB cache keyed by `org_domain|selector`
///    (always `org_domain|default` for subdomains).
/// 2. If `!allow_network` (e.g. "Ask before downloading pictures" is ON) or `cancelled()`,
///    returns `Transient` (no DNS lookup, no HTTPS fetch, no negative cache poisoning).
/// 3. Eliminates per-recipient subdomain beacons: when `from_domain != org_domain`,
///    queries ONLY `_dmarc.<org_domain>` (evaluating `sp=` then `p=` at `pct=100`) and
///    `default._bimi.<org_domain>`.
/// 4. Checks `cancelled()` immediately before every individual DNS or HTTPS request
///    and propagates `cancelled` into the resolver and HTTP fetcher (note: cannot
///    interrupt an already-blocked OS call or active socket read until it returns/times out).
/// 5. Requires non-empty `l=` (respecting BIMI decline-to-participate `l=;`) and `a=`
///    Mark Certificate URL, NEVER fetches `l=` (blocking read beacons), fetches ONLY `a=`,
///    and renders ONLY the SVG embedded inside the verified Mark Certificate.
/// 6. Missing, invalid, expired, or revoked certificates ALWAYS return initials
///    (`BimiStatus::None`), never a logo.
///    - Verified VMC + CRL NotRevoked -> logo + checkmark (`verified = true`).
///    - Verified CMC + CRL NotRevoked -> logo, no checkmark (`verified = false`).
///    - Unknown CRL status (unreachable/missing DP): documented in Settings -> About logos;
///      shows the certified logo WITHOUT a checkmark (`verified = false`) and caps cache
///      expiry at `MIN_CRL_TTL_SECS` (1 hour) so revocation is re-checked soon.
/// 7. Caps `expires_at` at `min(dmarc_ttl_exp, bimi_ttl_exp, cert_not_after, crl_next_update)`.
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
    if !allow_network || !crate::connectivity::POLICY.optional_downloads() || cancelled() {
        return transient_result(now_secs);
    }

    // 1. Check DMARC enforcement at the organizational domain level ONLY.
    //    When `from_domain != org_domain`, we NEVER query `_dmarc.<from_domain>` or
    //    `<sel>._bimi.<from_domain>`, eliminating per-recipient subdomain beacons:
    //    only `_dmarc.<org_domain>` (evaluating `sp=` then `p=` at `pct=100`) and
    //    `default._bimi.<org_domain>` are queried.
    let is_subdomain = target.from_domain != target.org_domain;
    let dmarc_name = format!("_dmarc.{}", target.org_domain);
    let (dmarc_ok, dmarc_ttl) = match dns.lookup_txt(&dmarc_name, cancelled) {
        Ok(recs) => (
            dmarc_enforcing(&recs, is_subdomain),
            recs.iter().map(|r| r.ttl).min(),
        ),
        Err(DnsError::Cancelled) => return transient_result(now_secs),
        Err(DnsError::Transient(_)) => {
            trace_log("dns-transient", &dmarc_name);
            return transient_result(now_secs);
        }
        Err(_) => (false, None),
    };
    if cancelled() {
        return transient_result(now_secs);
    }
    if !dmarc_ok {
        trace_log("dmarc-not-enforcing", &target.cache_key);
        let neg = negative_result(now_secs, dmarc_ttl);
        if !cancelled() {
            save_cached(store, &target.cache_key, &neg);
        }
        return neg;
    }

    // 2. Query BIMI TXT record on `org_domain`:
    //    - Subdomains (`from_domain != org_domain`): ONLY `default._bimi.<org_domain>`.
    //    - Org domain (`from_domain == org_domain`): `<selector>._bimi.<org_domain>`,
    //      falling back to `default._bimi.<org_domain>` if a custom selector was requested.
    let effective_selector = if is_subdomain {
        "default"
    } else {
        target.selector.as_str()
    };
    let primary_bimi = format!("{effective_selector}._bimi.{}", target.org_domain);
    let bimi_txt = match dns.lookup_txt(&primary_bimi, cancelled) {
        Ok(recs) => Ok(recs),
        Err(DnsError::Cancelled) => return transient_result(now_secs),
        Err(DnsError::Transient(e)) => {
            trace_log("bimi-dns-transient", &format!("{primary_bimi}: {e}"));
            return transient_result(now_secs);
        }
        Err(_) if effective_selector != "default" => {
            if cancelled() {
                return transient_result(now_secs);
            }
            let fallback_bimi = format!("default._bimi.{}", target.org_domain);
            match dns.lookup_txt(&fallback_bimi, cancelled) {
                Ok(recs) => Ok(recs),
                Err(DnsError::Cancelled | DnsError::Transient(_)) => {
                    return transient_result(now_secs);
                }
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    };
    if cancelled() {
        return transient_result(now_secs);
    }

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
    // Respect BIMI explicit decline-to-participate (`v=BIMI1; l=;`), and require a
    // Mark Certificate (`a=`) before making ANY HTTPS request. We NEVER fetch `l=`,
    // rendering only the SVG embedded inside the verified Mark Certificate so `l=`
    // cannot be abused as a read beacon.
    if bimi_rec.location.is_none() {
        let neg = negative_result(now_secs, Some(bimi_ttl));
        if !cancelled() {
            save_cached(store, &target.cache_key, &neg);
        }
        return neg;
    }
    let Some(cert_url) = bimi_rec.authority.as_deref() else {
        trace_log("bimi-no-cert", &target.cache_key);
        let neg = negative_result(now_secs, Some(bimi_ttl));
        if !cancelled() {
            save_cached(store, &target.cache_key, &neg);
        }
        return neg;
    };

    if cancelled() {
        return transient_result(now_secs);
    }

    // 3. Fetch ONLY the Mark Certificate (`a=`), verify it cryptographically against
    //    bundled MVA roots, check CRL revocation, and render ONLY the SVG embedded
    //    inside the verified certificate (`l=` is never fetched).
    let pem_bytes = match http.get_https(cert_url, MAX_CERT_BYTES, cancelled) {
        Ok(bytes) => bytes,
        Err(FetchError::Transient(e)) => {
            trace_log("vmc-fetch-transient", &format!("{}: {e}", target.cache_key));
            return transient_result(now_secs);
        }
        Err(FetchError::Permanent(e)) => {
            trace_log("vmc-fetch-perm", &format!("{}: {e}", target.cache_key));
            let neg = negative_result(now_secs, Some(bimi_ttl));
            if !cancelled() {
                save_cached(store, &target.cache_key, &neg);
            }
            return neg;
        }
    };
    if cancelled() {
        return transient_result(now_secs);
    }

    let mark = match verify_mark_certificate(
        &pem_bytes,
        &target.org_domain,
        None,
        now_secs.max(0) as u64,
        trust_anchors,
    ) {
        Ok(mark) => mark,
        Err(e) => {
            trace_log("vmc-invalid", &format!("{}: {e}", target.cache_key));
            let neg = negative_result(now_secs, Some(bimi_ttl));
            if !cancelled() {
                save_cached(store, &target.cache_key, &neg);
            }
            return neg;
        }
    };

    let mut expiry_cap: i64 = (now_secs + clamp_ttl_secs(bimi_ttl)).min(mark.not_after);
    if let Some(dt) = dmarc_ttl {
        expiry_cap = expiry_cap.min(now_secs + clamp_ttl_secs(dt));
    }

    // Check CRL revocation for ALL verified Mark Certificates (both VMC and CMC).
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
    if cancelled() {
        return transient_result(now_secs);
    }

    let (verified, verified_org) = match crl_outcome {
        CrlCheckOutcome::Revoked => {
            // Revoked certificate: show initials instead of any logo.
            trace_log("vmc-revoked", &target.cache_key);
            let neg = negative_result(now_secs, Some(bimi_ttl));
            if !cancelled() {
                save_cached(store, &target.cache_key, &neg);
            }
            return neg;
        }
        CrlCheckOutcome::NotRevoked { next_update } => {
            expiry_cap = expiry_cap.min(next_update);
            if mark.show_checkmark {
                (true, mark.organization)
            } else {
                (false, String::new())
            }
        }
        CrlCheckOutcome::Unknown => {
            // Documented policy for Unknown CRL status (also disclosed in Settings -> About logos):
            // the MVA certificate chain, validity dates, SAN, EKU, markType, and embedded SVG
            // SHA-256 all verified cryptographically, so show the certified logo WITHOUT a
            // checkmark and cap cache TTL at MIN_CRL_TTL_SECS (1 hour) for re-check.
            expiry_cap = expiry_cap.min(now_secs + MIN_CRL_TTL_SECS);
            trace_log("vmc-crl-unknown", &target.cache_key);
            (false, String::new())
        }
    };
    trace_log(
        "vmc-result",
        &format!(
            "{} kind={:?} checkmark={}",
            target.cache_key, mark.kind, verified
        ),
    );

    // Render ONLY the authoritative SVG embedded inside the verified Mark Certificate.
    let Some(svg_to_render) = mark.embedded_svg else {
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
        mark_kind: mark.kind,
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
// Bounded in-memory LRU cache helper (R4 / R2-7)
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

    fn touch(&mut self, key: &K) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.clone());
        }
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            self.touch(key);
            self.map.get(key)
        } else {
            None
        }
    }

    fn insert(&mut self, key: K, val: V) {
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), val);
            self.touch(&key);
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

    fn remove(&mut self, key: &K) -> Option<V> {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.map.remove(key)
    }

    fn remove_where(&mut self, mut pred: impl FnMut(&K, &V) -> bool) -> Vec<K> {
        let keys: Vec<K> = self
            .map
            .iter()
            .filter(|(k, v)| pred(k, v))
            .map(|(k, _)| k.clone())
            .collect();
        for k in &keys {
            self.remove(k);
        }
        keys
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

/// Single shared folder-junk classification used by both the UI eligibility
/// check (`Workspace::bimi_ui_allows_message`) and the BIMI background worker
/// (`Worker::enqueue`, `probe_eligibility`, `deliver_batch`, `verified_logo_for`).
pub fn is_bimi_junk_folder(
    folder_id: &str,
    folder_name: &str,
    folder_role: &str,
    provider: ReceivingProvider,
) -> bool {
    crate::pictures::is_junk_folder(folder_id, folder_role, provider)
        || crate::pictures::is_junk_folder_name(folder_name)
}

#[derive(Clone, Debug)]
pub struct RowProbe {
    pub account: String,
    pub message_id: String,
    pub folder: String,
    pub folder_name: String,
    pub folder_role: String,
    pub provider: ReceivingProvider,
    pub sender_address: String,
    /// True when the user opened this message (`build_detail_bimi_probe`);
    /// unopened list rows set this to `false` so unknown senders never trigger
    /// remote DNS or HTTPS fetches (SEC-04).
    pub network_allowed: bool,
}

/// SHA-256 digest of rendered logo PNG bytes, used by the UI list row to
/// detect changed artwork while skipping identical updates (zero flicker).
pub fn png_digest(png_bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(png_bytes).into()
}

/// Current Unix timestamp in seconds (shared with UI expiry checks).
pub fn now_unix_secs_pub() -> i64 {
    now_unix_secs()
}

#[derive(Clone, Debug)]
pub struct UiLogoUpdate {
    pub account: String,
    pub message_id: String,
    /// Normalized authenticated sender From address this positive update is bound to
    /// (empty for removal updates). UI delivery rejects positive updates whose
    /// `sender_address` is empty or differs from the row/detail address.
    pub sender_address: String,
    /// `Some(png)` installs a verified/certified logo; `None` explicitly clears
    /// any stale logo and checkmark when a message becomes ineligible.
    pub rgba_png: Option<Vec<u8>>,
    pub verified: bool,
    pub verified_org: String,
    /// Effective per-message + per-sender BIMI stamp validated at UI delivery.
    pub message_stamp: u64,
    /// Unix timestamp (seconds) after which this visible badge must be cleared
    /// and revalidated (respecting network privacy settings).
    pub expires_at: i64,
}

#[derive(Clone)]
pub struct CachedUiLogo {
    pub rgba_png: Option<Vec<u8>>,
    /// Precomputed SHA-256 digest of `rgba_png` (computed once in `deliver_batch`),
    /// avoiding per-refresh PNG cloning, decoding, and hashing on the UI thread.
    pub png_digest: [u8; 32],
    pub verified: bool,
    pub verified_org: String,
    /// Normalized (trimmed, lowercase) sender From address this cached entry is bound to.
    pub sender_address: String,
    /// Whether the probe's folder was classified as Junk when this entry was cached.
    /// Part of the cache freshness identity so folder Junk <-> normal role changes
    /// invalidate both positive entries and `i64::MAX` junk-ineligible negatives.
    pub folder_junk: bool,
    pub expires_at: i64,
    pub invalidation_gen: u64,
    pub policy_epoch: u64,
    pub message_stamp: u64,
}

/// Lightweight, zero-PNG-clone metadata view of a fresh positive `CachedUiLogo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedUiLogoMeta {
    pub png_digest: [u8; 32],
    pub verified: bool,
    pub verified_org: String,
    pub expires_at: i64,
}

struct QueueState {
    pending: VecDeque<RowProbe>,
    queued_messages: HashSet<(String, String)>,
    in_flight_domains: HashSet<String>,
    waiting_for_domain: HashMap<String, Vec<(RowProbe, u64, String)>>,
    /// Bounds distinct custom DKIM-signed selectors accepted per `from_domain`.
    custom_selectors: HashMap<String, Vec<String>>,
    #[cfg(test)]
    paused: bool,
    shutdown: bool,
}

enum ProbeEligibility {
    Eligible {
        target: EligibleTarget,
        authenticated_sender: String,
    },
    Ineligible {
        folder_junk: bool,
    },
    /// The stored record's From address or physical folder no longer matches the
    /// queued probe's context; drop the stale probe without caching or displaying art.
    StaleContext,
}

pub struct Worker {
    store: Arc<Store>,
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    message_cache: Arc<Mutex<BoundedMap<(String, String), CachedUiLogo>>>,
    #[cfg_attr(not(test), allow(dead_code))]
    domain_cache: Arc<Mutex<BoundedMap<String, ResolvedBimi>>>,
    /// Bounded set of PNG digests that failed UI decoding so corrupt bytes from
    /// `domain_cache` or stored `bimi_cache` are never repeatedly re-copied or
    /// re-decoded.
    undecodable_digests: Arc<Mutex<BoundedMap<[u8; 32], ()>>>,
    /// Bounded reverse index mapping positive PNG digests to the `bimi_cache`
    /// keys that produced them, so `evict_corrupt` deletes persisted RocksDB
    /// `bimi_cache` entries even after `domain_cache` has evicted them.
    digest_cache_keys: Arc<Mutex<BoundedMap<[u8; 32], Vec<String>>>>,
    /// Per-domain "no verified logo" answers of [`Worker::verified_domain_logo_png`]
    /// (cache key -> re-check time), so avatar lookups do not re-read and decrypt the
    /// stored cache for every visible contact. Cleared when the setting toggles or a
    /// worker stores a new result for that domain.
    domain_logo_misses: Arc<Mutex<BoundedMap<String, i64>>>,
    /// Monotonic generation bumped ONLY on invalidation / toggle / cancellation
    /// (not per delivery), so out-of-order batches within the same generation
    /// are all applied while stale post-invalidation batches are dropped.
    invalidation_gen: Arc<AtomicU64>,
    enabled: Arc<AtomicBool>,
    /// Lock-free shutdown flag so cancellation checks NEVER acquire `queue` mutex.
    shutdown: Arc<AtomicBool>,
    #[cfg(test)]
    processed_probes: Arc<(Mutex<usize>, Condvar)>,
    #[cfg(test)]
    enqueued_probes: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    after_dequeue_hook: Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>,
    #[cfg_attr(not(test), allow(dead_code))]
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Worker {
    pub fn new(
        store: Arc<Store>,
        on_ready: Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
    ) -> Self {
        let dns: Arc<dyn DnsResolver> = Arc::new(ConfiguredDnsResolver::new(store.clone()));
        let http: Arc<dyn HttpFetcher> = Arc::new(PublicHttpFetcher::new(dns.clone()));
        Self::with_backends(store, dns, http, on_ready)
    }

    pub fn with_backends(
        store: Arc<Store>,
        dns: Arc<dyn DnsResolver>,
        http: Arc<dyn HttpFetcher>,
        on_ready: Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
    ) -> Self {
        let anchors = Arc::new(bundled_mva_trust_anchors().to_vec());
        Self::with_backends_and_anchors(store, dns, http, anchors, on_ready)
    }

    pub fn with_backends_and_anchors(
        store: Arc<Store>,
        dns: Arc<dyn DnsResolver>,
        http: Arc<dyn HttpFetcher>,
        trust_anchors: Arc<Vec<TrustAnchor<'static>>>,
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
                #[cfg(test)]
                paused: false,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let message_cache = Arc::new(Mutex::new(BoundedMap::new(MAX_MESSAGE_CACHE)));
        let domain_cache = Arc::new(Mutex::new(BoundedMap::new(MAX_DOMAIN_CACHE)));
        let undecodable_digests = Arc::new(Mutex::new(BoundedMap::new(MAX_DOMAIN_CACHE)));
        let digest_cache_keys = Arc::new(Mutex::new(BoundedMap::new(MAX_MESSAGE_CACHE)));
        let domain_logo_misses = Arc::new(Mutex::new(BoundedMap::new(MAX_DOMAIN_CACHE)));
        let invalidation_gen = Arc::new(AtomicU64::new(0));
        let enabled = Arc::new(AtomicBool::new(initial_enabled));
        let shutdown = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let processed_probes = Arc::new((Mutex::new(0usize), Condvar::new()));
        #[cfg(test)]
        let enqueued_probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(test)]
        let after_dequeue_hook: Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>> =
            Arc::new(Mutex::new(None));

        let mut threads = Vec::with_capacity(MAX_CONCURRENT_LOOKUPS);
        for _ in 0..MAX_CONCURRENT_LOOKUPS {
            let store = store.clone();
            let dns = dns.clone();
            let http = http.clone();
            let trust_anchors = trust_anchors.clone();
            let queue = queue.clone();
            let message_cache = message_cache.clone();
            let domain_cache = domain_cache.clone();
            let undecodable_digests = undecodable_digests.clone();
            let digest_cache_keys = digest_cache_keys.clone();
            let domain_logo_misses = domain_logo_misses.clone();
            let invalidation_gen = invalidation_gen.clone();
            let enabled = enabled.clone();
            let shutdown = shutdown.clone();
            #[cfg(test)]
            let processed_probes = processed_probes.clone();
            #[cfg(test)]
            let after_dequeue_hook = after_dequeue_hook.clone();
            let on_ready = on_ready.clone();
            threads.push(std::thread::spawn(move || {
                let _hold = store.holders.hold(crate::holders::Holder::SenderLogos);
                Self::worker_loop(
                    store,
                    dns,
                    http,
                    trust_anchors,
                    queue,
                    message_cache,
                    domain_cache,
                    undecodable_digests,
                    digest_cache_keys,
                    domain_logo_misses,
                    invalidation_gen,
                    enabled,
                    shutdown,
                    #[cfg(test)]
                    processed_probes,
                    #[cfg(test)]
                    after_dequeue_hook,
                    on_ready,
                );
            }));
        }

        Self {
            store,
            queue,
            message_cache,
            domain_cache,
            undecodable_digests,
            digest_cache_keys,
            domain_logo_misses,
            invalidation_gen,
            enabled,
            shutdown,
            #[cfg(test)]
            processed_probes,
            #[cfg(test)]
            enqueued_probes,
            #[cfg(test)]
            after_dequeue_hook,
            threads,
        }
    }

    #[cfg(test)]
    pub fn wait_processed_at_least(&self, count: usize, timeout: Duration) -> bool {
        let (lock, cv) = &*self.processed_probes;
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = lock.lock().unwrap();
        while *guard < count {
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            let (g, _) = cv.wait_timeout(guard, rem).unwrap();
            guard = g;
        }
        true
    }

    #[cfg(test)]
    pub fn set_test_pause_dequeue(&self, paused: bool) {
        let (lock, cv) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.paused = paused;
            if !paused {
                cv.notify_all();
            }
        }
    }

    #[cfg(test)]
    pub fn set_after_dequeue_hook(&self, hook: impl FnOnce() + Send + 'static) {
        if let Ok(mut slot) = self.after_dequeue_hook.lock() {
            *slot = Some(Box::new(hook));
        }
    }

    #[cfg(test)]
    pub fn enqueued_probe_count(&self) -> usize {
        self.enqueued_probes.load(Ordering::Acquire)
    }

    pub fn invalidation_generation(&self) -> u64 {
        self.invalidation_gen.load(Ordering::Acquire)
    }

    pub fn is_message_pending(&self, account: &str, message_id: &str) -> bool {
        self.store.is_bimi_message_pending(account, message_id)
    }

    /// Shared UI-delivery validation check used by both the message list and
    /// the reading pane. Rejects any delivery whose message has a commit in
    /// flight (`is_bimi_message_pending`, checked before and after reading the
    /// stamp with seq-lock re-validation) or whose effective stamp no longer
    /// matches `expected_stamp`.
    pub fn delivery_stamp_matches(
        &self,
        account: &str,
        message_id: &str,
        sender: &str,
        expected_stamp: u64,
    ) -> bool {
        if self.store.is_bimi_message_pending(account, message_id) {
            return false;
        }
        if self.store.bimi_effective_stamp(account, message_id, sender) != expected_stamp {
            return false;
        }
        if self.store.is_bimi_message_pending(account, message_id) {
            return false;
        }
        self.store.bimi_effective_stamp(account, message_id, sender) == expected_stamp
    }

    /// Zero-PNG-clone metadata lookup for unchanged-list and unchanged-detail
    /// UI refreshes. Returns `Some` ONLY for fresh positive entries matching
    /// sender, generation, policy epoch, and effective stamp without cloning
    /// or decoding `rgba_png`.
    pub fn cached_meta_for_message_with_sender(
        &self,
        account: &str,
        message_id: &str,
        sender: &str,
    ) -> Option<CachedUiLogoMeta> {
        if !self.enabled.load(Ordering::Acquire) {
            return None;
        }
        let norm_sender = sender.trim().to_ascii_lowercase();
        if norm_sender.is_empty() {
            return None;
        }
        if self.store.is_bimi_message_pending(account, message_id) {
            return None;
        }
        let gen = self.invalidation_gen.load(Ordering::Acquire);
        let policy_epoch = self.store.bimi_policy_epoch();
        let msg_stamp = self
            .store
            .bimi_effective_stamp(account, message_id, &norm_sender);
        if self.store.is_bimi_message_pending(account, message_id)
            || self
                .store
                .bimi_effective_stamp(account, message_id, &norm_sender)
                != msg_stamp
        {
            return None;
        }
        let now = now_unix_secs();
        let meta = {
            let mut mc = self.message_cache.lock().ok()?;
            let entry = mc.get(&(account.to_owned(), message_id.to_owned()))?;
            if entry.rgba_png.is_some()
                && !entry.sender_address.is_empty()
                && entry.sender_address == norm_sender
                && entry.invalidation_gen == gen
                && entry.policy_epoch == policy_epoch
                && entry.message_stamp == msg_stamp
                && entry.expires_at > now
            {
                Some(CachedUiLogoMeta {
                    png_digest: entry.png_digest,
                    verified: entry.verified,
                    verified_org: entry.verified_org.clone(),
                    expires_at: entry.expires_at,
                })
            } else {
                None
            }
        }?;
        if self.store.is_bimi_message_pending(account, message_id) {
            return None;
        }
        Some(meta)
    }

    /// Synchronous, lock-light lookup for the UI thread (zero disk I/O).
    /// Returns `Some` ONLY for fresh positive logo entries; negative cached
    /// entries stay in `message_cache` to avoid re-queuing on every refresh
    /// while returning `None` here so rows show initials.
    pub fn cached_for_message_with_sender(
        &self,
        account: &str,
        message_id: &str,
        sender: &str,
    ) -> Option<CachedUiLogo> {
        if !self.enabled.load(Ordering::Acquire) {
            return None;
        }
        let norm_sender = sender.trim().to_ascii_lowercase();
        if norm_sender.is_empty() {
            return None;
        }
        if self.store.is_bimi_message_pending(account, message_id) {
            return None;
        }
        let gen = self.invalidation_gen.load(Ordering::Acquire);
        let policy_epoch = self.store.bimi_policy_epoch();
        let msg_stamp = self
            .store
            .bimi_effective_stamp(account, message_id, &norm_sender);
        // Re-check pending and stamp after reading `msg_stamp` so a lookup
        // overlapping a commit cannot return a stale positive.
        if self.store.is_bimi_message_pending(account, message_id)
            || self
                .store
                .bimi_effective_stamp(account, message_id, &norm_sender)
                != msg_stamp
        {
            return None;
        }
        let now = now_unix_secs();
        let entry = self
            .message_cache
            .lock()
            .ok()?
            .get(&(account.to_owned(), message_id.to_owned()))
            .cloned()?;
        if self.store.is_bimi_message_pending(account, message_id) {
            return None;
        }
        if entry.rgba_png.is_some()
            && !entry.sender_address.is_empty()
            && entry.sender_address == norm_sender
            && entry.invalidation_gen == gen
            && entry.policy_epoch == policy_epoch
            && entry.message_stamp == msg_stamp
            && entry.expires_at > now
        {
            Some(entry)
        } else {
            None
        }
    }

    pub fn is_ask_before_pictures(&self) -> bool {
        self.store.ask_before_pictures().unwrap_or(false)
    }

    /// Public contract for contact-photos: returns a decoded `slint::Image` ONLY
    /// when this message already passed the full BIMI trust gate, is NOT in a Junk
    /// folder (by ID, role, or display name — checked against both current folder
    /// metadata and the cached entry's `folder_junk` flag), its sender is NOT
    /// blocked or picture-blocked, and it has a fresh (`expires_at > now`),
    /// non-invalidated `status == Ok` logo with a matching per-message/per-sender
    /// effective stamp. Never performs network I/O and stores no `brand-logo/*` keys.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn verified_logo_for(
        &self,
        account: &str,
        message_id: &str,
        folder: &str,
        folder_name: &str,
        folder_role: &str,
        provider: ReceivingProvider,
        sender_address: &str,
    ) -> Option<slint::Image> {
        if !self.store.show_sender_logos().unwrap_or(false) {
            return None;
        }
        let norm_sender = sender_address.trim().to_ascii_lowercase();
        if norm_sender.is_empty() {
            return None;
        }
        if is_bimi_junk_folder(folder, folder_name, folder_role, provider) {
            return None;
        }
        if self
            .store
            .junk_senders(account)
            .is_ok_and(|senders| senders.is_blocked(&norm_sender))
        {
            return None;
        }
        if self
            .store
            .is_picture_blocked(account, &norm_sender)
            .unwrap_or(false)
        {
            return None;
        }
        let cached = self.cached_for_message_with_sender(account, message_id, &norm_sender)?;
        if cached.folder_junk || cached.sender_address != norm_sender {
            return None;
        }
        let png = cached.rgba_png.as_deref()?;
        decode_png_to_slint_image(png)
    }

    /// Per-domain verified logo for message-less avatar slots (People, compose
    /// recipients), read ONLY from the existing BIMI caches: the in-memory
    /// `domain_cache` first, then the encrypted stored `bimi_cache`. Never
    /// performs DNS or HTTPS, so it never fetches anything the sender-logo and
    /// picture settings have not already allowed.
    ///
    /// Returns PNG bytes only for a fresh `status == Ok` entry whose mark is
    /// *verified* (VMC with a clean CRL, the checkmark tier). Certified-only
    /// (CMC) or unknown-revocation marks, negative, transient, expired, and
    /// known-undecodable entries all return `None`. Uses the default selector
    /// keys `org|default|org` / `org|default|sub`, matching
    /// [`evaluate_eligibility`] for mail from that domain.
    pub fn verified_domain_logo_png(&self, sender_address: &str) -> Option<Vec<u8>> {
        if !self.enabled.load(Ordering::Acquire) || !self.store.show_sender_logos().unwrap_or(false) {
            return None;
        }
        let from_domain = extract_sender_domain(sender_address)?;
        let org_domain = organizational_domain(&from_domain)?;
        let cache_key = if from_domain != org_domain {
            format!("{org_domain}|default|sub")
        } else {
            format!("{org_domain}|default|org")
        };
        let now = now_unix_secs();
        let mem = self
            .domain_cache
            .lock()
            .ok()
            .and_then(|mut dc| dc.get(&cache_key).cloned())
            .filter(|r| r.expires_at > now);
        let png = match mem {
            Some(r) => verified_logo_png(&r, now)?,
            None => {
                let memo_miss = self
                    .domain_logo_misses
                    .lock()
                    .ok()
                    .and_then(|mut m| m.get(&cache_key).copied())
                    .is_some_and(|until| until > now);
                if memo_miss {
                    return None;
                }
                match load_cached(&self.store, &cache_key, now).and_then(|r| verified_logo_png(&r, now)) {
                    Some(png) => png,
                    None => {
                        if let Ok(mut m) = self.domain_logo_misses.lock() {
                            m.insert(cache_key, now.saturating_add(crate::avatar::BRAND_LOGO_TTL_SECS));
                        }
                        return None;
                    }
                }
            }
        };
        let digest = png_digest(&png);
        let is_bad = self
            .undecodable_digests
            .lock()
            .ok()
            .is_some_and(|mut ud| ud.get(&digest).is_some());
        (!is_bad).then_some(png)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Release);
        self.invalidation_gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut misses) = self.domain_logo_misses.lock() {
            misses.clear();
        }
        if !on {
            {
                let (lock, _) = &*self.queue;
                if let Ok(mut q) = lock.lock() {
                    q.pending.clear();
                    q.queued_messages.clear();
                    q.waiting_for_domain.clear();
                }
            }
            if let Ok(mut mc) = self.message_cache.lock() {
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

    /// Clears message-level eligibility cache globally and bumps `invalidation_gen`
    /// so in-flight results from before the change cannot refill the cache or UI.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn invalidate_messages(&self) {
        self.invalidation_gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut mc) = self.message_cache.lock() {
            mc.clear();
        }
        let (lock, _) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.pending.clear();
            q.queued_messages.clear();
            q.waiting_for_domain.clear();
        }
    }

    fn record_digest_cache_key(
        digest_cache_keys: &Mutex<BoundedMap<[u8; 32], Vec<String>>>,
        digest: [u8; 32],
        cache_key: &str,
    ) {
        if digest == [0u8; 32] || cache_key.is_empty() {
            return;
        }
        if let Ok(mut map) = digest_cache_keys.lock() {
            let mut keys = map.get(&digest).cloned().unwrap_or_default();
            if !keys.iter().any(|k| k == cache_key) {
                if keys.len() >= 16 {
                    keys.remove(0);
                }
                keys.push(cache_key.to_owned());
                map.insert(digest, keys);
            }
        }
    }

    /// Evicts a corrupt/undecodable PNG digest across `undecodable_digests`,
    /// `domain_cache`, `digest_cache_keys` + persisted `bimi_cache`, and any
    /// `message_cache` entries carrying that exact digest, without touching
    /// unrelated queued probes or newer valid entries. Never nests locks.
    pub fn evict_corrupt_digest_only(&self, corrupt_digest: [u8; 32]) {
        if corrupt_digest == [0u8; 32] {
            return;
        }
        if let Ok(mut ud) = self.undecodable_digests.lock() {
            ud.insert(corrupt_digest, ());
        }
        let mut evicted_keys = self
            .domain_cache
            .lock()
            .ok()
            .map(|mut dc| {
                dc.remove_where(|_, r| {
                    r.rgba_png.as_deref().map(png_digest) == Some(corrupt_digest)
                })
            })
            .unwrap_or_default();
        if let Ok(mut dck) = self.digest_cache_keys.lock() {
            if let Some(tracked) = dck.remove(&corrupt_digest) {
                for k in tracked {
                    if !evicted_keys.iter().any(|existing| existing == &k) {
                        evicted_keys.push(k);
                    }
                }
            }
        }
        for cache_key in evicted_keys {
            let _ = self.store.delete_bimi_cache(&cache_key);
        }
        if let Ok(mut mc) = self.message_cache.lock() {
            let matching: Vec<((String, String), CachedUiLogo)> = mc
                .map
                .iter()
                .filter(|(_, v)| v.rgba_png.is_some() && v.png_digest == corrupt_digest)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (k, prev) in matching {
                mc.insert(
                    k,
                    CachedUiLogo {
                        rgba_png: None,
                        png_digest: [0u8; 32],
                        verified: false,
                        verified_org: String::new(),
                        sender_address: prev.sender_address,
                        folder_junk: prev.folder_junk,
                        expires_at: prev.expires_at,
                        invalidation_gen: prev.invalidation_gen,
                        policy_epoch: prev.policy_epoch,
                        message_stamp: prev.message_stamp,
                    },
                );
            }
        }
    }

    /// Evicts a corrupt/undecodable PNG payload across `domain_cache`, stored
    /// `bimi_cache` (even after `domain_cache` eviction), and `message_cache`,
    /// records its digest in the bounded `undecodable_digests` set, and
    /// replaces the message cache entry with a negative entry so subsequent
    /// refreshes neither decode nor re-enqueue the same bad payload. Never nests locks.
    pub fn evict_corrupt(&self, account: &str, message_id: &str, corrupt_digest: [u8; 32]) {
        self.evict_corrupt_digest_only(corrupt_digest);
        if let Ok(mut mc) = self.message_cache.lock() {
            let key = (account.to_owned(), message_id.to_owned());
            if let Some(prev) = mc.get(&key).cloned() {
                if prev.rgba_png.is_some()
                    && (corrupt_digest == [0u8; 32] || prev.png_digest == corrupt_digest)
                {
                    mc.insert(
                        key,
                        CachedUiLogo {
                            rgba_png: None,
                            png_digest: [0u8; 32],
                            verified: false,
                            verified_org: String::new(),
                            sender_address: prev.sender_address,
                            folder_junk: prev.folder_junk,
                            expires_at: prev.expires_at,
                            invalidation_gen: prev.invalidation_gen,
                            policy_epoch: prev.policy_epoch,
                            message_stamp: prev.message_stamp,
                        },
                    );
                }
            }
        }
        let (lock, _) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.pending
                .retain(|p| !(p.account == account && p.message_id == message_id));
            q.queued_messages
                .remove(&(account.to_owned(), message_id.to_owned()));
            q.waiting_for_domain.retain(|_, waiters| {
                waiters.retain(|(p, _, _)| !(p.account == account && p.message_id == message_id));
                !waiters.is_empty()
            });
        }
    }

    /// Invalidates ONLY the specified messages in `account` (never touching other
    /// senders' cached logos or bumping the global `invalidation_gen`).
    pub fn invalidate_affected_messages(&self, account: &str, message_ids: &[String]) {
        if message_ids.is_empty() {
            return;
        }
        if let Ok(mut mc) = self.message_cache.lock() {
            for id in message_ids {
                mc.remove(&(account.to_owned(), id.clone()));
            }
        }
        let (lock, _) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            let affected: HashSet<&str> = message_ids.iter().map(String::as_str).collect();
            q.pending
                .retain(|p| !(p.account == account && affected.contains(p.message_id.as_str())));
            q.queued_messages
                .retain(|(a, id)| !(a == account && affected.contains(id.as_str())));
            for waiters in q.waiting_for_domain.values_mut() {
                waiters.retain(|(p, _, _)| {
                    !(p.account == account && affected.contains(p.message_id.as_str()))
                });
            }
        }
    }

    /// Queues visible rows for background BIMI resolution, deduplicating by message
    /// and bounding queue length (`MAX_PENDING_QUEUE`). Never nests `message_cache`
    /// and `queue` locks, preventing AB-BA deadlocks with worker delivery.
    pub fn enqueue(&self, probes: Vec<RowProbe>) {
        if !self.enabled.load(Ordering::Acquire)
            || self.shutdown.load(Ordering::Acquire)
            || probes.is_empty()
        {
            return;
        }
        let gen = self.invalidation_gen.load(Ordering::Acquire);
        let policy_epoch = self.store.bimi_policy_epoch();
        let now = now_unix_secs();

        // Phase 1: Filter out messages that already have a fresh, valid cached logo
        // under `message_cache` ONLY, then release `message_cache` before touching `queue`.
        let mut to_queue = Vec::with_capacity(probes.len());
        {
            let mut mc = self.message_cache.lock().ok();
            for probe in probes {
                if probe.account.is_empty() || probe.message_id.is_empty() {
                    continue;
                }
                let msg_stamp = self.store.bimi_effective_stamp(
                    &probe.account,
                    &probe.message_id,
                    &probe.sender_address,
                );
                let key = (probe.account.clone(), probe.message_id.clone());
                let is_junk = is_bimi_junk_folder(
                    &probe.folder,
                    &probe.folder_name,
                    &probe.folder_role,
                    probe.provider,
                );
                let pending = self
                    .store
                    .is_bimi_message_pending(&probe.account, &probe.message_id);
                let cached_fresh = !pending
                    && mc.as_mut().is_some_and(|m| {
                        let Some(c) = m.get(&key) else {
                            return false;
                        };
                        if c.folder_junk != is_junk {
                            m.remove(&key);
                            return false;
                        }
                        c.invalidation_gen == gen
                            && c.policy_epoch == policy_epoch
                            && c.message_stamp == msg_stamp
                            && c.expires_at > now
                    });
                if !cached_fresh {
                    to_queue.push((key, probe));
                }
            }
        }
        if to_queue.is_empty() {
            return;
        }

        // Phase 2: Acquire `queue` ONLY (never holding `message_cache`) and enqueue.
        let (lock, cv) = &*self.queue;
        let Ok(mut q) = lock.lock() else { return };
        if q.shutdown {
            return;
        }
        // Single O(|to_queue| + |waiters|) pass to prune stale waiters whose
        // folder/name/role/provider/sender changed, dropping emptied Vec entries.
        if !q.waiting_for_domain.is_empty() {
            let incoming: HashMap<(&str, &str), &RowProbe> = to_queue
                .iter()
                .map(|((acct, id), p)| ((acct.as_str(), id.as_str()), p))
                .collect();
            q.waiting_for_domain.retain(|_, waiters| {
                waiters.retain(|(w, _, _)| {
                    let Some(probe) = incoming.get(&(w.account.as_str(), w.message_id.as_str()))
                    else {
                        return true;
                    };
                    !(w.folder != probe.folder
                        || w.folder_name != probe.folder_name
                        || w.folder_role != probe.folder_role
                        || w.provider != probe.provider
                        || w.sender_address != probe.sender_address)
                });
                !waiters.is_empty()
            });
        }
        let mut added = false;
        for (key, probe) in to_queue {
            if q.queued_messages.contains(&key) {
                if let Some(existing) = q
                    .pending
                    .iter_mut()
                    .find(|p| p.account == key.0 && p.message_id == key.1)
                {
                    if existing.folder != probe.folder
                        || existing.folder_name != probe.folder_name
                        || existing.folder_role != probe.folder_role
                        || existing.provider != probe.provider
                        || existing.sender_address != probe.sender_address
                        || (!existing.network_allowed && probe.network_allowed)
                    {
                        *existing = probe;
                        #[cfg(test)]
                        self.enqueued_probes.fetch_add(1, Ordering::AcqRel);
                        added = true;
                    }
                }
                continue;
            }
            // Bound pending queue size by dropping oldest pending probe if saturated.
            while q.pending.len() >= MAX_PENDING_QUEUE {
                if let Some(evicted) = q.pending.pop_front() {
                    q.queued_messages
                        .remove(&(evicted.account, evicted.message_id));
                } else {
                    break;
                }
            }
            q.queued_messages.insert(key);
            q.pending.push_back(probe);
            #[cfg(test)]
            self.enqueued_probes.fetch_add(1, Ordering::AcqRel);
            added = true;
        }
        if added {
            cv.notify_all();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn worker_loop(
        store: Arc<Store>,
        dns: Arc<dyn DnsResolver>,
        http: Arc<dyn HttpFetcher>,
        trust_anchors: Arc<Vec<TrustAnchor<'static>>>,
        queue: Arc<(Mutex<QueueState>, Condvar)>,
        message_cache: Arc<Mutex<BoundedMap<(String, String), CachedUiLogo>>>,
        domain_cache: Arc<Mutex<BoundedMap<String, ResolvedBimi>>>,
        undecodable_digests: Arc<Mutex<BoundedMap<[u8; 32], ()>>>,
        digest_cache_keys: Arc<Mutex<BoundedMap<[u8; 32], Vec<String>>>>,
        domain_logo_misses: Arc<Mutex<BoundedMap<String, i64>>>,
        invalidation_gen: Arc<AtomicU64>,
        enabled: Arc<AtomicBool>,
        shutdown: Arc<AtomicBool>,
        #[cfg(test)] processed_probes: Arc<(Mutex<usize>, Condvar)>,
        #[cfg(test)] after_dequeue_hook: Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>,
        on_ready: Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
    ) {
        #[cfg(test)]
        struct ProbeDoneGuard<'a>(&'a (Mutex<usize>, Condvar));
        #[cfg(test)]
        impl Drop for ProbeDoneGuard<'_> {
            fn drop(&mut self) {
                let (lock, cv) = self.0;
                if let Ok(mut n) = lock.lock() {
                    *n += 1;
                    cv.notify_all();
                }
            }
        }
        loop {
            let probe = {
                let (lock, cv) = &*queue;
                let mut q = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                while (q.pending.is_empty() || {
                    #[cfg(test)]
                    {
                        q.paused
                    }
                    #[cfg(not(test))]
                    {
                        false
                    }
                }) && !q.shutdown
                {
                    q = match cv.wait(q) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                }
                if q.shutdown {
                    return;
                }
                let p = q.pending.pop_front();
                // Remove dedup key under the SAME queue lock as `pop_front` so a
                // recovery probe arriving at the dequeue boundary can never see
                // the key as queued without a pending entry to replace.
                if let Some(ref popped) = p {
                    q.queued_messages
                        .remove(&(popped.account.clone(), popped.message_id.clone()));
                }
                p
            };
            let Some(probe) = probe else { continue };
            #[cfg(test)]
            if let Some(hook) = after_dequeue_hook
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
            {
                hook();
            }
            #[cfg(test)]
            let _probe_done = ProbeDoneGuard(&processed_probes);

            let start_gen = invalidation_gen.load(Ordering::Acquire);
            let start_policy_epoch = store.bimi_policy_epoch();
            let start_msg_stamp = store.bimi_effective_stamp(
                &probe.account,
                &probe.message_id,
                &probe.sender_address,
            );
            // Lock-free global cancellation check (never touches `queue` mutex!).
            let is_cancelled = || {
                shutdown.load(Ordering::Acquire)
                    || !enabled.load(Ordering::Acquire)
                    || !store.show_sender_logos().unwrap_or(false)
                    || invalidation_gen.load(Ordering::Acquire) != start_gen
                    || store.bimi_policy_epoch() != start_policy_epoch
            };
            let is_probe_cancelled = || {
                is_cancelled()
                    || store.is_bimi_message_pending(&probe.account, &probe.message_id)
                    || store.bimi_effective_stamp(
                        &probe.account,
                        &probe.message_id,
                        &probe.sender_address,
                    ) != start_msg_stamp
            };
            if is_probe_cancelled() {
                continue;
            }

            // Evaluate per-message eligibility from the stored record on this background thread.
            // Require the stored From address to be non-empty and match the probe's address;
            // otherwise drop the stale probe without caching or showing any artwork.
            let (mut target, authenticated_sender) = match Self::probe_eligibility(&store, &probe) {
                ProbeEligibility::Eligible {
                    target,
                    authenticated_sender,
                } => (target, authenticated_sender),
                ProbeEligibility::StaleContext => {
                    continue;
                }
                ProbeEligibility::Ineligible { folder_junk } => {
                    if !is_probe_cancelled() {
                        let neg = ResolvedBimi {
                            status: BimiStatus::None,
                            rgba_png: None,
                            verified: false,
                            mark_kind: MarkKind::None,
                            verified_org: String::new(),
                            expires_at: i64::MAX,
                        };
                        let probe_sender = probe.sender_address.trim().to_ascii_lowercase();
                        Self::deliver_batch(
                            &store,
                            &message_cache,
                            &undecodable_digests,
                            start_gen,
                            start_policy_epoch,
                            &is_cancelled,
                            &on_ready,
                            vec![(probe, start_msg_stamp, probe_sender)],
                            &neg,
                            folder_junk,
                        );
                    }
                    continue;
                }
            };

            // Enforce per-domain bound on distinct custom selectors (org-domain only).
            if target.selector != "default" {
                let (lock, _) = &*queue;
                if let Ok(mut q) = lock.lock() {
                    if q.custom_selectors.len() >= MAX_DOMAIN_CACHE
                        && !q.custom_selectors.contains_key(&target.org_domain)
                    {
                        q.custom_selectors.clear();
                    }
                    let list = q
                        .custom_selectors
                        .entry(target.org_domain.clone())
                        .or_default();
                    if !list.contains(&target.selector) {
                        if list.len() < MAX_CUSTOM_SELECTORS_PER_DOMAIN {
                            list.push(target.selector.clone());
                        } else {
                            target.selector = "default".to_owned();
                            target.cache_key = format!("{}|default|org", target.org_domain);
                        }
                    }
                }
            }

            let now = now_unix_secs();
            // Fast path: in-memory domain cache hit (positive OR negative)!
            let mem_hit = domain_cache
                .lock()
                .ok()
                .and_then(|mut dc| dc.get(&target.cache_key).cloned())
                .filter(|r| r.expires_at > now);
            if let Some(resolved) = mem_hit {
                if let Some(d) = resolved.rgba_png.as_deref().map(png_digest) {
                    let is_bad = undecodable_digests
                        .lock()
                        .ok()
                        .is_some_and(|mut ud| ud.get(&d).is_some());
                    if is_bad {
                        if let Ok(mut dc) = domain_cache.lock() {
                            dc.remove(&target.cache_key);
                        }
                        let _ = store.delete_bimi_cache(&target.cache_key);
                    } else {
                        Self::record_digest_cache_key(&digest_cache_keys, d, &target.cache_key);
                    }
                }
                if !is_probe_cancelled()
                    && matches!(resolved.status, BimiStatus::Ok | BimiStatus::None)
                {
                    Self::deliver_batch(
                        &store,
                        &message_cache,
                        &undecodable_digests,
                        start_gen,
                        start_policy_epoch,
                        &is_cancelled,
                        &on_ready,
                        vec![(probe, start_msg_stamp, authenticated_sender)],
                        &resolved,
                        false,
                    );
                }
                continue;
            }

            // SEC-04: Never perform remote DNS or HTTPS lookups for an unknown
            // sender from an unopened list row. Allow network lookups only for
            // contacts, correspondents, allowed/safe senders, or messages the
            // user opened (`probe.network_allowed`), and still respect the
            // global "Ask before downloading pictures" kill switch.
            let sender_trusted = store
                .is_contact(&probe.account, &authenticated_sender)
                .unwrap_or(false)
                || store
                    .is_correspondent(&probe.account, &authenticated_sender)
                    .unwrap_or(false)
                || store
                    .pictures_allowed(&probe.account, &authenticated_sender, false)
                    .unwrap_or(false)
                || store
                    .junk_senders(&probe.account)
                    .is_ok_and(|s| s.is_safe(&authenticated_sender));
            let written_or_allowed = store
                .is_correspondent(&probe.account, &authenticated_sender)
                .unwrap_or(false)
                || store
                    .pictures_allowed(&probe.account, &authenticated_sender, false)
                    .unwrap_or(false);
            let ask_all = store.ask_before_pictures().unwrap_or(false);
            let ask_unknown = store.ask_pictures_unknown_senders().unwrap_or(false);
            let allow_network = (probe.network_allowed || sender_trusted)
                && !ask_all
                && (!ask_unknown || written_or_allowed);
            if !allow_network {
                if let Some(cached) = load_cached(&store, &target.cache_key, now) {
                    let cached_corrupt = cached.rgba_png.as_deref().map(png_digest).is_some_and(|d| {
                        undecodable_digests
                            .lock()
                            .ok()
                            .is_some_and(|mut ud| ud.get(&d).is_some())
                    });
                    if !cached_corrupt {
                        if let Some(d) = cached.rgba_png.as_deref().map(png_digest) {
                            Self::record_digest_cache_key(&digest_cache_keys, d, &target.cache_key);
                        }
                        if let Ok(mut dc) = domain_cache.lock() {
                            dc.insert(target.cache_key.clone(), cached.clone());
                        }
                        if !is_probe_cancelled()
                            && matches!(cached.status, BimiStatus::Ok | BimiStatus::None)
                        {
                            Self::deliver_batch(
                                &store,
                                &message_cache,
                                &undecodable_digests,
                                start_gen,
                                start_policy_epoch,
                                &is_cancelled,
                                &on_ready,
                                vec![(probe, start_msg_stamp, authenticated_sender)],
                                &cached,
                                false,
                            );
                        }
                    }
                }
                continue;
            }

            // Deduplicate concurrent network lookups per `cache_key`.
            let should_fetch = {
                let (lock, _) = &*queue;
                let Ok(mut q) = lock.lock() else { continue };
                if q.in_flight_domains.contains(&target.cache_key) {
                    let waiters = q
                        .waiting_for_domain
                        .entry(target.cache_key.clone())
                        .or_default();
                    if waiters.len() < MAX_PENDING_QUEUE {
                        waiters.push((probe.clone(), start_msg_stamp, authenticated_sender.clone()));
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

            let is_network_cancelled = || {
                is_probe_cancelled() || store.ask_before_pictures().unwrap_or(false)
            };
            let resolved = resolve_domain_controlled(
                &store,
                &target,
                dns.as_ref(),
                http.as_ref(),
                trust_anchors.as_slice(),
                now,
                allow_network,
                &is_network_cancelled,
            );
            let resolved_digest = resolved.rgba_png.as_deref().map(png_digest);
            let resolved_corrupt = resolved_digest.is_some_and(|d| {
                undecodable_digests
                    .lock()
                    .ok()
                    .is_some_and(|mut ud| ud.get(&d).is_some())
            });
            // Never re-insert a payload whose digest was already marked undecodable
            // into `domain_cache`, and purge any stored `bimi_cache` entry as well.
            if resolved_corrupt {
                let _ = store.delete_bimi_cache(&target.cache_key);
            } else if !is_network_cancelled()
                && (resolved.status != BimiStatus::Transient || allow_network)
            {
                if let Some(d) = resolved_digest {
                    Self::record_digest_cache_key(&digest_cache_keys, d, &target.cache_key);
                }
                if let Ok(mut dc) = domain_cache.lock() {
                    dc.insert(target.cache_key.clone(), resolved.clone());
                }
                if let Ok(mut misses) = domain_logo_misses.lock() {
                    misses.remove(&target.cache_key);
                }
            }

            let extra_waiters = {
                let (lock, cv) = &*queue;
                let mut extra = Vec::new();
                if let Ok(mut q) = lock.lock() {
                    q.in_flight_domains.remove(&target.cache_key);
                    if let Some(w) = q.waiting_for_domain.remove(&target.cache_key) {
                        extra = w;
                    }
                    // If the leader was cancelled by its own message stamp changing while
                    // global work is still active, re-queue surviving waiters so they are
                    // not silently dropped.
                    if resolved.status == BimiStatus::Transient
                        && is_probe_cancelled()
                        && !is_cancelled()
                        && !store.ask_before_pictures().unwrap_or(false)
                        && !extra.is_empty()
                    {
                        let mut requeued = false;
                        for (w_probe, w_stamp, _w_sender) in extra.drain(..) {
                            if store.bimi_effective_stamp(
                                &w_probe.account,
                                &w_probe.message_id,
                                &w_probe.sender_address,
                            ) != w_stamp
                            {
                                continue;
                            }
                            let w_key = (w_probe.account.clone(), w_probe.message_id.clone());
                            if !q.queued_messages.contains(&w_key) {
                                while q.pending.len() >= MAX_PENDING_QUEUE {
                                    if let Some(evicted) = q.pending.pop_front() {
                                        q.queued_messages
                                            .remove(&(evicted.account, evicted.message_id));
                                    } else {
                                        break;
                                    }
                                }
                                q.queued_messages.insert(w_key);
                                q.pending.push_back(w_probe);
                                requeued = true;
                            }
                        }
                        if requeued {
                            cv.notify_all();
                        }
                    }
                }
                extra
            };
            if matches!(resolved.status, BimiStatus::Ok | BimiStatus::None) {
                let mut waiters = vec![(probe, start_msg_stamp, authenticated_sender)];
                waiters.extend(extra_waiters);
                Self::deliver_batch(
                    &store,
                    &message_cache,
                    &undecodable_digests,
                    start_gen,
                    start_policy_epoch,
                    &is_cancelled,
                    &on_ready,
                    waiters,
                    &resolved,
                    false,
                );
            }
        }
    }

    fn probe_eligibility(store: &Store, probe: &RowProbe) -> ProbeEligibility {
        let probe_sender = probe.sender_address.trim().to_ascii_lowercase();
        if probe_sender.is_empty() {
            return ProbeEligibility::StaleContext;
        }
        let Ok(rec) = store.record(&probe.account, "Mail", &probe.message_id) else {
            return ProbeEligibility::Ineligible { folder_junk: false };
        };
        let Some(map) = rec.as_object() else {
            return ProbeEligibility::Ineligible { folder_junk: false };
        };
        let stored_folder = map
            .get("folder")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let probe_folder = probe.folder.trim();
        let folder_changed = !stored_folder.is_empty()
            && !probe_folder.is_empty()
            && stored_folder != probe_folder;
        let eff_folder = if !stored_folder.is_empty() {
            stored_folder
        } else {
            probe_folder
        };
        // Resolve the stored folder's CURRENT role from Store instead of trusting
        // the queued probe's potentially stale folder_role/folder_name (e.g. a
        // message moved from Inbox to an opaque Graph Junk folder before dequeue).
        let resolved_role = store
            .folder_role(&probe.account, eff_folder)
            .ok()
            .flatten();
        let eff_role: &str = match resolved_role.as_deref() {
            Some(r) if !r.is_empty() => r,
            _ if !folder_changed => probe.folder_role.as_str(),
            _ => "",
        };
        let eff_folder_name: &str = if folder_changed {
            ""
        } else {
            probe.folder_name.as_str()
        };
        let html = map
            .get("pictureHtml")
            .or_else(|| map.get("html"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut policy = policy_input_from_map(
            &probe.account,
            map,
            Some(eff_role),
            probe.provider,
            html,
        );
        // Require a non-empty stored From address that matches the probe's
        // address so a stale probe for sender A can never authenticate sender B
        // and cache B's artwork under A.
        let stored_sender = policy.sender.trim().to_ascii_lowercase();
        if stored_sender.is_empty() || stored_sender != probe_sender {
            return ProbeEligibility::StaleContext;
        }
        policy.sender = stored_sender.clone();
        if policy.folder.is_empty() {
            policy.folder = probe.folder.clone();
        }
        if is_bimi_junk_folder(
            eff_folder,
            eff_folder_name,
            eff_role,
            probe.provider,
        ) {
            return ProbeEligibility::Ineligible { folder_junk: true };
        }
        // Reject stale folder context whenever the stored folder changed and is
        // either unknown to the Store (`resolved_role.is_none()` — even for
        // virtual views, so an unindexed opaque Graph Junk subfolder can never
        // verify) or the probe came from a physical non-virtual folder.
        let probe_is_virtual = probe_folder.starts_with('@')
            || matches!(
                probe.folder_role.trim().to_ascii_lowercase().as_str(),
                "starred" | "flagged" | "all" | "snoozed"
            );
        if folder_changed && (resolved_role.is_none() || !probe_is_virtual) {
            return ProbeEligibility::StaleContext;
        }
        policy.trusted_auth_host = store
            .trusted_auth_host(&probe.account)
            .ok()
            .flatten()
            .unwrap_or_default();
        policy.own_domain = store
            .account_domain(&probe.account)
            .ok()
            .flatten()
            .unwrap_or_default();
        policy.own_tenant = store.account_tenant(&probe.account).ok().flatten();
        policy.own_addresses = store.own_addresses(&probe.account).unwrap_or_default();
        policy.own_sender = crate::pictures::is_own_sender(&policy.sender, &policy.own_addresses);
        if let Ok(senders) = store.junk_senders(&probe.account) {
            policy.sender_blocked = senders.is_blocked(&policy.sender);
        }
        policy.picture_blocked = store
            .is_picture_blocked(&probe.account, &policy.sender)
            .unwrap_or(false);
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
        let dkim_signatures: Vec<DkimSignatureCoverage> = map
            .get("bimiSelectorDkimSignatures")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let obj = item.as_object()?;
                        let domain = obj.get("d")?.as_str()?.to_owned();
                        let selector = obj.get("s").and_then(|v| v.as_str()).map(str::to_owned);
                        let b_prefix = obj.get("b").and_then(|v| v.as_str()).map(str::to_owned);
                        Some(DkimSignatureCoverage {
                            domain,
                            selector,
                            b_prefix,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        match evaluate_eligibility(&EligibilityInput {
            policy: &policy,
            bimi_selector,
            bimi_selector_dkim_domains: &dkim_domains,
            bimi_selector_dkim_signatures: &dkim_signatures,
            show_sender_logos: store.show_sender_logos().unwrap_or(false),
        }) {
            Some(target) => ProbeEligibility::Eligible {
                target,
                authenticated_sender: stored_sender,
            },
            None => ProbeEligibility::Ineligible { folder_junk: false },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_batch(
        store: &Store,
        message_cache: &Arc<Mutex<BoundedMap<(String, String), CachedUiLogo>>>,
        undecodable_digests: &Arc<Mutex<BoundedMap<[u8; 32], ()>>>,
        start_gen: u64,
        start_policy_epoch: u64,
        is_cancelled: &dyn Fn() -> bool,
        on_ready: &Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync>,
        probes: Vec<(RowProbe, u64, String)>,
        resolved: &ResolvedBimi,
        force_folder_junk: bool,
    ) {
        if is_cancelled() {
            return;
        }
        let mut png_opt = if resolved.status == BimiStatus::Ok {
            let Some(png) = &resolved.rgba_png else {
                return;
            };
            Some(png.clone())
        } else if resolved.status == BimiStatus::None {
            None
        } else {
            return;
        };
        let mut digest = png_opt.as_deref().map(png_digest).unwrap_or([0u8; 32]);
        if png_opt.is_some()
            && undecodable_digests
                .lock()
                .ok()
                .is_some_and(|mut ud| ud.get(&digest).is_some())
        {
            png_opt = None;
            digest = [0u8; 32];
        }
        let verified = png_opt.is_some() && resolved.verified;
        let verified_org = if verified {
            resolved.verified_org.clone()
        } else {
            String::new()
        };
        let mut updates = Vec::new();
        if let Ok(mut mc) = message_cache.lock() {
            if is_cancelled() {
                return;
            }
            for (p, msg_stamp, auth_sender) in probes {
                let norm_auth = auth_sender.trim().to_ascii_lowercase();
                if png_opt.is_some()
                    && (norm_auth.is_empty()
                        || p.sender_address.trim().to_ascii_lowercase() != norm_auth)
                {
                    continue;
                }
                let stamp_sender = if norm_auth.is_empty() {
                    p.sender_address.as_str()
                } else {
                    norm_auth.as_str()
                };
                // Skip only messages whose own effective stamp changed or whose
                // transaction is mid-commit (checked before & after stamp read).
                if store.is_bimi_message_pending(&p.account, &p.message_id)
                    || store.bimi_effective_stamp(&p.account, &p.message_id, stamp_sender)
                        != msg_stamp
                    || store.is_bimi_message_pending(&p.account, &p.message_id)
                {
                    continue;
                }
                let probe_junk = force_folder_junk
                    || is_bimi_junk_folder(
                        &p.folder,
                        &p.folder_name,
                        &p.folder_role,
                        p.provider,
                    );
                let had_positive = mc
                    .get(&(p.account.clone(), p.message_id.clone()))
                    .is_some_and(|prev| prev.rgba_png.is_some());
                mc.insert(
                    (p.account.clone(), p.message_id.clone()),
                    CachedUiLogo {
                        rgba_png: png_opt.clone(),
                        png_digest: digest,
                        verified,
                        verified_org: verified_org.clone(),
                        sender_address: norm_auth.clone(),
                        folder_junk: probe_junk,
                        expires_at: resolved.expires_at,
                        invalidation_gen: start_gen,
                        policy_epoch: start_policy_epoch,
                        message_stamp: msg_stamp,
                    },
                );
                // Always emit positive updates, and emit explicit removal updates
                // whenever `png_opt.is_none()` (including when a message became
                // ineligible after previously showing a logo, or on reprobe).
                if png_opt.is_some() || had_positive || msg_stamp > 0 {
                    updates.push(UiLogoUpdate {
                        account: p.account,
                        message_id: p.message_id,
                        sender_address: if png_opt.is_some() {
                            norm_auth
                        } else {
                            String::new()
                        },
                        rgba_png: png_opt.clone(),
                        verified,
                        verified_org: verified_org.clone(),
                        message_stamp: msg_stamp,
                        expires_at: resolved.expires_at,
                    });
                }
            }
        }
        if !updates.is_empty() && !is_cancelled() {
            on_ready(updates, start_gen);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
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
    use crate::pictures::{authorship, AuthHeader, AuthHeaderKind, PolicyInput, ReceivingProvider};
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
        fn lookup_txt(
            &self,
            name: &str,
            cancelled: &dyn Fn() -> bool,
        ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
            if cancelled() {
                return Err(DnsError::Cancelled);
            }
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
        paths: Arc<Mutex<Vec<String>>>,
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
            let paths = Arc::new(Mutex::new(Vec::<String>::new()));
            let paths_bg = paths.clone();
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
                            if let Ok(mut g) = paths_bg.lock() {
                                g.push(path.to_owned());
                            }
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
                            tls.conn.send_close_notify();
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
                paths,
                stop,
                handle: Some(handle),
            }
        }
        fn url(&self, path: &str) -> String {
            // Use explicit IPv4 loopback matching TcpListener::bind("127.0.0.1:0")
            // so Windows never stalls ~2s trying IPv6 [::1] before falling back.
            format!("https://127.0.0.1:{}{path}", self.port)
        }
        fn fetch_count(&self) -> usize {
            self.fetches.load(Ordering::SeqCst)
        }
        fn requested_paths(&self) -> Vec<String> {
            self.paths.lock().unwrap().clone()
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
        fn get_https(
            &self,
            url: &str,
            max_bytes: usize,
            cancelled: &dyn Fn() -> bool,
        ) -> std::result::Result<Vec<u8>, FetchError> {
            if cancelled() {
                return Err(FetchError::Transient("cancelled".into()));
            }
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
        let ca = TestCaFixture::new("DmarcPassMVA");
        let anchors = vec![ca.anchor()];
        let now: i64 = 1_765_000_000;

        let clean_crl = ca.sign_crl(&[999], (2025, 12, 1), (2025, 12, 20));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = MockHttpsServer::start(crl_routes);

        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            101,
            Some(&crl_server.url("/clean.crl")),
        );
        let cmc_pem = ca.issue_leaf_with_crl(
            "cmc.example",
            "CMC Brand LLC",
            "Prior Use Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            102,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        routes.insert("/cmc.pem".into(), cmc_pem.into_bytes());
        let server = MockHttpsServer::start(routes);

        struct Combined<'a>(&'a MockHttpsServer, &'a MockHttpsServer);
        impl HttpFetcher for Combined<'_> {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let fetcher = Combined(&crl_server, &server);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/vmc.pem")),
            86400,
        );
        dns.insert("_dmarc.cmc.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.cmc.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/cmc.pem")),
            86400,
        );
        dns.insert("_dmarc.nocert.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.nocert.example",
            &format!("v=BIMI1; l={}", server.url("/logo.svg")),
            86400,
        );

        // 1. Valid VMC + aligned DKIM pass + enforcing DMARC -> logo AND checkmark.
        let policy = base_policy(
            "billing@acme.example",
            Some("mx.google.com; spf=pass; dkim=pass header.d=acme.example; dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=acme.example"),
        );
        let target = evaluate_eligibility(&EligibilityInput {
            policy: &policy,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .expect("authenticated aligned DKIM + DMARC pass must be eligible");
        let res = resolve_domain_with(&store, &target, &dns, &fetcher, &anchors, now);
        assert_eq!(res.status, BimiStatus::Ok);
        assert!(res.rgba_png.as_ref().is_some_and(|b| !b.is_empty()));
        assert!(res.verified, "valid VMC must show logo and checkmark");
        assert_eq!(res.mark_kind, MarkKind::Vmc);

        // 2. Valid CMC + aligned DKIM pass -> logo WITHOUT checkmark.
        let cmc_policy = base_policy(
            "billing@cmc.example",
            Some("mx.google.com; spf=pass; dkim=pass header.d=cmc.example; dmarc=pass header.from=cmc.example"),
        );
        let cmc_target = evaluate_eligibility(&EligibilityInput {
            policy: &cmc_policy,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .unwrap();
        let res_cmc = resolve_domain_with(&store, &cmc_target, &dns, &fetcher, &anchors, now);
        assert_eq!(res_cmc.status, BimiStatus::Ok);
        assert!(res_cmc.rgba_png.as_ref().is_some_and(|b| !b.is_empty()));
        assert!(!res_cmc.verified, "valid CMC must show logo without checkmark");
        assert_eq!(res_cmc.mark_kind, MarkKind::Cmc);

        // 3. Domain with no a= certificate -> initials (BimiStatus::None), zero logo fetch.
        let fetches_before = server.fetch_count();
        let nocert_policy = base_policy(
            "billing@nocert.example",
            Some("mx.google.com; spf=pass; dkim=pass header.d=nocert.example; dmarc=pass header.from=nocert.example"),
        );
        let nocert_target = evaluate_eligibility(&EligibilityInput {
            policy: &nocert_policy,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .unwrap();
        let res_nocert = resolve_domain_with(&store, &nocert_target, &dns, &fetcher, &anchors, now);
        assert_eq!(res_nocert.status, BimiStatus::None, "no a= cert must show initials");
        assert!(res_nocert.rgba_png.is_none());
        assert!(!res_nocert.verified);
        assert_eq!(server.fetch_count(), fetches_before, "missing a= cert must not fetch SVG");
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
            Some("mx.google.com; dkim=pass header.d=none.example; dmarc=pass header.from=none.example"),
        );
        let target_none = evaluate_eligibility(&EligibilityInput {
            policy: &p_none,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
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
            Some("mx.google.com; dkim=pass header.d=acme.example; dmarc=fail (p=REJECT dis=REJECT) header.from=acme.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_fail,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .is_none());

        let p_missing = base_policy("hi@acme.example", None);
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_missing,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .is_none());

        let p_unaligned = base_policy(
            "spoof@bank.example",
            Some("mx.google.com; dkim=pass header.d=attacker.example; dmarc=pass header.from=attacker.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_unaligned,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .is_none());

        let mut p_junk = base_policy(
            "hi@acme.example",
            Some("mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example"),
        );
        p_junk.is_junk = true;
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_junk,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .is_none());

        let mut p_blocked = base_policy(
            "hi@acme.example",
            Some("mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example"),
        );
        p_blocked.sender_blocked = true;
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_blocked,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .is_none());

        let p_forged = base_policy(
            "hi@acme.example",
            Some("forged.attacker.test; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example"),
        );
        assert!(evaluate_eligibility(&EligibilityInput {
            policy: &p_forged,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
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
        let ca = TestCaFixture::new("CacheMVA");
        let anchors = vec![ca.anchor()];
        let vmc_pem = ca.issue_leaf(
            "cached.example",
            "Cached Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = MockHttpsServer::start(routes);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.cached.example", "v=DMARC1; p=quarantine; pct=100", 86400);
        dns.insert(
            "default._bimi.cached.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/vmc.pem")),
            86400,
        );
        let target = EligibleTarget {
            from_domain: "cached.example".into(),
            org_domain: "cached.example".into(),
            selector: "default".into(),
            cache_key: "cached.example|default".into(),
        };
        let now = 1_765_000_000;
        let r1 = resolve_domain_with(&store, &target, &dns, &server, &anchors, now);
        assert_eq!(r1.status, BimiStatus::Ok);
        let fetches_after_first = server.fetch_count();
        assert_eq!(fetches_after_first, 1, "must fetch ONLY VMC once (never l=)");
        let dns_after_first = dns.count();
        assert!(dns_after_first >= 2);

        let r2 = resolve_domain_with(&store, &target, &dns, &server, &anchors, now + 60);
        assert_eq!(r2.status, BimiStatus::Ok);
        assert_eq!(server.fetch_count(), fetches_after_first);
        assert_eq!(dns.count(), dns_after_first);

        let neg_target = EligibleTarget {
            from_domain: "nobimi.example".into(),
            org_domain: "nobimi.example".into(),
            selector: "default".into(),
            cache_key: "nobimi.example|default".into(),
        };
        let mut dns_neg = MockDns::new();
        dns_neg.insert("_dmarc.nobimi.example", "v=DMARC1; p=reject; pct=100", 86400);
        let n1 = resolve_domain_with(&store, &neg_target, &dns_neg, &server, &anchors, now);
        assert_eq!(n1.status, BimiStatus::None);
        let neg_dns_calls = dns_neg.count();
        assert!(neg_dns_calls >= 2);
        let n2 = resolve_domain_with(&store, &neg_target, &dns_neg, &server, &anchors, now + 60);
        assert_eq!(n2.status, BimiStatus::None);
        assert_eq!(dns_neg.count(), neg_dns_calls, "negative result must be cached");
    }

    #[test]
    fn tdd_setting_off_performs_zero_lookups() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("SettingOffMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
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
                        "value": "mx.google.com; spf=pass; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let vmc_pem = ca.issue_leaf(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns_inner = MockDns::new();
        dns_inner.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns_inner.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/vmc.pem")),
            86400,
        );
        let dns = Arc::new(dns_inner);

        assert!(store.show_sender_logos().unwrap(), "default must be ON");
        store.set_show_sender_logos(false).unwrap();
        assert!(!store.show_sender_logos().unwrap());

        let delivered = Arc::new(AtomicUsize::new(0));
        let delivered_bg = delivered.clone();
        let worker = Worker::with_backends_and_anchors(
            store.clone(),
            dns.clone(),
            server.clone(),
            anchors,
            Arc::new(move |u, _| {
                delivered_bg.fetch_add(u.len(), Ordering::SeqCst);
            }),
        );
        let probe = RowProbe {
            account: acct.into(),
            message_id: "m1".into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "hi@acme.example".into(),
            network_allowed: true,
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
        assert_eq!(server.fetch_count(), 1, "setting ON must fetch ONLY the VMC (never l=)");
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
            Some(VALID_SVG),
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
            Some(VALID_SVG),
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
            Some(VALID_SVG),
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
            Some(VALID_SVG),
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
            Some(VALID_SVG),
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
            Some(VALID_SVG),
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
            ..Default::default()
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
                sender_address: "billing@acme.example".into(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Acme Corporation".into(),
                message_stamp: 0,
                expires_at: i64::MAX,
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
        let ca = TestCaFixture::new("DedupMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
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
                            "value": "mx.google.com; spf=pass; dkim=pass header.d=acme.example; dmarc=pass (p=REJECT) header.from=acme.example",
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

        let vmc_pem = ca.issue_leaf(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/vmc.pem")),
            86400,
        );
        let dns = Arc::new(dns);

        let delivered: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let delivered_bg = delivered.clone();
        let worker = Worker::with_backends_and_anchors(
            store,
            dns.clone(),
            server.clone(),
            anchors,
            Arc::new(move |updates, _| {
                let mut g = delivered_bg.lock().unwrap();
                for u in updates {
                    if u.rgba_png.is_some() {
                        g.insert(u.message_id);
                    }
                }
            }),
        );

        let mut probes: Vec<RowProbe> = (0..10)
            .map(|i| RowProbe {
                account: acct.into(),
                message_id: format!("auth-{i}"),
                folder: "INBOX".into(),
                folder_name: String::new(),
                folder_role: "inbox".into(),
                provider: ReceivingProvider::Gmail,
                sender_address: "billing@acme.example".into(),
                network_allowed: true,
            })
            .collect();
        probes.push(RowProbe {
            account: acct.into(),
            message_id: "spoof-1".into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "billing@acme.example".into(),
            network_allowed: true,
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
            "10 messages + scroll re-enqueue from same domain must fetch VMC exactly ONCE (never l=)"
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
            let out = maktab_kit::update::command_without_console(exe)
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

        // Register the bundled fonts before building the UI, as the app does,
        // so the first layout is measured with the interface typeface.
        crate::i18n::register_bundled_fonts();
        let ui = Desktop::new().unwrap();
        let (w, h) = (1180u32, 740u32);
        let win = LAST_WIN
            .with(|c| c.borrow().clone())
            .expect("PixelPlatform must create MinimalSoftwareWindow");
        win.set_size(slint::PhysicalSize::new(w, h));

        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_account_name("alex@gmail.com".into());
        ui.set_account_provider("Gmail".into());
        ui.set_folders(crate::workspace::model(vec![Nav {
            id: "INBOX".into(),
            name: "Inbox".into(),
            icon_index: 0,
            unread: 0,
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
            ..Default::default()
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
        ws.seed_test_bimi_detail("a1", "m-pixel", "billing@acme.example");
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
        // Scan strictly below the 83px titlebar + command ribbon (`y = 90..h`) so
        // toolbar icons never pollute list-row / reading-header pixel assertions.
        let color_stats = |rgba: &[u8], x0: u32, x1: u32, y0: u32, y1: u32| -> (usize, f64, usize, f64) {
            let (mut red, mut red_x, mut blue, mut blue_x) = (0usize, 0f64, 0usize, 0f64);
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    let i = ((y * w + x) * 4) as usize;
                    let (r, g, b) = (rgba[i], rgba[i + 1], rgba[i + 2]);
                    if r > 170 && g < 90 && b < 90 {
                        red += 1;
                        red_x += x as f64;
                    }
                    if b > 180 && r < 90 && g > 70 && g < 170 {
                        blue += 1;
                        blue_x += x as f64;
                    }
                }
            }
            (
                red,
                if red > 0 { red_x / red as f64 } else { 0.0 },
                blue,
                if blue > 0 { blue_x / blue as f64 } else { 0.0 },
            )
        };
        let diff_bbox = |a: &[u8], b: &[u8], x0: u32, x1: u32, y0: u32, y1: u32| -> Option<(u32, u32, u32, u32)> {
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (u32::MAX, 0u32, u32::MAX, 0u32);
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    let i = ((y * w + x) * 4) as usize;
                    if a[i..i + 4] != b[i..i + 4] {
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                    }
                }
            }
            (min_x <= max_x).then_some((min_x, max_x, min_y, max_y))
        };

        let rendered = render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap();
        let png = encode_rendered_png(&rendered).unwrap();

        // Exercise ALL FOUR combinations: EN (LTR) + AR (RTL) × Light + Dark,
        // with real Arabic fixture text in AR modes, asserting absolute avatar
        // bounds, mirrored badge position, zero surrounding text shift, and
        // exact pixel restoration on badge removal.
        let cases = [
            (crate::i18n::Lang::En, false, false, "LTR-Light", "Acme Corp", "Your statement is ready", "Acme Corporation"),
            (crate::i18n::Lang::En, false, true,  "LTR-Dark",  "Acme Corp", "Your statement is ready", "Acme Corporation"),
            (crate::i18n::Lang::Ar, true,  false, "RTL-Light", "شركة أكمي", "كشف الحساب جاهز",        "شركة أكمي"),
            (crate::i18n::Lang::Ar, true,  true,  "RTL-Dark",  "شركة أكمي", "كشف الحساب جاهز",        "شركة أكمي"),
        ];
        for (lang, rtl, dark, tag, sender_name, subj, org_name) in cases {
            let _lang_guard = crate::i18n::test_support::ScopedLang::new(lang);
            crate::i18n::apply_ui_lang(&ui);
            ui.set_rtl(rtl);
            ui.global::<crate::Dir>().set_rtl(rtl);
            ui.set_dark(dark);
            ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
            ui.set_subject(subj.into());
            ui.set_sender(sender_name.into());
            let rm_case = std::rc::Rc::new(slint::VecModel::from(vec![Row {
                title: subj.into(),
                subtitle: sender_name.into(),
                meta: "10:24".into(),
                unread: true,
                preview: if rtl { "شكرًا لدفعتك." } else { "Thank you for your payment." }.into(),
                count: 1,
                child: false,
                expanded: false,
                chips: crate::workspace::model(vec![]),
                initials: sender_initials(sender_name, "billing@acme.example").into(),
                avatar_hue: 0,
                logo: slint::Image::default(),
                has_logo: false,
                verified: false,
                verified_org: "".into(),
                ..Default::default()
            }]));
            ws.seed_test_bimi_rows(
                vec![crate::store::Entry {
                    id: "m-pixel".into(),
                    title: subj.into(),
                    subtitle: sender_name.into(),
                    address: "billing@acme.example".into(),
                    folder: "INBOX".into(),
                    ..Default::default()
                }],
                rm_case,
                &ui,
            );
            ws.seed_test_bimi_detail("a1", "m-pixel", "billing@acme.example");
            ui.set_sender_logo(slint::Image::default());
            ui.set_sender_has_logo(false);
            ui.set_sender_verified(false);
            ui.set_sender_verified_org("".into());

            // In w=1180: LTR list is x=278..602, reading is x=612..1180;
            //            RTL reading is x=0..568, list is x=578..902.
            let (list_x0, list_x1, read_x0, read_x1) = if rtl {
                (578u32, 902u32, 0u32, 568u32)
            } else {
                (278u32, 602u32, 612u32, w)
            };

            let before = render_frame(&win);
            let (l_r0, _, l_b0, _) = color_stats(&before, list_x0, list_x1, 90, h);
            let (r_r0, _, r_b0, _) = color_stats(&before, read_x0, read_x1, 90, h);
            assert_eq!((l_r0, l_b0), (0, 0), "{tag}: list initials must have 0 logo/badge pixels");
            assert_eq!((r_r0, r_b0), (0, 0), "{tag}: reading initials must have 0 logo/badge pixels");

            ws.apply_bimi_updates(
                vec![UiLogoUpdate {
                    account: "a1".into(),
                    message_id: "m-pixel".into(),
                    sender_address: "billing@acme.example".into(),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: org_name.into(),
                    message_stamp: 0,
                    expires_at: i64::MAX,
                }],
                0,
                &ui,
            );
            let after = render_frame(&win);
            let (l_red, l_red_x, l_blue, l_blue_x) = color_stats(&after, list_x0, list_x1, 90, h);
            let (r_red, r_red_x, r_blue, r_blue_x) = color_stats(&after, read_x0, read_x1, 90, h);
            assert!(l_red > 100 && l_blue > 20, "{tag}: list must show logo+badge: red={l_red} blue={l_blue}");
            assert!(r_red > 100 && r_blue > 20, "{tag}: reading pane must show logo+badge: red={r_red} blue={r_blue}");

            // Mirrored badge position: LTR badge sits at bottom-right (blue_x > red_x);
            // RTL badge sits at bottom-left (blue_x < red_x).
            if rtl {
                assert!(l_blue_x < l_red_x, "{tag}: RTL list badge must mirror left of logo ({l_blue_x:.1} < {l_red_x:.1})");
                assert!(r_blue_x < r_red_x, "{tag}: RTL reading badge must mirror left of logo ({r_blue_x:.1} < {r_red_x:.1})");
            } else {
                assert!(l_blue_x > l_red_x, "{tag}: LTR list badge must sit right of logo ({l_blue_x:.1} > {l_red_x:.1})");
                assert!(r_blue_x > r_red_x, "{tag}: LTR reading badge must sit right of logo ({r_blue_x:.1} > {r_red_x:.1})");
            }

            // Absolute avatar bounds AND unchanged surrounding text geometry!
            let (lx0, lx1, ly0, ly1) = diff_bbox(&before, &after, list_x0, list_x1, 90, h)
                .expect("list diff bbox");
            assert!(
                lx1 - lx0 <= 40 && ly1 - ly0 <= 40,
                "{tag}: list text geometry shifted! bbox=({lx0}..={lx1}, {ly0}..={ly1})"
            );
            let (rx0, rx1, ry0, ry1) = diff_bbox(&before, &after, read_x0, read_x1, 90, h)
                .expect("reading diff bbox");
            assert!(
                rx1 - rx0 <= 44 && ry1 - ry0 <= 44,
                "{tag}: reading text geometry shifted! bbox=({rx0}..={rx1}, {ry0}..={ry1})"
            );
            if rtl {
                // 96px RTL row (y≈124..=220) vertically centers the 36px avatar slot (y≈154..=190).
                assert!(lx0 >= 845 && lx1 <= 900 && ly0 >= 125 && ly1 <= 195, "{tag}: RTL list avatar out of bounds: ({lx0}..={lx1}, {ly0}..={ly1})");
                assert!(rx0 >= 490 && rx1 <= 560 && ry0 >= 95 && ry1 <= 185, "{tag}: RTL reading avatar out of bounds: ({rx0}..={rx1}, {ry0}..={ry1})");
            } else {
                assert!(lx0 >= 280 && lx1 <= 335 && ly0 >= 125 && ly1 <= 185, "{tag}: LTR list avatar out of bounds: ({lx0}..={lx1}, {ly0}..={ly1})");
                assert!(rx0 >= 625 && rx1 <= 690 && ry0 >= 95 && ry1 <= 185, "{tag}: LTR reading avatar out of bounds: ({rx0}..={rx1}, {ry0}..={ry1})");
            }

            // Explicit removal clears BOTH surfaces back to the exact pre-logo frame!
            ws.apply_bimi_updates(
                vec![UiLogoUpdate {
                    account: "a1".into(),
                    message_id: "m-pixel".into(),
                    sender_address: String::new(),
                    rgba_png: None,
                    verified: false,
                    verified_org: String::new(),
                    message_stamp: 0,
                    expires_at: 0,
                }],
                0,
                &ui,
            );
            let removed = render_frame(&win);
            assert_eq!(removed, before, "{tag}: removal must restore exact pre-logo frame");
        }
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
        let vmc_strict = ca.issue_leaf(
            "strict-org.example",
            "Strict Org",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let vmc_lax = ca.issue_leaf(
            "lax-sp-org.example",
            "Lax Subdomain Org",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/strict.pem".into(), vmc_strict.into_bytes());
        routes.insert("/lax.pem".into(), vmc_lax.into_bytes());
        let server = MockHttpsServer::start(routes);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.strict-org.example", "v=DMARC1; p=reject; sp=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.strict-org.example",
            &format!("v=BIMI1; l=https://cdn.strict-org.example/logo.svg; a={}", server.url("/strict.pem")),
            86400,
        );
        // Org domain has p=reject, but sp=none for subdomains!
        dns.insert("_dmarc.lax-sp-org.example", "v=DMARC1; p=reject; sp=none; pct=100", 86400);
        dns.insert(
            "default._bimi.lax-sp-org.example",
            &format!("v=BIMI1; l=https://cdn.lax-sp-org.example/logo.svg; a={}", server.url("/lax.pem")),
            86400,
        );

        let p_strict = base_policy(
            "alerts@sub.strict-org.example",
            Some("mx.google.com; dkim=pass header.d=strict-org.example; dmarc=pass header.from=sub.strict-org.example"),
        );
        let t_strict = evaluate_eligibility(&EligibilityInput {
            policy: &p_strict,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .unwrap();
        let r_strict = resolve_domain_with(&store, &t_strict, &dns, &server, &anchors, now);
        assert_eq!(r_strict.status, BimiStatus::Ok);

        let p_lax = base_policy(
            "promo@sub.lax-sp-org.example",
            Some("mx.google.com; dkim=pass header.d=lax-sp-org.example; dmarc=pass header.from=sub.lax-sp-org.example"),
        );
        let t_lax = evaluate_eligibility(&EligibilityInput {
            policy: &p_lax,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .unwrap();
        let r_lax = resolve_domain_with(&store, &t_lax, &dns, &server, &anchors, now + 10);
        assert_eq!(r_lax.status, BimiStatus::None, "subdomain under org sp=none must get no logo");
        assert!(!r_lax.verified);
    }

    #[test]
    fn review_s2_dmarc_pass_for_different_from_domain_is_rejected() {
        let p_mismatch = base_policy(
            "billing@example.com",
            Some("mx.google.com; dkim=pass header.d=example.com; dmarc=pass header.from=other.example.com"),
        );
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_mismatch,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "header.from=other.example.com must not authorize billing@example.com"
        );

        let p_dup = base_policy(
            "billing@example.com",
            Some("mx.google.com; dkim=pass header.d=example.com; dmarc=pass header.from=other.example.com header.from=example.com"),
        );
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_dup,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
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
            Some("mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example"),
        );
        p_imp.from_name = "PayPal Support <security@paypal.com>".into();
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_imp,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "display-name impersonation must block BIMI logo"
        );

        let mut p_link = base_policy(
            "billing@acme.example",
            Some("mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example"),
        );
        p_link.html = r#"<a href="https://evil.example/steal">https://paypal.com/login</a>"#.into();
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_link,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "link domain mismatch must block BIMI logo"
        );

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("S3MVA");
        let anchors = Arc::new(vec![ca.anchor()]);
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
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();
        let vmc_pem = ca.issue_leaf(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/vmc.pem")),
            86400,
        );
        let worker = Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            server,
            anchors,
            Arc::new(|_, _| {}),
        );
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-junk-later".into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if worker
                .cached_for_message_with_sender(acct, "m-junk-later", "a@acme.example")
                .and_then(|c| c.rgba_png)
                .is_some()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(worker
            .cached_for_message_with_sender(acct, "m-junk-later", "a@acme.example")
            .and_then(|c| c.rgba_png)
            .is_some());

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
            worker
                .cached_for_message_with_sender(acct, "m-junk-later", "a@acme.example")
                .and_then(|c| c.rgba_png)
                .is_none(),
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
        let verified = verify_mark_certificate(pem.as_bytes(), "rfc9399.example", Some(VALID_SVG), now, &anchors)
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
        assert!(verify_mark_certificate(pem2.as_bytes(), "rfc9399.example", Some(VALID_SVG), now, &anchors).is_err());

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
        assert!(verify_mark_certificate(pem3.as_bytes(), "rfc9399.example", Some(VALID_SVG), now, &anchors).is_err());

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
        assert!(verify_mark_certificate(pem4.as_bytes(), "rfc9399.example", Some(VALID_SVG), now, &anchors).is_err());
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
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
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
        assert_eq!(r_rev.status, BimiStatus::None, "revoked cert must show initials (no logo)");
        assert!(r_rev.rgba_png.is_none(), "revoked cert must not return logo PNG");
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
        assert_eq!(r_dead.status, BimiStatus::Ok, "unreachable/unknown CRL shows certified logo without checkmark");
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
        let ca = TestCaFixture::new("P1MVA");
        let anchors = vec![ca.anchor()];
        let vmc_pem = ca.issue_leaf(
            "track.example",
            "Track Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/default.svg".into(), VALID_SVG.to_vec());
        routes.insert("/r1.svg".into(), VALID_SVG.to_vec());
        routes.insert("/r2.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = MockHttpsServer::start(routes);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.track.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.track.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/default.svg"), server.url("/vmc.pem")),
            86400,
        );
        dns.insert(
            "recipient1._bimi.track.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/r1.svg"), server.url("/vmc.pem")),
            86400,
        );
        dns.insert(
            "recipient2._bimi.track.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/r2.svg"), server.url("/vmc.pem")),
            86400,
        );

        let p = base_policy(
            "news@track.example",
            Some("mx.google.com; dkim=pass header.d=track.example; dmarc=pass header.from=track.example"),
        );
        let t1 = evaluate_eligibility(&EligibilityInput {
            policy: &p,
            bimi_selector: Some("v=BIMI1; s=recipient1;"),
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .unwrap();
        let t2 = evaluate_eligibility(&EligibilityInput {
            policy: &p,
            bimi_selector: Some("v=BIMI1; s=recipient2;"),
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .unwrap();
        assert_eq!(t1.selector, "default", "unsigned BIMI-Selector must fall back to default");
        assert_eq!(t2.selector, "default", "unsigned BIMI-Selector must fall back to default");
        let now = 1_765_000_000;
        let _ = resolve_domain_with(&store, &t1, &dns, &server, &anchors, now);
        let _ = resolve_domain_with(&store, &t2, &dns, &server, &anchors, now + 10);
        assert_eq!(server.fetch_count(), 1, "unsigned per-recipient selectors must reuse cached default (ONLY 1 VMC fetch, never l=)");

        // When DKIM-Signature covers bimi-selector with matching passing aligned d=, custom selector IS honored!
        let dkim_doms = vec!["track.example".to_owned()];
        let t_signed = evaluate_eligibility(&EligibilityInput {
            policy: &p,
            bimi_selector: Some("v=BIMI1; s=recipient1;"),
            bimi_selector_dkim_domains: &dkim_doms,
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .unwrap();
        assert_eq!(t_signed.selector, "recipient1");
    }

    #[test]
    fn review_p2_ask_before_pictures_gates_new_fetches_and_doh_filters_private_ips() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ca = TestCaFixture::new("P2MVA");
        let anchors = vec![ca.anchor()];
        let vmc_pem = ca.issue_leaf(
            "priv.example",
            "Priv Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = MockHttpsServer::start(routes);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.priv.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.priv.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/vmc.pem")),
            86400,
        );
        let target = EligibleTarget {
            from_domain: "priv.example".into(),
            org_domain: "priv.example".into(),
            selector: "default".into(),
            cache_key: "priv.example|default".into(),
        };
        let now = 1_765_000_000;

        // With Ask before downloading pictures ON: uncached domain performs 0 DNS and 0 HTTPS fetches
        store.set_ask_before_pictures(true).unwrap();
        let blocked = resolve_domain_with(&store, &target, &dns, &server, &anchors, now);
        assert_eq!(blocked.status, BimiStatus::Transient);
        assert_eq!(dns.count(), 0);
        assert_eq!(server.fetch_count(), 0);

        // Turn OFF to populate cache, then turn back ON -> cached logo IS still served with 0 fetches!
        store.set_ask_before_pictures(false).unwrap();
        let fetched = resolve_domain_with(&store, &target, &dns, &server, &anchors, now);
        assert_eq!(fetched.status, BimiStatus::Ok);
        assert_eq!(server.fetch_count(), 1);
        let dns_before = dns.count();

        store.set_ask_before_pictures(true).unwrap();
        let cached = resolve_domain_with(&store, &target, &dns, &server, &anchors, now + 30);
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
            fn lookup_txt(
                &self,
                name: &str,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                if cancelled() {
                    return Err(DnsError::Cancelled);
                }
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
        let ca = TestCaFixture::new("R1MVA");
        let anchors = Arc::new(vec![ca.anchor()]);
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

        let vmc_pem = ca.issue_leaf(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url("/vmc.pem")),
            86400,
        );
        let delivered = Arc::new(AtomicUsize::new(0));
        let del_bg = delivered.clone();
        let worker = Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            server,
            anchors,
            Arc::new(move |u, _| {
                del_bg.fetch_add(u.len(), Ordering::SeqCst);
            }),
        );
        let probe = RowProbe {
            account: acct.into(),
            message_id: "m-graph-1".into(),
            folder: "inbox".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Microsoft,
            sender_address: "hi@acme.example".into(),
            network_allowed: true,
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
                        "value": "spf=pass; dkim=pass header.d=acme.example; dmarc=pass action=none header.from=acme.example; compauth=pass reason=100",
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
            cert_url: String,
        }
        impl DnsResolver for FlakyDns {
            fn lookup_txt(
                &self,
                name: &str,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                if cancelled() {
                    return Err(DnsError::Cancelled);
                }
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
                        value: format!("v=BIMI1; l={}; a={}", self.logo_url, self.cert_url),
                        ttl: 86400,
                    }])
                } else {
                    Err(DnsError::NxDomain)
                }
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ca = TestCaFixture::new("R2FlakyMVA");
        let anchors = vec![ca.anchor()];
        let vmc_pem = ca.issue_leaf(
            "flaky.example",
            "Flaky Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = MockHttpsServer::start(routes);
        let dns = FlakyDns {
            calls: AtomicUsize::new(0),
            logo_url: server.url("/logo.svg"),
            cert_url: server.url("/vmc.pem"),
        };
        let target = EligibleTarget {
            from_domain: "flaky.example".into(),
            org_domain: "flaky.example".into(),
            selector: "default".into(),
            cache_key: "flaky.example|default".into(),
        };
        let now = 1_765_000_000;
        let r1 = resolve_domain_with(&store, &target, &dns, &server, &anchors, now);
        assert_eq!(r1.status, BimiStatus::Transient);
        assert!(
            r1.expires_at - now <= 120,
            "transient DNS failure must not have 1-day sticky expiry (got {}s)",
            r1.expires_at - now
        );
        let r2 = resolve_domain_with(&store, &target, &dns, &server, &anchors, now + 121);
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
                ..Default::default()
            },
            Row {
                title: "Two".into(), subtitle: "Beta".into(), meta: "09:00".into(), unread: false,
                preview: "".into(), count: 1, child: false, expanded: false, chips: crate::workspace::model(vec![]),
                initials: "B".into(), avatar_hue: 1, logo: slint::Image::default(), has_logo: false,
                verified: false, verified_org: "".into(),
                ..Default::default()
            },
        ]));
        w.seed_test_bimi_rows(
            vec![
                crate::store::Entry { id: "m1".into(), title: "One".into(), subtitle: "Alpha".into(), address: "a@alpha.example".into(), folder: "INBOX".into(), ..Default::default() },
                crate::store::Entry { id: "m2".into(), title: "Two".into(), subtitle: "Beta".into(), address: "b@beta.example".into(), folder: "INBOX".into(), ..Default::default() },
            ],
            rm.clone(),
            &ui,
        );
        // Same invalidation generation (0): out-of-order m2 then m1 BOTH apply!
        w.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a1".into(),
                message_id: "m2".into(),
                sender_address: "b@beta.example".into(),
                rgba_png: Some(png.clone()),
                verified: false,
                verified_org: String::new(),
                message_stamp: 0,
                expires_at: i64::MAX,
            }],
            0,
            &ui,
        );
        w.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a1".into(),
                message_id: "m1".into(),
                sender_address: "a@alpha.example".into(),
                rgba_png: Some(png.clone()),
                verified: false,
                verified_org: String::new(),
                message_stamp: 0,
                expires_at: i64::MAX,
            }],
            0,
            &ui,
        );
        assert!(rm.row_data(1).unwrap().has_logo, "row m2 must have logo");
        assert!(rm.row_data(0).unwrap().has_logo, "out-of-order row m1 in same generation must NOT be dropped");

        // Invalidate (simulating full reset): visible rows clear immediately AND stale gen=0 update is dropped!
        w.invalidate_bimi_messages(&ui);
        assert!(!rm.row_data(0).unwrap().has_logo, "invalidation must immediately clear visible row logos");
        assert!(!rm.row_data(1).unwrap().has_logo);
        w.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a1".into(),
                message_id: "m1".into(),
                sender_address: "a@alpha.example".into(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Stale".into(),
                message_stamp: 0,
                expires_at: i64::MAX,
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
                folder_name: String::new(),
                folder_role: "inbox".into(),
                provider: ReceivingProvider::Gmail,
                sender_address: "x@y.example".into(),
                network_allowed: true,
            })
            .collect();
        worker.enqueue(huge_burst);
        let q_len = worker.queue.0.lock().unwrap().pending.len();
        assert!(q_len <= MAX_PENDING_QUEUE, "pending queue must stay <= {MAX_PENDING_QUEUE}, got {q_len}");
        assert!(worker.message_cache.lock().unwrap().len() <= MAX_MESSAGE_CACHE);
        assert!(worker.domain_cache.lock().unwrap().len() <= MAX_DOMAIN_CACHE);
    }

    // -----------------------------------------------------------------------
    // Round-2 Review Fixes (Items 1-9) — TDD Regression Suite
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r2_1_no_deadlock_between_enqueue_and_deliver_batch() {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let tmp = tempfile::tempdir().unwrap();
            let store = Arc::new(Store::open(tmp.path()).unwrap());
            let acct = "acct-dl";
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
            for i in 0..8 {
                store
                    .ingest(
                        acct,
                        &format!("dl-{i}"),
                        serde_json::json!({
                            "id": format!("dl-{i}"), "folder": "INBOX", "subject": "Hi",
                            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                            "receivedDateTime": "2026-12-10T10:00:00Z",
                            "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                            "authHeaders": [{
                                "kind": "auth",
                                "value": "mx.google.com; spf=pass; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                                "aboveBoundary": true
                            }]
                        }),
                        &[],
                    )
                    .unwrap();
            }
            let ca = TestCaFixture::new("DeadlockMVA");
            let anchors = Arc::new(vec![ca.anchor()]);
            let vmc_pem = ca.issue_leaf(
                "acme.example",
                "Acme Corp",
                "Registered Mark",
                VALID_SVG,
                (2024, 1, 1),
                (2028, 1, 1),
            );
            let mut routes = HashMap::new();
            routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
            let server = Arc::new(MockHttpsServer::start(routes));
            let mut dns = MockDns::new();
            dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
            dns.insert(
                "default._bimi.acme.example",
                &format!("v=BIMI1; l=https://cdn.acme.example/logo.svg; a={}", server.url("/vmc.pem")),
                86400,
            );
            let worker = Arc::new(Worker::with_backends_and_anchors(
                store.clone(),
                Arc::new(dns),
                server,
                anchors,
                Arc::new(|_, _| {}),
            ));
            let stop = Arc::new(AtomicBool::new(false));
            let w_enq = worker.clone();
            let stop_enq = stop.clone();
            let h_enq = std::thread::spawn(move || {
                let probes: Vec<RowProbe> = (0..8)
                    .map(|i| RowProbe {
                        account: acct.into(),
                        message_id: format!("dl-{i}"),
                        folder: "INBOX".into(),
                        folder_name: String::new(),
                        folder_role: "inbox".into(),
                        provider: ReceivingProvider::Gmail,
                        sender_address: "a@acme.example".into(),
                        network_allowed: true,
                    })
                    .collect();
                for i in 0..1200 {
                    if stop_enq.load(Ordering::Relaxed) {
                        break;
                    }
                    w_enq.enqueue(probes.clone());
                    let _ = w_enq.cached_for_message_with_sender(acct, "dl-0", "a@acme.example");
                    if i % 50 == 0 {
                        w_enq.invalidate_affected_messages(acct, &["dl-0".into()]);
                    }
                }
            });
            let w_del = worker.clone();
            let store_del = store.clone();
            let stop_del = stop.clone();
            let h_del = std::thread::spawn(move || {
                let resolved = ResolvedBimi {
                    status: BimiStatus::Ok,
                    rgba_png: Some(vec![1, 2, 3, 4]),
                    verified: true,
                    mark_kind: MarkKind::Vmc,
                    verified_org: "Acme".into(),
                    expires_at: now_unix_secs() + 3600,
                };
                let on_ready: Arc<dyn Fn(Vec<UiLogoUpdate>, u64) + Send + Sync> = Arc::new(|_, _| {});
                let probes = vec![(
                    RowProbe {
                        account: acct.into(),
                        message_id: "dl-0".into(),
                        folder: "INBOX".into(),
                        folder_name: String::new(),
                        folder_role: "inbox".into(),
                        provider: ReceivingProvider::Gmail,
                        sender_address: "a@acme.example".into(),
                        network_allowed: true,
                    },
                    0u64,
                    "a@acme.example".to_owned(),
                )];
                // Deliberately acquire `queue.0.lock()` inside `is_cancelled` (the exact
                // reverse lock path that used to AB-BA deadlock when `enqueue()` nested
                // `queue` -> `message_cache`): if `enqueue()` ever regresses to holding
                // `queue` while acquiring `message_cache`, this deadlocks immediately!
                let is_cancelled = || {
                    let (lock, _) = &*w_del.queue;
                    lock.lock().map(|q| q.shutdown).unwrap_or(true)
                };
                for _ in 0..1200 {
                    if stop_del.load(Ordering::Relaxed) {
                        break;
                    }
                    Worker::deliver_batch(
                        &store_del,
                        &w_del.message_cache,
                        &w_del.undecodable_digests,
                        0,
                        0,
                        &is_cancelled,
                        &on_ready,
                        probes.clone(),
                        &resolved,
                        false,
                    );
                }
            });
            let _ = h_enq.join();
            let _ = h_del.join();
            stop.store(true, Ordering::Relaxed);
            drop(worker);
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("DEADLOCK detected between enqueue() and deliver_batch()");
    }

    #[test]
    fn tdd_r2_2_requires_valid_mark_cert_and_aligned_dkim_pass() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ca = TestCaFixture::new("R2CertMVA");
        let rogue_ca = TestCaFixture::new("R2Rogue");
        let anchors = vec![ca.anchor()];
        let now: i64 = 1_765_000_000;

        // 1. SPF-only DMARC pass (no aligned DKIM pass) must NOT be eligible for any logo.
        let p_spf_only = base_policy(
            "billing@acme.example",
            Some("mx.google.com; spf=pass smtp.mailfrom=acme.example; dmarc=pass header.from=acme.example"),
        );
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_spf_only,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "SPF-only DMARC pass without aligned DKIM pass must not show logo"
        );

        // Unaligned DKIM pass + SPF DMARC pass must also be rejected.
        let p_unaligned_dkim = base_policy(
            "billing@acme.example",
            Some("mx.google.com; spf=pass; dkim=pass header.d=unrelated.example; dmarc=pass header.from=acme.example"),
        );
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_unaligned_dkim,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "unaligned dkim=pass must not authorize logo"
        );

        // Aligned DKIM pass via Gmail's header.i=@orgdomain is accepted.
        let p_gmail_i = base_policy(
            "alerts@mail.acme.example",
            Some("mx.google.com; dkim=pass header.i=@acme.example header.s=s1; dmarc=pass header.from=mail.acme.example"),
        );
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_gmail_i,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_some(),
            "aligned dkim=pass via header.i=@acme.example must be eligible"
        );

        // 2. No a= cert, expired cert, untrusted cert, and revoked CMC must all show initials.
        let revoked_crl = ca.sign_crl(&[555], (2025, 12, 1), (2025, 12, 20));
        let clean_crl = ca.sign_crl(&[999], (2025, 12, 1), (2025, 12, 20));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/revoked.crl".into(), revoked_crl);
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = MockHttpsServer::start(crl_routes);

        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        let expired_pem = ca.issue_leaf(
            "expired.example",
            "Expired Corp",
            "Registered Mark",
            VALID_SVG,
            (2020, 1, 1),
            (2022, 1, 1),
        );
        let untrusted_pem = rogue_ca.issue_leaf(
            "untrusted.example",
            "Rogue Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let revoked_cmc_pem = ca.issue_leaf_with_crl(
            "revcmc.example",
            "Revoked CMC LLC",
            "Prior Use Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            555,
            Some(&crl_server.url("/revoked.crl")),
        );
        let valid_vmc_pem = ca.issue_leaf_with_crl(
            "validvmc.example",
            "Valid VMC Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            556,
            Some(&crl_server.url("/clean.crl")),
        );
        let valid_cmc_pem = ca.issue_leaf_with_crl(
            "validcmc.example",
            "Valid CMC LLC",
            "Prior Use Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            557,
            Some(&crl_server.url("/clean.crl")),
        );
        let unknown_crl_vmc_pem = ca.issue_leaf_with_crl(
            "unkcrl.example",
            "Unknown CRL Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            558,
            Some(&crl_server.url("/missing-404.crl")),
        );
        routes.insert("/expired.pem".into(), expired_pem.into_bytes());
        routes.insert("/untrusted.pem".into(), untrusted_pem.into_bytes());
        routes.insert("/revcmc.pem".into(), revoked_cmc_pem.into_bytes());
        routes.insert("/validvmc.pem".into(), valid_vmc_pem.into_bytes());
        routes.insert("/validcmc.pem".into(), valid_cmc_pem.into_bytes());
        routes.insert("/unkcrl.pem".into(), unknown_crl_vmc_pem.into_bytes());
        let server = MockHttpsServer::start(routes);

        struct Dual<'a>(&'a MockHttpsServer, &'a MockHttpsServer);
        impl HttpFetcher for Dual<'_> {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let fetcher = Dual(&crl_server, &server);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.nocert.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert("default._bimi.nocert.example", &format!("v=BIMI1; l={}", server.url("/logo.svg")), 86400);
        for (dom, pem) in [
            ("expired.example", "/expired.pem"),
            ("untrusted.example", "/untrusted.pem"),
            ("revcmc.example", "/revcmc.pem"),
            ("validvmc.example", "/validvmc.pem"),
            ("validcmc.example", "/validcmc.pem"),
            ("unkcrl.example", "/unkcrl.pem"),
        ] {
            dns.insert(&format!("_dmarc.{dom}"), "v=DMARC1; p=reject; pct=100", 86400);
            dns.insert(
                &format!("default._bimi.{dom}"),
                &format!("v=BIMI1; l={}; a={}", server.url("/logo.svg"), server.url(pem)),
                86400,
            );
        }

        for dom in ["nocert.example", "expired.example", "untrusted.example", "revcmc.example"] {
            let target = EligibleTarget {
                from_domain: dom.into(),
                org_domain: dom.into(),
                selector: "default".into(),
                cache_key: format!("{dom}|default"),
            };
            let res = resolve_domain_with(&store, &target, &dns, &fetcher, &anchors, now);
            assert_eq!(
                res.status,
                BimiStatus::None,
                "{dom}: must show initials (BimiStatus::None) when cert is missing/expired/invalid/revoked"
            );
            assert!(res.rgba_png.is_none());
            assert!(!res.verified);
        }

        // Valid VMC -> logo + checkmark.
        let r_vmc = resolve_domain_with(
            &store,
            &EligibleTarget {
                from_domain: "validvmc.example".into(),
                org_domain: "validvmc.example".into(),
                selector: "default".into(),
                cache_key: "validvmc.example|default".into(),
            },
            &dns,
            &fetcher,
            &anchors,
            now,
        );
        assert_eq!(r_vmc.status, BimiStatus::Ok);
        assert!(r_vmc.rgba_png.is_some());
        assert!(r_vmc.verified);

        // Valid CMC -> logo, NO checkmark.
        let r_cmc = resolve_domain_with(
            &store,
            &EligibleTarget {
                from_domain: "validcmc.example".into(),
                org_domain: "validcmc.example".into(),
                selector: "default".into(),
                cache_key: "validcmc.example|default".into(),
            },
            &dns,
            &fetcher,
            &anchors,
            now,
        );
        assert_eq!(r_cmc.status, BimiStatus::Ok);
        assert!(r_cmc.rgba_png.is_some());
        assert!(!r_cmc.verified);
        assert_eq!(r_cmc.mark_kind, MarkKind::Cmc);

        // Unknown CRL -> documented policy: logo WITHOUT checkmark, short cache TTL.
        let r_unk = resolve_domain_with(
            &store,
            &EligibleTarget {
                from_domain: "unkcrl.example".into(),
                org_domain: "unkcrl.example".into(),
                selector: "default".into(),
                cache_key: "unkcrl.example|default".into(),
            },
            &dns,
            &fetcher,
            &anchors,
            now,
        );
        assert_eq!(r_unk.status, BimiStatus::Ok);
        assert!(r_unk.rgba_png.is_some());
        assert!(!r_unk.verified, "unknown CRL status must not award checkmark");
        assert!(
            r_unk.expires_at <= now + MIN_CRL_TTL_SECS,
            "unknown CRL status must use short re-check TTL"
        );
    }

    #[test]
    fn tdd_r2_3_ask_setting_cancels_inflight_lookup_before_next_request() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R2AskMVA");
        let anchors = vec![ca.anchor()];
        let vmc = ca.issue_leaf(
            "askcancel.example",
            "Ask Cancel Inc",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc.into_bytes());
        let server = MockHttpsServer::start(routes);

        struct AskFlippingDns {
            store: Arc<Store>,
            calls: AtomicUsize,
            logo_url: String,
            cert_url: String,
        }
        impl DnsResolver for AskFlippingDns {
            fn lookup_txt(
                &self,
                name: &str,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                if cancelled() {
                    return Err(DnsError::Cancelled);
                }
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Turn ON "Ask before downloading pictures" immediately after the first DNS query!
                    self.store.set_ask_before_pictures(true).unwrap();
                    Ok(vec![TxtRecord {
                        value: "v=DMARC1; p=reject; pct=100".into(),
                        ttl: 86400,
                    }])
                } else if name.contains("_bimi.") {
                    Ok(vec![TxtRecord {
                        value: format!("v=BIMI1; l={}; a={}", self.logo_url, self.cert_url),
                        ttl: 86400,
                    }])
                } else {
                    Err(DnsError::NxDomain)
                }
            }
        }
        let dns = AskFlippingDns {
            store: store.clone(),
            calls: AtomicUsize::new(0),
            logo_url: server.url("/logo.svg"),
            cert_url: server.url("/vmc.pem"),
        };
        let target = EligibleTarget {
            from_domain: "askcancel.example".into(),
            org_domain: "askcancel.example".into(),
            selector: "default".into(),
            cache_key: "askcancel.example|default".into(),
        };
        let res = resolve_domain_with(&store, &target, &dns, &server, &anchors, 1_765_000_000);
        assert_eq!(res.status, BimiStatus::Transient);
        assert_eq!(
            dns.calls.load(Ordering::SeqCst),
            1,
            "turning Ask ON after first DNS query must stop before second DNS query"
        );
        assert_eq!(server.fetch_count(), 0, "no HTTPS fetch may occur after Ask turns ON");

        // Now test mock DohTransport directly:
        // (a) Ask turns ON during first DoH endpoint failure -> fallback endpoint MUST NOT be queried.
        store.set_ask_before_pictures(false).unwrap();
        struct FallbackCancellingTransport {
            store: Arc<Store>,
            requests: AtomicUsize,
        }
        impl DohTransport for FallbackCancellingTransport {
            fn post_dns(
                &self,
                _endpoint: &str,
                _wire_query: &[u8],
            ) -> std::result::Result<Vec<u8>, String> {
                self.requests.fetch_add(1, Ordering::SeqCst);
                self.store.set_ask_before_pictures(true).unwrap();
                Err("primary timeout".into())
            }
        }
        let fb_transport = Arc::new(FallbackCancellingTransport {
            store: store.clone(),
            requests: AtomicUsize::new(0),
        });
        let doh_fb = DohDnsResolver::with_transport(fb_transport.clone());
        let fb_res = doh_fb.lookup_txt("_dmarc.cancel.example", &|| {
            store.ask_before_pictures().unwrap_or(false)
        });
        assert_eq!(fb_res, Err(DnsError::Cancelled));
        assert_eq!(
            fb_transport.requests.load(Ordering::SeqCst),
            1,
            "DoH fallback endpoint must NOT be contacted after Ask turns ON"
        );

        // (b) Ask turns ON after A query in lookup_ips -> AAAA query MUST NOT be sent.
        store.set_ask_before_pictures(false).unwrap();
        struct AToAaaaCancellingTransport {
            store: Arc<Store>,
            requests: AtomicUsize,
        }
        impl DohTransport for AToAaaaCancellingTransport {
            fn post_dns(
                &self,
                _endpoint: &str,
                wire_query: &[u8],
            ) -> std::result::Result<Vec<u8>, String> {
                self.requests.fetch_add(1, Ordering::SeqCst);
                self.store.set_ask_before_pictures(true).unwrap();
                // Return valid A record response (93.184.216.34)
                let mut resp = wire_query.to_vec();
                resp[2] = 0x81;
                resp[3] = 0x80;
                resp[6] = 0x00;
                resp[7] = 0x01;
                resp.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 93, 184, 216, 34]);
                Ok(resp)
            }
        }
        let ip_transport = Arc::new(AToAaaaCancellingTransport {
            store: store.clone(),
            requests: AtomicUsize::new(0),
        });
        let doh_ip = DohDnsResolver::with_transport(ip_transport.clone());
        let ip_res = doh_ip.lookup_ips("cdn.cancel.example", &|| {
            store.ask_before_pictures().unwrap_or(false)
        });
        assert_eq!(ip_res, Err(DnsError::Cancelled));
        assert_eq!(
            ip_transport.requests.load(Ordering::SeqCst),
            1,
            "AAAA query must NOT be sent after Ask turns ON during A query"
        );
    }

    #[test]
    fn tdd_r2_4_subdomain_beacon_uses_org_level_only() {
        // Round 3 Item 2 supersedes the per-day cap with total elimination:
        // even a SINGLE unique subdomain (`u1.example.test`, plus `u2..u4`) must emit
        // ZERO DNS names or HTTPS URLs beyond `_dmarc.example.test`,
        // `default._bimi.example.test`, and the org-level VMC URL.
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ca = TestCaFixture::new("R2SubMVA");
        let anchors = vec![ca.anchor()];
        let now: i64 = 1_765_000_000;

        let org_vmc = ca.issue_leaf(
            "example.test",
            "Beacon Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/org-vmc.pem".into(), org_vmc.into_bytes());
        routes.insert("/beacon-l.svg".into(), VALID_SVG.to_vec());
        let server = MockHttpsServer::start(routes);

        struct RecordingDns {
            records: HashMap<String, Vec<TxtRecord>>,
            queries: Mutex<Vec<String>>,
        }
        impl DnsResolver for RecordingDns {
            fn lookup_txt(
                &self,
                name: &str,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                if cancelled() {
                    return Err(DnsError::Cancelled);
                }
                self.queries.lock().unwrap().push(name.to_ascii_lowercase());
                self.records
                    .get(&name.to_ascii_lowercase())
                    .cloned()
                    .ok_or(DnsError::NxDomain)
            }
        }
        let mut records = HashMap::new();
        records.insert(
            "_dmarc.example.test".into(),
            vec![TxtRecord {
                value: "v=DMARC1; p=reject; sp=reject; pct=100".into(),
                ttl: 86400,
            }],
        );
        records.insert(
            "default._bimi.example.test".into(),
            vec![TxtRecord {
                value: format!(
                    "v=BIMI1; l={}; a={}",
                    server.url("/beacon-l.svg"),
                    server.url("/org-vmc.pem")
                ),
                ttl: 86400,
            }],
        );
        let dns = RecordingDns {
            records,
            queries: Mutex::new(Vec::new()),
        };

        for sub in ["u1", "u2", "u3", "u4"] {
            let dom = format!("{sub}.example.test");
            let p = base_policy(
                &format!("hi@{dom}"),
                Some(&format!(
                    "mx.google.com; dkim=pass header.d={dom}; dmarc=pass header.from={dom}"
                )),
            );
            let dkim_doms = vec![dom.clone()];
            let target = evaluate_eligibility(&EligibilityInput {
                policy: &p,
                bimi_selector: Some("v=BIMI1; s=tracker99;"),
                bimi_selector_dkim_domains: &dkim_doms,
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .unwrap();
            assert_eq!(target.selector, "default", "subdomains must never use sender-chosen selectors");
            assert_eq!(target.cache_key, "example.test|default|sub");
            let res = resolve_domain_with(&store, &target, &dns, &server, &anchors, now);
            assert_eq!(res.status, BimiStatus::Ok);
        }

        let queries = dns.queries.lock().unwrap().clone();
        assert_eq!(
            queries,
            vec![
                "_dmarc.example.test".to_owned(),
                "default._bimi.example.test".to_owned()
            ],
            "only org-level _dmarc and default._bimi may ever be queried: {queries:?}"
        );
        assert_eq!(
            server.requested_paths(),
            vec!["/org-vmc.pem".to_owned()],
            "only the org-level VMC URL may be fetched (never l= or subdomain URLs)"
        );
    }

    #[test]
    fn tdd_r2_5_public_only_filter_and_settings_disclosure() {
        // 1. Full PublicOnly IP filtering: CGNAT, IPv4-mapped IPv6 loopback, multicast, doc, 6to4, Teredo.
        assert!(
            filter_public_ips(&[IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))]).is_err(),
            "CGNAT 100.64.0.1 must be rejected by PublicOnly filter"
        );
        assert!(
            filter_public_ips(&["::ffff:127.0.0.1".parse::<IpAddr>().unwrap()]).is_err(),
            "IPv4-mapped IPv6 loopback must be rejected by PublicOnly filter"
        );
        assert!(
            filter_public_ips(&[IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1))]).is_err(),
            "multicast must be rejected"
        );
        assert!(
            filter_public_ips(&[IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))]).is_err(),
            "TEST-NET-1 documentation IP must be rejected"
        );
        assert!(
            filter_public_ips(&["2002:0a00:0001::1".parse::<IpAddr>().unwrap()]).is_err(),
            "6to4 IPv6 must be rejected"
        );
        assert!(
            filter_public_ips(&["2001:0::1".parse::<IpAddr>().unwrap()]).is_err(),
            "Teredo IPv6 must be rejected"
        );

        // 2. Actual routing behaviour of ConfiguredDnsResolver:
        //    default (bimi_use_doh = false) routes ONLY to system resolver;
        //    opt-in (bimi_use_doh = true) routes ONLY to DoH resolver.
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        assert!(!store.bimi_use_doh().unwrap(), "Cloudflare/Google DoH must be OFF by default");

        let mut sys_mock = MockDns::new();
        sys_mock.insert("_dmarc.route.example", "v=DMARC1; p=reject; pct=100", 600);
        let sys_mock = Arc::new(sys_mock);
        let mut doh_mock = MockDns::new();
        doh_mock.insert("_dmarc.route.example", "v=DMARC1; p=quarantine; pct=100", 600);
        let doh_mock = Arc::new(doh_mock);
        let cfg_dns = ConfiguredDnsResolver::with_resolvers(
            store.clone(),
            sys_mock.clone(),
            doh_mock.clone(),
        );

        let r_sys = cfg_dns.lookup_txt("_dmarc.route.example", &|| false).unwrap();
        assert_eq!(r_sys[0].value, "v=DMARC1; p=reject; pct=100");
        assert_eq!(sys_mock.count(), 1, "default must route to system DNS");
        assert_eq!(doh_mock.count(), 0, "default must NOT call DoH");

        store.set_bimi_use_doh(true).unwrap();
        let r_doh = cfg_dns.lookup_txt("_dmarc.route.example", &|| false).unwrap();
        assert_eq!(r_doh[0].value, "v=DMARC1; p=quarantine; pct=100");
        assert_eq!(sys_mock.count(), 1, "DoH ON must NOT call system DNS");
        assert_eq!(doh_mock.count(), 1, "DoH ON must route to DoH");

        // Persistence across reopen.
        drop(cfg_dns);
        drop(store);
        let reopened = Store::open(tmp.path()).unwrap();
        assert!(reopened.bimi_use_doh().unwrap(), "bimi_use_doh must persist across reopen");

        // 3. Actual DoH endpoint ordering behaviour: Cloudflare tried FIRST, Google ONLY on failure.
        struct OrderRecordingTransport {
            fail_first: bool,
            endpoints: Mutex<Vec<String>>,
        }
        impl DohTransport for OrderRecordingTransport {
            fn post_dns(&self, endpoint: &str, wire_query: &[u8]) -> std::result::Result<Vec<u8>, String> {
                let mut g = self.endpoints.lock().unwrap();
                g.push(endpoint.to_owned());
                if self.fail_first && g.len() == 1 {
                    return Err("cloudflare unreachable".into());
                }
                let mut resp = wire_query.to_vec();
                resp[2] = 0x81;
                resp[3] = 0x80;
                resp[6] = 0x00;
                resp[7] = 0x01;
                resp.extend_from_slice(&[0xC0, 0x0C, 0, 16, 0, 1, 0, 0, 0, 60]);
                let txt = b"v=DMARC1; p=reject; pct=100";
                resp.extend_from_slice(&((txt.len() + 1) as u16).to_be_bytes());
                resp.push(txt.len() as u8);
                resp.extend_from_slice(txt);
                Ok(resp)
            }
        }
        let ok_tr = Arc::new(OrderRecordingTransport {
            fail_first: false,
            endpoints: Mutex::new(Vec::new()),
        });
        let _ = DohDnsResolver::with_transport(ok_tr.clone())
            .lookup_txt("_dmarc.cf-first.example", &|| false)
            .unwrap();
        assert_eq!(
            *ok_tr.endpoints.lock().unwrap(),
            vec!["https://cloudflare-dns.com/dns-query".to_owned()],
            "when Cloudflare succeeds, Google must NOT be contacted"
        );
        let fb_tr = Arc::new(OrderRecordingTransport {
            fail_first: true,
            endpoints: Mutex::new(Vec::new()),
        });
        let _ = DohDnsResolver::with_transport(fb_tr.clone())
            .lookup_txt("_dmarc.cf-fallback.example", &|| false)
            .unwrap();
        assert_eq!(
            *fb_tr.endpoints.lock().unwrap(),
            vec![
                "https://cloudflare-dns.com/dns-query".to_owned(),
                "https://dns.google/dns-query".to_owned(),
            ],
            "Google must be queried ONLY after Cloudflare fails"
        );

        // 4. SystemDnsResolver honours cancellation immediately before OS calls.
        let sys = SystemDnsResolver;
        assert_eq!(sys.lookup_txt("_dmarc.example.com", &|| true), Err(DnsError::Cancelled));
        assert_eq!(sys.lookup_ips("example.com", &|| true), Err(DnsError::Cancelled));

        // 5. Windows proxy parser handles both flat and per-scheme formats.
        assert_eq!(
            parse_windows_proxy_server("proxy.corp:8080"),
            Some("http://proxy.corp:8080".into())
        );
        assert_eq!(
            parse_windows_proxy_server("http=10.0.0.1:8080;https=10.0.0.1:8443"),
            Some("http://10.0.0.1:8443".into())
        );

        // 6. Settings disclosure copy (EN + AR): system DNS default, Cloudflare-first / Google-fallback,
        //    proxy bypass, and About logos 1-hour unknown-CRL policy.
        let slint = std::fs::read_to_string("src/ui/desktop.slint").unwrap();
        assert!(!slint.contains("once per domain"));
        assert!(slint.contains("By default, verifies authenticated sender domains using your system DNS resolver"));
        assert!(slint.contains("to Cloudflare (1.1.1.1) first, and to Google (8.8.8.8) only if Cloudflare fails"));
        assert!(slint.contains("ignore your system proxy"));
        assert!(slint.contains("About logos") && slint.contains("expires after 1 hour so it can be re-checked when network lookups are allowed"));

        let ar_po = std::fs::read_to_string("assets/translations/ar/LC_MESSAGES/bareed-desktop.po").unwrap();
        assert!(!ar_po.contains("مرة واحدة لكل نطاق"));
        assert!(ar_po.contains("يتحقق افتراضيًا") && ar_po.contains("محلِّل DNS في النظام"));
        assert!(ar_po.contains("Cloudflare (1.1.1.1) أولًا") && ar_po.contains("Google (8.8.8.8) فقط إذا فشل Cloudflare"));
        assert!(ar_po.contains("حول الشعارات") && ar_po.contains("وتنتهي صلاحيته بعد ساعة واحدة"));
    }

    #[test]
    fn tdd_r2_6_unrelated_header_fetch_does_not_invalidate_other_row_logo() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-stamp";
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
        for (id, rem) in [("msg-a", "rem-a"), ("msg-b", "rem-b")] {
            store
                .ingest(
                    acct,
                    id,
                    serde_json::json!({
                        "id": id, "remote": rem, "folder": "INBOX", "subject": "Hello",
                        "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                        "receivedDateTime": "2026-12-10T10:00:00Z",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                        "authHeaders": [{
                            "kind": "auth",
                            "value": "mx.google.com; spf=pass; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                            "aboveBoundary": true
                        }]
                    }),
                    &[],
                )
                .unwrap();
        }
        let worker = Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        );
        // Seed msg-a in worker.message_cache as if it was just resolved.
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "msg-a".into()),
                CachedUiLogo {
                    png_digest: png_digest(&[1, 2, 3]),
                    rgba_png: Some(vec![1, 2, 3]),
                    verified: true,
                    verified_org: "Acme".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_message_stamp(acct, "msg-a"),
                },
            );
        }
        assert!(worker
            .cached_for_message_with_sender(acct, "msg-a", "a@acme.example")
            .is_some());
        assert!(
            worker
                .cached_for_message_with_sender(acct, "msg-a", "")
                .is_none(),
            "empty sender address must never wildcard-match a cached logo"
        );

        // Fetch headers for UNRELATED msg-b!
        store
            .cache_policy_headers(
                acct,
                "msg-b",
                "rem-b",
                &serde_json::json!({
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; spf=pass; dkim=pass header.d=other.example; dmarc=pass header.from=other.example",
                        "aboveBoundary": true
                    }],
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                }),
            )
            .unwrap();

        assert!(
            worker
                .cached_for_message_with_sender(acct, "msg-a", "a@acme.example")
                .is_some(),
            "header fetch for unrelated msg-b must NOT invalidate msg-a's cached logo"
        );

        // Updating msg-a itself (e.g. spamFlag=YES) MUST invalidate msg-a's cached logo.
        store
            .cache_policy_headers(
                acct,
                "msg-a",
                "rem-a",
                &serde_json::json!({
                    "spamFlag": "YES",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                }),
            )
            .unwrap();
        assert!(
            worker
                .cached_for_message_with_sender(acct, "msg-a", "a@acme.example")
                .is_none(),
            "updating msg-a itself must invalidate msg-a's cached logo"
        );
    }

    #[test]
    fn tdd_r2_7_bounded_map_is_real_lru_on_get_and_replace() {
        // 1. Read refreshes recency: insert A, insert B, read A, insert C -> A survives, B evicted.
        let mut bm: BoundedMap<&str, usize> = BoundedMap::new(2);
        bm.insert("A", 1);
        bm.insert("B", 2);
        assert_eq!(bm.get(&"A"), Some(&1));
        bm.insert("C", 3);
        assert_eq!(bm.get(&"A"), Some(&1), "A was read recently and must survive eviction");
        assert_eq!(bm.get(&"B"), None, "B was least recently used and must be evicted");
        assert_eq!(bm.get(&"C"), Some(&3));

        // 2. Replace refreshes recency: insert A(1), insert B(2), replace A(10), insert C(3) -> A survives, B evicted.
        let mut bm2: BoundedMap<&str, usize> = BoundedMap::new(2);
        bm2.insert("A", 1);
        bm2.insert("B", 2);
        bm2.insert("A", 10);
        bm2.insert("C", 3);
        assert_eq!(bm2.get(&"A"), Some(&10), "replaced A must survive eviction");
        assert_eq!(bm2.get(&"B"), None, "B must be evicted after A was replaced");
        assert_eq!(bm2.get(&"C"), Some(&3));
    }

    #[test]
    fn tdd_r2_8_failing_dkim_signature_cannot_authorize_custom_bimi_selector() {
        let parse_sigs = |map: &serde_json::Map<String, serde_json::Value>| -> Vec<DkimSignatureCoverage> {
            map.get("bimiSelectorDkimSignatures")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let obj = item.as_object()?;
                            Some(DkimSignatureCoverage {
                                domain: obj.get("d")?.as_str()?.to_owned(),
                                selector: obj.get("s").and_then(|v| v.as_str()).map(str::to_owned),
                                b_prefix: obj.get("b").and_then(|v| v.as_str()).map(str::to_owned),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        };

        // Case 1: With header.b binding — passing sig does NOT cover selector, failing sig DOES.
        let mut target = serde_json::json!({
            "folder": "INBOX",
            "from": { "emailAddress": { "name": "Acme", "address": "news@acme.example" } }
        });
        crate::pictures::apply_policy_headers(
            &mut target,
            [
                (
                    "Authentication-Results",
                    "mx.google.com; dkim=pass header.d=acme.example header.s=s1 header.b=PASSING1; dkim=fail header.d=acme.example header.s=s2 header.b=FAILING2; dmarc=pass header.from=acme.example",
                ),
                (
                    "DKIM-Signature",
                    "v=1; a=rsa-sha256; d=acme.example; s=s1; h=from:subject; b=PASSING1111111111",
                ),
                (
                    "DKIM-Signature",
                    "v=1; a=rsa-sha256; d=acme.example; s=s2; h=from:bimi-selector; b=FAILING2222222222",
                ),
                ("BIMI-Selector", "v=BIMI1; s=tracker;"),
            ],
        );
        let map = target.as_object().unwrap();
        let policy = policy_input_from_map("acct", map, Some("inbox"), ReceivingProvider::Gmail, "");
        let bimi_selector = map.get("bimiSelector").and_then(|v| v.as_str());
        let dkim_domains: Vec<String> = map
            .get("bimiSelectorDkimDomains")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let dkim_sigs = parse_sigs(map);
        let elig = evaluate_eligibility(&EligibilityInput {
            policy: &policy,
            bimi_selector,
            bimi_selector_dkim_domains: &dkim_domains,
            bimi_selector_dkim_signatures: &dkim_sigs,
            show_sender_logos: true,
        })
        .expect("passing aligned DKIM + DMARC still eligible for default selector");
        assert_eq!(
            elig.selector, "default",
            "failing DKIM signature covering BIMI-Selector must NOT authorize custom selector"
        );

        // Case 2: Without header.b — any failing DKIM for that d= rejects the custom selector.
        let mut target_no_b = serde_json::json!({
            "folder": "INBOX",
            "from": { "emailAddress": { "name": "Acme", "address": "news@acme.example" } }
        });
        crate::pictures::apply_policy_headers(
            &mut target_no_b,
            [
                (
                    "Authentication-Results",
                    "mx.google.com; dkim=pass header.d=acme.example; dkim=fail header.d=acme.example; dmarc=pass header.from=acme.example",
                ),
                (
                    "DKIM-Signature",
                    "v=1; a=rsa-sha256; d=acme.example; s=s1; h=from:subject; b=PASSING1111111111",
                ),
                (
                    "DKIM-Signature",
                    "v=1; a=rsa-sha256; d=acme.example; s=s2; h=from:bimi-selector; b=FAILING2222222222",
                ),
                ("BIMI-Selector", "v=BIMI1; s=tracker;"),
            ],
        );
        let map2 = target_no_b.as_object().unwrap();
        let policy2 = policy_input_from_map("acct", map2, Some("inbox"), ReceivingProvider::Gmail, "");
        let dkim_sigs2 = parse_sigs(map2);
        let elig2 = evaluate_eligibility(&EligibilityInput {
            policy: &policy2,
            bimi_selector: map2.get("bimiSelector").and_then(|v| v.as_str()),
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &dkim_sigs2,
            show_sender_logos: true,
        })
        .unwrap();
        assert_eq!(
            elig2.selector, "default",
            "without header.b, a failing DKIM for the same d= must reject custom selector"
        );

        // Case 3: Positive — when the passing signature ITSELF covers bimi-selector (bound via header.b), selector IS honored.
        let mut target_ok = serde_json::json!({
            "folder": "INBOX",
            "from": { "emailAddress": { "name": "Acme", "address": "news@acme.example" } }
        });
        crate::pictures::apply_policy_headers(
            &mut target_ok,
            [
                (
                    "Authentication-Results",
                    "mx.google.com; dkim=pass header.d=acme.example header.s=s1 header.b=PASSING1; dkim=fail header.d=acme.example header.s=s2 header.b=FAILING2; dmarc=pass header.from=acme.example",
                ),
                (
                    "DKIM-Signature",
                    "v=1; a=rsa-sha256; d=acme.example; s=s1; h=from:bimi-selector; b=PASSING1111111111",
                ),
                (
                    "DKIM-Signature",
                    "v=1; a=rsa-sha256; d=acme.example; s=s2; h=from:subject; b=FAILING2222222222",
                ),
                ("BIMI-Selector", "v=BIMI1; s=brand2026;"),
            ],
        );
        let map3 = target_ok.as_object().unwrap();
        let policy3 = policy_input_from_map("acct", map3, Some("inbox"), ReceivingProvider::Gmail, "");
        let dkim_sigs3 = parse_sigs(map3);
        let elig3 = evaluate_eligibility(&EligibilityInput {
            policy: &policy3,
            bimi_selector: map3.get("bimiSelector").and_then(|v| v.as_str()),
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &dkim_sigs3,
            show_sender_logos: true,
        })
        .unwrap();
        assert_eq!(
            elig3.selector, "brand2026",
            "custom selector covered by a passing signature bound via header.b must be honored"
        );
    }

    #[test]
    fn tdd_r2_9_gmail_forged_auth_header_below_boundary_gives_none() {
        let mut p = PolicyInput {
            account: "acct1".into(),
            sender: "billing@acme.example".into(),
            from_name: "Acme Corp".into(),
            folder: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            has_policy_evidence: true,
            ..Default::default()
        };
        p.auth_headers.push(AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "mx.google.com; spf=pass; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example".into(),
            above_boundary: false,
        });
        assert!(
            trusted_auth_headers(&p.auth_headers, ReceivingProvider::Gmail, None).is_empty(),
            "Gmail trusted_auth_headers must reject headers below external Received boundary"
        );
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "Gmail with only a forged Authentication-Results below boundary must give None"
        );
    }

    #[test]
    fn tdd_r3_authorship_signed_allows_logo() {
        use crate::pictures::Authorship;
        let p = base_policy(
            "billing@acme.example",
            Some("mx.google.com; spf=pass smtp.mailfrom=acme.example; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example"),
        );
        let verdict = authorship(&p);
        assert_eq!(verdict, Authorship::Signed("acme.example".into()));
        assert_eq!(verdict.signed_domain(), Some("acme.example"));
        let elig = evaluate_eligibility(&EligibilityInput {
            policy: &p,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        });
        assert!(elig.is_some(), "Authorship::Signed must allow BIMI eligibility");
    }

    #[test]
    fn tdd_r3_authorship_softseal_path_only_blocks_logo() {
        use crate::pictures::Authorship;
        // SoftSeal scenario: SPF passes, DMARC passes, ARC-Authentication-Results
        // reports aligned DKIM pass, and a third-party relay DKIM passes — but there
        // is NO aligned DKIM pass in the receiving server's Authentication-Results.
        let mut p = base_policy(
            "billing@acme.example",
            Some("mx.google.com; spf=pass smtp.mailfrom=relay.example; dkim=pass header.d=relay.example; dmarc=pass header.from=acme.example"),
        );
        p.auth_headers.push(AuthHeader {
            kind: AuthHeaderKind::Arc,
            value: "i=1; mx.google.com; spf=pass smtp.mailfrom=acme.example; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example".into(),
            above_boundary: true,
        });
        let verdict = authorship(&p);
        assert!(
            matches!(verdict, Authorship::PathOnly { .. }),
            "SoftSeal message must be Authorship::PathOnly, got {verdict:?}"
        );
        assert!(verdict.signed_domain().is_none());
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "SoftSeal / PathOnly message (SPF + DMARC + ARC pass, no aligned DKIM) must get no logo"
        );
    }

    #[test]
    fn tdd_r3_authorship_foreign_tenant_blocks_logo() {
        use crate::pictures::{Authorship, PathHints};
        // Non-relayed ForeignTenant (note-only for pictures, still no logo for BIMI)
        let mut p_note = base_policy(
            "billing@acme.example",
            Some("mx.google.com; spf=pass smtp.mailfrom=acme.example; dmarc=pass header.from=acme.example"),
        );
        p_note.path_hints = PathHints {
            orgs: vec!["other-tenant.onmicrosoft.com".into()],
            ..Default::default()
        };
        let v_note = authorship(&p_note);
        assert!(
            matches!(v_note, Authorship::ForeignTenant { relayed: false, .. }),
            "expected ForeignTenant(relayed=false), got {v_note:?}"
        );
        assert!(v_note.signed_domain().is_none());
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_note,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "ForeignTenant (relayed=false) must never get a logo"
        );

        // Relayed ForeignTenant (warning for pictures, also no logo for BIMI)
        let mut p_relayed = p_note;
        p_relayed.path_hints.hybrid = true;
        p_relayed.path_hints.sfp_1501 = true;
        let v_relayed = authorship(&p_relayed);
        assert!(
            matches!(v_relayed, Authorship::ForeignTenant { relayed: true, .. }),
            "expected ForeignTenant(relayed=true), got {v_relayed:?}"
        );
        assert!(v_relayed.signed_domain().is_none());
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_relayed,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "ForeignTenant (relayed=true) must never get a logo"
        );
    }

    #[test]
    fn tdd_r3_authorship_failed_blocks_logo() {
        use crate::pictures::Authorship;
        let p = base_policy(
            "billing@acme.example",
            Some("mx.google.com; spf=fail; dkim=fail header.d=acme.example; dmarc=fail header.from=acme.example"),
        );
        let verdict = authorship(&p);
        assert_eq!(verdict, Authorship::Failed);
        assert!(verdict.signed_domain().is_none());
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "Authorship::Failed must never get a logo"
        );
    }

    #[test]
    fn tdd_r3_authorship_unknown_blocks_logo() {
        use crate::pictures::Authorship;
        let p = base_policy("billing@acme.example", None);
        let verdict = authorship(&p);
        assert_eq!(verdict, Authorship::Unknown);
        assert!(verdict.signed_domain().is_none());
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "Authorship::Unknown must never get a logo"
        );
    }

    #[test]
    fn tdd_r3_message_on_hold_blocks_logo() {
        // 1. Microsoft message held while awaiting policy headers (has_policy_evidence = false)
        //    with a tracked link (the exact AwaitingEvidence hold path).
        let mut p_ms_hold = PolicyInput {
            account: "acct-ms".into(),
            sender: "news@acme.example".into(),
            from_name: "Acme News".into(),
            folder: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Microsoft,
            has_policy_evidence: false,
            html: r#"<a href="https://track.example/c">https://acme.example/story</a>"#.into(),
            ..Default::default()
        };
        assert!(is_message_on_hold(&p_ms_hold), "Microsoft message awaiting evidence must be on hold");
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_ms_hold,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "message on hold must never get a logo"
        );

        // Even if stale/partial auth headers exist on a pre-v3 Microsoft message still
        // awaiting current policy evidence, it must stay blocked until evidence arrives.
        p_ms_hold.html = "<p>Hello</p>".into();
        p_ms_hold.auth_headers.push(AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "spf=pass; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example".into(),
            above_boundary: true,
        });
        assert!(is_message_on_hold(&p_ms_hold));
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_ms_hold,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "Microsoft message with has_policy_evidence=false must not show a logo while held"
        );

        // Once current policy evidence arrives, the hold clears and Signed becomes eligible.
        p_ms_hold.has_policy_evidence = true;
        assert!(!is_message_on_hold(&p_ms_hold));
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_ms_hold,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_some(),
            "once hold clears with aligned DKIM + DMARC pass, message becomes BIMI-eligible"
        );

        // 2. Proton message awaiting policy headers (has_policy_evidence = false) is also held.
        let p_proton_hold = PolicyInput {
            account: "acct-proton".into(),
            sender: "news@acme.example".into(),
            from_name: "Acme News".into(),
            folder: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Proton,
            has_policy_evidence: false,
            auth_headers: vec![AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mailin01.protonmail.ch; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example".into(),
                above_boundary: true,
            }],
            ..Default::default()
        };
        assert!(is_message_on_hold(&p_proton_hold));
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_proton_hold,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "Proton message on hold must not show a logo"
        );
    }

    // -----------------------------------------------------------------------
    // Round-3 security, privacy, UX, a11y, and soundness regression suite
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r3_1_never_fetches_l_renders_embedded_cert_svg() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ca = TestCaFixture::new("R3NoFetchL");
        let anchors = vec![ca.anchor()];
        let now: i64 = 1_765_000_000;

        let clean_crl = ca.sign_crl(&[999], (2025, 12, 1), (2025, 12, 20));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = MockHttpsServer::start(crl_routes);

        let vmc_pem = ca.issue_leaf_with_crl(
            "beaconless.example",
            "Beaconless Brand",
            "Registered Mark",
            ALT_CERT_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
            401,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/beacon-l.svg".into(), VALID_SVG.to_vec());
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = MockHttpsServer::start(routes);

        struct Dual<'a>(&'a MockHttpsServer, &'a MockHttpsServer);
        impl HttpFetcher for Dual<'_> {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let fetcher = Dual(&crl_server, &server);

        let mut dns = MockDns::new();
        dns.insert("_dmarc.beaconless.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.beaconless.example",
            &format!(
                "v=BIMI1; l={}; a={}",
                server.url("/beacon-l.svg"),
                server.url("/vmc.pem")
            ),
            86400,
        );
        let target = EligibleTarget {
            from_domain: "beaconless.example".into(),
            org_domain: "beaconless.example".into(),
            selector: "default".into(),
            cache_key: "beaconless.example|default|org".into(),
        };
        let res = resolve_domain_with(&store, &target, &dns, &fetcher, &anchors, now);
        assert_eq!(res.status, BimiStatus::Ok);
        assert!(res.verified, "verified VMC with clean CRL must show checkmark");
        assert_eq!(res.verified_org, "Beaconless Brand");
        assert_eq!(
            server.requested_paths(),
            vec!["/vmc.pem".to_owned()],
            "l= URL must NEVER be fetched; only a= certificate URL may be fetched"
        );
        let img = image::load_from_memory(res.rgba_png.as_ref().unwrap())
            .unwrap()
            .to_rgba8();
        let px = img.get_pixel(10, 32);
        assert!(
            px[1] > px[0] + 40,
            "must render ONLY the green SVG embedded inside the verified cert, got {:?}",
            px
        );
    }

    #[test]
    fn tdd_r3_2_subdomain_queries_only_org_level_dns_and_cert() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ca = TestCaFixture::new("R3SubOrgOnly");
        let anchors = vec![ca.anchor()];
        let now: i64 = 1_765_000_000;

        let org_vmc = ca.issue_leaf(
            "org.test",
            "Org Test Inc",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/org.pem".into(), org_vmc.into_bytes());
        let server = MockHttpsServer::start(routes);

        struct SpyDns {
            records: HashMap<String, Vec<TxtRecord>>,
            queries: Mutex<Vec<String>>,
        }
        impl DnsResolver for SpyDns {
            fn lookup_txt(
                &self,
                name: &str,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                if cancelled() {
                    return Err(DnsError::Cancelled);
                }
                self.queries.lock().unwrap().push(name.to_ascii_lowercase());
                self.records
                    .get(&name.to_ascii_lowercase())
                    .cloned()
                    .ok_or(DnsError::NxDomain)
            }
        }
        let mut records = HashMap::new();
        records.insert(
            "_dmarc.org.test".into(),
            vec![TxtRecord {
                value: "v=DMARC1; p=reject; pct=100".into(),
                ttl: 86400,
            }],
        );
        records.insert(
            "default._bimi.org.test".into(),
            vec![TxtRecord {
                value: format!("v=BIMI1; l=https://sender.org.test/track.svg; a={}", server.url("/org.pem")),
                ttl: 86400,
            }],
        );
        let dns = SpyDns {
            records,
            queries: Mutex::new(Vec::new()),
        };

        // Even a SINGLE unique per-recipient subdomain with a DKIM-signed custom selector
        // must emit ZERO queries containing the subdomain or custom selector.
        let p = base_policy(
            "u@recipient-abc123.org.test",
            Some("mx.google.com; dkim=pass header.d=recipient-abc123.org.test; dmarc=pass header.from=recipient-abc123.org.test"),
        );
        let dkim_doms = vec!["recipient-abc123.org.test".to_owned()];
        let target = evaluate_eligibility(&EligibilityInput {
            policy: &p,
            bimi_selector: Some("v=BIMI1; s=track123;"),
            bimi_selector_dkim_domains: &dkim_doms,
            bimi_selector_dkim_signatures: &[],
            show_sender_logos: true,
        })
        .unwrap();
        let res = resolve_domain_with(&store, &target, &dns, &server, &anchors, now);
        assert_eq!(res.status, BimiStatus::Ok);
        let queries = dns.queries.lock().unwrap().clone();
        assert_eq!(
            queries,
            vec!["_dmarc.org.test".to_owned(), "default._bimi.org.test".to_owned()],
            "a single new subdomain must produce ZERO sender-chosen DNS names beyond org-level"
        );
        assert_eq!(
            server.requested_paths(),
            vec!["/org.pem".to_owned()],
            "only the org-level VMC URL may be requested"
        );
    }

    #[test]
    fn tdd_r3_3_ineligible_message_clears_stale_row_and_reading_pane_badge() {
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
        let ca = TestCaFixture::new("R3ClearStale");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "a-stale";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-stale",
                serde_json::json!({
                    "id": "m-stale", "remote": "rem-stale", "folder": "INBOX", "subject": "Hello",
                    "from": { "emailAddress": { "name": "Acme Corp", "address": "billing@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        // Use long validity covering the live wall clock (`Worker` checks `now_unix_secs()`).
        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corporation",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            501,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));

        struct DualArc(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualArc {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let fetcher: Arc<dyn HttpFetcher> = Arc::new(DualArc(crl_server, server.clone()));

        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l=https://cdn.acme.example/l.svg; a={}", server.url("/vmc.pem")),
            86400,
        );

        let batch_log: Arc<Mutex<Vec<(Vec<UiLogoUpdate>, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let batch_bg = batch_log.clone();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            fetcher,
            anchors,
            Arc::new(move |u, g| {
                batch_bg.lock().unwrap().push((u, g));
            }),
        ));

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let account = crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![account]).unwrap();
        ws.set_bimi(worker.clone());
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
            title: "Hello".into(),
            subtitle: "Acme Corp".into(),
            meta: "10:00".into(),
            unread: true,
            preview: "Hi".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "AC".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        }]));
        ws.seed_test_bimi_rows(
            vec![crate::store::Entry {
                id: "m-stale".into(),
                title: "Hello".into(),
                subtitle: "Acme Corp".into(),
                address: "billing@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            }],
            rm.clone(),
            &ui,
        );
        ws.seed_test_bimi_detail(acct, "m-stale", "billing@acme.example");

        // 1. Resolve and install a VISIBLE verified logo + checkmark in both row & reading pane.
        let probe = RowProbe {
            account: acct.into(),
            message_id: "m-stale".into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "billing@acme.example".into(),
            network_allowed: true,
        };
        worker.enqueue(vec![probe.clone()]);
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < deadline && batch_log.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let first_batches = std::mem::take(&mut *batch_log.lock().unwrap());
        assert!(!first_batches.is_empty(), "initial verified logo batch must arrive");
        let stale_positive_batch = first_batches[0].clone();
        for (u, g) in first_batches {
            ws.apply_bimi_updates(u, g, &ui);
        }
        assert!(rm.row_data(0).unwrap().has_logo && rm.row_data(0).unwrap().verified);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // 2. Message becomes suspicious (late spam/auth failure) -> stamp bumps -> reprobe!
        store
            .cache_policy_headers(
                acct,
                "m-stale",
                "rem-stale",
                &serde_json::json!({
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dmarc=fail header.from=acme.example",
                        "aboveBoundary": true
                    }],
                    "spamFlag": "YES",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                }),
            )
            .unwrap();
        worker.enqueue(vec![probe]);
        let deadline2 = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < deadline2 && batch_log.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let clear_batches = std::mem::take(&mut *batch_log.lock().unwrap());
        assert!(
            clear_batches
                .iter()
                .any(|(u, _)| u.iter().any(|x| x.message_id == "m-stale" && x.rgba_png.is_none())),
            "ineligible message must emit an explicit removal UiLogoUpdate"
        );
        for (u, g) in clear_batches {
            ws.apply_bimi_updates(u, g, &ui);
        }
        assert!(!rm.row_data(0).unwrap().has_logo, "stale row logo must be cleared");
        assert!(!rm.row_data(0).unwrap().verified, "stale row checkmark must be cleared");
        assert!(!ui.get_sender_has_logo(), "stale reading-pane logo must be cleared");
        assert!(!ui.get_sender_verified(), "stale reading-pane checkmark must be cleared");

        // 3. Replaying the stale queued positive update (with the old stamp) MUST be rejected!
        ws.apply_bimi_updates(stale_positive_batch.0, stale_positive_batch.1, &ui);
        assert!(!rm.row_data(0).unwrap().has_logo, "stale positive update with old stamp must be dropped");
        assert!(!ui.get_sender_has_logo(), "stale positive update must not restore reading-pane badge");
    }

    #[test]
    fn tdd_r3_4_configured_proxy_enforces_public_only_before_request() {
        let proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = proxy_listener.local_addr().unwrap().port();
        proxy_listener.set_nonblocking(true).unwrap();
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = proxy_hits.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match proxy_listener.accept() {
                    Ok(_) => {
                        hits_bg.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        struct PrivateIpDns;
        impl DnsResolver for PrivateIpDns {
            fn lookup_txt(&self, _: &str, _: &dyn Fn() -> bool) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                Err(DnsError::NoRecords)
            }
            fn lookup_ips(&self, name: &str, cancelled: &dyn Fn() -> bool) -> std::result::Result<Vec<IpAddr>, DnsError> {
                if cancelled() {
                    return Err(DnsError::Cancelled);
                }
                if name.contains("meta") {
                    Ok(vec![IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))])
                } else if name.contains("lan") {
                    Ok(vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))])
                } else {
                    Ok(vec![IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))])
                }
            }
        }

        let proxy = ureq::Proxy::new(&format!("http://127.0.0.1:{proxy_port}")).unwrap();
        let fetcher = PublicHttpFetcher::with_proxy_and_dns(Arc::new(PrivateIpDns), Some(proxy));
        for url in [
            "https://internal-ssrf.example/vmc.pem",
            "https://meta-ssrf.example/vmc.pem",
            "https://lan-ssrf.example/vmc.pem",
        ] {
            let err = fetcher
                .get_https(url, MAX_CERT_BYTES, &|| false)
                .expect_err("configured proxy must still reject non-public target hostname");
            assert!(
                matches!(err, FetchError::Permanent(_)),
                "expected Permanent SSRF rejection for {url}, got {err:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(40));
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        assert_eq!(
            proxy_hits.load(Ordering::SeqCst),
            0,
            "ZERO connections may reach the proxy when target resolves to a non-public IP"
        );
    }

    #[test]
    fn tdd_r3_5_uses_judge_pictures_allows_signed_tracker_and_blocks_picture_blocked() {
        // 1. Signed brand mail with own-domain click tracking link MUST be eligible (judge_pictures allows it).
        let mut p_tracker = base_policy(
            "news@acme.example",
            Some("mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example"),
        );
        p_tracker.html = r#"<a href="https://click.trk.example/go?id=1">https://acme.example/deals</a>"#.into();
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_tracker,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_some(),
            "signed brand mail using click tracking for its own domain must remain BIMI-eligible"
        );

        // 2. Deceptive third-party link mismatch MUST be rejected.
        let mut p_phish = p_tracker.clone();
        p_phish.html = r#"<a href="https://evil.example/steal">https://paypal.com/login</a>"#.into();
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_phish,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "deceptive third-party link mismatch must block BIMI"
        );

        // 3. Per-sender picture_blocked MUST reject BIMI (even if Ask is on or off).
        let mut p_pic_blocked = base_policy(
            "news@acme.example",
            Some("mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example"),
        );
        p_pic_blocked.picture_blocked = true;
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_pic_blocked,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_none(),
            "picture_blocked sender must not show a BIMI logo"
        );

        // 4. Ask before downloading pictures does NOT mark eligibility None (cached logos still work).
        let mut p_ask = base_policy(
            "news@acme.example",
            Some("mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example"),
        );
        p_ask.ask_before_downloading = true;
        assert!(
            evaluate_eligibility(&EligibilityInput {
                policy: &p_ask,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .is_some(),
            "eligibility forces ask=false so already-cached logos can still display"
        );
    }

    #[test]
    fn tdd_r3_6_mixed_sender_conversation_suppresses_verified_badge() {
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
        let store = Store::open(tmp.path()).unwrap();
        let acct = "acct-conv";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "c1",
                serde_json::json!({
                    "id": "c1", "folder": "INBOX", "subject": "Quarterly plan",
                    "conversation": "conv-mixed",
                    "from": { "emailAddress": { "name": "Acme Corp", "address": "billing@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();
        store
            .ingest(
                acct,
                "c2",
                serde_json::json!({
                    "id": "c2", "folder": "INBOX", "subject": "Re: Quarterly plan",
                    "conversation": "conv-mixed",
                    "from": { "emailAddress": { "name": "External Bob", "address": "bob@external.test" } },
                    "receivedDateTime": "2026-12-10T11:00:00Z"
                }),
                &[],
            )
            .unwrap();
        let summary = store.conversations(acct, "INBOX", 0, "", &|| false).unwrap();
        assert_eq!(summary.len(), 1);
        assert!(summary[0].mixed_senders, "mixed-sender conversation summary must set mixed_senders=true");
        let expanded = store
            .conversations(acct, "INBOX", 0, &summary[0].conversation, &|| false)
            .unwrap();
        assert!(expanded.len() >= 3);
        assert!(expanded[0].mixed_senders && !expanded[0].child);
        assert!(expanded[1].child && !expanded[1].mixed_senders);

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let account = crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![account]).unwrap();
        let make_row = |child: bool, count: i32| Row {
            title: "Quarterly plan".into(),
            subtitle: "Acme Corp; External Bob".into(),
            meta: "11:00".into(),
            unread: true,
            preview: "Hi".into(),
            count,
            child,
            expanded: !child,
            chips: crate::workspace::model(vec![]),
            initials: "AC".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        };
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![make_row(false, 2), make_row(true, 1)]));
        ws.seed_test_bimi_rows(
            vec![
                crate::store::Entry {
                    id: "c1".into(),
                    title: "Quarterly plan".into(),
                    subtitle: "Acme Corp; External Bob".into(),
                    address: "billing@acme.example".into(),
                    folder: "INBOX".into(),
                    count: 2,
                    child: false,
                    mixed_senders: true,
                    ..Default::default()
                },
                crate::store::Entry {
                    id: "c1".into(),
                    title: "Quarterly plan".into(),
                    subtitle: "Acme Corp".into(),
                    address: "billing@acme.example".into(),
                    folder: "INBOX".into(),
                    count: 1,
                    child: true,
                    mixed_senders: false,
                    ..Default::default()
                },
            ],
            rm.clone(),
            &ui,
        );
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        ws.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "c1".into(),
                sender_address: "billing@acme.example".into(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: i64::MAX,
            }],
            0,
            &ui,
        );
        assert!(
            !rm.row_data(0).unwrap().verified,
            "mixed-sender conversation summary row must suppress the verified checkmark"
        );
        assert!(
            rm.row_data(1).unwrap().verified,
            "individual authenticated child row inside the expanded conversation may show verified checkmark"
        );
    }

    #[test]
    fn tdd_r3_7_a11y_names_and_no_double_announcement() {
        use crate::{Desktop, Row};
        use i_slint_backend_testing::ElementHandle;
        use slint::ComponentHandle;
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let rendered = render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap();
        let png = encode_rendered_png(&rendered).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();

        // 1. Runtime accessibility tree inspection in BOTH English (LTR) and Arabic (RTL).
        for (lang, sender, org, subj_single, subj_multi, subj_unverified_multi, want_row_single, want_row_multi, want_row_unverified_multi, want_header, want_logo, forbidden_tip) in [
            (
                crate::i18n::Lang::En,
                "Acme Corp",
                "Acme Corporation",
                "Statement",
                "Thread",
                "Unverified Thread",
                "Acme Corp, verified brand Acme Corporation, Statement",
                "Acme Corp, verified brand Acme Corporation, Thread, 3 messages",
                "Acme Corp Unverified Thread, 3 messages",
                "Acme Corp, verified brand Acme Corporation",
                "Logo of Acme Corporation",
                "Verified brand: Acme Corporation",
            ),
            (
                crate::i18n::Lang::Ar,
                "شركة أكمي",
                "شركة أكمي الدولية",
                "كشف الحساب",
                "محادثة",
                "محادثة غير موثّقة",
                "شركة أكمي، علامة تجارية موثّقة باسم شركة أكمي الدولية، كشف الحساب",
                "شركة أكمي، علامة تجارية موثّقة باسم شركة أكمي الدولية، محادثة، عدد الرسائل 3",
                "شركة أكمي محادثة غير موثّقة، عدد الرسائل 3",
                "شركة أكمي، علامة تجارية موثّقة باسم شركة أكمي الدولية",
                "شعار شركة أكمي الدولية",
                "علامة تجارية موثّقة: شركة أكمي الدولية",
            ),
        ] {
            let _guard = crate::i18n::test_support::ScopedLang::new(lang);
            let ui = Desktop::new().unwrap();
            crate::i18n::apply_ui_lang(&ui);
            ui.set_profile_loaded(true);
            ui.set_show_folders(true);
            ui.set_has_account(true);
            ui.set_mode("Mail".into());
            ui.set_heading("Inbox".into());
            ui.set_show_sender_logos(true);
            ui.set_rows(crate::workspace::model(vec![
                Row {
                    title: subj_single.into(),
                    subtitle: sender.into(),
                    meta: "10:00".into(),
                    unread: false,
                    preview: "Hi".into(),
                    count: 1,
                    child: false,
                    expanded: false,
                    chips: crate::workspace::model(vec![]),
                    initials: "AC".into(),
                    avatar_hue: 0,
                    logo: img.clone(),
                    has_logo: true,
                    verified: true,
                    verified_org: org.into(),
                    ..Default::default()
                },
                Row {
                    title: subj_multi.into(),
                    subtitle: sender.into(),
                    meta: "10:05".into(),
                    unread: false,
                    preview: "Hi".into(),
                    count: 3,
                    child: false,
                    expanded: false,
                    chips: crate::workspace::model(vec![]),
                    initials: "AC".into(),
                    avatar_hue: 0,
                    logo: img.clone(),
                    has_logo: true,
                    verified: true,
                    verified_org: org.into(),
                    ..Default::default()
                },
                Row {
                    title: subj_unverified_multi.into(),
                    subtitle: sender.into(),
                    meta: "10:10".into(),
                    unread: false,
                    preview: "Hi".into(),
                    count: 3,
                    child: false,
                    expanded: false,
                    chips: crate::workspace::model(vec![]),
                    initials: "AC".into(),
                    avatar_hue: 0,
                    logo: slint::Image::default(),
                    has_logo: false,
                    verified: false,
                    verified_org: "".into(),
                    ..Default::default()
                },
            ]));
            ui.set_picked(0);
            ui.set_subject(subj_single.into());
            ui.set_sender(sender.into());
            ui.set_sender_logo(img.clone());
            ui.set_sender_has_logo(true);
            ui.set_sender_verified(true);
            ui.set_sender_verified_org(org.into());
            ui.show().unwrap();
            ui.window().set_size(slint::LogicalSize::new(1180., 740.));

            assert_eq!(
                ElementHandle::find_by_accessible_label(&ui, want_row_single).count(),
                1,
                "{lang:?}: single-message row must expose exact runtime accessible label {want_row_single:?}"
            );
            assert_eq!(
                ElementHandle::find_by_accessible_label(&ui, want_row_multi).count(),
                1,
                "{lang:?}: multi-message row must expose exact runtime accessible label {want_row_multi:?}"
            );
            assert_eq!(
                ElementHandle::find_by_accessible_label(&ui, want_row_unverified_multi).count(),
                1,
                "{lang:?}: unverified multi-message row must expose exact runtime accessible label {want_row_unverified_multi:?}"
            );
            assert_eq!(
                ElementHandle::find_by_accessible_label(&ui, want_header).count(),
                1,
                "{lang:?}: reading-pane sender header must expose exact runtime accessible label {want_header:?}"
            );
            assert_eq!(
                ElementHandle::find_by_accessible_label(&ui, want_logo).count(),
                1,
                "{lang:?}: reading-pane logo must expose exact runtime accessible label {want_logo:?} once (not duplicated by list rows)"
            );
            assert_eq!(
                ElementHandle::find_by_accessible_label(&ui, forbidden_tip).count(),
                0,
                "{lang:?}: VerifiedBadge tooltip must NOT double-announce as an accessible node"
            );
            for badge in ElementHandle::find_by_element_type_name(&ui, "VerifiedBadge") {
                assert!(
                    badge.accessible_label().is_none(),
                    "{lang:?}: VerifiedBadge must not carry an accessible label"
                );
            }
        }

        // 2. Programmatically validate placeholder counts for every BIMI/a11y msgid/msgstr in Arabic PO
        //    and confirm no ungrammatical "{} رسائل" remains in our BIMI strings.
        let ar_po = std::fs::read_to_string("assets/translations/ar/LC_MESSAGES/bareed-desktop.po").unwrap();
        let mut cur_id: Option<String> = None;
        let mut pairs: HashMap<String, String> = HashMap::new();
        for line in ar_po.lines() {
            if let Some(rest) = line.strip_prefix("msgid \"") {
                cur_id = rest.strip_suffix('"').map(|s| s.replace("\\\"", "\""));
            } else if let Some(rest) = line.strip_prefix("msgstr \"") {
                if let (Some(id), Some(tr)) = (cur_id.take(), rest.strip_suffix('"')) {
                    pairs.insert(id, tr.replace("\\\"", "\""));
                }
            }
        }
        for id in [
            "Logo of {}",
            "Verified brand: {}",
            "Verified sender",
            "{}, verified brand {}",
            "{}, verified sender",
            "{}, verified brand {}, {}",
            "{}, verified sender, {}",
            "{}, verified brand {}, {}, {} messages",
            "{}, verified sender, {}, {} messages",
            "{} {}, {} messages",
        ] {
            let tr = pairs
                .get(id)
                .unwrap_or_else(|| panic!("bareed-desktop.po missing translation for {id:?}"));
            assert!(!tr.is_empty(), "empty Arabic translation for {id:?}");
            assert_eq!(
                id.matches("{}").count(),
                tr.matches("{}").count(),
                "placeholder count mismatch for {id:?} -> {tr:?}"
            );
            assert!(
                !tr.contains("{} رسائل"),
                "Arabic translation for {id:?} must not use ungrammatical '{{}} رسائل': {tr:?}"
            );
        }
    }

    #[test]
    fn tdd_r3_9_blocking_one_sender_preserves_other_senders_logos() {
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
        let acct = "a-block-one";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let account = crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![account]).unwrap();
        ws.set_bimi(worker.clone());

        let mk_row = |sub: &str| Row {
            title: "Subject".into(),
            subtitle: sub.into(),
            meta: "10:00".into(),
            unread: true,
            preview: "Hi".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "A".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        };
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![mk_row("Acme"), mk_row("Beta")]));
        ws.seed_test_bimi_rows(
            vec![
                crate::store::Entry {
                    id: "m-acme".into(),
                    title: "Subject".into(),
                    subtitle: "Acme".into(),
                    address: "billing@acme.example".into(),
                    folder: "INBOX".into(),
                    ..Default::default()
                },
                crate::store::Entry {
                    id: "m-beta".into(),
                    title: "Subject".into(),
                    subtitle: "Beta".into(),
                    address: "team@beta.example".into(),
                    folder: "INBOX".into(),
                    ..Default::default()
                },
            ],
            rm.clone(),
            &ui,
        );
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        // Seed both rows in Worker's message_cache and UI model.
        {
            let mut mc = worker.message_cache.lock().unwrap();
            for (id, org, addr) in [
                ("m-acme", "Acme Corp", "billing@acme.example"),
                ("m-beta", "Beta Inc", "team@beta.example"),
            ] {
                mc.insert(
                    (acct.into(), id.into()),
                    CachedUiLogo {
                        png_digest: png_digest(&png),
                        rgba_png: Some(png.clone()),
                        verified: true,
                        verified_org: org.into(),
                        sender_address: addr.into(),
                        folder_junk: false,
                        expires_at: now_unix_secs() + 3600,
                        invalidation_gen: worker.invalidation_generation(),
                        policy_epoch: store.bimi_policy_epoch(),
                        message_stamp: 0,
                    },
                );
            }
        }
        ws.apply_bimi_updates(
            vec![
                UiLogoUpdate {
                    account: acct.into(),
                    message_id: "m-acme".into(),
                    sender_address: "billing@acme.example".into(),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    message_stamp: 0,
                    expires_at: i64::MAX,
                },
                UiLogoUpdate {
                    account: acct.into(),
                    message_id: "m-beta".into(),
                    sender_address: "team@beta.example".into(),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Beta Inc".into(),
                    message_stamp: 0,
                    expires_at: i64::MAX,
                },
            ],
            worker.invalidation_generation(),
            &ui,
        );
        assert!(rm.row_data(0).unwrap().has_logo && rm.row_data(1).unwrap().has_logo);

        // Block ONLY billing@acme.example in Store + Workspace.
        let prev_junk = crate::junk::Senders::default();
        let mut next_junk = crate::junk::Senders::default();
        next_junk.block("billing@acme.example").unwrap();
        store.set_junk_senders(acct, &next_junk).unwrap();
        ws.invalidate_bimi_for_sender_change(acct, &prev_junk, &next_junk, &ui);

        assert!(
            !rm.row_data(0).unwrap().has_logo && !rm.row_data(0).unwrap().verified,
            "blocked sender row must be cleared immediately"
        );
        assert!(
            rm.row_data(1).unwrap().has_logo && rm.row_data(1).unwrap().verified,
            "unaffected sender's visible logo & badge MUST stay intact when blocking another sender"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-beta", "team@beta.example")
                .is_some(),
            "unaffected sender's cached logo MUST stay valid in worker cache"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-acme", "billing@acme.example")
                .is_none(),
            "blocked sender's cache entry must be invalidated"
        );
    }

    #[test]
    fn tdd_r3_11_system_resolver_concurrent_no_global_lock() {
        // Exercises concurrent `SystemDnsResolver` calls across 4 threads without
        // panicking or serializing behind a global lock.
        // Live OS resolver FFI (`DnsQuery_W` on Windows, `DNSServiceQueryRecord` on
        // macOS, `dlsym` `res_nsend` on Linux) is opt-in ONLY when
        // `BAREED_LIVE_DNS_TEST=1` so unit tests remain 100% offline by default
        // (including when `BAREED_LIVE_DNS_TEST=0`).
        let live_enabled = |val: Option<&str>| val == Some("1");
        assert!(!live_enabled(None));
        assert!(!live_enabled(Some("")));
        assert!(!live_enabled(Some("0")));
        assert!(!live_enabled(Some("false")));
        assert!(live_enabled(Some("1")));
        let run_live = live_enabled(std::env::var("BAREED_LIVE_DNS_TEST").ok().as_deref());
        let handles: Vec<_> = (0..4)
            .map(|i| {
                std::thread::spawn(move || {
                    let sys = SystemDnsResolver;
                    assert_eq!(
                        sys.lookup_txt(&format!("_dmarc.t{i}.invalid"), &|| true),
                        Err(DnsError::Cancelled)
                    );
                    assert!(matches!(
                        sys.lookup_txt("bad host with spaces", &|| false),
                        Err(DnsError::Transient(_))
                    ));
                    if run_live {
                        // Optional live OS resolver FFI check: `.invalid` must never return
                        // valid records; NxDomain / NoRecords / Transient are all safe.
                        let res = sys.lookup_txt(&format!("bimi-test-{i}.invalid"), &|| false);
                        assert!(
                            matches!(
                                res,
                                Err(DnsError::NxDomain | DnsError::NoRecords | DnsError::Transient(_))
                            ),
                            "OS TXT lookup on .invalid must return clean error, got {res:?}"
                        );
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn tdd_r3_12_svg_use_expansion_bounded_and_nested_rejected() {
        // 1. Valid flat <use> within cap is allowed.
        let ok_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><defs><circle id="c" cx="10" cy="10" r="8" fill="#d92b2b"/></defs><use href="#c" x="0" y="0"/><use href="#c" x="20" y="0"/></svg>"##;
        assert!(sanitize_svg_tiny_ps(ok_svg).is_ok(), "small flat <use> must be allowed");

        // 2. Exceeding 64 <use> elements is rejected.
        let mut many = String::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><defs><circle id="c" cx="10" cy="10" r="4" fill="#d92b2b"/></defs>"##,
        );
        for _ in 0..65 {
            many.push_str(r##"<use href="#c"/>"##);
        }
        many.push_str("</svg>");
        assert!(
            sanitize_svg_tiny_ps(many.as_bytes()).is_err(),
            ">64 <use> elements must be rejected"
        );

        // 3. Nested <use> (billion-laughs style <g id="g1"><use href="#g2"/></g> + <use href="#g1"/>) is rejected.
        let nested_group = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><defs><circle id="c" cx="10" cy="10" r="4" fill="#d92b2b"/><g id="g2"><use href="#c"/><use href="#c"/></g><g id="g1"><use href="#g2"/><use href="#g2"/></g></defs><use href="#g1"/></svg>"##;
        assert!(
            sanitize_svg_tiny_ps(nested_group).is_err(),
            "nested <use> expansion chain must be rejected"
        );

        // 4. Direct <use> referencing another <use> is rejected.
        let direct_nested = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><defs><circle id="c" cx="10" cy="10" r="4" fill="#d92b2b"/><use id="u1" href="#c"/></defs><use href="#u1"/></svg>"##;
        assert!(
            sanitize_svg_tiny_ps(direct_nested).is_err(),
            "direct <use>-to-<use> reference must be rejected"
        );
    }

    #[test]
    fn tdd_r3_13_read_unread_and_harmless_html_update_do_not_bump_stamp() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let acct = "acct-flicker";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        // Use `merge_remote` (the real sync update path that invokes `write_mail_with(Some(old), msg)`).
        store
            .merge_remote(
                acct,
                "rem-read",
                &serde_json::json!({
                    "remote": "rem-read", "folder": "INBOX", "subject": "News",
                    "isRead": false, "flags": [],
                    "from": { "emailAddress": { "name": "Acme", "address": "news@acme.example" } },
                    "html": "<p>Hello world</p>",
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();
        let id = store
            .conversations(acct, "INBOX", 0, "", &|| false)
            .unwrap()[0]
            .id
            .clone();
        let s0 = store.bimi_message_stamp(acct, &id);

        // 1. Read/unread + \Seen / \Flagged flags change must NOT bump stamp!
        store
            .merge_remote(
                acct,
                "rem-read",
                &serde_json::json!({
                    "remote": "rem-read", "folder": "INBOX", "subject": "News",
                    "isRead": true, "flags": ["\\Seen", "\\Flagged"],
                    "from": { "emailAddress": { "name": "Acme", "address": "news@acme.example" } },
                    "html": "<p>Hello world</p>",
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();
        assert_eq!(
            store.bimi_message_stamp(acct, &id),
            s0,
            "toggling read/unread or \\Seen/\\Flagged must NOT bump BIMI message stamp"
        );

        // 2. Harmless HTML update (no link-mismatch change) must NOT bump stamp!
        store
            .merge_remote(
                acct,
                "rem-read",
                &serde_json::json!({
                    "remote": "rem-read", "folder": "INBOX", "subject": "News",
                    "isRead": true, "flags": ["\\Seen"],
                    "from": { "emailAddress": { "name": "Acme", "address": "news@acme.example" } },
                    "html": "<p>Hello world (reflowed)</p>",
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();
        assert_eq!(
            store.bimi_message_stamp(acct, &id),
            s0,
            "harmless HTML update without link-mismatch change must NOT bump BIMI stamp"
        );

        // 3. Adding a deceptive link mismatch in HTML MUST bump stamp!
        store
            .merge_remote(
                acct,
                "rem-read",
                &serde_json::json!({
                    "remote": "rem-read", "folder": "INBOX", "subject": "News",
                    "isRead": true, "flags": ["\\Seen"],
                    "from": { "emailAddress": { "name": "Acme", "address": "news@acme.example" } },
                    "html": r#"<a href="https://evil.example/phish">https://paypal.com/login</a>"#,
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();
        let s1 = store.bimi_message_stamp(acct, &id);
        assert_ne!(
            s1,
            s0,
            "introducing a link mismatch in HTML MUST bump BIMI message stamp"
        );

        // 4. Adding a `$Junk` flag MUST bump stamp!
        store
            .merge_remote(
                acct,
                "rem-read",
                &serde_json::json!({
                    "remote": "rem-read", "folder": "INBOX", "subject": "News",
                    "isRead": true, "flags": ["\\Seen", "$Junk"],
                    "from": { "emailAddress": { "name": "Acme", "address": "news@acme.example" } },
                    "html": r#"<a href="https://evil.example/phish">https://paypal.com/login</a>"#,
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();
        assert_ne!(
            store.bimi_message_stamp(acct, &id),
            s1,
            "adding a $Junk flag MUST bump BIMI message stamp"
        );
    }

    /// A stored message that comes again with a link only the layout of
    /// the page finds, or with links nobody read, is no longer judged as
    /// it was when its logo was looked up: its stamp moves, and what was
    /// kept for it under the old stamp is not shown.
    #[test]
    fn round26_5_a_link_only_the_layout_finds_and_links_nobody_read_bump_the_stamp() {
        // A message of plain words is stored, and then comes again as `html`:
        // its stamp before and after.
        let stamps = |html: &str| {
            let tmp = tempfile::tempdir().unwrap();
            let store = Store::open(tmp.path()).unwrap();
            let acct = "acct-laid";
            store
                .save_config(
                    acct,
                    &serde_json::json!({
                        "id": acct, "email": "me@gmail.com", "provider": "imap",
                        "imap": { "host": "imap.gmail.com" },
                        "folders": [["INBOX", "Inbox", "inbox", false]]
                    }),
                )
                .unwrap();
            let put = |html: &str| {
                store
                    .merge_remote(
                        acct,
                        "rem-laid",
                        &serde_json::json!({
                            "remote": "rem-laid", "folder": "INBOX", "subject": "News",
                            "isRead": false, "flags": [],
                            "from": { "emailAddress": { "name": "Acme", "address": "news@acme.example" } },
                            "html": html,
                            "receivedDateTime": "2026-12-10T10:00:00Z"
                        }),
                        &[],
                    )
                    .unwrap();
            };
            put("<p>Hello world</p>");
            let id = store.conversations(acct, "INBOX", 0, "", &|| false).unwrap()[0].id.clone();
            let before = store.bimi_message_stamp(acct, &id);
            put(html);
            (before, store.bimi_message_stamp(acct, &id))
        };
        let (before, after) = stamps("<p>Hello world, again</p>");
        assert_eq!(before, after, "words with no link in them moved the stamp");
        // As written the link names the site it leads to: the part that
        // says so is not shown.
        let (before, after) = stamps(
            r#"<table><tr><td style="padding:8px"><a href="https://x.evil-example.test/">www.bank-example<span style="display:none">.evil-example.test/</span>.test</a></td></tr></table>"#,
        );
        assert_ne!(before, after, "a link that names another site on the page did not move the stamp");
        // Too long to be read to its end, with a link in it.
        let html = format!(r#"{}<a href="https://news-example.test/">News</a>"#, "<p>word</p>".repeat(crate::pictures::HTML_LIMIT / 11 + 1));
        let (before, after) = stamps(&html);
        assert_ne!(before, after, "links nobody read did not move the stamp");
    }

    #[test]
    fn tdd_r3_14_negative_message_cache_prevents_requeue_until_stamp_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-negcache";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@outlook.com", "provider": "outlook",
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-neg",
                serde_json::json!({
                    "id": "m-neg", "remote": "rem-neg", "folder": "INBOX", "subject": "Hi",
                    "from": { "emailAddress": { "name": "Acme", "address": "hi@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();

        let worker = Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        );
        let probe = RowProbe {
            account: acct.into(),
            message_id: "m-neg".into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Microsoft,
            sender_address: "hi@acme.example".into(),
            network_allowed: true,
        };
        worker.enqueue(vec![probe.clone()]);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if worker
                .message_cache
                .lock()
                .unwrap()
                .get(&(acct.into(), "m-neg".into()))
                .is_some()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let cached = worker
            .message_cache
            .lock()
            .unwrap()
            .get(&(acct.into(), "m-neg".into()))
            .cloned()
            .expect("ineligible message must be negatively cached keyed by stamp");
        assert!(cached.rgba_png.is_none());
        assert_eq!(cached.message_stamp, 0);
        // UI helper returns None for negative entries while enqueue skips re-queuing them!
        assert!(worker
            .cached_for_message_with_sender(acct, "m-neg", "hi@acme.example")
            .is_none());
        // Re-enqueue with unchanged stamp must NOT push to pending queue.
        {
            let (lock, _) = &*worker.queue;
            let _hold = lock.lock().unwrap();
            // Even before unlocking queue, Phase 1 filters it out in message_cache!
        }
        worker.enqueue(vec![probe.clone()]);
        {
            let (lock, _) = &*worker.queue;
            let q = lock.lock().unwrap();
            assert!(
                !q.queued_messages.contains(&(acct.into(), "m-neg".into())),
                "negatively cached row with unchanged stamp must not be re-queued on list refresh"
            );
        }

        // Once headers arrive (bumping stamp), enqueue DOES accept the message again!
        store
            .cache_policy_headers(
                acct,
                "m-neg",
                "rem-neg",
                &serde_json::json!({
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "spf=pass; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }],
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                }),
            )
            .unwrap();
        let new_stamp = store.bimi_effective_stamp(acct, "m-neg", "hi@acme.example");
        assert_ne!(new_stamp, 0);
        worker.enqueue(vec![probe]);
        let deadline2 = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline2 {
            let st = worker
                .message_cache
                .lock()
                .unwrap()
                .get(&(acct.into(), "m-neg".into()))
                .map(|c| c.message_stamp);
            if st == Some(new_stamp) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let updated_stamp = worker
            .message_cache
            .lock()
            .unwrap()
            .get(&(acct.into(), "m-neg".into()))
            .map(|c| c.message_stamp);
        assert_eq!(
            updated_stamp,
            Some(new_stamp),
            "stamp change must re-probe negatively cached message"
        );
    }

    #[test]
    fn tdd_r3_15_cancelled_leader_requeues_waiters() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R3LeaderCancel");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-waiter";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        for id in ["leader-1", "waiter-2"] {
            store
                .ingest(
                    acct,
                    id,
                    serde_json::json!({
                        "id": id, "folder": "INBOX", "subject": "Hi",
                        "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                        "receivedDateTime": "2026-12-10T10:00:00Z",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                        "authHeaders": [{
                            "kind": "auth",
                            "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                            "aboveBoundary": true
                        }]
                    }),
                    &[],
                )
                .unwrap();
        }
        let vmc_pem = ca.issue_leaf(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));

        // First `_dmarc` call pauses until `waiter-2` is registered, then cancels ONLY `leader-1`
        // by bumping `leader-1`'s per-message stamp!
        struct LeaderCancellingDns {
            store: Arc<Store>,
            acct: String,
            bimi_txt: String,
            first_entered: Arc<AtomicBool>,
            release_leader: Arc<AtomicBool>,
            dmarc_calls: AtomicUsize,
        }
        impl DnsResolver for LeaderCancellingDns {
            fn lookup_txt(
                &self,
                name: &str,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                if cancelled() {
                    return Err(DnsError::Cancelled);
                }
                if name == "_dmarc.acme.example" {
                    let n = self.dmarc_calls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        self.first_entered.store(true, Ordering::Release);
                        let deadline = std::time::Instant::now() + Duration::from_secs(3);
                        while !self.release_leader.load(Ordering::Acquire)
                            && std::time::Instant::now() < deadline
                        {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        // Cancel ONLY the leader by bumping leader-1's stamp!
                        self.store.bump_bimi_message_stamp(&self.acct, "leader-1");
                        return Ok(vec![TxtRecord {
                            value: "v=DMARC1; p=reject; pct=100".into(),
                            ttl: 86400,
                        }]);
                    }
                    return Ok(vec![TxtRecord {
                        value: "v=DMARC1; p=reject; pct=100".into(),
                        ttl: 86400,
                    }]);
                }
                if name == "default._bimi.acme.example" {
                    return Ok(vec![TxtRecord {
                        value: self.bimi_txt.clone(),
                        ttl: 86400,
                    }]);
                }
                Err(DnsError::NxDomain)
            }
        }

        let first_entered = Arc::new(AtomicBool::new(false));
        let release_leader = Arc::new(AtomicBool::new(false));
        let dns = Arc::new(LeaderCancellingDns {
            store: store.clone(),
            acct: acct.into(),
            bimi_txt: format!(
                "v=BIMI1; l=https://cdn.acme.example/l.svg; a={}",
                server.url("/vmc.pem")
            ),
            first_entered: first_entered.clone(),
            release_leader: release_leader.clone(),
            dmarc_calls: AtomicUsize::new(0),
        });

        let delivered: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let del_bg = delivered.clone();
        let worker = Worker::with_backends_and_anchors(
            store,
            dns,
            server,
            anchors,
            Arc::new(move |updates, _| {
                let mut g = del_bg.lock().unwrap();
                for u in updates {
                    if u.rgba_png.is_some() {
                        g.push(u.message_id);
                    }
                }
            }),
        );

        let mk_probe = |id: &str| RowProbe {
            account: acct.into(),
            message_id: id.into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        };
        worker.enqueue(vec![mk_probe("leader-1")]);
        let wait_enter = std::time::Instant::now() + Duration::from_secs(3);
        while !first_entered.load(Ordering::Acquire) && std::time::Instant::now() < wait_enter {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(first_entered.load(Ordering::Acquire), "leader must start DNS lookup");

        // Enqueue waiter-2 while leader-1 is in-flight so waiter-2 parks in waiting_for_domain.
        worker.enqueue(vec![mk_probe("waiter-2")]);
        let wait_park = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < wait_park {
            let parked = {
                let (lock, _) = &*worker.queue;
                lock.lock()
                    .unwrap()
                    .waiting_for_domain
                    .get("acme.example|default|org")
                    .is_some_and(|v| v.iter().any(|(p, _, _)| p.message_id == "waiter-2"))
            };
            if parked {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Release leader-1 (which immediately cancels itself); waiter-2 MUST be re-queued and succeed!
        release_leader.store(true, Ordering::Release);

        let wait_del = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < wait_del {
            if delivered.lock().unwrap().iter().any(|id| id == "waiter-2") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let ids = delivered.lock().unwrap().clone();
        assert!(
            ids.iter().any(|id| id == "waiter-2"),
            "waiter-2 must be re-queued and receive its logo when leader-1 is cancelled; delivered={ids:?}"
        );
    }

    #[test]
    fn tdd_r3_17_real_world_mva_chain_verifies_through_webpki() {
        // 1. Verify all 5 bundled real-world MVA root CA PEMs parse into valid webpki TrustAnchors
        //    and match the published DigiCert, Entrust, GlobalSign, and SSL.com MVA issuers.
        let anchors = bundled_mva_trust_anchors();
        assert_eq!(anchors.len(), 5, "all 5 real-world MVA roots must load");
        let mut root_orgs = Vec::new();
        for pem in BUNDLED_MVA_ROOTS_PEM {
            let ders = decode_pem_certs(pem.as_bytes());
            assert_eq!(ders.len(), 1);
            let (_, parsed) = x509_parser::parse_x509_certificate(ders[0].as_ref()).unwrap();
            let subj = parsed.subject().to_string();
            root_orgs.push(subj);
        }
        assert!(root_orgs.iter().any(|s| s.contains("DigiCert")), "missing DigiCert MVA root: {root_orgs:?}");
        assert!(root_orgs.iter().any(|s| s.contains("Entrust")), "missing Entrust MVA root: {root_orgs:?}");
        assert!(root_orgs.iter().any(|s| s.contains("GlobalSign")), "missing GlobalSign MVA root: {root_orgs:?}");
        assert!(root_orgs.iter().any(|s| s.contains("SSL")), "missing SSL.com MVA root: {root_orgs:?}");

        // 2. Construct a full 3-tier MVA chain modelled on DigiCert Verified Mark Root CA ->
        //    DigiCert Verified Mark Issuing CA (pathlen=0, KeyCertSign+CrlSign, BIMI EKU) ->
        //    VMC Leaf (SAN, BIMI EKU, O=, markType=Registered Mark, RFC 9399 gzipped SVG + SHA-256)
        //    and verify end-to-end through `rustls-webpki`.
        let root_key = KeyPair::generate().unwrap();
        let mut root_params = CertificateParams::default();
        root_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        root_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let mut rdn = DistinguishedName::new();
        rdn.push(DnType::OrganizationName, "DigiCert Inc");
        rdn.push(DnType::CommonName, "DigiCert Verified Mark Root CA (Test Fixture)");
        root_params.distinguished_name = rdn;
        root_params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        root_params.not_after = rcgen::date_time_ymd(2040, 1, 1);
        let root_cert = root_params.self_signed(&root_key).unwrap();
        let root_issuer = Issuer::from_params(&root_params, &root_key);

        let inter_key = KeyPair::generate().unwrap();
        let mut inter_params = CertificateParams::default();
        inter_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        inter_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        inter_params.extended_key_usages =
            vec![ExtendedKeyUsagePurpose::Other(vec![1, 3, 6, 1, 5, 5, 7, 3, 31])];
        let mut idn = DistinguishedName::new();
        idn.push(DnType::OrganizationName, "DigiCert Inc");
        idn.push(DnType::CommonName, "DigiCert Verified Mark RSA4096 SHA256 2024 CA1 (Test Fixture)");
        inter_params.distinguished_name = idn;
        inter_params.not_before = rcgen::date_time_ymd(2024, 1, 1);
        inter_params.not_after = rcgen::date_time_ymd(2034, 1, 1);
        let inter_cert = inter_params.signed_by(&inter_key, &root_issuer).unwrap();
        let inter_issuer = Issuer::from_params(&inter_params, &inter_key);

        let leaf_key = KeyPair::generate().unwrap();
        let mut leaf_params = CertificateParams::default();
        leaf_params.is_ca = IsCa::NoCa;
        leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf_params.subject_alt_names =
            vec![SanType::DnsName("brand-vmc.example".try_into().unwrap())];
        leaf_params.extended_key_usages =
            vec![ExtendedKeyUsagePurpose::Other(vec![1, 3, 6, 1, 5, 5, 7, 3, 31])];
        let mut ldn = DistinguishedName::new();
        ldn.push(DnType::OrganizationName, "Brand VMC Holdings");
        ldn.push(
            DnType::CustomDnType(vec![1, 3, 6, 1, 4, 1, 53087, 1, 13]),
            DnValue::Utf8String("Registered Mark".into()),
        );
        leaf_params.distinguished_name = ldn;
        leaf_params.not_before = rcgen::date_time_ymd(2025, 1, 1);
        leaf_params.not_after = rcgen::date_time_ymd(2027, 1, 1);
        leaf_params.custom_extensions = vec![CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 12],
            build_rfc9399_implicit_logotype_ext_der(VALID_SVG, true),
        )];
        let leaf_cert = leaf_params.signed_by(&leaf_key, &inter_issuer).unwrap();
        let chain_pem = format!("{}\n{}", leaf_cert.pem(), inter_cert.pem());

        let anchor = webpki::anchor_from_trusted_cert(root_cert.der()).unwrap().to_owned();
        let verified = verify_mark_certificate(
            chain_pem.as_bytes(),
            "brand-vmc.example",
            None,
            1_765_000_000,
            &[anchor],
        )
        .expect("3-tier MVA chain (Root -> pathlen=0 Intermediate -> RFC 9399 VMC leaf) must verify through webpki");
        assert_eq!(verified.kind, MarkKind::Vmc);
        assert!(verified.show_checkmark);
        assert_eq!(verified.organization, "Brand VMC Holdings");
        assert_eq!(verified.embedded_svg.as_deref(), Some(VALID_SVG));

        // 3. Verify a REAL publicly published DigiCert VMC PEM (`default._bimi.digicert.com`,
        //    valid 2026-03-05..2027-03-04) end-to-end through `rustls-webpki` against the
        //    actual bundled MVA roots (`bundled_mva_trust_anchors()`), including its real
        //    RFC 3709 logotype extension and SVG Tiny PS rendering!
        const REAL_DIGICERT_VMC: &[u8] = include_bytes!("bimi_roots/test_digicert_vmc.pem");
        let real_vmc = verify_mark_certificate(
            REAL_DIGICERT_VMC,
            "digicert.com",
            None,
            1_780_000_000, // 2026-05-28 UTC (inside cert validity window)
            anchors,
        )
        .expect("real public DigiCert VMC PEM must verify against bundled MVA roots");
        assert_eq!(real_vmc.kind, MarkKind::Vmc);
        assert!(real_vmc.show_checkmark);
        assert_eq!(real_vmc.organization, "DigiCert, Inc.");
        let real_svg = real_vmc.embedded_svg.as_deref().expect("real VMC embedded SVG");
        assert!(
            render_svg_circle(real_svg, LOGO_BITMAP_SIZE).is_ok(),
            "embedded SVG from real public DigiCert VMC must rasterize cleanly"
        );
    }

    #[test]
    fn tdd_r3_18_settings_about_logos_documents_unknown_crl_1h_policy() {
        let slint = std::fs::read_to_string("src/ui/desktop.slint").unwrap();
        let ar_po = std::fs::read_to_string("assets/translations/ar/LC_MESSAGES/bareed-desktop.po").unwrap();
        assert!(
            slint.contains("@tr(\"About logos\")"),
            "Settings must include an 'About logos' section"
        );
        assert!(
            slint.contains("revocation list (CRL) cannot be checked, the logo is still shown without a checkmark and expires after 1 hour so it can be re-checked when network lookups are allowed"),
            "Settings -> About logos must document unknown-CRL 1h expiry/recheck policy in EN"
        );
        assert!(
            ar_po.contains("msgid \"About logos\"")
                && ar_po.contains("msgstr \"حول الشعارات\"")
                && ar_po.contains("قائمة إلغاء الشهادة (CRL)")
                && ar_po.contains("وتنتهي صلاحيته بعد ساعة واحدة"),
            "Settings -> About logos must document unknown-CRL 1h expiry/recheck policy in AR"
        );
    }

    // -----------------------------------------------------------------------
    // Round-4 regression suite (Items 1–14)
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r4_1_org_and_subdomain_cache_keys_do_not_bleed() {
        let ca = TestCaFixture::new("R4CacheKeyMVA");
        let anchors = vec![ca.anchor()];
        let now: i64 = 1_765_000_000;
        let vmc_pem = ca.issue_leaf(
            "brand.test",
            "Brand Test Inc",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = MockHttpsServer::start(routes);
        let bimi_txt = format!("v=BIMI1; l=https://cdn.brand.test/l.svg; a={}", server.url("/vmc.pem"));

        let mk_target = |sender: &str, domain: &str| {
            let p = base_policy(
                sender,
                Some(&format!("mx.google.com; dkim=pass header.d={domain}; dmarc=pass header.from={domain}")),
            );
            evaluate_eligibility(&EligibilityInput {
                policy: &p,
                bimi_selector: None,
                bimi_selector_dkim_domains: &[],
                bimi_selector_dkim_signatures: &[],
                show_sender_logos: true,
            })
            .unwrap()
        };
        let t_org = mk_target("hi@brand.test", "brand.test");
        let t_sub = mk_target("hi@sub.brand.test", "sub.brand.test");
        assert_eq!(t_org.cache_key, "brand.test|default|org");
        assert_eq!(t_sub.cache_key, "brand.test|default|sub");

        // Policy A: p=reject; sp=none -> org MUST succeed, sub MUST fail in BOTH arrival orders.
        for org_first in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let store = Store::open(tmp.path()).unwrap();
            let mut dns = MockDns::new();
            dns.insert("_dmarc.brand.test", "v=DMARC1; p=reject; sp=none; pct=100", 86400);
            dns.insert("default._bimi.brand.test", &bimi_txt, 86400);
            let (r_org, r_sub) = if org_first {
                let o = resolve_domain_with(&store, &t_org, &dns, &server, &anchors, now);
                let s = resolve_domain_with(&store, &t_sub, &dns, &server, &anchors, now + 5);
                (o, s)
            } else {
                let s = resolve_domain_with(&store, &t_sub, &dns, &server, &anchors, now);
                let o = resolve_domain_with(&store, &t_org, &dns, &server, &anchors, now + 5);
                (o, s)
            };
            assert_eq!(r_org.status, BimiStatus::Ok, "p=reject org mail must get logo (org_first={org_first})");
            assert_eq!(r_sub.status, BimiStatus::None, "sp=none sub mail must NOT inherit org Ok cache (org_first={org_first})");
        }

        // Policy B: p=none; sp=reject -> sub MUST succeed, org MUST fail in BOTH arrival orders.
        for sub_first in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let store = Store::open(tmp.path()).unwrap();
            let mut dns = MockDns::new();
            dns.insert("_dmarc.brand.test", "v=DMARC1; p=none; sp=reject; pct=100", 86400);
            dns.insert("default._bimi.brand.test", &bimi_txt, 86400);
            let (r_org, r_sub) = if sub_first {
                let s = resolve_domain_with(&store, &t_sub, &dns, &server, &anchors, now);
                let o = resolve_domain_with(&store, &t_org, &dns, &server, &anchors, now + 5);
                (o, s)
            } else {
                let o = resolve_domain_with(&store, &t_org, &dns, &server, &anchors, now);
                let s = resolve_domain_with(&store, &t_sub, &dns, &server, &anchors, now + 5);
                (o, s)
            };
            assert_eq!(r_sub.status, BimiStatus::Ok, "sp=reject sub mail must get logo (sub_first={sub_first})");
            assert_eq!(r_org.status, BimiStatus::None, "p=none org mail must NOT inherit sub Ok cache (sub_first={sub_first})");
        }
    }

    #[test]
    fn tdd_r4_2_mixed_sender_checks_normalized_addresses_and_over_100_members() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let acct = "acct-mixed";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();

        // 1. Same display name ("Customer Support") with DIFFERENT addresses -> mixed_senders = true!
        store
            .ingest(
                acct,
                "same-name-1",
                serde_json::json!({
                    "id": "same-name-1", "folder": "INBOX", "subject": "Ticket 1",
                    "conversation": "conv-same-name",
                    "from": { "emailAddress": { "name": "Customer Support", "address": "help@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();
        store
            .ingest(
                acct,
                "same-name-2",
                serde_json::json!({
                    "id": "same-name-2", "folder": "INBOX", "subject": "Re: Ticket 1",
                    "conversation": "conv-same-name",
                    "from": { "emailAddress": { "name": "Customer Support", "address": "spoof@other.test" } },
                    "receivedDateTime": "2026-12-10T10:05:00Z"
                }),
                &[],
            )
            .unwrap();

        // 2. Same normalized address (different casing) -> mixed_senders = false!
        store
            .ingest(
                acct,
                "same-addr-1",
                serde_json::json!({
                    "id": "same-addr-1", "folder": "INBOX", "subject": "Receipt",
                    "conversation": "conv-same-addr",
                    "from": { "emailAddress": { "name": "Acme Billing", "address": "Billing@Acme.Example" } },
                    "receivedDateTime": "2026-12-10T09:00:00Z"
                }),
                &[],
            )
            .unwrap();
        store
            .ingest(
                acct,
                "same-addr-2",
                serde_json::json!({
                    "id": "same-addr-2", "folder": "INBOX", "subject": "Re: Receipt",
                    "conversation": "conv-same-addr",
                    "from": { "emailAddress": { "name": "Acme", "address": "billing@acme.example" } },
                    "receivedDateTime": "2026-12-10T09:05:00Z"
                }),
                &[],
            )
            .unwrap();

        // 3. 101-member conversation (exceeds MEMBERS_READ=100): full sender set cannot be established -> mixed_senders = true!
        let mut batch = Vec::with_capacity(101);
        for i in 0..101 {
            let mins = i % 60;
            let hrs = 1 + (i / 60);
            batch.push((
                format!("big-{i:03}"),
                serde_json::json!({
                    "id": format!("big-{i:03}"), "folder": "INBOX", "subject": "Long thread",
                    "conversation": "conv-101",
                    "from": { "emailAddress": { "name": "Acme", "address": "billing@acme.example" } },
                    "receivedDateTime": format!("2026-12-09T{hrs:02}:{mins:02}:00Z")
                }),
            ));
        }
        store.ingest_many(acct, batch).unwrap();

        let rows = store.conversations(acct, "INBOX", 0, "", &|| false).unwrap();
        let by_subj = |needle: &str| {
            rows.iter()
                .find(|r| r.title.contains(needle))
                .cloned()
                .unwrap_or_else(|| panic!("missing conversation containing {needle:?}; rows={:?}", rows.iter().map(|r| (&r.title, &r.conversation, r.count)).collect::<Vec<_>>()))
        };
        assert!(
            by_subj("Ticket 1").mixed_senders,
            "same display name with different email addresses MUST set mixed_senders=true"
        );
        assert!(
            !by_subj("Receipt").mixed_senders,
            "same normalized address with different casing/display name must remain mixed_senders=false"
        );
        assert!(
            by_subj("Long thread").mixed_senders,
            "101-member conversation cannot establish full sender set and MUST set mixed_senders=true"
        );
    }

    #[test]
    fn tdd_r4_3_domain_block_and_safe_override_removal_invalidate_inflight_and_cached() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R4DomBlock");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-domblock";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-sub",
                serde_json::json!({
                    "id": "m-sub", "folder": "INBOX", "subject": "Update",
                    "from": { "emailAddress": { "name": "News", "address": "hi@news.example.com" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=news.example.com; dmarc=pass header.from=news.example.com",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let vmc_pem = ca.issue_leaf(
            "example.com",
            "Example Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));

        // Part A: Block `@example.com` while lookup for `hi@news.example.com` is in flight!
        struct PausingDns {
            bimi_txt: String,
            entered: Arc<AtomicBool>,
            release: Arc<AtomicBool>,
            pause_first: Arc<AtomicBool>,
        }
        impl DnsResolver for PausingDns {
            fn lookup_txt(
                &self,
                name: &str,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                if cancelled() {
                    return Err(DnsError::Cancelled);
                }
                if name == "_dmarc.example.com" {
                    if self.pause_first.swap(false, Ordering::AcqRel) {
                        self.entered.store(true, Ordering::Release);
                        let dl = std::time::Instant::now() + Duration::from_secs(3);
                        while !self.release.load(Ordering::Acquire) && std::time::Instant::now() < dl {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    Ok(vec![TxtRecord {
                        value: "v=DMARC1; p=reject; sp=reject; pct=100".into(),
                        ttl: 86400,
                    }])
                } else if name == "default._bimi.example.com" {
                    Ok(vec![TxtRecord {
                        value: self.bimi_txt.clone(),
                        ttl: 86400,
                    }])
                } else {
                    Err(DnsError::NxDomain)
                }
            }
        }
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let dns = Arc::new(PausingDns {
            bimi_txt: format!("v=BIMI1; l=https://cdn.example.com/l.svg; a={}", server.url("/vmc.pem")),
            entered: entered.clone(),
            release: release.clone(),
            pause_first: Arc::new(AtomicBool::new(true)),
        });
        let positives = Arc::new(AtomicUsize::new(0));
        let pos_bg = positives.clone();
        let worker = Worker::with_backends_and_anchors(
            store.clone(),
            dns,
            server,
            anchors,
            Arc::new(move |updates, _| {
                for u in updates {
                    if u.rgba_png.is_some() {
                        pos_bg.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }),
        );
        let probe = RowProbe {
            account: acct.into(),
            message_id: "m-sub".into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "hi@news.example.com".into(),
            network_allowed: true,
        };
        worker.enqueue(vec![probe.clone()]);
        let wait_in = std::time::Instant::now() + Duration::from_secs(3);
        while !entered.load(Ordering::Acquire) && std::time::Instant::now() < wait_in {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(entered.load(Ordering::Acquire), "lookup must be in flight");

        // Block parent domain `@example.com` while `hi@news.example.com` is in flight!
        let stamp_before = store.bimi_effective_stamp(acct, "m-sub", "hi@news.example.com");
        store
            .change_junk_senders(acct, |s| {
                s.blocked.push("@example.com".into());
                Ok(())
            })
            .unwrap();
        let stamp_after_block = store.bimi_effective_stamp(acct, "m-sub", "hi@news.example.com");
        assert_ne!(
            stamp_after_block, stamp_before,
            "blocking @example.com MUST bump effective stamp for hi@news.example.com"
        );
        release.store(true, Ordering::Release);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            positives.load(Ordering::SeqCst),
            0,
            "in-flight lookup for news.example.com MUST NOT deliver positive logo after @example.com is blocked"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-sub", "hi@news.example.com")
                .is_none(),
            "in-flight lookup MUST NOT cache positive logo for now-blocked subdomain"
        );

        // Part B: Add safe override for `hi@news.example.com` -> resolves and caches logo;
        // then REMOVE the safe override -> cached logo MUST immediately invalidate!
        store
            .change_junk_senders(acct, |s| s.trust("hi@news.example.com"))
            .unwrap();
        worker.enqueue(vec![probe]);
        let wait_ok = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < wait_ok {
            if worker
                .cached_for_message_with_sender(acct, "m-sub", "hi@news.example.com")
                .is_some()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-sub", "hi@news.example.com")
                .is_some(),
            "safe override must allow logo to cache"
        );

        // Remove the safe override (restoring `@example.com` block effect).
        let stamp_with_safe = store.bimi_effective_stamp(acct, "m-sub", "hi@news.example.com");
        store
            .change_junk_senders(acct, |s| {
                s.safe.retain(|e| !e.eq_ignore_ascii_case("hi@news.example.com"));
                Ok(())
            })
            .unwrap();
        assert_ne!(
            store.bimi_effective_stamp(acct, "m-sub", "hi@news.example.com"),
            stamp_with_safe,
            "removing a safe-list override MUST bump effective stamp"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-sub", "hi@news.example.com")
                .is_none(),
            "removing safe override must immediately invalidate cached logo"
        );
    }

    #[test]
    fn tdd_r4_4_expired_visible_badges_cleared_and_revalidated_respecting_ask() {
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
        let ca = TestCaFixture::new("R4ExpiryMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "a-exp";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-exp",
                serde_json::json!({
                    "id": "m-exp", "folder": "INBOX", "subject": "Hi",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let vmc_pem = ca.issue_leaf(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l=https://cdn.acme.example/l.svg; a={}", server.url("/vmc.pem")),
            86400,
        );
        let dns = Arc::new(dns);
        let batches: Arc<Mutex<Vec<(Vec<UiLogoUpdate>, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let batches_bg = batches.clone();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store.clone(),
            dns.clone(),
            server.clone(),
            anchors,
            Arc::new(move |u, g| {
                batches_bg.lock().unwrap().push((u, g));
            }),
        ));

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let account = crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![account]).unwrap();
        ws.set_bimi(worker.clone());
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
            title: "Hi".into(),
            subtitle: "Acme".into(),
            meta: "10:00".into(),
            unread: false,
            preview: "Hi".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "AC".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        }]));
        ws.seed_test_bimi_rows(
            vec![crate::store::Entry {
                id: "m-exp".into(),
                title: "Hi".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            }],
            rm.clone(),
            &ui,
        );
        ws.seed_test_bimi_detail(acct, "m-exp", "a@acme.example");

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let exp: i64 = 1_765_003_600;
        let install = |ws: &mut crate::workspace::Workspace| {
            ws.apply_bimi_updates_at(
                vec![UiLogoUpdate {
                    account: acct.into(),
                    message_id: "m-exp".into(),
                    sender_address: "a@acme.example".into(),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    message_stamp: 0,
                    expires_at: exp,
                }],
                worker.invalidation_generation(),
                exp - 10,
                &ui,
            );
        };
        install(&mut ws);
        // Before expiry -> stays visible on both surfaces.
        ws.check_bimi_expiry_at(exp - 1, &ui);
        assert!(rm.row_data(0).unwrap().has_logo && rm.row_data(0).unwrap().verified);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // At/after expiry with Ask ON -> cleared promptly from BOTH surfaces, ZERO network lookups!
        store.set_ask_before_pictures(true).unwrap();
        ws.check_bimi_expiry_at(exp + 1, &ui);
        assert!(!rm.row_data(0).unwrap().has_logo && !rm.row_data(0).unwrap().verified);
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(dns.count(), 0, "expiry revalidation MUST respect Ask before downloading pictures");
        assert_eq!(server.fetch_count(), 0);

        // At/after expiry with Ask OFF -> cleared promptly AND schedules revalidation!
        store.set_ask_before_pictures(false).unwrap();
        install(&mut ws);
        ws.check_bimi_expiry_at(exp + 1, &ui);
        assert!(!rm.row_data(0).unwrap().has_logo);
        assert!(!ui.get_sender_has_logo());
        let dl = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < dl && batches.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !batches.lock().unwrap().is_empty() && dns.count() > 0,
            "expiry must schedule revalidation when network lookups are allowed"
        );
    }

    #[test]
    fn tdd_r4_5_changed_artwork_updates_row_identical_skips() {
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
            id: "a-art".into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![acct]).unwrap();
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
            title: "Hello".into(),
            subtitle: "Acme".into(),
            meta: "10:00".into(),
            unread: false,
            preview: "Hi".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "AC".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        }]));
        ws.seed_test_bimi_rows(
            vec![crate::store::Entry {
                id: "m-art".into(),
                title: "Hello".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            }],
            rm.clone(),
            &ui,
        );

        let red_png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let green_png = encode_rendered_png(&render_svg_circle(ALT_CERT_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        assert_ne!(png_digest(&red_png), png_digest(&green_png));

        let sample_px = |img: &slint::Image| -> (u8, u8, u8) {
            let buf = img.to_rgba8().expect("rgba8 image");
            let px = buf.as_bytes();
            let idx = (32 * buf.width() as usize + 10) * 4;
            (px[idx], px[idx + 1], px[idx + 2])
        };

        // Attach a real Slint model-change observer (`FilterModel` peer) to `rm`
        // so we can prove 0 `row_changed` notifications on identical artwork and
        // exactly 1 `row_changed` notification when the artwork changes.
        let row_notifications = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let n_obs = row_notifications.clone();
        let _observer = slint::FilterModel::new(rm.clone(), move |_row: &Row| {
            n_obs.set(n_obs.get() + 1);
            true
        });
        row_notifications.set(0);

        ws.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a-art".into(),
                message_id: "m-art".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(red_png.clone()),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: i64::MAX,
            }],
            0,
            &ui,
        );
        assert_eq!(
            row_notifications.get(),
            1,
            "initial artwork must emit exactly 1 model-change notification"
        );
        let (r1, g1, _) = sample_px(&rm.row_data(0).unwrap().logo);
        assert!(r1 > g1 + 40, "initial artwork must be red, got ({r1}, {g1})");

        // Identical artwork re-delivery MUST emit 0 model-change notifications (no redundant write).
        row_notifications.set(0);
        ws.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a-art".into(),
                message_id: "m-art".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(red_png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: i64::MAX,
            }],
            0,
            &ui,
        );
        assert_eq!(
            row_notifications.get(),
            0,
            "identical artwork re-delivery must emit 0 model-change notifications"
        );
        let (r2, g2, _) = sample_px(&rm.row_data(0).unwrap().logo);
        assert_eq!((r2, g2), (r1, g1));

        // Changed artwork with IDENTICAL verified=true and verified_org="Acme Corp" MUST emit 1 notification!
        row_notifications.set(0);
        ws.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: "a-art".into(),
                message_id: "m-art".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(green_png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: i64::MAX,
            }],
            0,
            &ui,
        );
        assert_eq!(
            row_notifications.get(),
            1,
            "changed artwork must emit exactly 1 model-change notification"
        );
        let (r3, g3, _) = sample_px(&rm.row_data(0).unwrap().logo);
        assert!(
            g3 > r3 + 40,
            "changed artwork with same verified/org MUST update row.logo to green, got ({r3}, {g3})"
        );
    }

    #[test]
    fn tdd_r4_8_proxy_rejects_mixed_public_and_private_ips() {
        let proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = proxy_listener.local_addr().unwrap().port();
        proxy_listener.set_nonblocking(true).unwrap();
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = proxy_hits.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match proxy_listener.accept() {
                    Ok(_) => {
                        hits_bg.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        struct MixedIpDns;
        impl DnsResolver for MixedIpDns {
            fn lookup_txt(&self, _: &str, _: &dyn Fn() -> bool) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                Err(DnsError::NoRecords)
            }
            fn lookup_ips(&self, _: &str, _: &dyn Fn() -> bool) -> std::result::Result<Vec<IpAddr>, DnsError> {
                Ok(vec![
                    IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                    IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
                ])
            }
        }
        let proxy = ureq::Proxy::new(&format!("http://127.0.0.1:{proxy_port}")).unwrap();
        let fetcher = PublicHttpFetcher::with_proxy_and_dns(Arc::new(MixedIpDns), Some(proxy));
        let err = fetcher
            .get_https("https://mixed-ssrf.example/vmc.pem", MAX_CERT_BYTES, &|| false)
            .expect_err("mixed public+private IP set must be rejected before calling proxy");
        assert!(matches!(err, FetchError::Permanent(_)));
        std::thread::sleep(Duration::from_millis(40));
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        assert_eq!(proxy_hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn mail_server_answers_are_read_with_compressed_names() {
        let answer = |rdata: &[u8]| {
            let mut resp = encode_dns_query("example.org", 15).unwrap();
            resp[2] = 0x81;
            resp[3] = 0x80;
            resp[7] = 1; // one answer
            // Its name points back at the question.
            resp.extend_from_slice(&[0xC0, 12, 0, 15, 0, 1, 0, 0, 0, 60]);
            resp.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            resp.extend_from_slice(rdata);
            resp
        };
        let value = |pkt: &[u8]| decode_dns_mx_response(pkt).map(|r| r.into_iter().map(|r| r.value).collect::<Vec<_>>());
        assert_eq!(value(&answer(b"\x00\x0a\x04mail\x0aprotonmail\x02ch\x00")), Ok(vec!["10 mail.protonmail.ch".into()]));
        assert_eq!(value(&answer(b"\x00\x14\x02mx\xc0\x0c")), Ok(vec!["20 mx.example.org".into()]));
        // A name that points at itself, or past the end, is no name.
        let own = encode_dns_query("example.org", 15).unwrap().len() as u8 + 14;
        for bad in [&[0, 10, 0xC0, own][..], &[0, 10, 0xC0, 250], &[0, 10, 9, b'x'], &[0]] {
            assert_eq!(value(&answer(bad)), Err(DnsError::NoRecords), "{bad:?}");
        }
        // Several records: each stays within its own bytes, whatever follows.
        let answers = |records: &[(&[u8], &[u8])]| {
            let mut resp = encode_dns_query("example.org", 15).unwrap();
            resp[2] = 0x81;
            resp[3] = 0x80;
            resp[7] = records.len() as u8;
            for (name, rdata) in records {
                resp.extend_from_slice(name);
                resp.extend_from_slice(&[0, 15, 0, 1, 0, 0, 0, 60]);
                resp.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
                resp.extend_from_slice(rdata);
            }
            resp
        };
        let question: &[u8] = &[0xC0, 12];
        let next: &[u8] = b"\x00\x14\x02mx\xc0\x0c";
        assert_eq!(
            value(&answers(&[(question, b"\x00\x0a\x04mail\xc0\x0c"), (question, next)])),
            Ok(vec!["10 mail.example.org".into(), "20 mx.example.org".into()])
        );
        // In each of these the bytes that follow would complete the name.
        let bad: [(&str, &[u8], &[u8]); 6] = [
            ("no name at all", b"\x00\x0a", question),
            ("a label that ends in the next record", b"\x00\x0a\x04a", b"\x02xy\x00"),
            ("a name that ends in the next record", b"\x00\x0a\x02mx", b"\x02xy\x00"),
            ("a pointer cut in half", b"\x00\x0a\x02mx\xc0", b"\x0cabcdefghijkl\x00"),
            ("bytes after the name", b"\x00\x0a\x02mx\x00\x00", question),
            ("bytes after the pointer", b"\x00\x0a\x02mx\xc0\x0c\x00", question),
        ];
        for (what, rdata, name) in bad {
            assert_eq!(value(&answers(&[(question, rdata), (name, next)])), Ok(vec!["20 mx.example.org".into()]), "{what}");
        }
        let mut missing = answer(b"");
        missing[3] = 0x83;
        assert_eq!(value(&missing), Err(DnsError::NxDomain));
    }

    #[test]
    fn macos_mail_server_replies_are_kept_only_when_asked_for() {
        let rdata = b"\x00\x0a\x04mail\x0aprotonmail\x02ch\x00";
        let mut st = DnsSdQueryState { mx: true, ..Default::default() };
        dns_sd_handle_reply(&mut st, K_DNS_SERVICE_FLAGS_ADD, 0, K_DNS_SERVICE_TYPE_TXT, b"\x01x", 60);
        assert!(!st.done);
        dns_sd_handle_reply(&mut st, K_DNS_SERVICE_FLAGS_ADD, 0, 15, rdata, 60);
        assert!(st.done);
        assert_eq!(dns_sd_finalize(st).unwrap()[0].value, "10 mail.protonmail.ch");
        let mut st = DnsSdQueryState::default();
        dns_sd_handle_reply(&mut st, K_DNS_SERVICE_FLAGS_ADD, 0, 15, rdata, 60);
        assert!(!st.done && st.records.is_empty());
    }

    #[test]
    fn tdd_r4_9_dns_wire_rcode_mapping_never_negative_caches_transient() {
        let mk_resp = |rcode: u8| {
            let mut resp = encode_dns_query("_dmarc.rcode.example", 16).unwrap();
            resp[2] = 0x81;
            resp[3] = 0x80 | (rcode & 0x0F);
            resp
        };
        assert_eq!(decode_dns_txt_response(&mk_resp(3)), Err(DnsError::NxDomain));
        assert_eq!(decode_dns_txt_response(&mk_resp(0)), Err(DnsError::NoRecords));
        assert!(matches!(decode_dns_txt_response(&mk_resp(2)), Err(DnsError::Transient(_))));
        assert!(matches!(decode_dns_txt_response(&mk_resp(5)), Err(DnsError::Transient(_))));

        // Transient DNS error (e.g. SERVFAIL) MUST NOT be negative-cached on disk.
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let server = MockHttpsServer::start(HashMap::new());
        struct ServfailDns;
        impl DnsResolver for ServfailDns {
            fn lookup_txt(&self, _: &str, _: &dyn Fn() -> bool) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                Err(DnsError::Transient("RCODE 2 SERVFAIL".into()))
            }
        }
        let target = EligibleTarget {
            from_domain: "servfail.example".into(),
            org_domain: "servfail.example".into(),
            selector: "default".into(),
            cache_key: "servfail.example|default|org".into(),
        };
        let res = resolve_domain_with(&store, &target, &ServfailDns, &server, &[], 1_765_000_000);
        assert_eq!(res.status, BimiStatus::Transient);
        assert!(
            store.get_bimi_cache(&target.cache_key).unwrap().is_none(),
            "transient DNS error must NEVER write a negative entry to disk cache"
        );
    }

    #[test]
    fn tdd_r4_11_svg_duplicate_ids_rejected() {
        let dup_standalone = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><rect id="x" width="64" height="64" fill="#d92b2b"/><circle id="x" cx="32" cy="32" r="10" fill="#ffffff"/></svg>"##;
        assert!(
            sanitize_svg_tiny_ps(dup_standalone).is_err(),
            "duplicate SVG id attributes must be rejected"
        );
        let dup_with_use = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><defs><circle id="c" cx="10" cy="10" r="5" fill="#d92b2b"/><rect id="c" width="10" height="10" fill="#15803d"/></defs><use href="#c"/></svg>"##;
        assert!(
            sanitize_svg_tiny_ps(dup_with_use).is_err(),
            "duplicate SVG id targeted by <use> must be rejected"
        );
        let unique_ids = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><rect id="bg" width="64" height="64" fill="#d92b2b"/><circle id="fg" cx="32" cy="32" r="10" fill="#ffffff"/></svg>"##;
        assert!(sanitize_svg_tiny_ps(unique_ids).is_ok(), "unique SVG ids must remain allowed");
    }

    /// Avatar slots without a message (People, compose recipients) get a sender domain's
    /// logo only when its mark is verified (VMC, clean CRL), only from the existing caches,
    /// and only while "Show sender logos" is on.
    #[test]
    fn verified_domain_logo_is_verified_only_cache_only_and_gated() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        store.publish_show_sender_logos(true);
        let worker = Worker::new(store.clone(), Arc::new(|_, _| {}));
        worker.set_enabled(true);
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let now = now_unix_secs();
        let entry = |status: BimiStatus, verified: bool, kind: MarkKind, expires_at: i64| ResolvedBimi {
            status,
            rgba_png: Some(png.clone()),
            verified,
            mark_kind: kind,
            verified_org: "Acme Corp".into(),
            expires_at,
        };
        let put = |key: &str, e: ResolvedBimi| {
            worker.domain_cache.lock().unwrap().insert(key.to_owned(), e);
        };
        put("acme.example|default|org", entry(BimiStatus::Ok, true, MarkKind::Vmc, now + 3600));
        put("cmc.example|default|org", entry(BimiStatus::Ok, false, MarkKind::Cmc, now + 3600));
        put("gone.example|default|org", entry(BimiStatus::Ok, true, MarkKind::Vmc, now - 1));
        put("none.example|default|org", entry(BimiStatus::None, true, MarkKind::Vmc, now + 3600));
        put("acme.example|default|sub", entry(BimiStatus::Ok, false, MarkKind::Cmc, now + 3600));

        assert_eq!(
            worker.verified_domain_logo_png("News@ACME.example"),
            Some(png.clone()),
            "a verified (VMC) domain logo must reach the avatar slot"
        );
        assert_eq!(
            worker.verified_domain_logo_png("hi@cmc.example"),
            None,
            "certified-only (CMC) marks are not verified"
        );
        assert_eq!(worker.verified_domain_logo_png("hi@gone.example"), None, "an expired entry must not show");
        assert_eq!(worker.verified_domain_logo_png("hi@none.example"), None, "a negative entry must not show");
        assert_eq!(
            worker.verified_domain_logo_png("hi@mail.acme.example"),
            None,
            "subdomain mail uses its own `|sub` entry, which here is not verified"
        );
        assert_eq!(worker.verified_domain_logo_png("not-an-address"), None);
        assert_eq!(
            worker.verified_domain_logo_png("hi@unknown.example"),
            None,
            "no cached entry means no logo and no fetch"
        );

        // The encrypted stored cache is used when memory no longer holds the domain.
        save_cached(&store, "disk.example|default|org", &entry(BimiStatus::Ok, true, MarkKind::Vmc, now + 3600));
        assert_eq!(worker.verified_domain_logo_png("hi@disk.example"), Some(png.clone()));
        save_cached(&store, "diskcmc.example|default|org", &entry(BimiStatus::Ok, false, MarkKind::Cmc, now + 3600));
        assert_eq!(worker.verified_domain_logo_png("hi@diskcmc.example"), None);

        // A miss is remembered per domain: no stored-cache re-read until it expires, the
        // setting toggles, or a fresh result lands in memory.
        assert_eq!(worker.verified_domain_logo_png("hi@late.example"), None);
        save_cached(&store, "late.example|default|org", &entry(BimiStatus::Ok, true, MarkKind::Vmc, now + 3600));
        assert_eq!(
            worker.verified_domain_logo_png("hi@late.example"),
            None,
            "a remembered miss skips the stored cache"
        );
        put("late.example|default|org", entry(BimiStatus::Ok, true, MarkKind::Vmc, now + 3600));
        assert!(worker.verified_domain_logo_png("hi@late.example").is_some(), "memory is checked first");
        assert_eq!(worker.verified_domain_logo_png("hi@late2.example"), None);
        save_cached(&store, "late2.example|default|org", &entry(BimiStatus::Ok, true, MarkKind::Vmc, now + 3600));
        worker.set_enabled(true);
        assert!(
            worker.verified_domain_logo_png("hi@late2.example").is_some(),
            "toggling the setting forgets remembered misses"
        );

        // "Show sender logos" off hides it.
        store.publish_show_sender_logos(false);
        assert_eq!(worker.verified_domain_logo_png("news@acme.example"), None);
        store.publish_show_sender_logos(true);
        assert!(worker.verified_domain_logo_png("news@acme.example").is_some());

        // Bytes known not to decode never reach an avatar.
        worker.undecodable_digests.lock().unwrap().insert(png_digest(&png), ());
        assert_eq!(worker.verified_domain_logo_png("news@acme.example"), None);
    }

    /// A remembered "no verified logo" answer is forgotten as soon as a worker stores a new
    /// result for that domain.
    #[test]
    fn verified_domain_logo_miss_is_cleared_when_worker_stores_a_result() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        store.publish_show_sender_logos(true);
        let ca = TestCaFixture::new("MissClearMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-miss";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-ok",
                serde_json::json!({
                    "id": "m-ok", "folder": "INBOX", "subject": "Hello",
                    "from": { "emailAddress": { "name": "Acme", "address": "hi@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();
        let vmc_pem = ca.issue_leaf(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l=https://cdn.acme.example/l.svg; a={}", server.url("/vmc.pem")),
            86400,
        );
        let worker = Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            server,
            anchors,
            Arc::new(|_, _| {}),
        );
        worker.set_enabled(true);
        let key = "acme.example|default|org".to_owned();

        assert_eq!(worker.verified_domain_logo_png("hi@acme.example"), None);
        assert!(
            worker.domain_logo_misses.lock().unwrap().get(&key).is_some(),
            "the miss is remembered"
        );

        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-ok".into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "hi@acme.example".into(),
            network_allowed: true,
        }]);
        let dl = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < dl && worker.domain_cache.lock().unwrap().get(&key).is_none() {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            worker.domain_cache.lock().unwrap().get(&key).is_some(),
            "the worker stored a result for the domain"
        );
        assert!(
            worker.domain_logo_misses.lock().unwrap().get(&key).is_none(),
            "storing a result must forget the remembered miss"
        );
    }

    #[test]
    fn tdd_r4_14_verified_logo_for_contract() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R4ContractMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-contract";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-ok",
                serde_json::json!({
                    "id": "m-ok", "folder": "INBOX", "subject": "Hello",
                    "from": { "emailAddress": { "name": "Acme", "address": "hi@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-spoof",
                serde_json::json!({
                    "id": "m-spoof", "folder": "INBOX", "subject": "Spoof",
                    "from": { "emailAddress": { "name": "Acme", "address": "hi@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:01:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; spf=pass; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let vmc_pem = ca.issue_leaf(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/vmc.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l=https://cdn.acme.example/l.svg; a={}", server.url("/vmc.pem")),
            86400,
        );
        let worker = Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            server,
            anchors,
            Arc::new(|_, _| {}),
        );

        worker.enqueue(vec![
            RowProbe {
                account: acct.into(),
                message_id: "m-ok".into(),
                folder: "INBOX".into(),
                folder_name: String::new(),
                folder_role: "inbox".into(),
                provider: ReceivingProvider::Gmail,
                sender_address: "hi@acme.example".into(),
                network_allowed: true,
            },
            RowProbe {
                account: acct.into(),
                message_id: "m-spoof".into(),
                folder: "INBOX".into(),
                folder_name: String::new(),
                folder_role: "inbox".into(),
                provider: ReceivingProvider::Gmail,
                sender_address: "hi@acme.example".into(),
                network_allowed: true,
            },
        ]);
        let dl = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < dl {
            if worker
                .verified_logo_for(
                    acct,
                    "m-ok",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "hi@acme.example",
                )
                .is_some()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-ok",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "hi@acme.example",
                )
                .is_some(),
            "verified_logo_for must return decoded image for fresh Ok message that passed gate"
        );
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-ok",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "HI@ACME.EXAMPLE",
                )
                .is_some(),
            "verified_logo_for must match normalized sender address case-insensitively"
        );
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-ok",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "spoof@evil.example",
                )
                .is_none(),
            "verified_logo_for must return None when sender address does not match cached From address"
        );
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-ok",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "",
                )
                .is_none(),
            "verified_logo_for must return None when sender address is empty"
        );
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-spoof",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "hi@acme.example",
                )
                .is_none(),
            "verified_logo_for must return None for SPF-only/SoftSeal message that failed gate"
        );
        // Junk folder by role or display name must be rejected by verified_logo_for.
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-ok",
                    "F_CUSTOM",
                    "Custom",
                    "junk",
                    ReceivingProvider::Gmail,
                    "hi@acme.example",
                )
                .is_none(),
            "verified_logo_for must return None for junk folder role"
        );
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-ok",
                    "F_OPAQUE",
                    "Junk",
                    "custom",
                    ReceivingProvider::Gmail,
                    "hi@acme.example",
                )
                .is_none(),
            "verified_logo_for must return None for junk folder display name"
        );
        // Picture-blocked sender must be rejected by verified_logo_for.
        store
            .picture_permission(acct, "hi@acme.example", Some(false))
            .unwrap();
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-ok",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "hi@acme.example",
                )
                .is_none(),
            "verified_logo_for must return None when sender pictures are blocked"
        );
        // Cached entry flagged `folder_junk = true` must be rejected even for INBOX.
        store
            .picture_permission(acct, "hi@acme.example", Some(true))
            .unwrap();
        {
            let mut mc = worker.message_cache.lock().unwrap();
            let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap())
                .unwrap();
            mc.insert(
                (acct.into(), "m-junk-cached".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "hi@acme.example".into(),
                    folder_junk: true,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-junk-cached", "hi@acme.example"),
                },
            );
        }
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-junk-cached",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "hi@acme.example",
                )
                .is_none(),
            "verified_logo_for must reject cached entries marked folder_junk=true"
        );

        // Blocking the parent domain immediately revokes verified_logo_for!
        store
            .change_junk_senders(acct, |s| {
                s.blocked.push("@acme.example".into());
                Ok(())
            })
            .unwrap();
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-ok",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "hi@acme.example",
                )
                .is_none(),
            "verified_logo_for must return None once sender/domain is blocked"
        );

        // Confirm zero `brand-logo/` keys were written to Store.
        for k in store.debug_bimi_raw_keys() {
            assert!(
                !String::from_utf8_lossy(&k).contains("brand-logo/"),
                "must never store brand-logo/* keys"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Round 5 regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r5_1_macos_dns_sd_negative_answers_and_cname_filtering() {
        // Must pass kDNSServiceFlagsReturnIntermediates (0x1000) so mDNSResponder
        // delivers negative answers instead of blocking for 5 s -> Transient.
        assert_ne!(
            MACOS_DNS_SD_QUERY_FLAGS & K_DNS_SERVICE_FLAGS_RETURN_INTERMEDIATES,
            0,
            "macOS DNSServiceQueryRecord flags must include kDNSServiceFlagsReturnIntermediates (0x1000)"
        );
        assert_eq!(K_DNS_SERVICE_ERR_NO_SUCH_NAME, -65538);
        assert_eq!(K_DNS_SERVICE_ERR_NO_SUCH_RECORD, -65554);

        // 1. Intermediate CNAME (rrtype=5) MUST be ignored (query stays open),
        //    and subsequent NXDOMAIN (-65538) MUST return NxDomain (never Transient).
        let mut st_nx = DnsSdQueryState::default();
        dns_sd_handle_reply(&mut st_nx, 0, 0, 5, b"\x04dest\x07example\x00", 60);
        assert!(!st_nx.done, "CNAME intermediate reply must NOT end TXT query");
        dns_sd_handle_reply(&mut st_nx, 0, K_DNS_SERVICE_ERR_NO_SUCH_NAME, 16, &[], 0);
        assert!(st_nx.done);
        assert_eq!(dns_sd_finalize(st_nx), Err(DnsError::NxDomain));

        // 2. Intermediate CNAME followed by NoSuchRecord (-65554) -> NoRecords (never Transient).
        let mut st_nr = DnsSdQueryState::default();
        dns_sd_handle_reply(&mut st_nr, K_DNS_SERVICE_FLAGS_ADD, 0, 5, b"\x04dest\x00", 60);
        assert!(!st_nr.done, "CNAME reply must NOT end TXT query");
        dns_sd_handle_reply(&mut st_nr, 0, K_DNS_SERVICE_ERR_NO_SUCH_RECORD, 16, &[], 0);
        assert!(st_nr.done);
        assert_eq!(dns_sd_finalize(st_nr), Err(DnsError::NoRecords));

        // 3. Negative cache reply (error_code=0, rrtype=16, rdlen=0, no MORE_COMING)
        //    -> NoRecords (never Transient).
        let mut st_empty = DnsSdQueryState::default();
        dns_sd_handle_reply(&mut st_empty, 0, 0, K_DNS_SERVICE_TYPE_TXT, &[], 30);
        assert!(st_empty.done);
        assert_eq!(dns_sd_finalize(st_empty), Err(DnsError::NoRecords));

        // 4. Intermediate CNAME followed by real TXT record (rrtype=16) -> Ok.
        let mut st_ok = DnsSdQueryState::default();
        dns_sd_handle_reply(&mut st_ok, 0, 0, 5, b"\x06target\x00", 60);
        assert!(!st_ok.done);
        let payload = b"v=BIMI1; a=https://example.test/vmc.pem";
        let mut rdata = Vec::with_capacity(1 + payload.len());
        rdata.push(payload.len() as u8);
        rdata.extend_from_slice(payload);
        dns_sd_handle_reply(
            &mut st_ok,
            K_DNS_SERVICE_FLAGS_ADD,
            0,
            K_DNS_SERVICE_TYPE_TXT,
            &rdata,
            300,
        );
        assert!(st_ok.done);
        assert_eq!(
            dns_sd_finalize(st_ok),
            Ok(vec![TxtRecord {
                value: "v=BIMI1; a=https://example.test/vmc.pem".into(),
                ttl: 300,
            }])
        );

        // 5. Real error (e.g. kDNSServiceErr_Timeout = -65568) -> Transient.
        let mut st_to = DnsSdQueryState::default();
        dns_sd_handle_reply(&mut st_to, 0, -65568, 16, &[], 0);
        assert!(st_to.done);
        assert!(matches!(dns_sd_finalize(st_to), Err(DnsError::Transient(_))));
    }

    #[test]
    fn tdd_r5_3_expired_positive_update_rejected_before_decode() {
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
            id: "a-exp".into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![acct]).unwrap();
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
            title: "Alert".into(),
            subtitle: "Acme".into(),
            meta: "10:00".into(),
            unread: false,
            preview: "Hi".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "AC".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        }]));
        ws.seed_test_bimi_rows(
            vec![crate::store::Entry {
                id: "m-exp".into(),
                title: "Alert".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            }],
            rm.clone(),
            &ui,
        );
        ws.seed_test_bimi_detail("a-exp", "m-exp", "a@acme.example");

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let exp = 1_800_000_000i64;

        // Delayed delivery arriving AT or AFTER `expires_at` MUST be rejected before decode.
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: "a-exp".into(),
                message_id: "m-exp".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png.clone()),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: exp,
            }],
            0,
            exp,
            &ui,
        );
        assert!(!rm.row_data(0).unwrap().has_logo, "expired update must not show list logo");
        assert!(!rm.row_data(0).unwrap().verified, "expired update must not show list checkmark");
        assert!(!ui.get_sender_has_logo(), "expired update must not show reading-pane logo");
        assert!(!ui.get_sender_verified(), "expired update must not show reading-pane checkmark");
        assert_eq!(ws.bimi_shown_len(), 0);

        // Fresh delivery BEFORE `expires_at` succeeds.
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: "a-exp".into(),
                message_id: "m-exp".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png.clone()),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: exp + 60,
            }],
            0,
            exp,
            &ui,
        );
        assert!(rm.row_data(0).unwrap().verified);
        assert!(ui.get_sender_verified());

        // Expire badge at `exp + 61`, then replay the delayed expired positive update.
        ws.check_bimi_expiry_at(exp + 61, &ui);
        assert!(!rm.row_data(0).unwrap().verified);
        assert!(!ui.get_sender_verified());

        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: "a-exp".into(),
                message_id: "m-exp".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: exp + 60,
            }],
            0,
            exp + 65,
            &ui,
        );
        assert!(
            !rm.row_data(0).unwrap().has_logo && !rm.row_data(0).unwrap().verified,
            "delayed expired positive update must never bring a list checkmark back"
        );
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "delayed expired positive update must never bring a reading-pane checkmark back"
        );
    }

    #[test]
    fn tdd_r5_4_bimi_shown_pruned_on_folder_and_account_switch() {
        use crate::{Desktop, Row};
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
        let a1 = crate::store::Account {
            id: "a1".into(),
            email: "u1@gmail.com".into(),
            provider: "imap".into(),
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("ARCHIVE".into(), "Archive".into(), "archive".into(), false),
            ],
            ..Default::default()
        };
        let a2 = crate::store::Account {
            id: "a2".into(),
            email: "u2@gmail.com".into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![a1, a2]).unwrap();
        let mk_row = || Row {
            title: "Subj".into(),
            subtitle: "Acme".into(),
            meta: "10:00".into(),
            unread: false,
            preview: "Hi".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "AC".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        };
        let mk_entry = |id: &str| crate::store::Entry {
            id: id.into(),
            title: "Subj".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            ..Default::default()
        };

        // 1. Display m1 and m2 in a1/INBOX, with m1 selected in the reading pane.
        ws.seed_test_bimi_rows(
            vec![mk_entry("m1"), mk_entry("m2")],
            std::rc::Rc::new(slint::VecModel::from(vec![mk_row(), mk_row()])),
            &ui,
        );
        ws.seed_test_bimi_detail("a1", "m1", "a@acme.example");
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let exp = 1_900_000_000i64;
        ws.apply_bimi_updates_at(
            vec![
                UiLogoUpdate {
                    account: "a1".into(),
                    message_id: "m1".into(),
                    sender_address: "a@acme.example".into(),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme".into(),
                    message_stamp: 0,
                    expires_at: exp,
                },
                UiLogoUpdate {
                    account: "a1".into(),
                    message_id: "m2".into(),
                    sender_address: "a@acme.example".into(),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme".into(),
                    message_stamp: 0,
                    expires_at: exp,
                },
            ],
            0,
            exp - 100,
            &ui,
        );
        assert_eq!(ws.bimi_shown_len(), 2);

        // 2. Replace visible rows with only m3 while keeping m1 selected -> m2 MUST be pruned, m1 kept.
        ws.seed_test_bimi_rows(
            vec![mk_entry("m3")],
            std::rc::Rc::new(slint::VecModel::from(vec![mk_row()])),
            &ui,
        );
        assert!(ws.bimi_shown_contains("a1", "m1"), "selected message must remain in bimi_shown");
        assert!(!ws.bimi_shown_contains("a1", "m2"), "offscreen row m2 must be pruned from bimi_shown");
        assert_eq!(ws.bimi_shown_len(), 1);

        // 3. Switch folder -> bimi_shown MUST be pruned to 0.
        ws.pick_folder(1, &ui).unwrap();
        assert_eq!(ws.bimi_shown_len(), 0, "switching folder must prune bimi_shown");

        // 4. Populate a1 row again, then switch to account a2 -> bimi_shown MUST be pruned to 0.
        ws.seed_test_bimi_rows(
            vec![mk_entry("m4")],
            std::rc::Rc::new(slint::VecModel::from(vec![mk_row()])),
            &ui,
        );
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: "a1".into(),
                message_id: "m4".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Acme".into(),
                message_stamp: 0,
                expires_at: exp,
            }],
            0,
            exp - 100,
            &ui,
        );
        assert_eq!(ws.bimi_shown_len(), 1);
        ws.switch_account(1, &ui).unwrap();
        assert_eq!(ws.bimi_shown_len(), 0, "switching account must prune bimi_shown");
    }

    #[test]
    fn tdd_r5_5_linux_resolv_cleanup_symbol_preference_order() {
        let labels: Vec<&str> = LINUX_RESOLV_CLEANUP_SYMS.iter().map(|&(_, l)| l).collect();
        assert_eq!(
            labels,
            vec!["__res_ndestroy", "res_ndestroy", "__res_nclose", "res_nclose"],
            "Linux libresolv cleanup symbol order must prefer __res_ndestroy, then res_ndestroy, then nclose names"
        );
        for &(raw, label) in LINUX_RESOLV_CLEANUP_SYMS {
            assert_eq!(raw.last(), Some(&0), "symbol {label} must be NUL-terminated");
            assert_eq!(&raw[..raw.len() - 1], label.as_bytes());
        }
    }

    #[test]
    fn tdd_r5_9_reading_pane_skips_identical_image_and_refreshes_expiry() {
        use crate::Desktop;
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
            id: "a-pane".into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![acct]).unwrap();
        ws.seed_test_bimi_detail("a-pane", "m-pane", "a@acme.example");

        let red_png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let green_png = encode_rendered_png(&render_svg_circle(ALT_CERT_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let t0 = 1_800_000_000i64;

        // 1. Initial delivery writes the reading-pane image once.
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: "a-pane".into(),
                message_id: "m-pane".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(red_png.clone()),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: t0 + 100,
            }],
            0,
            t0,
            &ui,
        );
        assert_eq!(ws.bimi_detail_write_count(), 1);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // 2. Identical image with a later `expires_at` MUST skip reassigning `sender_logo`,
        //    while STILL refreshing the expiry tracked in `bimi_shown`.
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: "a-pane".into(),
                message_id: "m-pane".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(red_png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: t0 + 500,
            }],
            0,
            t0 + 50,
            &ui,
        );
        assert_eq!(
            ws.bimi_detail_write_count(),
            1,
            "identical reading-pane image must skip redundant UI reassignment"
        );

        // Past the OLD expiry (`t0 + 100`), badge MUST stay visible because expiry refreshed to `t0 + 500`.
        ws.check_bimi_expiry_at(t0 + 200, &ui);
        assert!(
            ui.get_sender_has_logo() && ui.get_sender_verified(),
            "reading-pane expiry must have been refreshed even when image write was skipped"
        );

        // 3. Different artwork MUST reassign the reading-pane image.
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: "a-pane".into(),
                message_id: "m-pane".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(green_png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: 0,
                expires_at: t0 + 600,
            }],
            0,
            t0 + 200,
            &ui,
        );
        assert_eq!(
            ws.bimi_detail_write_count(),
            2,
            "changed artwork must update the reading-pane image"
        );

        // Past the NEW expiry (`t0 + 600`), badge clears.
        ws.check_bimi_expiry_at(t0 + 601, &ui);
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());
    }

    // -----------------------------------------------------------------------
    // Round 6 regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r6_1_stale_probe_after_from_change_shows_no_logo_for_either_address() {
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
        let ca = TestCaFixture::new("R6SenderMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r6-1";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        // Sync has already updated the stored record's From to B (`b@beta.example`),
        // which has valid DKIM/DMARC/VMC — while a stale probe still names A (`a@alpha.example`).
        store
            .ingest(
                acct,
                "m-from",
                serde_json::json!({
                    "id": "m-from", "folder": "INBOX", "subject": "Changed sender",
                    "from": { "emailAddress": { "name": "Beta", "address": "b@beta.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=beta.example; dmarc=pass header.from=beta.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let vmc_pem = ca.issue_leaf(
            "beta.example",
            "Beta Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
        );
        let mut routes = HashMap::new();
        routes.insert("/beta.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        let mut dns_raw = MockDns::new();
        dns_raw.insert("_dmarc.beta.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns_raw.insert(
            "default._bimi.beta.example",
            &format!("v=BIMI1; l=https://cdn.beta.example/l.svg; a={}", server.url("/beta.pem")),
            86400,
        );
        let dns = Arc::new(dns_raw);
        let batches: Arc<Mutex<Vec<(Vec<UiLogoUpdate>, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let batches_cb = batches.clone();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store.clone(),
            dns.clone(),
            server.clone(),
            anchors,
            Arc::new(move |u, g| {
                batches_cb.lock().unwrap().push((u, g));
            }),
        ));

        // Enqueue the stale probe referring to old sender A (`a@alpha.example`) and
        // wait deterministically for the worker to finish processing it.
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-from".into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@alpha.example".into(),
            network_allowed: true,
        }]);
        assert!(
            worker.wait_processed_at_least(1, Duration::from_secs(3)),
            "worker must finish processing the stale probe before asserting zero activity"
        );

        // Stale probe MUST be dropped before eligibility/network: zero DNS/HTTP fetches,
        // no cached logo under A, B, or empty string, and no positive UI update emitted.
        assert_eq!(dns.count(), 0, "stale sender probe must perform 0 DNS lookups");
        assert_eq!(server.fetch_count(), 0, "stale sender probe must perform 0 HTTPS fetches");
        assert!(worker.cached_for_message_with_sender(acct, "m-from", "a@alpha.example").is_none());
        assert!(worker.cached_for_message_with_sender(acct, "m-from", "b@beta.example").is_none());
        assert!(worker.cached_for_message_with_sender(acct, "m-from", "").is_none());
        assert!(
            batches.lock().unwrap().is_empty(),
            "stale sender probe must not emit any logo updates"
        );

        // Also verify the UI delivery guard rejects mismatched or empty `sender_address`
        // on BOTH list row and reading pane (and clears any previously displayed art).
        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let ws_acct = crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![ws_acct]).unwrap();
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
            title: "Changed sender".into(),
            subtitle: "Alpha".into(),
            meta: "10:00".into(),
            unread: false,
            preview: "".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "A".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        }]));
        ws.seed_test_bimi_rows(
            vec![crate::store::Entry {
                id: "m-from".into(),
                title: "Changed sender".into(),
                subtitle: "Alpha".into(),
                address: "a@alpha.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            }],
            rm.clone(),
            &ui,
        );
        ws.seed_test_bimi_detail(acct, "m-from", "a@alpha.example");
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();

        // Delivering a positive update authenticated for B (`b@beta.example`) to a row/detail
        // displaying A (`a@alpha.example`) must NEVER show a logo.
        ws.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-from".into(),
                sender_address: "b@beta.example".into(),
                rgba_png: Some(png.clone()),
                verified: true,
                verified_org: "Beta Corp".into(),
                message_stamp: 0,
                expires_at: i64::MAX,
            }],
            0,
            &ui,
        );
        assert!(!rm.row_data(0).unwrap().has_logo && !rm.row_data(0).unwrap().verified);
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());

        // Delivering a positive update with an empty `sender_address` must also be rejected.
        ws.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-from".into(),
                sender_address: String::new(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Beta Corp".into(),
                message_stamp: 0,
                expires_at: i64::MAX,
            }],
            0,
            &ui,
        );
        assert!(!rm.row_data(0).unwrap().has_logo && !rm.row_data(0).unwrap().verified);
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());
    }

    #[test]
    fn tdd_r6_2_pre_commit_stamp_pause_cannot_preserve_old_positive_result() {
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
        let ca = TestCaFixture::new("R6CommitMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r6-2";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-race",
                serde_json::json!({
                    "id": "m-race", "remote": "rem-race", "folder": "INBOX", "subject": "Order",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            501,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/acme.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        struct DualServer(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualServer {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!("v=BIMI1; l=https://cdn.acme.example/l.svg; a={}", server.url("/acme.pem")),
            86400,
        );
        let batches: Arc<Mutex<Vec<(Vec<UiLogoUpdate>, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let batches_cb = batches.clone();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            Arc::new(DualServer(server, crl_server)),
            anchors,
            Arc::new(move |u, g| {
                batches_cb.lock().unwrap().push((u, g));
            }),
        ));

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let ws_acct = crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![ws_acct]).unwrap();
        ws.set_bimi(worker.clone());
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
            title: "Order".into(),
            subtitle: "Acme".into(),
            meta: "10:00".into(),
            unread: false,
            preview: "".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "A".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        }]));
        ws.seed_test_bimi_rows(
            vec![crate::store::Entry {
                id: "m-race".into(),
                title: "Order".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            }],
            rm.clone(),
            &ui,
        );
        ws.seed_test_bimi_detail(acct, "m-race", "a@acme.example");

        let old_stamp = store.bimi_effective_stamp(acct, "m-race", "a@acme.example");
        let probe = RowProbe {
            account: acct.into(),
            message_id: "m-race".into(),
            folder: "INBOX".into(),
            folder_name: String::new(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        };

        // Start a write that marks `m-race` as spam (`spamFlag=YES`), PAUSED right before commit!
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let store_w = store.clone();
        let writer = std::thread::spawn(move || {
            Store::set_before_bimi_commit_hook(entered_tx, release_rx);
            store_w
                .cache_policy_headers(
                    acct,
                    "m-race",
                    "rem-race",
                    &serde_json::json!({
                        "spamFlag": "YES",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                    }),
                )
                .unwrap();
        });
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("writer must reach pre-commit hook");

        // While paused BEFORE commit: the stamp MUST NOT have bumped yet!
        assert_eq!(
            store.bimi_effective_stamp(acct, "m-race", "a@acme.example"),
            old_stamp,
            "stamp must NOT be published before RocksDB commit"
        );

        // Run the worker while the write is paused before commit: it authenticates the old
        // committed record and produces a positive update stamped with `old_stamp` (never the new stamp!).
        worker.enqueue(vec![probe.clone()]);
        let dl = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < dl && batches.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(15));
        }
        let pre_commit_batches: Vec<_> = batches.lock().unwrap().drain(..).collect();
        assert_eq!(pre_commit_batches.len(), 1);
        assert_eq!(pre_commit_batches[0].0[0].message_stamp, old_stamp);
        assert!(pre_commit_batches[0].0[0].rgba_png.is_some());

        // Apply that pre-commit positive so both row and reading pane currently display it.
        ws.apply_bimi_updates(pre_commit_batches[0].0.clone(), pre_commit_batches[0].1, &ui);
        assert!(rm.row_data(0).unwrap().verified);
        assert!(ui.get_sender_verified());

        // Release commit -> RocksDB commits `spamFlag=YES`, THEN stamp bumps to `new_stamp`.
        release_tx.send(()).unwrap();
        writer.join().unwrap();
        let new_stamp = store.bimi_effective_stamp(acct, "m-race", "a@acme.example");
        assert_ne!(new_stamp, old_stamp, "stamp must bump strictly after commit");

        // The old positive cache entry is immediately invalid under `new_stamp`.
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-race", "a@acme.example")
                .is_none(),
            "old positive result must not survive under the post-commit stamp"
        );

        // Reprobing after commit reads the committed `spamFlag=YES` record and emits an
        // explicit removal that clears BOTH the list row and the reading pane.
        worker.enqueue(vec![probe]);
        let dl2 = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < dl2 && batches.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(15));
        }
        let post_commit_batches: Vec<_> = batches.lock().unwrap().drain(..).collect();
        assert!(!post_commit_batches.is_empty(), "post-commit reprobe must emit removal");
        for (u, g) in post_commit_batches {
            ws.apply_bimi_updates(u, g, &ui);
        }
        assert!(
            !rm.row_data(0).unwrap().has_logo && !rm.row_data(0).unwrap().verified,
            "list row must not keep the old positive result after commit"
        );
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "reading pane must not keep the old positive result after commit"
        );

        // Replaying the stale pre-commit positive update after commit MUST also be rejected.
        ws.apply_bimi_updates(pre_commit_batches[0].0.clone(), pre_commit_batches[0].1, &ui);
        assert!(!rm.row_data(0).unwrap().has_logo && !rm.row_data(0).unwrap().verified);
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());
    }

    #[test]
    fn tdd_r6_3_macos_reply_cb_checks_error_before_from_raw_parts() {
        use std::os::raw::c_void;
        let bogus_rdata = std::ptr::dangling::<u8>().cast::<c_void>();
        let reset_conversions = || DNS_SD_SLICE_CONVERSIONS.with(|c| c.set(0));
        let conversions = || DNS_SD_SLICE_CONVERSIONS.with(|c| c.get());

        // 1. Nonzero NXDOMAIN error with non-null bogus rdata & rdlen > 0 MUST perform
        //    0 slice conversions and produce NxDomain.
        reset_conversions();
        let mut st_nx = DnsSdQueryState::default();
        unsafe {
            dns_sd_reply_cb(
                std::ptr::null_mut(),
                K_DNS_SERVICE_FLAGS_ADD,
                0,
                K_DNS_SERVICE_ERR_NO_SUCH_NAME,
                std::ptr::null(),
                K_DNS_SERVICE_TYPE_TXT,
                1,
                32,
                bogus_rdata,
                60,
                (&mut st_nx as *mut DnsSdQueryState).cast::<c_void>(),
            );
        }
        assert_eq!(conversions(), 0, "error_code=-65538 must perform 0 slice conversions");
        assert!(st_nx.done);
        assert_eq!(dns_sd_finalize(st_nx), Err(DnsError::NxDomain));

        // 2. Nonzero NoSuchRecord error with bogus rdata -> 0 conversions, NoRecords.
        reset_conversions();
        let mut st_nr = DnsSdQueryState::default();
        unsafe {
            dns_sd_reply_cb(
                std::ptr::null_mut(),
                K_DNS_SERVICE_FLAGS_ADD,
                0,
                K_DNS_SERVICE_ERR_NO_SUCH_RECORD,
                std::ptr::null(),
                K_DNS_SERVICE_TYPE_TXT,
                1,
                16,
                bogus_rdata,
                0,
                (&mut st_nr as *mut DnsSdQueryState).cast::<c_void>(),
            );
        }
        assert_eq!(conversions(), 0, "error_code=-65554 must perform 0 slice conversions");
        assert!(st_nr.done);
        assert_eq!(dns_sd_finalize(st_nr), Err(DnsError::NoRecords));

        // 3. Intermediate CNAME (rrtype=5) with bogus rdata -> 0 conversions, ignored.
        reset_conversions();
        let mut st_cname = DnsSdQueryState::default();
        unsafe {
            dns_sd_reply_cb(
                std::ptr::null_mut(),
                K_DNS_SERVICE_FLAGS_ADD,
                0,
                0,
                std::ptr::null(),
                5,
                1,
                24,
                bogus_rdata,
                60,
                (&mut st_cname as *mut DnsSdQueryState).cast::<c_void>(),
            );
        }
        assert_eq!(conversions(), 0, "non-TXT rrtype must perform 0 slice conversions");
        assert!(!st_cname.done, "CNAME reply must not end TXT query");

        // 4. Successful TXT reply without ADD flag -> 0 conversions, NoRecords.
        reset_conversions();
        unsafe {
            dns_sd_reply_cb(
                std::ptr::null_mut(),
                0,
                0,
                0,
                std::ptr::null(),
                K_DNS_SERVICE_TYPE_TXT,
                1,
                16,
                bogus_rdata,
                30,
                (&mut st_cname as *mut DnsSdQueryState).cast::<c_void>(),
            );
        }
        assert_eq!(conversions(), 0, "TXT reply without ADD must perform 0 slice conversions");
        assert!(st_cname.done);
        assert_eq!(dns_sd_finalize(st_cname), Err(DnsError::NoRecords));

        // 5. Successful TXT ADD with NULL rdata -> 0 conversions, NoRecords.
        reset_conversions();
        let mut st_null = DnsSdQueryState::default();
        unsafe {
            dns_sd_reply_cb(
                std::ptr::null_mut(),
                K_DNS_SERVICE_FLAGS_ADD,
                0,
                0,
                std::ptr::null(),
                K_DNS_SERVICE_TYPE_TXT,
                1,
                16,
                std::ptr::null(),
                30,
                (&mut st_null as *mut DnsSdQueryState).cast::<c_void>(),
            );
        }
        assert_eq!(conversions(), 0, "null rdata must perform 0 slice conversions");
        assert!(st_null.done);
        assert_eq!(dns_sd_finalize(st_null), Err(DnsError::NoRecords));

        // 6. Successful TXT ADD with zero rdlen -> 0 conversions, NoRecords.
        reset_conversions();
        let mut st_zero = DnsSdQueryState::default();
        unsafe {
            dns_sd_reply_cb(
                std::ptr::null_mut(),
                K_DNS_SERVICE_FLAGS_ADD,
                0,
                0,
                std::ptr::null(),
                K_DNS_SERVICE_TYPE_TXT,
                1,
                0,
                bogus_rdata,
                30,
                (&mut st_zero as *mut DnsSdQueryState).cast::<c_void>(),
            );
        }
        assert_eq!(conversions(), 0, "zero rdlen must perform 0 slice conversions");
        assert!(st_zero.done);
        assert_eq!(dns_sd_finalize(st_zero), Err(DnsError::NoRecords));

        // 7. Successful TXT ADD with real wire TXT buffer -> exactly 1 conversion and parsed Ok record.
        reset_conversions();
        let mut st_ok = DnsSdQueryState::default();
        let payload = b"v=BIMI1; a=https://example.test/cert.pem";
        let mut rdata = Vec::with_capacity(1 + payload.len());
        rdata.push(payload.len() as u8);
        rdata.extend_from_slice(payload);
        unsafe {
            dns_sd_reply_cb(
                std::ptr::null_mut(),
                K_DNS_SERVICE_FLAGS_ADD,
                0,
                0,
                std::ptr::null(),
                K_DNS_SERVICE_TYPE_TXT,
                1,
                rdata.len() as u16,
                rdata.as_ptr().cast::<c_void>(),
                120,
                (&mut st_ok as *mut DnsSdQueryState).cast::<c_void>(),
            );
        }
        assert_eq!(conversions(), 1, "valid TXT ADD must perform exactly 1 slice conversion");
        assert!(st_ok.done);
        assert_eq!(
            dns_sd_finalize(st_ok),
            Ok(vec![TxtRecord {
                value: "v=BIMI1; a=https://example.test/cert.pem".into(),
                ttl: 120,
            }])
        );
    }

    #[test]
    fn tdd_r6_4_folder_role_becoming_junk_rejects_cached_and_async_logos() {
        use crate::Desktop;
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
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let acct = "a-role";
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        // Seed a fresh positive cached logo for `("a-role", "m-role")` in folder `F_CUSTOM`.
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-role".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-role", "a@acme.example"),
                },
            );
        }

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let ws_acct = crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("F_CUSTOM".into(), "Custom".into(), "custom".into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![ws_acct]).unwrap();
        ws.set_bimi(worker.clone());

        let mk_entries = || {
            vec![crate::store::Entry {
                id: "m-role".into(),
                title: "Statement".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "F_CUSTOM".into(),
                ..Default::default()
            }]
        };

        // 1. While F_CUSTOM has role="custom", BOTH cached row path (`show_rows`) AND cached
        //    reading-pane path (`apply_detail_sender_avatar`) restore the cached positive logo.
        ws.test_show_rows(mk_entries(), &ui).unwrap();
        assert!(
            ui.get_rows().row_data(0).unwrap().has_logo && ui.get_rows().row_data(0).unwrap().verified,
            "cached positive should show before folder becomes Junk"
        );
        ws.seed_test_bimi_detail_in_folder(acct, "m-role", "F_CUSTOM", "a@acme.example");
        ws.test_apply_detail_sender_avatar("Acme", &ui);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // 2. Folder's role becomes "junk" while the positive entry is STILL in `worker.message_cache`.
        ws.set_test_folder_role(acct, "F_CUSTOM", "junk");

        // Existing rows fast-path (`entries == self.entries`) MUST immediately clear stale art.
        ws.test_show_rows(mk_entries(), &ui).unwrap();
        let row_same = ui.get_rows().row_data(0).unwrap();
        assert!(
            !row_same.has_logo && !row_same.verified,
            "existing row must clear stale logo once folder role becomes Junk"
        );

        // Full rebuild cached row path MUST NOT restore the cached positive from `worker.message_cache`.
        ui.set_rows(crate::workspace::model(vec![]));
        ws.test_show_rows(mk_entries(), &ui).unwrap();
        let row_after = ui.get_rows().row_data(0).unwrap();
        assert!(
            !row_after.has_logo && !row_after.verified,
            "cached positive must NOT be restored in list row once folder role becomes Junk"
        );

        // Cached reading-pane path MUST reject it and clear any already-shown art.
        ws.seed_test_bimi_detail_in_folder(acct, "m-role", "F_CUSTOM", "a@acme.example");
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ws.test_apply_detail_sender_avatar("Acme", &ui);
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "cached positive must NOT be restored in reading pane once folder role becomes Junk"
        );

        // 3. Async delivery path (`apply_bimi_updates`) MUST also reject it AND clear any art
        //    already shown on BOTH row and reading pane.
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ws.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-role".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-role", "a@acme.example"),
                expires_at: i64::MAX,
            }],
            worker.invalidation_generation(),
            &ui,
        );
        let row_async = ui.get_rows().row_data(0).unwrap();
        assert!(!row_async.has_logo && !row_async.verified);
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());
    }

    #[test]
    fn tdd_r6_7_rtl_verified_header_keyboard_reaches_reader_more_and_geometry() {
        use crate::Desktop;
        use i_slint_backend_testing::ElementHandle;
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.set_rtl(true);
        ui.global::<crate::Dir>().set_rtl(true);
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("البريد الوارد".into());
        ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
        ui.set_show_sender_logos(true);

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();
        let sender = "شركة أكمي";
        let org = "شركة أكمي الدولية";
        ui.set_subject("كشف الحساب".into());
        ui.set_sender(sender.into());
        ui.set_info("إلى: أنا".into());
        ui.set_sender_initials("شأ".into());
        ui.set_sender_logo(img);
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ui.set_sender_verified_org(org.into());

        let opened: std::rc::Rc<std::cell::RefCell<Vec<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let opened_cb = opened.clone();
        ui.on_menu_items(move |name| {
            opened_cb.borrow_mut().push(name.to_string());
            crate::workspace::model(vec!["Message details".into()])
        });

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let want_more_label = crate::i18n::tr("Message actions");
        let want_sender_label = format!("{sender}، علامة تجارية موثّقة باسم {org}");
        let want_logo_label = format!("شعار {org}");

        let more_el = ElementHandle::find_by_accessible_label(&ui, &want_more_label)
            .next()
            .expect("RTL reading header must expose Message actions button");
        let sender_el = ElementHandle::find_by_accessible_label(&ui, &want_sender_label)
            .next()
            .expect("RTL reading header must expose verified sender label");
        let logo_el = ElementHandle::find_by_accessible_label(&ui, &want_logo_label)
            .next()
            .expect("RTL reading header must expose verified brand logo");

        // Geometry checks in RTL with verified header showing:
        // Left-to-right order inside the RTL reading pane: [reader-more] [sender label] [avatar+badge].
        let mp = more_el.absolute_position();
        let ms = more_el.size();
        let sp = sender_el.absolute_position();
        let ss = sender_el.size();
        let lp = logo_el.absolute_position();
        let ls = logo_el.size();
        assert!(ms.width > 0.0 && ms.height > 0.0, "reader-more must have positive size");
        assert!(ss.width > 0.0 && ss.height > 0.0, "sender label must have positive size");
        assert!(ls.width > 0.0 && ls.height > 0.0, "sender logo must have positive size");
        assert!(
            mp.x >= 0.0 && lp.x + ls.width <= 575.0,
            "RTL verified header must stay inside left-hand reading pane: more={mp:?}+{ms:?}, logo={lp:?}+{ls:?}"
        );
        assert!(
            mp.x + ms.width <= sp.x + 1.0,
            "RTL reader-more ({mp:?}+{ms:?}) must sit strictly left of verified sender label ({sp:?}+{ss:?})"
        );
        assert!(
            sp.x + ss.width <= lp.x + 1.0,
            "RTL verified sender label ({sp:?}+{ss:?}) must sit strictly left of avatar ({lp:?}+{ls:?})"
        );
        assert!(
            (mp.y - lp.y).abs() < 40.0,
            "RTL reader-more ({mp:?}) and avatar ({lp:?}) must align in the same header band"
        );

        // Keyboard reachability: Tab through the RTL focus chain until the reader's More button
        // receives focus (confirmed via its focus-scheduled tooltip), then press Return.
        let mut reached_more = false;
        for _ in 0..120 {
            ui.window().dispatch_event(WindowEvent::KeyPressed {
                text: Key::Tab.into(),
            });
            ui.window().dispatch_event(WindowEvent::KeyReleased {
                text: Key::Tab.into(),
            });
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(600));
            update_timers_and_animations();
            if ui.global::<crate::Tips>().get_message().as_str() == want_more_label {
                reached_more = true;
                ui.window().dispatch_event(WindowEvent::KeyPressed {
                    text: Key::Return.into(),
                });
                ui.window().dispatch_event(WindowEvent::KeyReleased {
                    text: Key::Return.into(),
                });
                update_timers_and_animations();
                break;
            }
        }
        assert!(
            reached_more,
            "keyboard Tab navigation must reach reader-more in RTL with verified header showing"
        );
        assert_eq!(
            ui.get_menu_name().as_str(),
            "Reader",
            "pressing Return on focused RTL reader-more must open the Reader menu"
        );
        assert!(
            opened.borrow().iter().any(|name| name == "Reader"),
            "Reader menu items callback must have been invoked, got {:?}",
            opened.borrow()
        );
        let menu_row = ElementHandle::find_by_element_type_name(&ui, "MenuRow")
            .next()
            .expect("Reader flyout MenuRow must be visible after keyboard Return");
        let menu_top = menu_row.absolute_position().y - 6.0;
        assert!(
            (menu_top - (mp.y + ms.height)).abs() < 2.0,
            "Reader menu top ({menu_top}) must anchor right below reader-more bottom ({})",
            mp.y + ms.height
        );
        ui.hide().unwrap();
    }

    // -----------------------------------------------------------------------
    // Round 7 regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r7_1_folder_role_sync_clears_reader_badge_and_stale_list_cache_on_refresh() {
        use crate::Desktop;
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
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let acct = "acct-r7-1";
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-sync".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-sync", "a@acme.example"),
                },
            );
            mc.insert(
                (acct.into(), "m-evict".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-evict", "a@acme.example"),
                },
            );
            mc.insert(
                (acct.into(), "m-fast".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-fast", "a@acme.example"),
                },
            );
        }

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let reader = crate::reader::Reader::manual();
        let mk_acct = |custom_role: &str| crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("F_CUSTOM".into(), "Custom".into(), custom_role.into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(reader, vec![mk_acct("custom")]).unwrap();
        ws.set_bimi(worker.clone());

        let entries = vec![
            crate::store::Entry {
                id: "m-sync".into(),
                title: "Statement".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "F_CUSTOM".into(),
                ..Default::default()
            },
            crate::store::Entry {
                id: "m-evict".into(),
                title: "Receipt".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            },
            crate::store::Entry {
                id: "m-fast".into(),
                title: "Notice".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            },
        ];
        let msg_json = serde_json::json!({
            "id": "m-sync",
            "folder": "F_CUSTOM",
            "subject": "Statement",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        // 1. Open verified message through the normal present + show_detail flow.
        ws.present(entries.clone(), vec![mk_acct("custom")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert!(
            ui.get_rows().row_data(0).unwrap().has_logo && ui.get_rows().row_data(0).unwrap().verified,
            "row 0 must start with verified logo"
        );
        assert!(
            ui.get_rows().row_data(1).unwrap().has_logo && ui.get_rows().row_data(1).unwrap().verified,
            "row 1 must start with verified logo"
        );
        assert!(
            ui.get_sender_has_logo() && ui.get_sender_verified(),
            "reading pane must start with verified badge and logo"
        );

        // 2. Sync a folder-role change to Junk WITHOUT changing the message itself,
        //    then run the normal refresh sequence (`present` + unchanged `show_detail`)
        //    without calling the avatar helper directly.
        ws.present(entries.clone(), vec![mk_acct("junk")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert!(
            !ui.get_rows().row_data(0).unwrap().has_logo && !ui.get_rows().row_data(0).unwrap().verified,
            "list row must clear logo & badge after folder role becomes Junk"
        );
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "reading pane must clear verified badge & logo after folder role becomes Junk on unchanged refresh"
        );
        // Wait for the background worker to finish handling the evicted junk probe
        // before re-seeding `m-sync` in step 3.
        assert!(
            worker.wait_processed_at_least(1, Duration::from_secs(3)),
            "worker must process evicted junk probe cleanly"
        );

        // 3. Opus P3-2: in the unchanged-list branch, if a non-open row loses its
        //    valid cache entry under `cached_for_message_with_sender` while its folder
        //    stays eligible, `present` MUST clear the row.
        assert!(
            ui.get_rows().row_data(1).unwrap().has_logo && ui.get_rows().row_data(1).unwrap().verified
        );
        worker
            .message_cache
            .lock()
            .unwrap()
            .remove(&(acct.into(), "m-evict".into()));
        ws.present(entries, vec![mk_acct("junk")], vec![], (0, 0), &ui)
            .unwrap();
        assert!(
            !ui.get_rows().row_data(1).unwrap().has_logo && !ui.get_rows().row_data(1).unwrap().verified,
            "unchanged-list refresh must clear rows that lost their valid cache entry"
        );

        // 4. Unchanged-detail fast-path directly on `m-fast` (in INBOX) when INBOX's
        //    role flips to Junk and `show_detail` runs with identical message JSON.
        let fast_json = serde_json::json!({
            "id": "m-fast",
            "folder": "INBOX",
            "subject": "Notice",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:02:00Z",
            "categories": []
        });
        ws.show_detail(2, fast_json.clone(), &ui).unwrap();
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        assert!(ui.get_rows().row_data(2).unwrap().has_logo && ui.get_rows().row_data(2).unwrap().verified);
        ws.set_test_folder_role(acct, "INBOX", "junk");
        ws.show_detail(2, fast_json, &ui).unwrap();
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "unchanged-detail fast path must revalidate and clear reader badge when folder role is Junk"
        );
        assert!(
            !ui.get_rows().row_data(2).unwrap().has_logo && !ui.get_rows().row_data(2).unwrap().verified,
            "unchanged-detail revalidation must also clear matching visible list row"
        );
    }

    #[test]
    fn tdd_r7_4_pending_commit_misses_cache_and_uncommitted_write_skips_stamp() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r7-4";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-pend",
                serde_json::json!({
                    "id": "m-pend", "remote": "rem-pend", "folder": "INBOX", "subject": "Hello",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let worker = Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        );
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let old_stamp = store.bimi_effective_stamp(acct, "m-pend", "a@acme.example");
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-pend".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: old_stamp,
                },
            );
        }
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-pend", "a@acme.example")
                .is_some(),
            "cache must hit before commit begins"
        );

        // Pause STRICTLY BETWEEN `inner.commit()` and `bump_bimi_message_stamp`:
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let store_w = store.clone();
        let writer = std::thread::spawn(move || {
            Store::set_after_bimi_commit_before_bump_hook(entered_tx, release_rx);
            store_w
                .cache_policy_headers(
                    acct,
                    "m-pend",
                    "rem-pend",
                    &serde_json::json!({
                        "spamFlag": "YES",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                    }),
                )
                .unwrap();
        });
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("writer must reach post-commit/pre-bump hook");

        // During the post-commit/pre-bump window, the pending marker MUST force cache misses!
        assert!(
            store.is_bimi_message_pending(acct, "m-pend"),
            "message must be marked pending during commit-to-bump window"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-pend", "a@acme.example")
                .is_none(),
            "cache lookup must miss while commit is pending before stamp bump"
        );
        assert!(
            worker
                .verified_logo_for(
                    acct,
                    "m-pend",
                    "INBOX",
                    "Inbox",
                    "inbox",
                    ReceivingProvider::Gmail,
                    "a@acme.example",
                )
                .is_none(),
            "verified_logo_for must miss while commit is pending before stamp bump"
        );

        release_tx.send(()).unwrap();
        writer.join().unwrap();
        assert!(!store.is_bimi_message_pending(acct, "m-pend"));
        assert_ne!(
            store.bimi_effective_stamp(acct, "m-pend", "a@acme.example"),
            old_stamp
        );
        assert!(worker
            .cached_for_message_with_sender(acct, "m-pend", "a@acme.example")
            .is_none());

        // Dropping an uncommitted `write_mail` transaction (which previously bumped
        // the stamp eagerly inside `write_mail_with`) must NOT bump the stamp or
        // leave the message marked pending.
        let mut updated = store.record(acct, "Mail", "m-pend").unwrap();
        let stamp_before_abort = store.bimi_message_stamp(acct, "m-pend");
        updated["spamFlag"] = serde_json::json!("NO");
        store
            .test_write_mail_then_drop_uncommitted(acct, "m-pend", &updated)
            .unwrap();
        assert_eq!(
            store.bimi_message_stamp(acct, "m-pend"),
            stamp_before_abort,
            "uncommitted write_mail transaction must never publish queued BIMI stamps"
        );
        assert!(!store.is_bimi_message_pending(acct, "m-pend"));
        assert_eq!(
            store.record(acct, "Mail", "m-pend").unwrap()["spamFlag"],
            serde_json::json!("YES"),
            "dropped transaction must leave the stored record unchanged"
        );
    }

    #[test]
    fn tdd_r8_1_open_message_stamp_bump_clears_list_row_and_a11y_name() {
        use crate::Desktop;
        use i_slint_backend_testing::ElementHandle;
        use slint::{ComponentHandle, Model};
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r8-1";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-open",
                serde_json::json!({
                    "id": "m-open", "remote": "rem-open", "folder": "INBOX", "subject": "Statement",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-open".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-open", "a@acme.example"),
                },
            );
        }

        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_show_sender_logos(true);

        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let entries = vec![crate::store::Entry {
            id: "m-open".into(),
            title: "Statement".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-open",
            "folder": "INBOX",
            "subject": "Statement",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();
        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));

        let row_sub = crate::bidi::safe_sender_list("Acme");
        let verified_row_label = format!("{row_sub}, verified brand Acme Corp, Statement");
        let plain_row_label = format!("{row_sub} Statement");
        assert!(
            ui.get_rows().row_data(0).unwrap().has_logo && ui.get_rows().row_data(0).unwrap().verified,
            "open message's list row must start with verified logo"
        );
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, &verified_row_label).count(),
            1,
            "open message's list row must expose verified accessible label before stamp bump"
        );

        // Bump the stamp of the OPEN message while its folder stays eligible (INBOX)
        // and `entries` is unchanged (e.g. spamFlag YES arrives via policy header cache).
        store
            .cache_policy_headers(
                acct,
                "m-open",
                "rem-open",
                &serde_json::json!({
                    "spamFlag": "YES",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                }),
            )
            .unwrap();

        // Refresh with identical `entries`: `present` calls `set_accounts` ->
        // `revalidate_detail_bimi` before the unchanged-list branch. The list row
        // MUST lose its logo, checkmark, and verified accessible name too.
        ws.present(entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();

        let row0 = ui.get_rows().row_data(0).unwrap();
        assert!(
            !row0.has_logo && !row0.verified && row0.verified_org.is_empty(),
            "open message's list row must clear logo, checkmark, and org after stamp bump"
        );
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "reading pane must clear logo, checkmark, and org after stamp bump"
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, &verified_row_label).count(),
            0,
            "open message's list row must NOT retain verified accessible name after stamp bump"
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, &plain_row_label).count(),
            1,
            "open message's list row must revert to unverified accessible name after stamp bump"
        );
    }

    #[test]
    fn tdd_r8_2_queued_positive_delivery_rejected_during_pending_commit_window() {
        use crate::Desktop;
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
        let acct = "acct-r8-2";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-pend-ui",
                serde_json::json!({
                    "id": "m-pend-ui", "remote": "rem-pend-ui", "folder": "INBOX", "subject": "Notice",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let old_stamp = store.bimi_effective_stamp(acct, "m-pend-ui", "a@acme.example");
        let captured_positive = UiLogoUpdate {
            account: acct.into(),
            message_id: "m-pend-ui".into(),
            sender_address: "a@acme.example".into(),
            rgba_png: Some(png),
            verified: true,
            verified_org: "Acme Corp".into(),
            message_stamp: old_stamp,
            expires_at: now_unix_secs() + 3600,
        };

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let entries = vec![crate::store::Entry {
            id: "m-pend-ui".into(),
            title: "Notice".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-pend-ui",
            "folder": "INBOX",
            "subject": "Notice",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });
        ws.present(entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();
        assert!(!ui.get_rows().row_data(0).unwrap().has_logo);
        assert!(!ui.get_sender_has_logo());

        // Pause strictly inside the post-commit / pre-stamp-bump window.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let store_w = store.clone();
        let writer = std::thread::spawn(move || {
            Store::set_after_bimi_commit_before_bump_hook(entered_tx, release_rx);
            store_w
                .cache_policy_headers(
                    acct,
                    "m-pend-ui",
                    "rem-pend-ui",
                    &serde_json::json!({
                        "spamFlag": "YES",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                    }),
                )
                .unwrap();
        });
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("writer must pause inside post-commit/pre-bump window");

        assert!(store.is_bimi_message_pending(acct, "m-pend-ui"));
        assert_eq!(
            store.bimi_effective_stamp(acct, "m-pend-ui", "a@acme.example"),
            old_stamp,
            "stamp has not been bumped yet inside the post-commit window"
        );
        assert!(
            !worker.delivery_stamp_matches(acct, "m-pend-ui", "a@acme.example", old_stamp),
            "shared delivery check must reject while pending-commit marker is active"
        );

        // Deliver the previously captured positive inside the post-commit/pre-bump window.
        ws.apply_bimi_updates(
            vec![captured_positive.clone()],
            worker.invalidation_generation(),
            &ui,
        );
        let row0 = ui.get_rows().row_data(0).unwrap();
        assert!(
            !row0.has_logo && !row0.verified && row0.verified_org.is_empty(),
            "list row must reject queued positive delivery during pending-commit window"
        );
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "reading pane must reject queued positive delivery during pending-commit window"
        );

        release_tx.send(()).unwrap();
        writer.join().unwrap();
        assert!(!store.is_bimi_message_pending(acct, "m-pend-ui"));
        assert_ne!(
            store.bimi_effective_stamp(acct, "m-pend-ui", "a@acme.example"),
            old_stamp
        );

        // Even after commit completes, the stale captured positive must still be rejected.
        ws.apply_bimi_updates(
            vec![captured_positive],
            worker.invalidation_generation(),
            &ui,
        );
        assert!(!ui.get_rows().row_data(0).unwrap().has_logo);
        assert!(!ui.get_sender_has_logo());
    }

    #[test]
    fn tdd_r8_3_folder_recovering_from_junk_to_normal_restores_logo_via_refresh() {
        use crate::Desktop;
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
        let ca = TestCaFixture::new("R8JunkRecoveryMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r8-3";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [
                        ["INBOX", "Inbox", "inbox", false],
                        ["F_CUSTOM", "Custom", "custom", false]
                    ]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-rec",
                serde_json::json!({
                    "id": "m-rec", "remote": "rem-rec", "folder": "F_CUSTOM", "subject": "Statement",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            803,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/acme.pem".into(), vmc_pem.into_bytes());
        let vmc_server = Arc::new(MockHttpsServer::start(routes));
        struct DualServer(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualServer {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!(
                "v=BIMI1; l=https://cdn.acme.example/l.svg; a={}",
                vmc_server.url("/acme.pem")
            ),
            86400,
        );

        let (tx, rx) = std::sync::mpsc::channel::<(Vec<UiLogoUpdate>, u64)>();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            Arc::new(DualServer(vmc_server, crl_server)),
            anchors,
            Arc::new(move |upds, gen| {
                let _ = tx.send((upds, gen));
            }),
        ));

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = |role: &str| crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("F_CUSTOM".into(), "Custom".into(), role.into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(
            crate::reader::Reader::manual(),
            vec![mk_acct("custom")],
        )
        .unwrap();
        ws.set_bimi(worker.clone());

        let entries = vec![crate::store::Entry {
            id: "m-rec".into(),
            title: "Statement".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "F_CUSTOM".into(),
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-rec",
            "folder": "F_CUSTOM",
            "subject": "Statement",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        // 1. Normal folder ("custom"): resolve through real Worker pipeline (no manual seeding).
        ws.present(entries.clone(), vec![mk_acct("custom")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        let (upds1, gen1) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker must deliver initial verified logo for normal folder");
        ws.apply_bimi_updates(upds1, gen1, &ui);
        assert!(
            ui.get_rows().row_data(0).unwrap().has_logo
                && ui.get_rows().row_data(0).unwrap().verified
                && ui.get_rows().row_data(0).unwrap().verified_org == "Acme Corp",
            "list row must display verified logo while folder is normal"
        );
        assert!(
            ui.get_sender_has_logo()
                && ui.get_sender_verified()
                && ui.get_sender_verified_org() == "Acme Corp",
            "reading pane must display verified logo while folder is normal"
        );

        // 2. Folder role flips to Junk: UI clears and Worker caches `i64::MAX` junk negative.
        let before_junk = *worker.processed_probes.0.lock().unwrap();
        ws.present(entries.clone(), vec![mk_acct("junk")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        let junk_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < junk_deadline {
            if worker
                .message_cache
                .lock()
                .unwrap()
                .get(&(acct.into(), "m-rec".into()))
                .is_some_and(|e| e.folder_junk)
            {
                break;
            }
            let cur = *worker.processed_probes.0.lock().unwrap();
            let rem = junk_deadline.saturating_duration_since(std::time::Instant::now());
            let _ = worker.wait_processed_at_least(
                (before_junk + 1).max(cur + 1),
                rem.min(Duration::from_millis(50)),
            );
        }
        while let Ok((u, g)) = rx.try_recv() {
            ws.apply_bimi_updates(u, g, &ui);
        }
        assert!(
            !ui.get_rows().row_data(0).unwrap().has_logo && !ui.get_rows().row_data(0).unwrap().verified,
            "list row must clear logo when folder becomes Junk"
        );
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "reading pane must clear logo when folder becomes Junk"
        );
        {
            let mut mc = worker.message_cache.lock().unwrap();
            let neg = mc
                .get(&(acct.into(), "m-rec".into()))
                .expect("junk probe must cache negative entry");
            assert!(neg.rgba_png.is_none());
            assert_eq!(neg.expires_at, i64::MAX);
            assert!(neg.folder_junk, "negative cache entry must record folder_junk=true");
        }

        // 3. Folder role returns to normal ("custom") WITHOUT any manual cache reseeding:
        //    normal refresh MUST evict the junk negative, re-queue the probe, and
        //    restore the verified logo on BOTH list row and reading pane.
        ws.present(entries, vec![mk_acct("custom")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut recovered = false;
        while std::time::Instant::now() < deadline {
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            if let Ok((upds, gen)) = rx.recv_timeout(rem) {
                let has_pos = upds.iter().any(|u| u.rgba_png.is_some());
                ws.apply_bimi_updates(upds, gen, &ui);
                if has_pos {
                    recovered = true;
                    break;
                }
            }
        }
        assert!(
            recovered,
            "worker must re-resolve and deliver positive logo when folder returns from Junk to normal"
        );
        assert!(
            ui.get_rows().row_data(0).unwrap().has_logo
                && ui.get_rows().row_data(0).unwrap().verified
                && ui.get_rows().row_data(0).unwrap().verified_org == "Acme Corp",
            "list row must automatically recover verified logo after Junk -> normal refresh"
        );
        assert!(
            ui.get_sender_has_logo()
                && ui.get_sender_verified()
                && ui.get_sender_verified_org() == "Acme Corp",
            "reading pane must automatically recover verified logo after Junk -> normal refresh"
        );
    }

    #[test]
    fn tdd_r9_1_all_or_nothing_delivery_on_mid_delivery_pending_commit() {
        use crate::Desktop;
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
        let acct = "acct-r9-1";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-atomic",
                serde_json::json!({
                    "id": "m-atomic", "remote": "rem-atomic", "folder": "INBOX", "subject": "Notice",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let stamp0 = store.bimi_effective_stamp(acct, "m-atomic", "a@acme.example");
        let positive = UiLogoUpdate {
            account: acct.into(),
            message_id: "m-atomic".into(),
            sender_address: "a@acme.example".into(),
            rgba_png: Some(png),
            verified: true,
            verified_org: "Acme Corp".into(),
            message_stamp: stamp0,
            expires_at: now_unix_secs() + 3600,
        };

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let entries = vec![crate::store::Entry {
            id: "m-atomic".into(),
            title: "Notice".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-atomic",
            "folder": "INBOX",
            "subject": "Notice",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });
        ws.present(entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();

        // Case 1: Starting from unbadged, a pending commit enters mid-delivery
        // (via the deterministic delivery hook right before final validation).
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (writer_tx, writer_rx) = std::sync::mpsc::channel();
        let store_hook = store.clone();
        ws.set_bimi_delivery_hook(move || {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let sw = store_hook.clone();
            let handle = std::thread::spawn(move || {
                Store::set_after_bimi_commit_before_bump_hook(entered_tx, release_rx);
                sw.cache_policy_headers(
                    acct,
                    "m-atomic",
                    "rem-atomic",
                    &serde_json::json!({
                        "spamFlag": "YES",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                    }),
                )
                .unwrap();
            });
            entered_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("pending commit must enter before final validation");
            let _ = writer_tx.send(handle);
        });

        ws.apply_bimi_updates(
            vec![positive.clone()],
            worker.invalidation_generation(),
            &ui,
        );
        // List and reader MUST agree (both unbadged) and nothing badged is untracked.
        let row0 = ui.get_rows().row_data(0).unwrap();
        assert_eq!(row0.has_logo, ui.get_sender_has_logo());
        assert_eq!(row0.verified, ui.get_sender_verified());
        assert!(!row0.has_logo && !row0.verified && !ui.get_sender_has_logo() && !ui.get_sender_verified());
        assert!(
            !ws.bimi_shown_contains(acct, "m-atomic"),
            "rejected delivery must leave no untracked badge or stale bimi_shown entry"
        );
        release_tx.send(()).unwrap();
        writer_rx.recv().unwrap().join().unwrap();

        // Case 2: Starting from an ALREADY badged list + reader, a subsequent
        // delivery encounters a pending commit mid-delivery -> BOTH list and reader
        // AND bimi_shown tracking must be cleared together.
        let stamp1 = store.bimi_effective_stamp(acct, "m-atomic", "a@acme.example");
        let positive1 = UiLogoUpdate {
            message_stamp: stamp1,
            ..positive
        };
        ws.apply_bimi_updates(
            vec![positive1.clone()],
            worker.invalidation_generation(),
            &ui,
        );
        assert!(ui.get_rows().row_data(0).unwrap().verified && ui.get_sender_verified());
        assert!(ws.bimi_shown_contains(acct, "m-atomic"));

        let (release2_tx, release2_rx) = std::sync::mpsc::channel();
        let (writer2_tx, writer2_rx) = std::sync::mpsc::channel();
        let store_hook2 = store.clone();
        ws.set_bimi_delivery_hook(move || {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let sw = store_hook2.clone();
            let handle = std::thread::spawn(move || {
                Store::set_after_bimi_commit_before_bump_hook(entered_tx, release2_rx);
                sw.cache_policy_headers(
                    acct,
                    "m-atomic",
                    "rem-atomic",
                    &serde_json::json!({
                        "spamFlag": "NO",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                    }),
                )
                .unwrap();
            });
            entered_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("second pending commit must enter before final validation");
            let _ = writer2_tx.send(handle);
        });
        ws.apply_bimi_updates(vec![positive1], worker.invalidation_generation(), &ui);
        let row0_after = ui.get_rows().row_data(0).unwrap();
        assert!(!row0_after.has_logo && !row0_after.verified && row0_after.verified_org.is_empty());
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified() && ui.get_sender_verified_org().is_empty());
        assert!(!ws.bimi_shown_contains(acct, "m-atomic"));
        release2_tx.send(()).unwrap();
        writer2_rx.recv().unwrap().join().unwrap();
    }

    #[test]
    fn tdd_r9_2_queued_probe_replaced_on_quick_junk_normal_flip_both_ways() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R9FlipMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r9-2";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [
                        ["INBOX", "Inbox", "inbox", false],
                        ["F_FLIP", "Custom", "custom", false]
                    ]
                }),
            )
            .unwrap();
        for id in ["m-j2n", "m-n2j"] {
            store
                .ingest(
                    acct,
                    id,
                    serde_json::json!({
                        "id": id, "remote": format!("rem-{id}"), "folder": "F_FLIP", "subject": "Flip",
                        "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                        "receivedDateTime": "2026-12-10T10:00:00Z",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                        "authHeaders": [{
                            "kind": "auth",
                            "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                            "aboveBoundary": true
                        }]
                    }),
                    &[],
                )
                .unwrap();
        }

        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            902,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/acme.pem".into(), vmc_pem.into_bytes());
        let vmc_server = Arc::new(MockHttpsServer::start(routes));
        struct DualServer(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualServer {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!(
                "v=BIMI1; l=https://cdn.acme.example/l.svg; a={}",
                vmc_server.url("/acme.pem")
            ),
            86400,
        );

        let (tx, rx) = std::sync::mpsc::channel::<Vec<UiLogoUpdate>>();
        let worker = Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            Arc::new(DualServer(vmc_server, crl_server)),
            anchors,
            Arc::new(move |upds, _| {
                let _ = tx.send(upds);
            }),
        );

        // Hold worker threads BEFORE dequeue so both flips happen while still queued.
        worker.set_test_pause_dequeue(true);

        // Direction 1: Junk -> Normal while queued.
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-j2n".into(),
            folder: "F_FLIP".into(),
            folder_name: "Custom".into(),
            folder_role: "junk".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-j2n".into(),
            folder: "F_FLIP".into(),
            folder_name: "Custom".into(),
            folder_role: "custom".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);

        // Direction 2: Normal -> Junk while queued.
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-n2j".into(),
            folder: "F_FLIP".into(),
            folder_name: "Custom".into(),
            folder_role: "custom".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-n2j".into(),
            folder: "F_FLIP".into(),
            folder_name: "Custom".into(),
            folder_role: "junk".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);

        // Release worker threads and wait for both replaced probes to complete.
        worker.set_test_pause_dequeue(false);
        assert!(
            worker.wait_processed_at_least(2, Duration::from_secs(5)),
            "both replaced probes must finish processing"
        );

        // Collect all delivered updates.
        let mut delivered_pos = std::collections::HashSet::new();
        let dl = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < dl {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(batch) => {
                    for u in batch {
                        if u.rgba_png.is_some() {
                            delivered_pos.insert(u.message_id);
                        }
                    }
                    if delivered_pos.contains("m-j2n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        // Junk -> Normal MUST resolve as a verified positive (NOT dropped behind stale junk probe).
        assert!(
            delivered_pos.contains("m-j2n"),
            "Junk->Normal queued replacement must deliver positive logo"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-j2n", "a@acme.example")
                .is_some_and(|c| c.verified && !c.folder_junk),
            "Junk->Normal replacement must cache fresh verified non-junk positive"
        );

        // Normal -> Junk MUST resolve as a junk negative (NO positive delivered).
        assert!(
            !delivered_pos.contains("m-n2j"),
            "Normal->Junk queued replacement must NOT deliver a positive logo"
        );
        {
            let mut mc = worker.message_cache.lock().unwrap();
            let c = mc
                .get(&(acct.into(), "m-n2j".into()))
                .expect("Normal->Junk replacement must cache junk negative");
            assert!(c.rgba_png.is_none() && c.folder_junk);
        }
    }

    #[test]
    fn tdd_r9_3_folder_rename_to_junk_and_back_restores_list_row_logo() {
        use crate::Desktop;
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
        let ca = TestCaFixture::new("R9RenameMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r9-3";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [
                        ["INBOX", "Inbox", "inbox", false],
                        ["F_OPAQUE", "Projects", "custom", false]
                    ]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-ren",
                serde_json::json!({
                    "id": "m-ren", "remote": "rem-ren", "folder": "F_OPAQUE", "subject": "Update",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            903,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/acme.pem".into(), vmc_pem.into_bytes());
        let vmc_server = Arc::new(MockHttpsServer::start(routes));
        struct DualServer(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualServer {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!(
                "v=BIMI1; l=https://cdn.acme.example/l.svg; a={}",
                vmc_server.url("/acme.pem")
            ),
            86400,
        );

        let (tx, rx) = std::sync::mpsc::channel::<(Vec<UiLogoUpdate>, u64)>();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            Arc::new(DualServer(vmc_server, crl_server)),
            anchors,
            Arc::new(move |upds, gen| {
                let _ = tx.send((upds, gen));
            }),
        ));

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        // Same opaque ID ("F_OPAQUE") and unchanged role ("custom"); ONLY display name changes!
        let mk_acct = |folder_name: &str| crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("F_OPAQUE".into(), folder_name.into(), "custom".into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(
            crate::reader::Reader::manual(),
            vec![mk_acct("Projects")],
        )
        .unwrap();
        ws.set_bimi(worker.clone());

        let entries = vec![crate::store::Entry {
            id: "m-ren".into(),
            title: "Update".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "F_OPAQUE".into(),
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-ren",
            "folder": "F_OPAQUE",
            "subject": "Update",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        // 1. Initial normal folder name ("Projects"): resolve and display verified logo.
        ws.present(entries.clone(), vec![mk_acct("Projects")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        let (upds1, gen1) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker must deliver verified logo for Projects folder");
        ws.apply_bimi_updates(upds1, gen1, &ui);
        assert!(ui.get_rows().row_data(0).unwrap().has_logo && ui.get_rows().row_data(0).unwrap().verified);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // 2. Rename folder display name ONLY to "Junk" (opaque ID & role unchanged):
        //    normal refresh MUST clear both list row & reader AND worker MUST treat
        //    the probe as junk via shared `is_bimi_junk_folder`.
        let before_junk = *worker.processed_probes.0.lock().unwrap();
        ws.present(entries.clone(), vec![mk_acct("Junk")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert!(!ui.get_rows().row_data(0).unwrap().has_logo && !ui.get_rows().row_data(0).unwrap().verified);
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());
        let junk_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < junk_deadline {
            if worker
                .message_cache
                .lock()
                .unwrap()
                .get(&(acct.into(), "m-ren".into()))
                .is_some_and(|e| e.folder_junk)
            {
                break;
            }
            let cur = *worker.processed_probes.0.lock().unwrap();
            let rem = junk_deadline.saturating_duration_since(std::time::Instant::now());
            let _ = worker.wait_processed_at_least(
                (before_junk + 1).max(cur + 1),
                rem.min(Duration::from_millis(50)),
            );
        }
        while let Ok((u, g)) = rx.try_recv() {
            ws.apply_bimi_updates(u, g, &ui);
        }
        {
            let mut mc = worker.message_cache.lock().unwrap();
            let neg = mc
                .get(&(acct.into(), "m-ren".into()))
                .expect("junk-named probe must cache junk negative");
            assert!(neg.rgba_png.is_none() && neg.folder_junk);
        }

        // 3. Rename folder display name back to "Projects": normal refresh MUST
        //    re-resolve and restore the verified logo on BOTH list row and reader.
        ws.present(entries.clone(), vec![mk_acct("Projects")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut recovered = false;
        while std::time::Instant::now() < deadline {
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            if let Ok((upds, gen)) = rx.recv_timeout(rem) {
                let has_pos = upds.iter().any(|u| u.rgba_png.is_some());
                ws.apply_bimi_updates(upds, gen, &ui);
                if has_pos {
                    recovered = true;
                    break;
                }
            }
        }
        assert!(
            recovered,
            "renaming Junk back to Projects must re-resolve and restore positive logo"
        );
        assert!(
            ui.get_rows().row_data(0).unwrap().has_logo
                && ui.get_rows().row_data(0).unwrap().verified
                && ui.get_rows().row_data(0).unwrap().verified_org == "Acme Corp",
            "list row must regain verified logo after renaming Junk -> Projects"
        );
        assert!(
            ui.get_sender_has_logo()
                && ui.get_sender_verified()
                && ui.get_sender_verified_org() == "Acme Corp",
            "reading pane must regain verified logo after renaming Junk -> Projects"
        );

        // 4. Also verify unchanged-list AND unchanged-detail cached-positive restoration
        //    directly when surfaces are blank while worker cache holds a fresh eligible
        //    positive, AND confirm write counts stay constant across repeated refreshes.
        ui.set_show_sender_logos(false);
        ws.present(entries.clone(), vec![mk_acct("Projects")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert!(!ui.get_rows().row_data(0).unwrap().has_logo);
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());

        // First test unchanged-detail fast-path restoration directly (without `present`),
        // proving `show_detail` actually took the `same_mail` fast path.
        let fast_before_restore = ws.bimi_detail_fast_path_count();
        ui.set_show_sender_logos(true);
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert_eq!(
            ws.bimi_detail_fast_path_count(),
            fast_before_restore + 1,
            "unchanged-detail restore must execute through the same_mail fast path"
        );
        assert!(
            ui.get_sender_has_logo()
                && ui.get_sender_verified()
                && ui.get_sender_verified_org() == "Acme Corp",
            "unchanged-detail fast path must restore eligible cached positive onto blank reader"
        );

        // Now run `present` to restore list row too, then verify repeated refreshes
        // take the same_mail fast path and perform zero redundant reader writes.
        ws.present(entries.clone(), vec![mk_acct("Projects")], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert!(
            ui.get_rows().row_data(0).unwrap().has_logo
                && ui.get_rows().row_data(0).unwrap().verified
                && ui.get_rows().row_data(0).unwrap().verified_org == "Acme Corp",
            "unchanged-list branch must restore eligible fresh cached positive onto unbadged row"
        );
        assert!(
            ui.get_sender_has_logo()
                && ui.get_sender_verified()
                && ui.get_sender_verified_org() == "Acme Corp",
            "reader must remain restored with verified logo"
        );
        assert!(ws.bimi_shown_contains(acct, "m-ren"));

        let writes_before = ws.bimi_detail_write_count();
        let fast_before_repeat = ws.bimi_detail_fast_path_count();
        for _ in 0..2 {
            ws.present(entries.clone(), vec![mk_acct("Projects")], vec![], (0, 0), &ui)
                .unwrap();
            ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        }
        assert_eq!(
            ws.bimi_detail_fast_path_count(),
            fast_before_repeat + 2,
            "repeated unchanged refreshes must hit the same_mail fast path each time"
        );
        assert_eq!(
            ws.bimi_detail_write_count(),
            writes_before,
            "repeated unchanged refreshes must not trigger redundant reader writes"
        );
    }

    #[test]
    fn tdd_r10_1_reader_cache_miss_clears_list_row_and_tracking_together() {
        use crate::Desktop;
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
        let acct = "acct-r10-1";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-r10-1",
                serde_json::json!({
                    "id": "m-r10-1", "remote": "rem-r10-1", "folder": "INBOX", "subject": "Notice",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-r10-1".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-r10-1", "a@acme.example"),
                },
            );
        }

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let entries = vec![crate::store::Entry {
            id: "m-r10-1".into(),
            title: "Notice".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            ..Default::default()
        }];
        // Step 1: List row displays the cached verified positive (before detail render).
        ws.present(entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert!(
            ui.get_rows().row_data(0).unwrap().has_logo && ui.get_rows().row_data(0).unwrap().verified,
            "list row must start with cached verified logo"
        );
        assert!(ws.bimi_shown_contains(acct, "m-r10-1"));

        // Step 2: A policy-header commit enters the pending window BEFORE detail render
        // (`apply_detail_sender_avatar`) reads the cache.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let sw = store.clone();
        let writer = std::thread::spawn(move || {
            Store::set_after_bimi_commit_before_bump_hook(entered_tx, release_rx);
            sw.cache_policy_headers(
                acct,
                "m-r10-1",
                "rem-r10-1",
                &serde_json::json!({
                    "spamFlag": "YES",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                }),
            )
            .unwrap();
        });
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("pending commit must start between list restore and detail render");

        // Step 3: Detail render misses cache while commit is pending -> MUST clear
        // BOTH the reader AND the matching list row together with `bimi_shown`.
        let msg_json = serde_json::json!({
            "id": "m-r10-1",
            "folder": "INBOX",
            "subject": "Notice",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });
        ws.show_detail(0, msg_json, &ui).unwrap();

        let row0 = ui.get_rows().row_data(0).unwrap();
        assert_eq!(row0.has_logo, ui.get_sender_has_logo());
        assert_eq!(row0.verified, ui.get_sender_verified());
        assert!(
            !row0.has_logo && !row0.verified && row0.verified_org.is_empty(),
            "reader cache miss must also clear the matching list row so no badge is stranded"
        );
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "reader must stay unbadged on cache miss"
        );
        assert!(
            !ws.bimi_shown_contains(acct, "m-r10-1"),
            "shared bimi_shown key must be removed with nothing badged left untracked"
        );

        release_tx.send(()).unwrap();
        writer.join().unwrap();
    }

    #[test]
    fn tdd_r10_3_recovery_probe_at_dequeue_boundary_is_not_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R10DequeueMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r10-3";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [
                        ["INBOX", "Inbox", "inbox", false],
                        ["F_DEQ", "Custom", "custom", false]
                    ]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-deq",
                serde_json::json!({
                    "id": "m-deq", "remote": "rem-deq", "folder": "F_DEQ", "subject": "Dequeue",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            1003,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/acme.pem".into(), vmc_pem.into_bytes());
        let vmc_server = Arc::new(MockHttpsServer::start(routes));
        struct DualServer(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualServer {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!(
                "v=BIMI1; l=https://cdn.acme.example/l.svg; a={}",
                vmc_server.url("/acme.pem")
            ),
            86400,
        );

        let (del_tx, del_rx) = std::sync::mpsc::channel::<Vec<UiLogoUpdate>>();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store,
            Arc::new(dns),
            Arc::new(DualServer(vmc_server, crl_server)),
            anchors,
            Arc::new(move |upds, _| {
                let _ = del_tx.send(upds);
            }),
        ));

        // Hold dequeue, enqueue stale Junk probe, and fire a Normal recovery probe
        // immediately at the post-dequeue boundary (right after `queue` lock drops).
        worker.set_test_pause_dequeue(true);
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-deq".into(),
            folder: "F_DEQ".into(),
            folder_name: "Custom".into(),
            folder_role: "junk".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);

        let (check_tx, check_rx) = std::sync::mpsc::channel::<bool>();
        let wh = worker.clone();
        worker.set_after_dequeue_hook(move || {
            // Re-pause dequeue so the newly enqueued recovery probe waits until the
            // dequeued junk probe finishes, keeping the test 100% deterministic.
            wh.set_test_pause_dequeue(true);
            wh.enqueue(vec![RowProbe {
                account: acct.into(),
                message_id: "m-deq".into(),
                folder: "F_DEQ".into(),
                folder_name: "Custom".into(),
                folder_role: "custom".into(),
                provider: ReceivingProvider::Gmail,
                sender_address: "a@acme.example".into(),
                network_allowed: true,
            }]);
            let queued_normal = {
                let (lock, _) = &*wh.queue;
                lock.lock()
                    .unwrap()
                    .pending
                    .iter()
                    .any(|p| p.message_id == "m-deq" && p.folder_role == "custom")
            };
            let _ = check_tx.send(queued_normal);
        });

        // Release dequeue so the junk probe pops and hits the post-dequeue hook.
        worker.set_test_pause_dequeue(false);
        assert!(
            check_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("post-dequeue hook must fire"),
            "recovery probe arriving right after dequeue must NOT be dropped as already queued"
        );
        // Wait for the popped junk probe to complete first, then release the queued normal probe.
        assert!(
            worker.wait_processed_at_least(1, Duration::from_secs(5)),
            "popped junk probe must finish"
        );
        worker.set_test_pause_dequeue(false);
        assert!(
            worker.wait_processed_at_least(2, Duration::from_secs(5)),
            "recovery normal probe must finish"
        );

        let mut got_positive = false;
        let dl = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < dl {
            let Some(rem) = dl.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            if let Ok(batch) = del_rx.recv_timeout(rem) {
                if batch
                    .iter()
                    .any(|u| u.message_id == "m-deq" && u.rgba_png.is_some() && u.verified)
                {
                    got_positive = true;
                    break;
                }
            }
        }
        assert!(
            got_positive,
            "recovery probe queued at dequeue boundary must deliver verified positive"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-deq", "a@acme.example")
                .is_some_and(|c| c.verified && !c.folder_junk),
            "cache must hold the recovered non-junk verified positive"
        );
    }

    #[test]
    fn tdd_r10_6_waiter_pruned_when_requeued_as_junk() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R10WaiterPruneMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r10-6";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [
                        ["INBOX", "Inbox", "inbox", false],
                        ["F_WAIT", "Custom", "custom", false]
                    ]
                }),
            )
            .unwrap();
        for id in ["leader-1", "waiter-2"] {
            store
                .ingest(
                    acct,
                    id,
                    serde_json::json!({
                        "id": id, "remote": format!("rem-{id}"), "folder": "F_WAIT", "subject": "Hi",
                        "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                        "receivedDateTime": "2026-12-10T10:00:00Z",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                        "authHeaders": [{
                            "kind": "auth",
                            "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                            "aboveBoundary": true
                        }]
                    }),
                    &[],
                )
                .unwrap();
        }

        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            1006,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/acme.pem".into(), vmc_pem.into_bytes());
        let vmc_server = Arc::new(MockHttpsServer::start(routes));
        struct DualServer(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualServer {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }

        struct GatedDns {
            bimi_txt: String,
            entered: Arc<AtomicBool>,
            release: Arc<AtomicBool>,
        }
        impl DnsResolver for GatedDns {
            fn lookup_txt(
                &self,
                name: &str,
                _cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<TxtRecord>, DnsError> {
                if name == "_dmarc.acme.example" {
                    self.entered.store(true, Ordering::Release);
                    let dl = std::time::Instant::now() + Duration::from_secs(5);
                    while !self.release.load(Ordering::Acquire) && std::time::Instant::now() < dl {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Ok(vec![TxtRecord {
                        value: "v=DMARC1; p=reject; pct=100".into(),
                        ttl: 86400,
                    }]);
                }
                if name == "default._bimi.acme.example" {
                    return Ok(vec![TxtRecord {
                        value: self.bimi_txt.clone(),
                        ttl: 86400,
                    }]);
                }
                Err(DnsError::NxDomain)
            }
        }

        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let dns = Arc::new(GatedDns {
            bimi_txt: format!(
                "v=BIMI1; l=https://cdn.acme.example/l.svg; a={}",
                vmc_server.url("/acme.pem")
            ),
            entered: entered.clone(),
            release: release.clone(),
        });

        let delivered_pos: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let del_bg = delivered_pos.clone();
        let worker = Worker::with_backends_and_anchors(
            store,
            dns,
            Arc::new(DualServer(vmc_server, crl_server)),
            anchors,
            Arc::new(move |upds, _| {
                let mut g = del_bg.lock().unwrap();
                for u in upds {
                    if u.rgba_png.is_some() {
                        g.push(u.message_id);
                    }
                }
            }),
        );

        let mk_probe = |id: &str, role: &str| RowProbe {
            account: acct.into(),
            message_id: id.into(),
            folder: "F_WAIT".into(),
            folder_name: "Custom".into(),
            folder_role: role.into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        };

        // 1. Start leader-1 and wait until it is blocked in DNS lookup.
        worker.enqueue(vec![mk_probe("leader-1", "custom")]);
        let dl_enter = std::time::Instant::now() + Duration::from_secs(3);
        while !entered.load(Ordering::Acquire) && std::time::Instant::now() < dl_enter {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(entered.load(Ordering::Acquire), "leader-1 must enter DNS lookup");

        // 2. Park waiter-2 in `waiting_for_domain` behind leader-1.
        worker.enqueue(vec![mk_probe("waiter-2", "custom")]);
        let dl_park = std::time::Instant::now() + Duration::from_secs(3);
        let mut parked = false;
        while std::time::Instant::now() < dl_park {
            let (lock, _) = &*worker.queue;
            if lock
                .lock()
                .unwrap()
                .waiting_for_domain
                .get("acme.example|default|org")
                .is_some_and(|v| v.iter().any(|(p, _, _)| p.message_id == "waiter-2"))
            {
                parked = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(parked, "waiter-2 must park in waiting_for_domain behind leader-1");

        // 3. Re-enqueue waiter-2 with a Junk role: MUST prune waiter-2 from
        //    `waiting_for_domain` AND drop the now-empty domain entry.
        worker.enqueue(vec![mk_probe("waiter-2", "junk")]);
        {
            let (lock, _) = &*worker.queue;
            let q = lock.lock().unwrap();
            assert!(
                !q.waiting_for_domain.contains_key("acme.example|default|org"),
                "pruning the sole waiter must drop the empty waiting_for_domain entry"
            );
        }

        // 4. Release leader-1 and wait for leader-1 + parked waiter-2 + junk waiter-2.
        release.store(true, Ordering::Release);
        assert!(
            worker.wait_processed_at_least(3, Duration::from_secs(5)),
            "leader-1 and pruned junk waiter-2 must complete"
        );
        let dl_pos = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < dl_pos {
            if delivered_pos.lock().unwrap().iter().any(|id| id == "leader-1") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let pos = delivered_pos.lock().unwrap().clone();
        assert!(
            pos.iter().any(|id| id == "leader-1"),
            "leader-1 must still receive its verified positive logo; got {pos:?}"
        );
        assert!(
            !pos.iter().any(|id| id == "waiter-2"),
            "pruned waiter-2 re-queued as Junk must NEVER receive a positive logo; got {pos:?}"
        );
        {
            let mut mc = worker.message_cache.lock().unwrap();
            let c = mc
                .get(&(acct.into(), "waiter-2".into()))
                .expect("waiter-2 must have a cached junk negative entry");
            assert!(c.rgba_png.is_none());
            assert!(c.folder_junk, "waiter-2 cache entry must record folder_junk=true");
        }
    }

    #[test]
    fn tdd_r11_1() {
        use crate::Desktop;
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
        let acct = "acct-r11-1";
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));

        let svg_a = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><rect width="64" height="64" fill="#d92b2b"/></svg>"##;
        let svg_b = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><rect width="64" height="64" fill="#1d4ed8"/></svg>"##;
        let svg_c = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><rect width="64" height="64" fill="#15803d"/></svg>"##;
        let png_a = encode_rendered_png(&render_svg_circle(svg_a, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let png_b = encode_rendered_png(&render_svg_circle(svg_b, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let png_c = encode_rendered_png(&render_svg_circle(svg_c, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let px_a = decode_png_to_slint_image(&png_a)
            .unwrap()
            .to_rgba8()
            .unwrap()
            .as_bytes()
            .to_vec();
        let px_b = decode_png_to_slint_image(&png_b)
            .unwrap()
            .to_rgba8()
            .unwrap()
            .as_bytes()
            .to_vec();
        let px_c = decode_png_to_slint_image(&png_c)
            .unwrap()
            .to_rgba8()
            .unwrap()
            .as_bytes()
            .to_vec();
        assert_ne!(px_a, px_b);
        assert_ne!(px_b, px_c);

        let seed_cache_id = |id: &str, png_bytes: Vec<u8>| {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), id.into()),
                CachedUiLogo {
                    png_digest: png_digest(&png_bytes),
                    rgba_png: Some(png_bytes),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, id, "a@acme.example"),
                },
            );
        };
        let seed_cache = |png_bytes: Vec<u8>| seed_cache_id("m-art", png_bytes);
        seed_cache(png_a.clone());
        seed_cache_id("m-corrupt", png_a.clone());

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        // Duplicate summary (`child: false`) and expanded child (`child: true`) rows
        // referencing the same message ID, plus a non-open row `m-corrupt` for P3-2.
        let entries = vec![
            crate::store::Entry {
                id: "m-art".into(),
                title: "Statement".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                conversation: "conv-art".into(),
                count: 2,
                child: false,
                mixed_senders: false,
                ..Default::default()
            },
            crate::store::Entry {
                id: "m-art".into(),
                title: "Statement".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                conversation: "conv-art".into(),
                count: 1,
                child: true,
                mixed_senders: false,
                ..Default::default()
            },
            crate::store::Entry {
                id: "m-corrupt".into(),
                title: "Receipt".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            },
        ];
        let msg_json = serde_json::json!({
            "id": "m-art",
            "folder": "INBOX",
            "subject": "Statement",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        // 1. Show artwork A in BOTH matching list rows and the reader.
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert_eq!(ui.get_rows().row_data(0).unwrap().logo.to_rgba8().unwrap().as_bytes(), px_a.as_slice());
        assert_eq!(ui.get_rows().row_data(1).unwrap().logo.to_rgba8().unwrap().as_bytes(), px_a.as_slice());
        assert_eq!(ui.get_sender_logo().to_rgba8().unwrap().as_bytes(), px_a.as_slice());

        // 2. Replace cache entry with artwork B (same verified=true and verified_org="Acme Corp").
        //    Run reader sync FIRST, then unchanged-list `present`. Every matching row
        //    AND the reader MUST end up with artwork B.
        seed_cache(png_b);
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert_eq!(
            ui.get_sender_logo().to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "reader must update to artwork B first"
        );
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert_eq!(
            ui.get_rows().row_data(0).unwrap().logo.to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "summary row must update to artwork B even after reader sync ran first"
        );
        assert_eq!(
            ui.get_rows().row_data(1).unwrap().logo.to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "duplicate child row must also update to artwork B (not masked by summary row or reader)"
        );
        assert_eq!(
            ui.get_sender_logo().to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "reader must keep artwork B"
        );

        // 3. Replace cache with artwork C, sync reader FIRST, then deliver C via async
        //    `apply_bimi_updates`. Every matching row AND the reader MUST update to C.
        seed_cache(png_c.clone());
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert_eq!(ui.get_sender_logo().to_rgba8().unwrap().as_bytes(), px_c.as_slice());
        ws.apply_bimi_updates(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-art".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png_c),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-art", "a@acme.example"),
                expires_at: now_unix_secs() + 3600,
            }],
            worker.invalidation_generation(),
            &ui,
        );
        assert_eq!(
            ui.get_rows().row_data(0).unwrap().logo.to_rgba8().unwrap().as_bytes(),
            px_c.as_slice(),
            "async delivery must update summary row to artwork C even after reader sync wrote C"
        );
        assert_eq!(
            ui.get_rows().row_data(1).unwrap().logo.to_rgba8().unwrap().as_bytes(),
            px_c.as_slice(),
            "async delivery must update child row to artwork C too"
        );
        assert_eq!(ui.get_sender_logo().to_rgba8().unwrap().as_bytes(), px_c.as_slice());

        // 4. Opus P3-2 (R12 + R13): corrupt cached PNG bytes in BOTH `message_cache`
        //    and `domain_cache` must clear stale badges, evict `domain_cache`, and
        //    ensure a second refresh neither decodes nor re-enqueues the bad bytes.
        assert!(ui.get_rows().row_data(2).unwrap().has_logo && ui.get_rows().row_data(2).unwrap().verified);
        seed_cache_id("m-corrupt", b"corrupt-png-bytes".to_vec());
        {
            let mut dc = worker.domain_cache.lock().unwrap();
            dc.insert(
                "acme.example|default|org".into(),
                ResolvedBimi {
                    status: BimiStatus::Ok,
                    rgba_png: Some(b"corrupt-png-bytes".to_vec()),
                    verified: true,
                    mark_kind: MarkKind::Vmc,
                    verified_org: "Acme Corp".into(),
                    expires_at: now_unix_secs() + 3600,
                },
            );
        }
        let decodes_before_corrupt = png_decode_count();
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        let decodes_after_first = png_decode_count();
        let enqueues_after_first = worker.enqueued_probe_count();
        assert!(
            decodes_after_first > decodes_before_corrupt,
            "first refresh must attempt to decode the updated cached PNG"
        );
        assert!(
            !ui.get_rows().row_data(2).unwrap().has_logo && !ui.get_rows().row_data(2).unwrap().verified,
            "corrupt cached PNG on unchanged-list refresh must clear stale list row badge"
        );
        assert!(!ws.bimi_shown_contains(acct, "m-corrupt"));
        assert!(
            worker
                .domain_cache
                .lock()
                .unwrap()
                .get(&"acme.example|default|org".to_owned())
                .is_none(),
            "corrupt PNG eviction must also evict the matching domain_cache entry"
        );
        // Second refresh MUST NOT decode again AND MUST NOT re-enqueue!
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert_eq!(
            png_decode_count(),
            decodes_after_first,
            "second refresh must NOT retry decoding the evicted corrupt PNG"
        );
        assert_eq!(
            worker.enqueued_probe_count(),
            enqueues_after_first,
            "second refresh must NOT re-enqueue the evicted corrupt PNG"
        );

        // 5. Full-rebuild path with corrupt PNG on BOTH the open message (`m-art`)
        //    and a non-open rebuilt row (`m-rebuild-corrupt`): must clear rebuilt
        //    rows AND the reader, evict `domain_cache`, and avoid re-decoding or
        //    re-enqueuing on a subsequent refresh.
        seed_cache(b"corrupt-rebuild-bytes".to_vec());
        seed_cache_id("m-rebuild-corrupt", b"corrupt-rebuild-row".to_vec());
        {
            let mut dc = worker.domain_cache.lock().unwrap();
            dc.insert(
                "acme.example|default|org".into(),
                ResolvedBimi {
                    status: BimiStatus::Ok,
                    rgba_png: Some(b"corrupt-rebuild-bytes".to_vec()),
                    verified: true,
                    mark_kind: MarkKind::Vmc,
                    verified_org: "Acme Corp".into(),
                    expires_at: now_unix_secs() + 3600,
                },
            );
            dc.insert(
                "beta.example|default|org".into(),
                ResolvedBimi {
                    status: BimiStatus::Ok,
                    rgba_png: Some(b"corrupt-rebuild-row".to_vec()),
                    verified: true,
                    mark_kind: MarkKind::Vmc,
                    verified_org: "Beta Corp".into(),
                    expires_at: now_unix_secs() + 3600,
                },
            );
        }
        let rebuilt_entries = vec![
            entries[0].clone(),
            entries[1].clone(),
            crate::store::Entry {
                id: "m-rebuild-corrupt".into(),
                title: "Invoice".into(),
                subtitle: "Acme".into(),
                address: "a@acme.example".into(),
                folder: "INBOX".into(),
                ..Default::default()
            },
        ];
        ws.present(rebuilt_entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert!(
            !ui.get_rows().row_data(0).unwrap().has_logo && !ui.get_rows().row_data(0).unwrap().verified,
            "full rebuild with corrupt PNG must clear summary row"
        );
        assert!(
            !ui.get_rows().row_data(1).unwrap().has_logo && !ui.get_rows().row_data(1).unwrap().verified,
            "full rebuild with corrupt PNG must clear child row"
        );
        assert!(
            !ui.get_rows().row_data(2).unwrap().has_logo && !ui.get_rows().row_data(2).unwrap().verified,
            "full rebuild with corrupt PNG must clear non-open row"
        );
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "full rebuild with corrupt PNG must also clear the reader showing that message"
        );
        assert!(worker.domain_cache.lock().unwrap().get(&"acme.example|default|org".to_owned()).is_none());
        assert!(worker.domain_cache.lock().unwrap().get(&"beta.example|default|org".to_owned()).is_none());
        let decodes_after_rebuild = png_decode_count();
        let enqueues_after_rebuild = worker.enqueued_probe_count();
        ws.present(rebuilt_entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert_eq!(
            png_decode_count(),
            decodes_after_rebuild,
            "subsequent present after full-rebuild corrupt eviction must not re-decode"
        );
        assert_eq!(
            worker.enqueued_probe_count(),
            enqueues_after_rebuild,
            "subsequent present after full-rebuild corrupt eviction must not re-enqueue"
        );
    }

    #[test]
    fn tdd_r11_2() {
        use crate::Desktop;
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
        let acct = "acct-r11-2";
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let now = now_unix_secs();
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-conv".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now + 60,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-conv", "a@acme.example"),
                },
            );
        }

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker);

        let entries = vec![crate::store::Entry {
            id: "m-conv".into(),
            title: "Thread".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-toggle".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-conv",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        ws.present(entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();
        assert!(ui.get_rows().row_data(0).unwrap().has_logo && ui.get_rows().row_data(0).unwrap().verified);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        assert!(ws.bimi_shown_contains(acct, "m-conv"));

        // Click the already-selected conversation row to expand/toggle it.
        // This clears `selected_id` without blinking the visible reader badge.
        ws.pick(0, &ui).unwrap();
        assert!(
            ui.get_sender_has_logo() && ui.get_sender_verified(),
            "conversation toggle must not blink the reader badge before reload/expiry"
        );

        // Fire expiry BEFORE the async list/detail reload finishes: expiry MUST
        // identify the displayed reader badge via `bimi_detail_shown` and clear it.
        ws.check_bimi_expiry_at(now + 120, &ui);
        assert!(
            !ui.get_rows().row_data(0).unwrap().has_logo && !ui.get_rows().row_data(0).unwrap().verified,
            "expired conversation row must be cleared"
        );
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "expired reader badge must be cleared even after conversation toggle cleared selected_id"
        );
        assert!(!ws.bimi_shown_contains(acct, "m-conv"));
    }

    #[test]
    fn tdd_r12_1() {
        use crate::Desktop;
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
        let acct = "acct-r12-1";
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-blk".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-blk", "a@acme.example"),
                },
            );
        }

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker);

        let entries = vec![crate::store::Entry {
            id: "m-blk".into(),
            title: "Thread".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-blk".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-blk",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        ws.present(entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();
        assert!(ui.get_rows().row_data(0).unwrap().has_logo && ui.get_rows().row_data(0).unwrap().verified);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        assert!(ws.bimi_shown_contains(acct, "m-blk"));

        // Toggle open conversation -> clears `selected_id` while reader still shows badge.
        ws.pick(0, &ui).unwrap();
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // Block the sender BEFORE reload finishes: BOTH list row and displayed reader
        // badge must clear together with `bimi_shown` tracking.
        let prev_junk = crate::junk::Senders::default();
        let mut next_junk = crate::junk::Senders::default();
        next_junk.block("a@acme.example").unwrap();
        ws.invalidate_bimi_for_sender_change(acct, &prev_junk, &next_junk, &ui);

        assert!(
            !ui.get_rows().row_data(0).unwrap().has_logo && !ui.get_rows().row_data(0).unwrap().verified,
            "blocked sender's list badge must clear during conversation toggle"
        );
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "blocked sender's displayed reader badge must clear during conversation toggle"
        );
        assert!(
            !ws.bimi_shown_contains(acct, "m-blk"),
            "bimi_shown must be removed only after clearing the displayed reader badge"
        );
    }

    #[test]
    fn tdd_r12_2() {
        use crate::Desktop;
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
        let acct = "acct-r12-2";
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));

        let svg_a = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><rect width="64" height="64" fill="#d92b2b"/></svg>"##;
        let svg_b = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 64 64"><rect width="64" height="64" fill="#1d4ed8"/></svg>"##;
        let png_a = encode_rendered_png(&render_svg_circle(svg_a, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let png_b = encode_rendered_png(&render_svg_circle(svg_b, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let px_a = decode_png_to_slint_image(&png_a)
            .unwrap()
            .to_rgba8()
            .unwrap()
            .as_bytes()
            .to_vec();
        let px_b = decode_png_to_slint_image(&png_b)
            .unwrap()
            .to_rgba8()
            .unwrap()
            .as_bytes()
            .to_vec();
        assert_ne!(px_a, px_b);

        let now = now_unix_secs();
        let exp_a = now + 60;
        let exp_b = now + 3600;
        let seed_cache = |png_bytes: Vec<u8>, exp: i64| {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-tog".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png_bytes),
                    rgba_png: Some(png_bytes),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-tog", "a@acme.example"),
                },
            );
        };
        seed_cache(png_a.clone(), exp_a);

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let entries = vec![crate::store::Entry {
            id: "m-tog".into(),
            title: "Thread".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-tog".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-tog",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        // Part A: Toggle conversation while artwork A (exp_a) is shown, deliver B
        // (exp_b > exp_a) WITHOUT running reload, then advance clock past exp_a.
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert_eq!(ui.get_sender_logo().to_rgba8().unwrap().as_bytes(), px_a.as_slice());

        ws.pick(0, &ui).unwrap();
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-tog".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png_b.clone()),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-tog", "a@acme.example"),
                expires_at: exp_b,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        // Advance clock past A's expiry (still before B's) and run expiry:
        // reader must NOT still show expired artwork A (it updated to valid B!).
        ws.check_bimi_expiry_at(exp_a + 30, &ui);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        assert_eq!(
            ui.get_sender_logo().to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "positive delivery during toggle must update reader to B using stored detail context"
        );
        assert_eq!(
            ui.get_rows().row_data(0).unwrap().logo.to_rgba8().unwrap().as_bytes(),
            px_b.as_slice()
        );

        // Part B (R13 P2-1): During a conversation toggle (`selected_id` empty),
        // a list refresh (`present`, both full-rebuild and unchanged-list paths)
        // MUST reconcile the displayed reader against the cache in the same pass
        // so BOTH list and reader converge immediately on B (`exp_b`) with no blink.
        seed_cache(png_a.clone(), exp_a);
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert_eq!(ui.get_sender_logo().to_rgba8().unwrap().as_bytes(), px_a.as_slice());
        ws.pick(0, &ui).unwrap();
        seed_cache(png_b.clone(), exp_b);
        // Full-rebuild path (expanded changed): both list and reader converge on B immediately.
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert_eq!(
            ui.get_rows().row_data(0).unwrap().logo.to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "full-rebuild present during toggle must update row to B"
        );
        assert_eq!(
            ui.get_sender_logo().to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "full-rebuild present during toggle must converge reader on B in the same pass"
        );
        // Past exp_a (still before exp_b): BOTH list and reader stay valid on B (no blink!).
        ws.check_bimi_expiry_at(exp_a + 30, &ui);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        assert_eq!(ui.get_sender_logo().to_rgba8().unwrap().as_bytes(), px_b.as_slice());

        // Also test unchanged-list path during toggle converging from A -> B.
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        seed_cache(png_a.clone(), exp_a);
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert_eq!(ui.get_sender_logo().to_rgba8().unwrap().as_bytes(), px_a.as_slice());
        ws.pick(0, &ui).unwrap();
        // Run one present so `row_style` catches up, then update cache to B so
        // the next `present` takes the unchanged-list branch while `selected_id` is empty.
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        seed_cache(png_b, exp_b);
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert_eq!(
            ui.get_rows().row_data(0).unwrap().logo.to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "unchanged-list present during toggle must update row to B"
        );
        assert_eq!(
            ui.get_sender_logo().to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "unchanged-list present during toggle must converge reader on B in the same pass"
        );

        // Part C: Independent reader expiry when NO newer artwork exists.
        seed_cache(png_a, exp_a);
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();
        assert_eq!(ui.get_sender_logo().to_rgba8().unwrap().as_bytes(), px_a.as_slice());
        ws.pick(0, &ui).unwrap();
        // No newer artwork arrives; advancing past exp_a clears the toggled reader badge.
        ws.check_bimi_expiry_at(exp_a + 30, &ui);
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "independent reader expiry must clear expired A when no newer artwork exists"
        );
    }

    #[test]
    fn tdd_r13_2() {
        use crate::Desktop;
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
        let acct = "acct-r13-2";
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let now = now_unix_secs();
        let exp_a = now + 60;
        let exp_b = now + 3600;
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-junk-tog".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp_a,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-junk-tog", "a@acme.example"),
                },
            );
        }

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("JUNK".into(), "Junk".into(), "junk".into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let inbox_entries = vec![crate::store::Entry {
            id: "m-junk-tog".into(),
            title: "Thread".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-junk-tog".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-junk-tog",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        // 1. Display verified badge in both row and reader, then toggle conversation.
        ws.present(inbox_entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        assert!(ui.get_rows().row_data(0).unwrap().has_logo && ui.get_rows().row_data(0).unwrap().verified);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        ws.pick(0, &ui).unwrap();
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // 2. Move message to JUNK during the toggle, then run `present` WITHOUT
        //    completing the detail reload: BOTH row and reader MUST clear immediately.
        let mut junk_entry = inbox_entries[0].clone();
        junk_entry.folder = "JUNK".into();
        let junk_entries = vec![junk_entry];
        ws.present(junk_entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert!(
            !ui.get_rows().row_data(0).unwrap().has_logo && !ui.get_rows().row_data(0).unwrap().verified,
            "row moved to Junk during toggle must clear immediately on present"
        );
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "reader badge must clear immediately when message moves to Junk during toggle"
        );
        assert!(!ws.bimi_shown_contains(acct, "m-junk-tog"));

        // 3. A subsequent positive delivery with a later expiry MUST NOT restore
        //    either surface or extend expiry.
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-junk-tog".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png.clone()),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-junk-tog", "a@acme.example"),
                expires_at: exp_b,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(!ui.get_rows().row_data(0).unwrap().has_logo && !ui.get_rows().row_data(0).unwrap().verified);
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());
        assert!(!ws.bimi_shown_contains(acct, "m-junk-tog"));

        // 4. Also verify when a toggled message disappears from `entries`:
        //    both `present` AND fallback delivery clear the reader with no expiry extension.
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-gone-tog".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp_a,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-gone-tog", "a@acme.example"),
                },
            );
        }
        let gone_entries = vec![crate::store::Entry {
            id: "m-gone-tog".into(),
            title: "Thread 2".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-gone-tog".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        }];
        let gone_json = serde_json::json!({
            "id": "m-gone-tog",
            "folder": "INBOX",
            "subject": "Thread 2",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:01:00Z",
            "categories": []
        });
        ws.present(gone_entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, gone_json, &ui).unwrap();
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        ws.pick(0, &ui).unwrap();
        // Empty `entries` (message moved out of current view): `present` clears reader immediately.
        ws.present(vec![], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "reader badge must clear when toggled message disappears from entries"
        );
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-gone-tog".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-gone-tog", "a@acme.example"),
                expires_at: exp_b,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());
        assert!(!ws.bimi_shown_contains(acct, "m-gone-tog"));
    }

    // -----------------------------------------------------------------------
    // Round 14 regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r14_1_removed_selected_message_clears_and_offlist_conversation_retains() {
        use crate::Desktop;
        use slint::Model;
        i_slint_backend_testing::init_no_event_loop();

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r14-1";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [
                        ["INBOX", "Inbox", "inbox", false],
                        ["JUNK", "Junk", "junk", false]
                    ]
                }),
            )
            .unwrap();
        let mk_store_msg = |id: &str, remote: &str| {
            serde_json::json!({
                "id": id,
                "remote": remote,
                "folder": "INBOX",
                "subject": "Notice",
                "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                "receivedDateTime": "2026-12-10T10:00:00Z",
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                "authHeaders": [{
                    "kind": "auth",
                    "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                    "aboveBoundary": true
                }]
            })
        };

        // Part A: Deleting a Mail record via remove_remote, prune, or remove MUST
        // bump its BIMI message stamp so surviving cache/deliveries invalidate immediately.
        store.ingest(acct, "m-rem", mk_store_msg("m-rem", "rem-1"), &[]).unwrap();
        store.bind_remote_for_test(acct, "rem-1", "m-rem").unwrap();
        let stamp_rem_before = store.bimi_effective_stamp(acct, "m-rem", "a@acme.example");
        store.remove_remote(acct, "INBOX", "rem-1").unwrap();
        assert!(
            store.bimi_effective_stamp(acct, "m-rem", "a@acme.example") > stamp_rem_before,
            "remove_remote must bump BIMI message stamp on deletion"
        );

        store.ingest(acct, "m-prune", mk_store_msg("m-prune", "rem-2"), &[]).unwrap();
        store.bind_remote_for_test(acct, "rem-2", "m-prune").unwrap();
        let stamp_prune_before = store.bimi_effective_stamp(acct, "m-prune", "a@acme.example");
        store.prune(acct, "INBOX", &HashSet::new()).unwrap();
        assert!(
            store.bimi_effective_stamp(acct, "m-prune", "a@acme.example") > stamp_prune_before,
            "prune must bump BIMI message stamp on deletion"
        );

        store.ingest(acct, "m-rm", mk_store_msg("m-rm", "rem-3"), &[]).unwrap();
        let stamp_rm_before = store.bimi_effective_stamp(acct, "m-rm", "a@acme.example");
        store.remove(acct, "Mail", "m-rm").unwrap();
        assert!(
            store.bimi_effective_stamp(acct, "m-rm", "a@acme.example") > stamp_rm_before,
            "remove(Mail) must bump BIMI message stamp on deletion"
        );

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let now = now_unix_secs();
        let exp = now + 3600;
        let seed_cache = |msg_id: &str| {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), msg_id.into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, msg_id, "a@acme.example"),
                },
            );
        };

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("JUNK".into(), "Junk".into(), "junk".into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        // Part B: Removed message while `selected_id` is STILL set (even with a surviving
        // valid cache entry) MUST clear immediately on `present` AND on active-selection delivery.
        seed_cache("m-del");
        let del_entry = crate::store::Entry {
            id: "m-del".into(),
            title: "Bill".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-del".into(),
            count: 1,
            child: false,
            mixed_senders: false,
            ..Default::default()
        };
        let del_json = serde_json::json!({
            "id": "m-del",
            "folder": "INBOX",
            "subject": "Bill",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });
        ws.present(vec![del_entry.clone()], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, del_json.clone(), &ui).unwrap();
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // Message leaves the refreshed list while `selected_id == "m-del"` and cache still holds it.
        ws.present(vec![], vec![mk_acct()], vec![], (0, 0), &ui).unwrap();
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "removed message while selected must clear reader badge immediately on present"
        );
        assert!(!ws.bimi_shown_contains(acct, "m-del"));

        // Active-selection delivery path must also validate live entries (removal, Junk, sender change).
        for case in ["removed", "junk", "sender"] {
            ws.present(vec![del_entry.clone()], vec![mk_acct()], vec![], (0, 0), &ui)
                .unwrap();
            ws.show_detail(0, del_json.clone(), &ui).unwrap();
            assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
            match case {
                "removed" => ws.set_test_entries(vec![]),
                "junk" => {
                    let mut e = del_entry.clone();
                    e.folder = "JUNK".into();
                    ws.set_test_entries(vec![e]);
                }
                "sender" => {
                    let mut e = del_entry.clone();
                    e.address = "spoof@evil.example".into();
                    ws.set_test_entries(vec![e]);
                }
                _ => unreachable!(),
            }
            ws.apply_bimi_updates_at(
                vec![UiLogoUpdate {
                    account: acct.into(),
                    message_id: "m-del".into(),
                    sender_address: "a@acme.example".into(),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-del", "a@acme.example"),
                    expires_at: exp,
                }],
                worker.invalidation_generation(),
                now,
                &ui,
            );
            assert!(
                !ui.get_sender_has_logo()
                    && !ui.get_sender_verified()
                    && ui.get_sender_verified_org().is_empty(),
                "active-selection delivery must clear reader badge on live {case} change"
            );
            assert!(!ws.bimi_shown_contains(acct, "m-del"));
        }

        // Part C: Intentionally off-list conversation detail (`m-older` opened via
        // `thread_pick` under collapsed conversation row `m-head`) MUST retain its
        // valid verified badge across refreshes and deliveries, until `m-older` is
        // actually deleted in Store.
        store.ingest(acct, "m-older", mk_store_msg("m-older", "rem-older"), &[]).unwrap();
        store.bind_remote_for_test(acct, "rem-older", "m-older").unwrap();
        seed_cache("m-head");
        seed_cache("m-older");

        let head_entry = crate::store::Entry {
            id: "m-head".into(),
            title: "Thread".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-thread".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        };
        let thread_items = serde_json::json!([
            { "id": "m-head", "sender": "Acme", "date": "2026-12-10T11:00:00Z", "folder": "INBOX", "text": "Latest", "read": true },
            { "id": "m-older", "sender": "Acme", "date": "2026-12-10T10:00:00Z", "folder": "INBOX", "text": "Earlier", "read": true }
        ]);
        let head_json = serde_json::json!({
            "id": "m-head",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Latest",
            "receivedDateTime": "2026-12-10T11:00:00Z",
            "categories": [],
            "thread": thread_items
        });
        let older_json = serde_json::json!({
            "id": "m-older",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Earlier",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": [],
            "thread": thread_items
        });
        ws.present(vec![head_entry.clone()], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, head_json, &ui).unwrap();
        ws.thread_pick(1, &ui).unwrap();
        ws.show_detail(0, older_json, &ui).unwrap();
        assert_eq!(ws.selected_id(), "m-older");
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // List refresh still showing collapsed conversation row `m-head`: `m-older`
        // is legitimately off-list and MUST retain its verified badge.
        ws.present(vec![head_entry.clone()], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert!(
            ui.get_sender_has_logo() && ui.get_sender_verified(),
            "legit off-list conversation detail must retain its verified badge on list refresh"
        );
        assert!(ui.get_rows().row_data(0).unwrap().verified);

        // Positive delivery for `m-older` also succeeds cleanly.
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-older".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-older", "a@acme.example"),
                expires_at: exp,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // Once `m-older` is deleted in Store, its bumped stamp invalidates the cache
        // and the very next refresh clears the off-list reader badge immediately.
        store.remove_remote(acct, "INBOX", "rem-older").unwrap();
        ws.present(vec![head_entry], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "deleting off-list conversation detail in Store must invalidate its reader badge"
        );
    }

    #[test]
    fn tdd_r14_2_toggle_identical_delivery_does_not_extend_expiry_without_cache_renewal() {
        use crate::Desktop;
        i_slint_backend_testing::init_no_event_loop();

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r14-2";
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        // Keep background probes paused so Step 1's expiry revalidation cannot
        // asynchronously overwrite Step 2's seeded authoritative cache entry.
        worker.set_test_pause_dequeue(true);
        let png_a = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let png_b = encode_rendered_png(&render_svg_circle(ALT_CERT_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let px_b = decode_png_to_slint_image(&png_b)
            .unwrap()
            .to_rgba8()
            .unwrap()
            .as_bytes()
            .to_vec();
        let now = now_unix_secs();
        let exp_a = now + 60;
        let exp_b = now + 3600;
        let seed_cache = |png: Vec<u8>, exp: i64| {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-exp-tog".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-exp-tog", "a@acme.example"),
                },
            );
        };

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let entries = vec![crate::store::Entry {
            id: "m-exp-tog".into(),
            title: "Thread".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-exp-tog".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-exp-tog",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        // 1. Toggle while artwork A (exp_a) is displayed, cache still at exp_a.
        //    Deliver identical artwork A with later exp_b -> must NOT extend expiry.
        seed_cache(png_a.clone(), exp_a);
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        ws.pick(0, &ui).unwrap();
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-exp-tog".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png_a.clone()),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-exp-tog", "a@acme.example"),
                expires_at: exp_b,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        ws.check_bimi_expiry_at(exp_a + 30, &ui);
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "identical positive delivery during toggle must not extend expiry without cache renewal"
        );

        // 2. When a fresh authoritative cache entry DOES renew A to exp_b, identical
        //    delivery during toggle keeps the renewed expiry.
        seed_cache(png_a.clone(), exp_a);
        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json.clone(), &ui).unwrap();
        ws.pick(0, &ui).unwrap();
        seed_cache(png_a.clone(), exp_b);
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-exp-tog".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png_a.clone()),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-exp-tog", "a@acme.example"),
                expires_at: exp_b,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        ws.check_bimi_expiry_at(exp_a + 30, &ui);
        assert!(
            ui.get_sender_has_logo() && ui.get_sender_verified(),
            "authoritative cache renewal during toggle must keep renewed expiry"
        );

        // 3. Genuinely new artwork B (!visual_matches) adopts exp_b normally.
        seed_cache(png_a, exp_a);
        ws.present(entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();
        ws.pick(0, &ui).unwrap();
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-exp-tog".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png_b),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-exp-tog", "a@acme.example"),
                expires_at: exp_b,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        ws.check_bimi_expiry_at(exp_a + 30, &ui);
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        assert_eq!(
            ui.get_sender_logo().to_rgba8().unwrap().as_bytes(),
            px_b.as_slice(),
            "new artwork B during toggle must adopt its new expiry"
        );
    }

    #[test]
    fn tdd_r14_3_delivery_fallback_rejects_junk_removal_and_sender_change_before_present() {
        use crate::Desktop;
        i_slint_backend_testing::init_no_event_loop();

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r14-3";
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let now = now_unix_secs();
        let exp = now + 3600;
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-fb".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-fb", "a@acme.example"),
                },
            );
        }

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("JUNK".into(), "Junk".into(), "junk".into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let base_entry = crate::store::Entry {
            id: "m-fb".into(),
            title: "Thread".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-fb".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        };
        let msg_json = serde_json::json!({
            "id": "m-fb",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        for case in ["junk", "removed", "sender"] {
            ws.present(vec![base_entry.clone()], vec![mk_acct()], vec![], (0, 0), &ui)
                .unwrap();
            ws.show_detail(0, msg_json.clone(), &ui).unwrap();
            assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
            // Toggle conversation so `selected_id` is empty while `bimi_detail_shown` is STILL set.
            ws.pick(0, &ui).unwrap();
            assert!(ws.selected_id().is_empty());
            assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

            // Mutate `self.entries` directly WITHOUT calling `present()`, so the
            // delivery-fallback branch in `apply_bimi_updates_at` itself runs.
            match case {
                "junk" => {
                    let mut e = base_entry.clone();
                    e.folder = "JUNK".into();
                    ws.set_test_entries(vec![e]);
                }
                "removed" => ws.set_test_entries(vec![]),
                "sender" => {
                    let mut e = base_entry.clone();
                    e.address = "other@spoof.example".into();
                    ws.set_test_entries(vec![e]);
                }
                _ => unreachable!(),
            }
            ws.apply_bimi_updates_at(
                vec![UiLogoUpdate {
                    account: acct.into(),
                    message_id: "m-fb".into(),
                    sender_address: "a@acme.example".into(),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-fb", "a@acme.example"),
                    expires_at: exp,
                }],
                worker.invalidation_generation(),
                now,
                &ui,
            );
            assert!(
                !ui.get_sender_has_logo()
                    && !ui.get_sender_verified()
                    && ui.get_sender_verified_org().is_empty(),
                "delivery fallback must clear reader badge immediately on {case} without prior present"
            );
            assert!(!ws.bimi_shown_contains(acct, "m-fb"));
        }
    }

    #[test]
    fn tdd_r14_4_virtual_view_starred_delivery_matches_present_with_zero_blink() {
        use crate::Desktop;
        i_slint_backend_testing::init_no_event_loop();

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r14-4";
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png_a = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let png_b = encode_rendered_png(&render_svg_circle(ALT_CERT_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let px_b = decode_png_to_slint_image(&png_b)
            .unwrap()
            .to_rgba8()
            .unwrap()
            .as_bytes()
            .to_vec();
        let now = now_unix_secs();
        let exp = now + 3600;
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-star".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png_a),
                    rgba_png: Some(png_a.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: store.bimi_effective_stamp(acct, "m-star", "a@acme.example"),
                },
            );
        }

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("STARRED".into(), "Starred".into(), "starred".into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());
        ws.set_test_folder("STARRED");

        // In Starred virtual view, `entry.folder` is empty -> `live_folder` resolves to
        // `"STARRED"`, while `selected["folder"]` (`d.folder`) is `"INBOX"`.
        let entries = vec![crate::store::Entry {
            id: "m-star".into(),
            title: "Starred Thread".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: String::new(),
            conversation: "conv-star".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-star",
            "folder": "INBOX",
            "subject": "Starred Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });

        ws.present(entries.clone(), vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // Toggle conversation and deliver identical positive update: must NOT clear/blink!
        ws.pick(0, &ui).unwrap();
        let writes_before = ws.bimi_detail_write_count();
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-star".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png_a),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-star", "a@acme.example"),
                expires_at: exp,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(
            ui.get_sender_has_logo() && ui.get_sender_verified(),
            "virtual view Starred delivery during toggle must not clear reader badge"
        );
        assert_eq!(
            ws.bimi_detail_write_count(),
            writes_before,
            "virtual view Starred delivery must cause zero clear/restore blink"
        );

        // Subsequent `present` also keeps reader badged with zero writes.
        ws.present(entries, vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        assert_eq!(ws.bimi_detail_write_count(), writes_before);

        // New artwork B updates cleanly in the same virtual view.
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-star".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png_b),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-star", "a@acme.example"),
                expires_at: exp + 60,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        assert_eq!(ui.get_sender_logo().to_rgba8().unwrap().as_bytes(), px_b.as_slice());
    }

    #[test]
    fn tdd_r14_5_corrupt_entry_domain_reinsert_async_delivery_and_store_eviction() {
        use crate::Desktop;
        use slint::Model;
        i_slint_backend_testing::init_no_event_loop();

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r14-5";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();
        let ingest_eligible = |id: &str, domain: &str| {
            store
                .ingest(
                    acct,
                    id,
                    serde_json::json!({
                        "id": id,
                        "remote": format!("rem-{id}"),
                        "folder": "INBOX",
                        "subject": "Order",
                        "from": { "emailAddress": { "name": "Brand", "address": format!("a@{domain}") } },
                        "receivedDateTime": "2026-12-10T10:00:00Z",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                        "authHeaders": [{
                            "kind": "auth",
                            "value": format!("mx.google.com; dkim=pass header.d={domain}; dmarc=pass header.from={domain}"),
                            "aboveBoundary": true
                        }]
                    }),
                    &[],
                )
                .unwrap();
        };

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let now = now_unix_secs();
        let exp = now + 3600;

        // Gap 1: Worker MUST NOT re-insert an already-evicted undecodable digest
        // back into `domain_cache`, and must delete its persisted `bimi_cache` entry.
        ingest_eligible("m-corrupt-1", "acme.example");
        let corrupt1 = b"not-a-valid-png-gap1".to_vec();
        let digest1 = png_digest(&corrupt1);
        let cache_key1 = "acme.example|default|org";
        let bad_resolved1 = ResolvedBimi {
            status: BimiStatus::Ok,
            rgba_png: Some(corrupt1),
            verified: true,
            mark_kind: MarkKind::Vmc,
            verified_org: "Acme Corp".into(),
            expires_at: exp,
        };
        worker.evict_corrupt(acct, "m-corrupt-1", digest1);
        // Simulate a corrupt disk/resolver entry returning the same already-poisoned payload.
        store
            .put_bimi_cache(cache_key1, &serde_json::to_value(&bad_resolved1).unwrap())
            .unwrap();
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-corrupt-1".into(),
            folder: "INBOX".into(),
            folder_name: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);
        assert!(worker.wait_processed_at_least(1, Duration::from_secs(3)));
        assert!(
            worker
                .domain_cache
                .lock()
                .unwrap()
                .get(&cache_key1.to_owned())
                .is_none(),
            "worker must never re-insert a corrupt undecodable digest into domain_cache"
        );
        assert!(
            store.get_bimi_cache(cache_key1).unwrap().is_none(),
            "worker must purge persisted bimi_cache entry for an undecodable digest"
        );

        // Gap 3: `evict_corrupt` MUST delete persisted `store.get_bimi_cache(&cache_key)`
        // even AFTER `domain_cache` has evicted the entry from memory.
        ingest_eligible("m-corrupt-3", "beta.example");
        let corrupt3 = b"not-a-valid-png-gap3".to_vec();
        let digest3 = png_digest(&corrupt3);
        let cache_key3 = "beta.example|default|org";
        let bad_resolved3 = ResolvedBimi {
            status: BimiStatus::Ok,
            rgba_png: Some(corrupt3),
            verified: true,
            mark_kind: MarkKind::Vmc,
            verified_org: "Beta Corp".into(),
            expires_at: exp,
        };
        store
            .put_bimi_cache(cache_key3, &serde_json::to_value(&bad_resolved3).unwrap())
            .unwrap();
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-corrupt-3".into(),
            folder: "INBOX".into(),
            folder_name: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@beta.example".into(),
            network_allowed: true,
        }]);
        assert!(worker.wait_processed_at_least(2, Duration::from_secs(3)));
        // Evict everything from in-memory `domain_cache` BEFORE `evict_corrupt` runs.
        worker.domain_cache.lock().unwrap().clear();
        assert!(store.get_bimi_cache(cache_key3).unwrap().is_some());
        worker.evict_corrupt(acct, "m-corrupt-3", digest3);
        assert!(
            store.get_bimi_cache(cache_key3).unwrap().is_none(),
            "evict_corrupt must delete persisted bimi_cache even after domain_cache eviction"
        );

        // Gap 2: Undecodable positive async `UiLogoUpdate` with valid stamp MUST clear
        // matching row + reader AND call `evict_corrupt`; a stale-stamp corrupt delivery
        // must NOT clear a newer valid logo.
        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let valid_png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let entries = vec![crate::store::Entry {
            id: "m-corrupt-2".into(),
            title: "Invoice".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            ..Default::default()
        }];
        let msg_json = serde_json::json!({
            "id": "m-corrupt-2",
            "folder": "INBOX",
            "subject": "Invoice",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });
        ws.present(entries, vec![mk_acct()], vec![], (0, 0), &ui).unwrap();
        ws.show_detail(0, msg_json, &ui).unwrap();
        let stamp_v1 = store.bimi_effective_stamp(acct, "m-corrupt-2", "a@acme.example");
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-corrupt-2".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(valid_png.clone()),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: stamp_v1,
                expires_at: exp,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(ui.get_rows().row_data(0).unwrap().verified);
        assert!(ui.get_sender_verified());

        // Deliver undecodable positive update with valid stamp -> clears BOTH surfaces & evicts digest.
        let corrupt2 = b"corrupt-async-delivery-bytes".to_vec();
        let digest2 = png_digest(&corrupt2);
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-corrupt-2".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(corrupt2),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: stamp_v1,
                expires_at: exp,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(
            !ui.get_rows().row_data(0).unwrap().has_logo && !ui.get_rows().row_data(0).unwrap().verified,
            "undecodable positive delivery with valid stamp must clear row badge"
        );
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "undecodable positive delivery with valid stamp must clear reader badge"
        );
        assert!(!ws.bimi_shown_contains(acct, "m-corrupt-2"));
        assert!(
            worker.undecodable_digests.lock().unwrap().get(&digest2).is_some(),
            "undecodable positive delivery must record digest in worker undecodable_digests"
        );

        // Stale-stamp corrupt delivery MUST NOT clobber a newer valid logo.
        store.bump_bimi_message_stamp(acct, "m-corrupt-2");
        let stamp_v2 = store.bimi_effective_stamp(acct, "m-corrupt-2", "a@acme.example");
        assert!(stamp_v2 > stamp_v1);
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-corrupt-2".into()),
                CachedUiLogo {
                    png_digest: png_digest(&valid_png),
                    rgba_png: Some(valid_png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: stamp_v2,
                },
            );
        }
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-corrupt-2".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(valid_png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: stamp_v2,
                expires_at: exp,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(ui.get_rows().row_data(0).unwrap().verified && ui.get_sender_verified());

        let stale_corrupt = b"stale-stamp-corrupt-bytes".to_vec();
        let stale_digest = png_digest(&stale_corrupt);
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-corrupt-2".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(stale_corrupt),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: stamp_v1,
                expires_at: exp,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(
            ui.get_rows().row_data(0).unwrap().verified && ui.get_sender_verified(),
            "stale-stamp corrupt delivery must not clobber a newer valid logo"
        );
        assert!(worker.undecodable_digests.lock().unwrap().get(&stale_digest).is_some());
    }

    #[test]
    fn tdd_r14_6_verified_tooltip_refreshes_on_org_change_and_dismisses_when_unverified() {
        use crate::{Desktop, Row, Tips};
        use i_slint_backend_testing::{mock_elapsed_time, ElementHandle};
        use slint::{
            platform::{update_timers_and_animations, WindowEvent},
            ComponentHandle, LogicalPosition, Model, ModelRc,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_rtl(false);
        ui.global::<crate::Dir>().set_rtl(false);
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_show_sender_logos(true);

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();
        let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
            title: "Statement".into(),
            subtitle: "Acme".into(),
            meta: "10:00".into(),
            unread: false,
            preview: "Preview".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "AC".into(),
            avatar_hue: 0,
            logo: img.clone(),
            has_logo: true,
            verified: true,
            verified_org: "Acme Corp".into(),
            ..Default::default()
        }]));
        ui.set_rows(ModelRc::from(rm.clone()));
        ui.set_picked(0);
        ui.set_subject("Statement".into());
        ui.set_sender("Acme".into());
        ui.set_info("a@acme.example".into());
        ui.set_sender_initials("AC".into());
        ui.set_sender_logo(img);
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ui.set_sender_verified_org("Acme Corp".into());

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let badges: Vec<_> = ElementHandle::find_by_element_type_name(&ui, "VerifiedBadge")
            .filter(|el| el.size().width > 0.0 && el.size().height > 0.0)
            .collect();
        let list_badge = badges
            .iter()
            .find(|el| {
                let x = el.absolute_position().x;
                x > 200.0 && x < 605.0
            })
            .expect("visible list-row VerifiedBadge");
        let reader_badge = badges
            .iter()
            .find(|el| el.absolute_position().x > 610.0)
            .expect("visible reading-pane VerifiedBadge");

        let center_of = |el: &ElementHandle| {
            let p = el.absolute_position();
            let s = el.size();
            LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0)
        };
        let reader_pt = center_of(reader_badge);
        let list_pt = center_of(list_badge);

        // 1. Reader VerifiedBadge: hover -> tip shows org -> org changes without pointer motion ->
        //    tip refreshes -> org clears -> generic tip -> verification disappears -> tip dismisses.
        ui.window().dispatch_event(WindowEvent::PointerMoved { position: reader_pt });
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified brand: Acme Corp"
        );

        ui.set_sender_verified_org("Beta Corp".into());
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified brand: Beta Corp",
            "reader verified tooltip must refresh immediately when org changes while hovered"
        );

        ui.set_sender_verified_org("".into());
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified sender",
            "reader verified tooltip must fall back when org becomes empty while hovered"
        );

        ui.set_sender_verified(false);
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "reader verified tooltip must dismiss immediately when verification disappears"
        );

        // 2. List-row VerifiedBadge: hover -> org updates -> tip refreshes -> unverified -> dismisses.
        ui.window().dispatch_event(WindowEvent::PointerExited);
        mock_elapsed_time(Duration::from_millis(1));
        ui.window().dispatch_event(WindowEvent::PointerMoved { position: list_pt });
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified brand: Acme Corp"
        );

        let mut row0 = rm.row_data(0).unwrap();
        row0.verified_org = "Delta LLC".into();
        rm.set_row_data(0, row0);
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified brand: Delta LLC",
            "list-row verified tooltip must refresh immediately when row org changes while hovered"
        );

        let mut row0 = rm.row_data(0).unwrap();
        row0.verified = false;
        rm.set_row_data(0, row0);
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "list-row verified tooltip must dismiss immediately when row verification disappears"
        );

        // 3. Re-verify row, re-hover, then replace `rows` model (row removed) -> tip dismisses.
        let mut row0 = rm.row_data(0).unwrap();
        row0.verified = true;
        row0.verified_org = "Echo Inc".into();
        rm.set_row_data(0, row0);
        ui.window().dispatch_event(WindowEvent::PointerExited);
        mock_elapsed_time(Duration::from_millis(1));
        ui.window().dispatch_event(WindowEvent::PointerMoved { position: list_pt });
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified brand: Echo Inc"
        );

        ui.set_rows(crate::workspace::model(vec![]));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "list-row verified tooltip must dismiss when rows model is replaced"
        );

        ui.hide().unwrap();
    }

    // -----------------------------------------------------------------------
    // Round 15 regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r15_1_queued_inbox_probe_moved_to_opaque_graph_junk_never_verifies() {
        use crate::Desktop;
        use slint::Model;
        i_slint_backend_testing::init_no_event_loop();

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R15GraphJunkMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r15-1";
        let opaque_junk_id = "AAMkAGI2TG93AAA=";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "me@outlook.com",
                    "provider": "outlook",
                    "folders": [
                        { "id": "INBOX", "name": "Inbox", "role": "inbox" },
                        { "id": opaque_junk_id, "name": "Junk Email", "role": "junk" }
                    ]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-move-junk",
                serde_json::json!({
                    "id": "m-move-junk",
                    "remote": "rem-mj",
                    "folder": "INBOX",
                    "subject": "Invoice",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mail.protection.outlook.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            1501,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/acme.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        struct DualServer(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualServer {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!(
                "v=BIMI1; l=https://cdn.acme.example/l.svg; a={}",
                server.url("/acme.pem")
            ),
            86400,
        );

        let batches: Arc<Mutex<Vec<(Vec<UiLogoUpdate>, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let batches_cb = batches.clone();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            Arc::new(DualServer(server.clone(), crl_server)),
            anchors,
            Arc::new(move |u, g| batches_cb.lock().unwrap().push((u, g))),
        ));

        // 1. Pause worker dequeue and queue an Inbox probe BEFORE the move.
        worker.set_test_pause_dequeue(true);
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-move-junk".into(),
            folder: "INBOX".into(),
            folder_name: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Microsoft,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);

        // 2. Move the message to the opaque Graph Junk folder BEFORE dequeue
        //    (without setting `isJunk: true` on the record).
        let moved = store
            .move_sender_mail(
                acct,
                "a@acme.example",
                &["m-move-junk".into()],
                "INBOX",
                opaque_junk_id,
            )
            .unwrap();
        assert_eq!(moved, 1);
        let stored_after = store.record(acct, "Mail", "m-move-junk").unwrap();
        assert_eq!(stored_after["folder"], opaque_junk_id);
        assert!(stored_after.get("isJunk").is_none());

        // 3. Unpause worker and wait for the queued Inbox probe to finish.
        worker.set_test_pause_dequeue(false);
        assert!(worker.wait_processed_at_least(1, Duration::from_secs(3)));

        // 4. Worker must NEVER have fetched or cached a positive logo, and delivering
        //    any emitted batches to a still-visible Inbox row + reader shows no logo.
        assert_eq!(
            server.fetch_count(),
            0,
            "moved-to-opaque-Junk probe must not fetch VMC certificate"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-move-junk", "a@acme.example")
                .is_none(),
            "moved-to-opaque-Junk message must not have a positive cache entry"
        );

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@outlook.com".into(),
            provider: "outlook".into(),
            receiving_provider: ReceivingProvider::Microsoft,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                (opaque_junk_id.into(), "Junk Email".into(), "junk".into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());
        let stale_inbox_entry = crate::store::Entry {
            id: "m-move-junk".into(),
            title: "Invoice".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            ..Default::default()
        };
        let stale_inbox_json = serde_json::json!({
            "id": "m-move-junk",
            "folder": "INBOX",
            "subject": "Invoice",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Hello",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": []
        });
        ws.present(vec![stale_inbox_entry], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, stale_inbox_json, &ui).unwrap();

        let emitted: Vec<_> = batches.lock().unwrap().drain(..).collect();
        for (u, g) in emitted {
            assert!(
                u.iter().all(|upd| upd.rgba_png.is_none()),
                "moved-to-opaque-Junk probe must never emit a positive UiLogoUpdate"
            );
            ws.apply_bimi_updates(u, g, &ui);
        }
        assert!(
            !ui.get_rows().row_data(0).unwrap().has_logo
                && !ui.get_rows().row_data(0).unwrap().verified,
            "still-visible Inbox row must not display a verified logo after move to opaque Junk"
        );
        assert!(
            !ui.get_sender_has_logo() && !ui.get_sender_verified(),
            "reading pane must not display a verified logo after move to opaque Junk"
        );
    }

    #[test]
    fn tdd_r15_2_cold_cache_thread_pick_resolves_offlist_member_and_clears_on_delete() {
        use crate::Desktop;
        i_slint_backend_testing::init_no_event_loop();

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R15ColdThreadMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r15-2";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "me@gmail.com",
                    "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [
                        { "id": "INBOX", "name": "Inbox", "role": "inbox" },
                        { "id": "JUNK", "name": "Spam", "role": "junk" }
                    ]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-head-cold",
                serde_json::json!({
                    "id": "m-head-cold",
                    "remote": "rem-head-cold",
                    "folder": "INBOX",
                    "subject": "Thread",
                    "from": { "emailAddress": { "name": "Other", "address": "o@other.example" } },
                    "receivedDateTime": "2026-12-10T11:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                }),
                &[],
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-older-cold",
                serde_json::json!({
                    "id": "m-older-cold",
                    "remote": "rem-older-cold",
                    "folder": "INBOX",
                    "subject": "Thread",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();
        store
            .bind_remote_for_test(acct, "rem-older-cold", "m-older-cold")
            .unwrap();
        store
            .ingest(
                acct,
                "m-junk-cold",
                serde_json::json!({
                    "id": "m-junk-cold",
                    "remote": "rem-junk-cold",
                    "folder": "JUNK",
                    "subject": "Thread",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T09:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            1502,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/acme.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        struct DualServer(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualServer {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!(
                "v=BIMI1; l=https://cdn.acme.example/l.svg; a={}",
                server.url("/acme.pem")
            ),
            86400,
        );

        let batches: Arc<Mutex<Vec<(Vec<UiLogoUpdate>, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let batches_cb = batches.clone();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            Arc::new(DualServer(server, crl_server)),
            anchors,
            Arc::new(move |u, g| batches_cb.lock().unwrap().push((u, g))),
        ));

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![
                ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
                ("JUNK".into(), "Spam".into(), "junk".into(), false),
            ],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let head_entry = crate::store::Entry {
            id: "m-head-cold".into(),
            title: "Thread".into(),
            subtitle: "Other".into(),
            address: "o@other.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-cold".into(),
            count: 3,
            child: false,
            mixed_senders: true,
            ..Default::default()
        };
        let thread_items = serde_json::json!([
            { "id": "m-head-cold", "sender": "Other", "date": "2026-12-10T11:00:00Z", "folder": "INBOX", "text": "Latest", "read": true },
            { "id": "m-older-cold", "sender": "Acme", "date": "2026-12-10T10:00:00Z", "folder": "INBOX", "text": "Earlier", "read": true },
            { "id": "m-junk-cold", "sender": "Acme", "date": "2026-12-10T09:00:00Z", "folder": "JUNK", "text": "Junk", "read": true }
        ]);
        let head_json = serde_json::json!({
            "id": "m-head-cold",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Other", "address": "o@other.example" } },
            "body": "Latest",
            "receivedDateTime": "2026-12-10T11:00:00Z",
            "categories": [],
            "thread": thread_items
        });
        let older_json = serde_json::json!({
            "id": "m-older-cold",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Earlier",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": [],
            "thread": thread_items
        });
        let junk_older_json = serde_json::json!({
            "id": "m-junk-cold",
            "folder": "JUNK",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Junk",
            "receivedDateTime": "2026-12-10T09:00:00Z",
            "categories": [],
            "thread": thread_items
        });

        // 1. Open head row on a completely cold cache, then thread_pick `m-older-cold`.
        ws.present(vec![head_entry.clone()], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, head_json, &ui).unwrap();
        ws.thread_pick(1, &ui).unwrap();
        ws.show_detail(0, older_json.clone(), &ui).unwrap();
        assert_eq!(ws.selected_id(), "m-older-cold");

        // Wait for the reader-enqueued probe for `m-older-cold` to resolve via mock DNS/HTTPS.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut resolved_older = false;
        while std::time::Instant::now() < deadline && !resolved_older {
            let drained: Vec<_> = batches.lock().unwrap().drain(..).collect();
            for (u, g) in drained {
                if u.iter().any(|upd| upd.message_id == "m-older-cold" && upd.rgba_png.is_some()) {
                    resolved_older = true;
                }
                ws.apply_bimi_updates(u, g, &ui);
            }
            if !resolved_older {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        assert!(
            resolved_older,
            "cold-cache thread_pick must enqueue and resolve a reader probe for the off-list member"
        );
        assert!(
            ui.get_sender_has_logo()
                && ui.get_sender_verified()
                && ui.get_sender_verified_org().as_str() == "Acme Corp",
            "reading pane must display resolved verified logo for off-list conversation member"
        );

        // 2. `reprobe_bimi_message` must also enqueue a probe for the off-list selected member.
        worker.invalidate_affected_messages(acct, &["m-older-cold".into()]);
        let enq_before = worker.enqueued_probe_count();
        ws.reprobe_bimi_message(acct, "m-older-cold", &ui);
        assert!(
            worker.enqueued_probe_count() > enq_before,
            "reprobe_bimi_message must enqueue probe for off-list conversation detail"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline
            && worker
                .cached_for_message_with_sender(acct, "m-older-cold", "a@acme.example")
                .is_none()
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        for (u, g) in batches.lock().unwrap().drain(..) {
            ws.apply_bimi_updates(u, g, &ui);
        }
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // 3. Opening a Junk-folder off-list member must still obey the Junk gate (no probe/logo).
        let enq_before_junk = worker.enqueued_probe_count();
        ws.thread_pick(2, &ui).unwrap();
        ws.show_detail(0, junk_older_json, &ui).unwrap();
        assert_eq!(ws.selected_id(), "m-junk-cold");
        assert_eq!(
            worker.enqueued_probe_count(),
            enq_before_junk,
            "Junk-folder off-list conversation member must not enqueue a BIMI probe"
        );
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());

        // 4. Re-select `m-older-cold`, then delete it in Store -> badge clears immediately.
        ws.thread_pick(1, &ui).unwrap();
        ws.show_detail(0, older_json, &ui).unwrap();
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());
        store.remove_remote(acct, "INBOX", "rem-older-cold").unwrap();
        ws.present(vec![head_entry], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert!(
            !ui.get_sender_has_logo()
                && !ui.get_sender_verified()
                && ui.get_sender_verified_org().is_empty(),
            "deleting resolved off-list conversation member in Store must clear reader badge"
        );
    }

    #[test]
    fn tdd_r15_3_thread_picked_message_retains_badge_during_conversation_toggle() {
        use crate::Desktop;
        i_slint_backend_testing::init_no_event_loop();

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r15-3";
        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        worker.set_test_pause_dequeue(true);

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let now = now_unix_secs();
        let exp = now + 3600;
        {
            let mut mc = worker.message_cache.lock().unwrap();
            for id in ["m-head-t", "m-older-t"] {
                mc.insert(
                    (acct.into(), id.into()),
                    CachedUiLogo {
                        png_digest: png_digest(&png),
                        rgba_png: Some(png.clone()),
                        verified: true,
                        verified_org: "Acme Corp".into(),
                        sender_address: "a@acme.example".into(),
                        folder_junk: false,
                        expires_at: exp,
                        invalidation_gen: worker.invalidation_generation(),
                        policy_epoch: store.bimi_policy_epoch(),
                        message_stamp: store.bimi_effective_stamp(acct, id, "a@acme.example"),
                    },
                );
            }
        }

        let ui = Desktop::new().unwrap();
        ui.set_show_sender_logos(true);
        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "me@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut ws = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
            .unwrap();
        ws.set_bimi(worker.clone());

        let head_entry = crate::store::Entry {
            id: "m-head-t".into(),
            title: "Thread".into(),
            subtitle: "Acme".into(),
            address: "a@acme.example".into(),
            folder: "INBOX".into(),
            conversation: "conv-tog-offlist".into(),
            count: 2,
            child: false,
            mixed_senders: false,
            ..Default::default()
        };
        let thread_items = serde_json::json!([
            { "id": "m-head-t", "sender": "Acme", "date": "2026-12-10T11:00:00Z", "folder": "INBOX", "text": "Latest", "read": true },
            { "id": "m-older-t", "sender": "Acme", "date": "2026-12-10T10:00:00Z", "folder": "INBOX", "text": "Earlier", "read": true }
        ]);
        let head_json = serde_json::json!({
            "id": "m-head-t",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Latest",
            "receivedDateTime": "2026-12-10T11:00:00Z",
            "categories": [],
            "thread": thread_items
        });
        let older_json = serde_json::json!({
            "id": "m-older-t",
            "folder": "INBOX",
            "subject": "Thread",
            "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
            "body": "Earlier",
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "categories": [],
            "thread": thread_items
        });

        ws.present(vec![head_entry.clone()], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        ws.show_detail(0, head_json, &ui).unwrap();
        ws.thread_pick(1, &ui).unwrap();
        ws.show_detail(0, older_json, &ui).unwrap();
        assert_eq!(ws.selected_id(), "m-older-t");
        assert!(ui.get_sender_has_logo() && ui.get_sender_verified());

        // Toggle the conversation row (`again == true` -> `selected_id` becomes empty
        // while `bimi_detail_shown` holds off-list `m-older-t`).
        ws.pick(0, &ui).unwrap();
        assert!(ws.selected_id().is_empty());

        // 1. `present()` with collapsed `[head_entry]` MUST retain `m-older-t`'s badge.
        ws.present(vec![head_entry], vec![mk_acct()], vec![], (0, 0), &ui)
            .unwrap();
        assert!(
            ui.get_sender_has_logo() && ui.get_sender_verified(),
            "thread-picked message must retain its verified badge on present during conversation toggle"
        );

        // 2. Async delivery during the toggle MUST also retain `m-older-t`'s badge.
        ws.apply_bimi_updates_at(
            vec![UiLogoUpdate {
                account: acct.into(),
                message_id: "m-older-t".into(),
                sender_address: "a@acme.example".into(),
                rgba_png: Some(png),
                verified: true,
                verified_org: "Acme Corp".into(),
                message_stamp: store.bimi_effective_stamp(acct, "m-older-t", "a@acme.example"),
                expires_at: exp,
            }],
            worker.invalidation_generation(),
            now,
            &ui,
        );
        assert!(
            ui.get_sender_has_logo() && ui.get_sender_verified(),
            "thread-picked message must retain its verified badge on async delivery during toggle"
        );

        // 3. Removing the conversation from `entries` clears the toggled badge immediately.
        ws.present(vec![], vec![mk_acct()], vec![], (0, 0), &ui).unwrap();
        assert!(!ui.get_sender_has_logo() && !ui.get_sender_verified());
    }

    #[test]
    fn tdd_r15_4_bulk_prune_over_16k_does_not_wipe_unrelated_cached_logos() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r15-4";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "me@gmail.com",
                    "provider": "imap",
                    "folders": [
                        { "id": "INBOX", "name": "Inbox", "role": "inbox" },
                        { "id": "ARCHIVE", "name": "Archive", "role": "archive" }
                    ]
                }),
            )
            .unwrap();

        // Ingest 16,500 Archive messages + 1 Inbox message.
        let mut bulk: Vec<(String, serde_json::Value)> = Vec::with_capacity(16_501);
        for i in 0..16_500usize {
            let id = format!("m-arch-{i}");
            bulk.push((
                id,
                serde_json::json!({
                    "folder": "ARCHIVE",
                    "remote": format!("r-arch-{i}"),
                    "subject": "Old",
                    "from": { "emailAddress": { "name": "Old", "address": "old@archive.example" } },
                    "receivedDateTime": "2026-01-01T00:00:00Z"
                }),
            ));
        }
        bulk.push((
            "m-inbox-keep".into(),
            serde_json::json!({
                "folder": "INBOX",
                "remote": "r-inbox-keep",
                "subject": "Important",
                "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                "receivedDateTime": "2026-12-10T10:00:00Z"
            }),
        ));
        store.ingest_many(acct, bulk).unwrap();

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let exp = now_unix_secs() + 3600;
        let epoch_before = store.bimi_policy_epoch();

        // Observe and cache ONE unrelated Inbox message AND ONE Archive message (`m-arch-42`).
        let inbox_stamp = store.bimi_effective_stamp(acct, "m-inbox-keep", "a@acme.example");
        let arch_obs_stamp = store.bimi_effective_stamp(acct, "m-arch-42", "old@archive.example");
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-inbox-keep".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: epoch_before,
                    message_stamp: inbox_stamp,
                },
            );
            mc.insert(
                (acct.into(), "m-arch-42".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Old Corp".into(),
                    sender_address: "old@archive.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: epoch_before,
                    message_stamp: arch_obs_stamp,
                },
            );
        }
        assert!(worker
            .cached_for_message_with_sender(acct, "m-inbox-keep", "a@acme.example")
            .is_some());
        assert!(worker
            .cached_for_message_with_sender(acct, "m-arch-42", "old@archive.example")
            .is_some());

        // Prune all 16,500 Archive messages (>16,384 stamp cap).
        store.prune(acct, "ARCHIVE", &HashSet::new()).unwrap();

        assert_eq!(
            store.bimi_policy_epoch(),
            epoch_before,
            "bulk prune of >16k unobserved messages must not overflow and bump bimi_policy_epoch"
        );
        assert!(
            store.bimi_message_stamp_count() <= 16,
            "bulk prune must only stamp BIMI-observed messages, got {} stamps",
            store.bimi_message_stamp_count()
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-inbox-keep", "a@acme.example")
                .is_some(),
            "unrelated cached Inbox logo must survive a >16k Archive prune"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-arch-42", "old@archive.example")
                .is_none(),
            "observed Archive message deleted during bulk prune must still be invalidated"
        );
    }

    #[test]
    fn tdd_r15_5_known_bad_digest_removed_from_domain_cache_on_fast_path() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r15-5";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "me@gmail.com",
                    "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [{ "id": "INBOX", "name": "Inbox", "role": "inbox" }]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-bad-fast",
                serde_json::json!({
                    "id": "m-bad-fast",
                    "remote": "rem-bad-fast",
                    "folder": "INBOX",
                    "subject": "Order",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z",
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "value": "mx.google.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                        "aboveBoundary": true
                    }]
                }),
                &[],
            )
            .unwrap();

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let corrupt = b"corrupt-fast-path-png-r15".to_vec();
        let digest = png_digest(&corrupt);
        let cache_key = "acme.example|default|org";
        let bad_resolved = ResolvedBimi {
            status: BimiStatus::Ok,
            rgba_png: Some(corrupt),
            verified: true,
            mark_kind: MarkKind::Vmc,
            verified_org: "Acme Corp".into(),
            expires_at: now_unix_secs() + 3600,
        };

        // Seed corrupt entry directly into BOTH `domain_cache` and persisted `bimi_cache`
        // while `undecodable_digests` already knows `digest` is bad (simulating fast-path race).
        store
            .put_bimi_cache(cache_key, &serde_json::to_value(&bad_resolved).unwrap())
            .unwrap();
        worker
            .domain_cache
            .lock()
            .unwrap()
            .insert(cache_key.to_owned(), bad_resolved);
        worker
            .undecodable_digests
            .lock()
            .unwrap()
            .insert(digest, ());

        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-bad-fast".into(),
            folder: "INBOX".into(),
            folder_name: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);
        assert!(worker.wait_processed_at_least(1, Duration::from_secs(3)));

        assert!(
            worker
                .domain_cache
                .lock()
                .unwrap()
                .get(&cache_key.to_owned())
                .is_none(),
            "known-bad digest must be removed from domain_cache on the mem_hit fast path"
        );
        assert!(
            store.get_bimi_cache(cache_key).unwrap().is_none(),
            "known-bad digest must also be deleted from persisted bimi_cache on the fast path"
        );
    }

    #[test]
    fn tdd_r15_6_keyboard_focus_reveals_and_dismisses_verified_tooltip_en_and_ar() {
        use crate::{Desktop, Row, Tips};
        use i_slint_backend_testing::mock_elapsed_time;
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle, ModelRc,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();

        let cases = [
            (
                crate::i18n::Lang::En,
                false,
                "Acme Row",
                "Verified brand: Acme Row",
                "Beta Reader",
                "Verified brand: Beta Reader",
            ),
            (
                crate::i18n::Lang::Ar,
                true,
                "شركة أكمي الدولية",
                "علامة تجارية موثّقة: شركة أكمي الدولية",
                "مؤسسة بيتا للتقنية",
                "علامة تجارية موثّقة: مؤسسة بيتا للتقنية",
            ),
        ];

        for (lang, rtl, row_org, want_row_tip, reader_org, want_reader_tip) in cases {
            let _guard = crate::i18n::test_support::ScopedLang::new(lang);
            let ui = Desktop::new().unwrap();
            crate::i18n::apply_ui_lang(&ui);
            ui.global::<Tips>().invoke_dismiss();
            ui.set_rtl(rtl);
            ui.global::<crate::Dir>().set_rtl(rtl);
            ui.set_profile_loaded(true);
            ui.set_show_folders(true);
            ui.set_has_account(true);
            ui.set_mode("Mail".into());
            ui.set_heading("Inbox".into());
            ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
            ui.set_show_sender_logos(true);

            let rm = std::rc::Rc::new(slint::VecModel::from(vec![Row {
                title: "Statement".into(),
                subtitle: "Acme".into(),
                meta: "10:00".into(),
                unread: false,
                preview: "Preview".into(),
                count: 1,
                child: false,
                expanded: false,
                chips: crate::workspace::model(vec![]),
                initials: "AC".into(),
                avatar_hue: 0,
                logo: img.clone(),
                has_logo: true,
                verified: true,
                verified_org: row_org.into(),
                ..Default::default()
            }]));
            ui.set_rows(ModelRc::from(rm));
            ui.set_picked(0);
            ui.set_thread_focus(0);
            ui.set_subject("Statement".into());
            ui.set_sender("Beta".into());
            ui.set_info("b@beta.example".into());
            ui.set_sender_initials("BE".into());
            ui.set_sender_logo(img.clone());
            ui.set_sender_has_logo(true);
            ui.set_sender_verified(true);
            ui.set_sender_verified_org(reader_org.into());

            ui.show().unwrap();
            ui.window().set_size(slint::LogicalSize::new(1180., 740.));
            update_timers_and_animations();

            let press = |key: Key| {
                let text: slint::SharedString = key.into();
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            };
            let tab_until_tip = |want: &str| -> bool {
                for _ in 0..120 {
                    press(Key::Tab);
                    mock_elapsed_time(Duration::from_millis(1));
                    mock_elapsed_time(Duration::from_millis(300));
                    update_timers_and_animations();
                    if ui.global::<Tips>().get_message().as_str() == want {
                        return true;
                    }
                }
                false
            };

            // 1. Keyboard arrow navigation on the list reveals the picked verified row's
            //    org tooltip without per-row Tab stops -> Escape dismisses.
            press(Key::DownArrow);
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                want_row_tip,
                "{lang:?}: keyboard arrow nav must reveal picked row verified tooltip {want_row_tip:?}"
            );
            press(Key::Escape);
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: Escape must dismiss keyboard-selected row verified tooltip"
            );

            // 2. Re-revealing via arrow then Tabbing out of list (focus loss, NO Escape) dismisses immediately.
            press(Key::UpArrow);
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            assert_eq!(ui.global::<Tips>().get_message().as_str(), want_row_tip);
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: list focus loss (Tab away) must dismiss row verified tooltip immediately"
            );

            // 3. Keyboard-only Tab reaches verified reader header -> reveals org tooltip -> Escape dismisses.
            assert!(
                tab_until_tip(want_reader_tip),
                "{lang:?}: keyboard Tab must reveal reader header verified tooltip {want_reader_tip:?}"
            );
            press(Key::Escape);
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: Escape must dismiss keyboard-focused reader verified tooltip"
            );

            // 4. Tabbing to reader header then Tabbing away (focus loss, NO Escape) dismisses immediately.
            assert!(
                tab_until_tip(want_reader_tip),
                "{lang:?}: keyboard Tab must reach reader verified tooltip on second pass"
            );
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: focus loss (Tab away) must dismiss reader verified tooltip immediately"
            );

            ui.hide().unwrap();
        }
    }

    // -----------------------------------------------------------------------
    // Round 16 regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r16_1_keyboard_list_arrows_open_picked_row_no_extra_tab_stops_and_help_gate() {
        use crate::{Desktop, Row, Tips};
        use i_slint_backend_testing::mock_elapsed_time;
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle, ModelRc,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();

        let cases = [
            (
                crate::i18n::Lang::En,
                false,
                "Alpha Corp",
                "Verified brand: Alpha Corp",
                "Gamma Corp",
                "Verified brand: Gamma Corp",
                "Delta Corp",
                "Verified brand: Delta Corp",
                "Reader Corp",
                "Verified brand: Reader Corp",
            ),
            (
                crate::i18n::Lang::Ar,
                true,
                "شركة ألفا",
                "علامة تجارية موثّقة: شركة ألفا",
                "شركة غاما",
                "علامة تجارية موثّقة: شركة غاما",
                "شركة دلتا",
                "علامة تجارية موثّقة: شركة دلتا",
                "شركة القارئ",
                "علامة تجارية موثّقة: شركة القارئ",
            ),
        ];

        let mk_row = |title: &str, verified: bool, org: &str, img: &slint::Image| Row {
            title: title.into(),
            subtitle: "Sender".into(),
            meta: "10:00".into(),
            unread: false,
            preview: "Preview".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "SE".into(),
            avatar_hue: 0,
            logo: if verified { img.clone() } else { slint::Image::default() },
            has_logo: verified,
            verified,
            verified_org: if verified { org.into() } else { "".into() },
            ..Default::default()
        };

        for (lang, rtl, org0, tip0, org2, tip2, org3, tip3, reader_org, reader_tip) in cases {
            let _guard = crate::i18n::test_support::ScopedLang::new(lang);
            let ui = Desktop::new().unwrap();
            crate::i18n::apply_ui_lang(&ui);
            ui.global::<Tips>().invoke_dismiss();
            ui.set_rtl(rtl);
            ui.global::<crate::Dir>().set_rtl(rtl);
            ui.set_profile_loaded(true);
            ui.set_show_folders(true);
            ui.set_has_account(true);
            ui.set_mode("Mail".into());
            ui.set_heading("Inbox".into());
            ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
            ui.set_show_sender_logos(true);

            let rows = vec![
                mk_row("Row 0", true, org0, &img),
                mk_row("Row 1", false, "", &img),
                mk_row("Row 2", true, org2, &img),
                mk_row("Row 3", true, org3, &img),
            ];
            let row_count = rows.len() as i32;
            ui.set_rows(ModelRc::from(std::rc::Rc::new(slint::VecModel::from(rows))));
            ui.set_picked(0);
            ui.set_subject("Statement".into());
            ui.set_sender("Reader".into());
            ui.set_info("r@reader.example".into());
            ui.set_sender_initials("RE".into());
            ui.set_sender_logo(img.clone());
            ui.set_sender_has_logo(true);
            ui.set_sender_verified(true);
            ui.set_sender_verified_org(reader_org.into());

            let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::<i32>::new()));
            let opened_cb = opened.clone();
            let selected_clicks = std::rc::Rc::new(std::cell::RefCell::new(Vec::<i32>::new()));
            let selected_cb = selected_clicks.clone();
            ui.on_select_row(move |i| selected_cb.borrow_mut().push(i));

            let weak = ui.as_weak();
            ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
                let ui = weak.unwrap();
                let (mode, form, search) = (ui.get_mode(), ui.get_form(), ui.get_search());
                let ctx = crate::shortcuts::Context {
                    mode: &mode,
                    form: &form,
                    typing,
                    searching: !search.is_empty(),
                    help: ui.get_help_open(),
                    selecting: false,
                    mac: false,
                };
                let Some(cmd) = crate::shortcuts::command(
                    crate::shortcuts::Press {
                        text: &text,
                        ctrl,
                        shift,
                        alt,
                    },
                    &ctx,
                ) else {
                    return "".into();
                };
                match cmd {
                    "Next item" => {
                        let next = (ui.get_picked() + 1).min(row_count - 1);
                        ui.set_picked(next);
                    }
                    "Previous item" => {
                        let prev = (ui.get_picked() - 1).max(0);
                        ui.set_picked(prev);
                    }
                    "Open item" => opened_cb.borrow_mut().push(ui.get_picked()),
                    "Help" => ui.set_help_open(true),
                    "Close help" => ui.set_help_open(false),
                    _ => {}
                }
                cmd.into()
            });

            ui.show().unwrap();
            ui.window().set_size(slint::LogicalSize::new(1180., 740.));
            update_timers_and_animations();

            let press = |text: slint::SharedString| {
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            };

            // 1. Down, Down, Return opens picked row 2 (NEVER row 0), and tooltip follows arrows.
            press(Key::DownArrow.into());
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            assert_eq!(ui.get_picked(), 1);
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: unverified picked row 1 must show no tooltip"
            );

            press(Key::DownArrow.into());
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            assert_eq!(ui.get_picked(), 2);
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                tip2,
                "{lang:?}: arrowing to verified row 2 must reveal {tip2:?}"
            );

            press(Key::Return.into());
            update_timers_and_animations();
            assert_eq!(
                *opened.borrow(),
                vec![2],
                "{lang:?}: Return after Down Down must open picked row 2 via Open item"
            );
            assert!(
                selected_clicks.borrow().is_empty(),
                "{lang:?}: Return must stay with Open item, not per-row FocusScope select_row"
            );

            // Arrow to row 3 -> tip updates to org3; arrow up to row 1 (unverified) -> clears;
            // arrow up to row 0 -> shows org0; Escape -> clears.
            press(Key::DownArrow.into());
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            assert_eq!(ui.get_picked(), 3);
            assert_eq!(ui.global::<Tips>().get_message().as_str(), tip3);

            press(Key::UpArrow.into());
            press(Key::UpArrow.into());
            mock_elapsed_time(Duration::from_millis(1));
            update_timers_and_animations();
            assert_eq!(ui.get_picked(), 1);
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: moving to unverified row must clear prior tooltip immediately"
            );

            press(Key::UpArrow.into());
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            assert_eq!(ui.get_picked(), 0);
            assert_eq!(ui.global::<Tips>().get_message().as_str(), tip0);

            // 2. F1 opens Help, dismisses tooltip, and Enter/Space do NOTHING beneath Help.
            press(Key::F1.into());
            update_timers_and_animations();
            assert!(ui.get_help_open(), "{lang:?}: F1 must open Help overlay");
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: opening Help must dismiss active row tooltip"
            );
            press(Key::Return.into());
            press(" ".into());
            update_timers_and_animations();
            assert_eq!(
                *opened.borrow(),
                vec![2],
                "{lang:?}: Return/Space beneath Help must not open a row"
            );
            assert!(
                selected_clicks.borrow().is_empty(),
                "{lang:?}: Return/Space beneath Help must not select a row"
            );
            press(Key::Escape.into());
            update_timers_and_animations();
            assert!(!ui.get_help_open());
            ui.hide().unwrap();

            // 3. No extra Tab stops per row: Tab presses from initial shortcuts focus to
            //    reach reader header MUST be identical with 1 row vs 10 rows.
            let tabs_to_reader = |n_rows: usize| -> usize {
                let ui2 = Desktop::new().unwrap();
                crate::i18n::apply_ui_lang(&ui2);
                ui2.global::<Tips>().invoke_dismiss();
                ui2.set_rtl(rtl);
                ui2.global::<crate::Dir>().set_rtl(rtl);
                ui2.set_profile_loaded(true);
                ui2.set_show_folders(true);
                ui2.set_has_account(true);
                ui2.set_mode("Mail".into());
                ui2.set_heading("Inbox".into());
                ui2.set_tools(crate::workspace::model(vec!["Reply".into()]));
                ui2.set_show_sender_logos(true);
                let rs: Vec<Row> = (0..n_rows)
                    .map(|k| mk_row(&format!("R{k}"), true, org0, &img))
                    .collect();
                ui2.set_rows(ModelRc::from(std::rc::Rc::new(slint::VecModel::from(rs))));
                ui2.set_picked(0);
                ui2.set_thread_focus(0);
                ui2.set_subject("Statement".into());
                ui2.set_sender("Reader".into());
                ui2.set_info("r@reader.example".into());
                ui2.set_sender_initials("RE".into());
                ui2.set_sender_logo(img.clone());
                ui2.set_sender_has_logo(true);
                ui2.set_sender_verified(true);
                ui2.set_sender_verified_org(reader_org.into());
                ui2.show().unwrap();
                ui2.window().set_size(slint::LogicalSize::new(1180., 740.));
                update_timers_and_animations();

                let mut count = 0usize;
                for step in 1..=60 {
                    let t: slint::SharedString = Key::Tab.into();
                    ui2.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
                    ui2.window().dispatch_event(WindowEvent::KeyReleased { text: t });
                    mock_elapsed_time(Duration::from_millis(1));
                    mock_elapsed_time(Duration::from_millis(300));
                    update_timers_and_animations();
                    if ui2.global::<Tips>().get_message().as_str() == reader_tip {
                        count = step;
                        break;
                    }
                }
                ui2.hide().unwrap();
                count
            };
            let tabs_1 = tabs_to_reader(1);
            let tabs_10 = tabs_to_reader(10);
            assert!(tabs_1 > 0, "{lang:?}: Tab must reach reader header");
            assert_eq!(
                tabs_1, tabs_10,
                "{lang:?}: list rows must not add per-row Tab stops (1 row={tabs_1}, 10 rows={tabs_10})"
            );
        }
    }

    #[test]
    fn tdd_r16_2_reader_header_accessible_label_focus_ring_and_modal_gating() {
        use crate::{Desktop, Tips};
        use i_slint_backend_testing::{mock_elapsed_time, AccessibleRole, ElementHandle};
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();

        let cases = [
            (
                crate::i18n::Lang::En,
                false,
                "Acme",
                "Acme Corp",
                "Collapse message from Acme, verified brand Acme Corp",
                "Acme, verified brand Acme Corp",
                "Verified brand: Acme Corp",
            ),
            (
                crate::i18n::Lang::Ar,
                true,
                "شركة أكمي",
                "شركة أكمي الدولية",
                "طيّ الرسالة من شركة أكمي، علامة تجارية موثّقة باسم شركة أكمي الدولية",
                "شركة أكمي، علامة تجارية موثّقة باسم شركة أكمي الدولية",
                "علامة تجارية موثّقة: شركة أكمي الدولية",
            ),
        ];

        for (lang, rtl, sender, org, want_hdr_label, want_sender_label, want_tip) in cases {
            let _guard = crate::i18n::test_support::ScopedLang::new(lang);
            let ui = Desktop::new().unwrap();
            crate::i18n::apply_ui_lang(&ui);
            ui.global::<Tips>().invoke_dismiss();
            ui.set_rtl(rtl);
            ui.global::<crate::Dir>().set_rtl(rtl);
            ui.set_profile_loaded(true);
            ui.set_show_folders(true);
            ui.set_has_account(true);
            ui.set_mode("Mail".into());
            ui.set_heading("Inbox".into());
            ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
            ui.set_show_sender_logos(true);
            ui.set_thread_focus(1);
            ui.set_subject("Thread".into());
            ui.set_sender(sender.into());
            ui.set_info("a@acme.example".into());
            ui.set_sender_initials("AC".into());
            ui.set_sender_logo(img.clone());
            ui.set_sender_has_logo(true);
            ui.set_sender_verified(true);
            ui.set_sender_verified_org(org.into());

            let picks = std::rc::Rc::new(std::cell::Cell::new(0usize));
            let picks_cb = picks.clone();
            ui.on_thread_pick(move |_| picks_cb.set(picks_cb.get() + 1));

            ui.show().unwrap();
            ui.window().set_size(slint::LogicalSize::new(1180., 740.));
            update_timers_and_animations();

            // 1. Accessible role + label (with org/verification) on reader-hdr-keys,
            //    while keeping the inner sender Label unique.
            let hdr_els: Vec<_> =
                ElementHandle::find_by_accessible_label(&ui, want_hdr_label).collect();
            assert_eq!(
                hdr_els.len(),
                1,
                "{lang:?}: reader-hdr-keys must expose accessible label {want_hdr_label:?}"
            );
            assert_eq!(
                hdr_els[0].accessible_role(),
                Some(AccessibleRole::Button),
                "{lang:?}: reader-hdr-keys must expose Button accessible role"
            );
            assert_eq!(
                ElementHandle::find_by_accessible_label(&ui, want_sender_label).count(),
                1,
                "{lang:?}: inner sender Label must stay unique"
            );

            let press = |text: slint::SharedString| {
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            };

            // 2. Tab to reader header -> reveals tooltip and Return activates thread_pick.
            let mut reached = false;
            for _ in 0..80 {
                press(Key::Tab.into());
                mock_elapsed_time(Duration::from_millis(1));
                mock_elapsed_time(Duration::from_millis(300));
                update_timers_and_animations();
                if ui.global::<Tips>().get_message().as_str() == want_tip {
                    reached = true;
                    break;
                }
            }
            assert!(reached, "{lang:?}: Tab must reach reader header and reveal {want_tip:?}");
            press(Key::Return.into());
            update_timers_and_animations();
            assert_eq!(picks.get(), 1, "{lang:?}: Return on focused reader header must activate thread_pick");

            // 3. Modal gating: when Help or a modal form is open, Return/Space MUST NOT
            //    activate reader-hdr-keys and tooltip stays dismissed.
            ui.set_help_open(true);
            update_timers_and_animations();
            assert_eq!(ui.global::<Tips>().get_message().as_str(), "");
            press(Key::Return.into());
            press(" ".into());
            update_timers_and_animations();
            assert_eq!(
                picks.get(),
                1,
                "{lang:?}: reader-hdr-keys must not activate beneath Help overlay"
            );
            ui.set_help_open(false);
            ui.set_form("New message".into());
            update_timers_and_animations();
            press(Key::Return.into());
            press(" ".into());
            update_timers_and_animations();
            assert_eq!(
                picks.get(),
                1,
                "{lang:?}: reader-hdr-keys must not activate beneath modal form"
            );

            ui.hide().unwrap();
        }
    }

    #[test]
    fn tdd_r16_3_virtual_view_probe_rejects_unknown_graph_junk_subfolder() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("R16UnknownSubJunkMVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-r16-3";
        let unknown_subjunk_id = "AAMkSUBJUNK99==";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "me@outlook.com",
                    "provider": "outlook",
                    "folders": [
                        { "id": "INBOX", "name": "Inbox", "role": "inbox" }
                    ]
                }),
            )
            .unwrap();
        let ingest_msg = |id: &str| {
            store
                .ingest(
                    acct,
                    id,
                    serde_json::json!({
                        "id": id,
                        "remote": format!("rem-{id}"),
                        "folder": "INBOX",
                        "subject": "Alert",
                        "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                        "receivedDateTime": "2026-12-10T10:00:00Z",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                        "authHeaders": [{
                            "kind": "auth",
                            "value": "mail.protection.outlook.com; dkim=pass header.d=acme.example; dmarc=pass header.from=acme.example",
                            "aboveBoundary": true
                        }]
                    }),
                    &[],
                )
                .unwrap();
        };
        ingest_msg("m-star-unk");
        ingest_msg("m-flag-unk");
        ingest_msg("m-star-ok");

        let clean_crl = ca.sign_crl(&[999], (2024, 1, 1), (2030, 1, 1));
        let mut crl_routes = HashMap::new();
        crl_routes.insert("/clean.crl".into(), clean_crl);
        let crl_server = Arc::new(MockHttpsServer::start(crl_routes));
        let vmc_pem = ca.issue_leaf_with_crl(
            "acme.example",
            "Acme Corp",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2030, 1, 1),
            1603,
            Some(&crl_server.url("/clean.crl")),
        );
        let mut routes = HashMap::new();
        routes.insert("/acme.pem".into(), vmc_pem.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));
        struct DualServer(Arc<MockHttpsServer>, Arc<MockHttpsServer>);
        impl HttpFetcher for DualServer {
            fn get_https(
                &self,
                url: &str,
                max_bytes: usize,
                cancelled: &dyn Fn() -> bool,
            ) -> std::result::Result<Vec<u8>, FetchError> {
                if url.contains(&format!(":{}", self.0.port)) {
                    self.0.get_https(url, max_bytes, cancelled)
                } else {
                    self.1.get_https(url, max_bytes, cancelled)
                }
            }
        }
        let mut dns = MockDns::new();
        dns.insert("_dmarc.acme.example", "v=DMARC1; p=reject; pct=100", 86400);
        dns.insert(
            "default._bimi.acme.example",
            &format!(
                "v=BIMI1; l=https://cdn.acme.example/l.svg; a={}",
                server.url("/acme.pem")
            ),
            86400,
        );

        let batches: Arc<Mutex<Vec<(Vec<UiLogoUpdate>, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let batches_cb = batches.clone();
        let worker = Arc::new(Worker::with_backends_and_anchors(
            store.clone(),
            Arc::new(dns),
            Arc::new(DualServer(server.clone(), crl_server)),
            anchors,
            Arc::new(move |u, g| batches_cb.lock().unwrap().push((u, g))),
        ));

        // Queue @star and @flagged virtual-view probes, then move both messages into an
        // unknown opaque Graph Junk subfolder (not in Store's folders list -> folder_role == None).
        worker.set_test_pause_dequeue(true);
        worker.enqueue(vec![
            RowProbe {
                account: acct.into(),
                message_id: "m-star-unk".into(),
                folder: "@star".into(),
                folder_name: "Starred".into(),
                folder_role: "starred".into(),
                provider: ReceivingProvider::Microsoft,
                sender_address: "a@acme.example".into(),
                network_allowed: true,
            },
            RowProbe {
                account: acct.into(),
                message_id: "m-flag-unk".into(),
                folder: "@flagged".into(),
                folder_name: "Flagged".into(),
                folder_role: "flagged".into(),
                provider: ReceivingProvider::Microsoft,
                sender_address: "a@acme.example".into(),
                network_allowed: true,
            },
        ]);
        let moved = store
            .move_sender_mail(
                acct,
                "a@acme.example",
                &["m-star-unk".into(), "m-flag-unk".into()],
                "INBOX",
                unknown_subjunk_id,
            )
            .unwrap();
        assert_eq!(moved, 2);
        assert_eq!(store.folder_role(acct, unknown_subjunk_id).unwrap(), None);

        worker.set_test_pause_dequeue(false);
        assert!(worker.wait_processed_at_least(2, Duration::from_secs(3)));

        assert_eq!(
            server.fetch_count(),
            0,
            "virtual-view probes moved into an unknown folder must not fetch VMC"
        );
        assert!(worker
            .cached_for_message_with_sender(acct, "m-star-unk", "a@acme.example")
            .is_none());
        assert!(worker
            .cached_for_message_with_sender(acct, "m-flag-unk", "a@acme.example")
            .is_none());
        assert!(
            batches
                .lock()
                .unwrap()
                .iter()
                .all(|(u, _)| u.iter().all(|upd| upd.rgba_png.is_none())),
            "no positive UiLogoUpdate may be emitted for unknown-folder moves"
        );

        // Positive control: a @star probe for a message in KNOWN Inbox still verifies cleanly.
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-star-ok".into(),
            folder: "@star".into(),
            folder_name: "Starred".into(),
            folder_role: "starred".into(),
            provider: ReceivingProvider::Microsoft,
            sender_address: "a@acme.example".into(),
            network_allowed: true,
        }]);
        assert!(worker.wait_processed_at_least(3, Duration::from_secs(3)));
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-star-ok", "a@acme.example")
                .is_some(),
            "@star probe for a message in known INBOX must still verify"
        );
    }

    #[test]
    fn tdd_r16_4_bulk_delete_via_remove_and_remove_remote_preserves_unrelated_logos() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r16-4";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "me@gmail.com",
                    "provider": "imap",
                    "folders": [
                        { "id": "INBOX", "name": "Inbox", "role": "inbox" },
                        { "id": "TRASH", "name": "Trash", "role": "trash" }
                    ]
                }),
            )
            .unwrap();

        let mut bulk: Vec<(String, serde_json::Value)> = Vec::with_capacity(201);
        for i in 0..200usize {
            bulk.push((
                format!("m-tr-{i}"),
                serde_json::json!({
                    "folder": "TRASH",
                    "remote": format!("r-tr-{i}"),
                    "subject": "Trash",
                    "from": { "emailAddress": { "name": "Trash", "address": "t@trash.example" } },
                    "receivedDateTime": "2026-01-01T00:00:00Z"
                }),
            ));
        }
        bulk.push((
            "m-inbox-survive".into(),
            serde_json::json!({
                "folder": "INBOX",
                "remote": "r-inbox-survive",
                "subject": "Keep",
                "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                "receivedDateTime": "2026-12-10T10:00:00Z"
            }),
        ));
        store.ingest_many(acct, bulk).unwrap();
        for i in 0..100usize {
            store
                .bind_remote_for_test(acct, &format!("r-tr-{i}"), &format!("m-tr-{i}"))
                .unwrap();
        }

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let exp = now_unix_secs() + 3600;
        let epoch_before = store.bimi_policy_epoch();

        let inbox_stamp = store.bimi_effective_stamp(acct, "m-inbox-survive", "a@acme.example");
        let tr42_stamp = store.bimi_effective_stamp(acct, "m-tr-42", "t@trash.example");
        let tr143_stamp = store.bimi_effective_stamp(acct, "m-tr-143", "t@trash.example");
        {
            let mut mc = worker.message_cache.lock().unwrap();
            for (id, addr, st) in [
                ("m-inbox-survive", "a@acme.example", inbox_stamp),
                ("m-tr-42", "t@trash.example", tr42_stamp),
                ("m-tr-143", "t@trash.example", tr143_stamp),
            ] {
                mc.insert(
                    (acct.into(), id.into()),
                    CachedUiLogo {
                        png_digest: png_digest(&png),
                        rgba_png: Some(png.clone()),
                        verified: true,
                        verified_org: "Acme Corp".into(),
                        sender_address: addr.into(),
                        folder_junk: false,
                        expires_at: exp,
                        invalidation_gen: worker.invalidation_generation(),
                        policy_epoch: epoch_before,
                        message_stamp: st,
                    },
                );
            }
        }

        // Delete 100 Trash messages via `remove_remote` and 100 via `remove`.
        // Only the 2 observed messages (`m-tr-42`, `m-tr-143`) may allocate stamp entries;
        // unobserved deletes must never accumulate toward the 16,384 stamp cap.
        for i in 0..100usize {
            store
                .remove_remote(acct, "TRASH", &format!("r-tr-{i}"))
                .unwrap();
        }
        for i in 100..200usize {
            store.remove(acct, "Mail", &format!("m-tr-{i}")).unwrap();
        }

        assert_eq!(
            store.bimi_policy_epoch(),
            epoch_before,
            "bulk delete via remove/remove_remote must not bump bimi_policy_epoch"
        );
        assert_eq!(
            store.bimi_message_stamp_count(),
            2,
            "only the 2 observed deleted Trash messages should be stamped (not all 200)"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-inbox-survive", "a@acme.example")
                .is_some(),
            "unrelated cached Inbox logo must survive bulk Trash delete"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-tr-42", "t@trash.example")
                .is_none(),
            "observed Trash message deleted via remove_remote must be invalidated"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-tr-143", "t@trash.example")
                .is_none(),
            "observed Trash message deleted via remove must be invalidated"
        );
    }

    #[test]
    fn tdd_r16_5_late_observed_delete_during_commit_never_returns_cached_positive() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r16-5";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "me@gmail.com",
                    "provider": "imap",
                    "folders": [{ "id": "INBOX", "name": "Inbox", "role": "inbox" }]
                }),
            )
            .unwrap();
        store
            .ingest(
                acct,
                "m-late-del",
                serde_json::json!({
                    "id": "m-late-del",
                    "remote": "rem-late-del",
                    "folder": "INBOX",
                    "subject": "Late",
                    "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();
        store
            .bind_remote_for_test(acct, "rem-late-del", "m-late-del")
            .unwrap();

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        // Seed `message_cache` directly WITHOUT calling `bimi_effective_stamp` first so
        // `m-late-del` is NOT yet in `bimi_observed_messages` before `remove_remote` commits.
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-late-del".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: now_unix_secs() + 3600,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: store.bimi_policy_epoch(),
                    message_stamp: 0,
                },
            );
        }

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let store_w = store.clone();
        let writer = std::thread::spawn(move || {
            Store::set_after_bimi_commit_before_bump_hook(entered_tx, release_rx);
            store_w.remove_remote(acct, "INBOX", "rem-late-del").unwrap();
        });
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("delete commit must enter post-commit pending window even when initially unobserved");

        // During the post-commit-before-bump window: delete MUST already be pending,
        // so cache lookups MUST miss (never briefly returning a cached positive).
        assert!(
            store.is_bimi_message_pending(acct, "m-late-del"),
            "initially-unobserved delete must still be marked pending across inner.commit()"
        );
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-late-del", "a@acme.example")
                .is_none(),
            "cache lookup during delete commit window must miss even if message was unobserved pre-commit"
        );
        // Simulate observing the message concurrently during the commit window.
        let stamp_during = store.bimi_effective_stamp(acct, "m-late-del", "a@acme.example");

        let _ = release_tx.send(());
        writer.join().unwrap();

        assert!(
            store.bimi_effective_stamp(acct, "m-late-del", "a@acme.example") > stamp_during,
            "late-observed delete must bump its stamp before pending guard drops"
        );
        assert!(worker
            .cached_for_message_with_sender(acct, "m-late-del", "a@acme.example")
            .is_none());
    }

    #[test]
    fn tdd_r16_6_observed_set_cap_overflow_invalidates_earlier_observed_deleted_message() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r16-6";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "me@gmail.com",
                    "provider": "imap",
                    "folders": [{ "id": "INBOX", "name": "Inbox", "role": "inbox" }]
                }),
            )
            .unwrap();
        for (id, rem) in [("m-early", "rem-early"), ("m-after-cap", "rem-after-cap")] {
            store
                .ingest(
                    acct,
                    id,
                    serde_json::json!({
                        "id": id,
                        "remote": rem,
                        "folder": "INBOX",
                        "subject": "Cap",
                        "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                        "receivedDateTime": "2026-12-10T10:00:00Z"
                    }),
                    &[],
                )
                .unwrap();
            store.bind_remote_for_test(acct, rem, id).unwrap();
        }

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let exp = now_unix_secs() + 3600;
        let epoch_0 = store.bimi_policy_epoch();
        let early_stamp = store.bimi_effective_stamp(acct, "m-early", "a@acme.example");
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-early".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png.clone()),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: epoch_0,
                    message_stamp: early_stamp,
                },
            );
        }
        assert!(worker
            .cached_for_message_with_sender(acct, "m-early", "a@acme.example")
            .is_some());

        // Fill `bimi_observed_messages` past its 16,384 cap.
        for i in 0..16_385usize {
            let _ = store.bimi_effective_stamp(acct, &format!("m-cap-{i}"), "a@acme.example");
        }
        let epoch_1 = store.bimi_policy_epoch();
        assert!(
            epoch_1 > epoch_0,
            "overflowing bimi_observed_messages past 16,384 must bump bimi_policy_epoch"
        );

        // Delete the earlier-observed message -> cache MUST miss (never stale-hit).
        store.remove_remote(acct, "INBOX", "rem-early").unwrap();
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-early", "a@acme.example")
                .is_none(),
            "earlier-observed message deleted after observed-set cap overflow must miss cache"
        );

        // A message observed AFTER the overflow is tracked in the fresh set and invalidated on delete.
        let after_stamp = store.bimi_effective_stamp(acct, "m-after-cap", "a@acme.example");
        {
            let mut mc = worker.message_cache.lock().unwrap();
            mc.insert(
                (acct.into(), "m-after-cap".into()),
                CachedUiLogo {
                    png_digest: png_digest(&png),
                    rgba_png: Some(png),
                    verified: true,
                    verified_org: "Acme Corp".into(),
                    sender_address: "a@acme.example".into(),
                    folder_junk: false,
                    expires_at: exp,
                    invalidation_gen: worker.invalidation_generation(),
                    policy_epoch: epoch_1,
                    message_stamp: after_stamp,
                },
            );
        }
        assert!(worker
            .cached_for_message_with_sender(acct, "m-after-cap", "a@acme.example")
            .is_some());
        store.remove_remote(acct, "INBOX", "rem-after-cap").unwrap();
        assert!(
            worker
                .cached_for_message_with_sender(acct, "m-after-cap", "a@acme.example")
                .is_none(),
            "post-overflow observed message deleted via remove_remote must miss cache"
        );
    }

    // -----------------------------------------------------------------------
    // Round 17 regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r17_1_keyboard_badge_tooltip_survives_real_detail_toolbar_lifecycle() {
        use crate::{Desktop, Tips};
        use i_slint_backend_testing::mock_elapsed_time;
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle, Model,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();

        let cases = [
            (
                crate::i18n::Lang::En,
                false,
                "Acme Corp",
                "Verified brand: Acme Corp",
            ),
            (
                crate::i18n::Lang::Ar,
                true,
                "شركة أكمي",
                "علامة تجارية موثّقة: شركة أكمي",
            ),
        ];

        for (lang, rtl, org, want_tip) in cases {
            let _guard = crate::i18n::test_support::ScopedLang::new(lang);
            let tmp = tempfile::tempdir().unwrap();
            let store = Arc::new(Store::open(tmp.path()).unwrap());
            let acct = "acct-r17-1";
            store
                .save_config(
                    acct,
                    &serde_json::json!({
                        "id": acct,
                        "email": "me@gmail.com",
                        "provider": "imap",
                        "folders": [{ "id": "INBOX", "name": "Inbox", "role": "inbox" }]
                    }),
                )
                .unwrap();
            for (id, name, addr) in [
                ("m-0", "Plain Sender", "plain@unverified.example"),
                ("m-1", "Acme", "a@acme.example"),
            ] {
                store
                    .ingest(
                        acct,
                        id,
                        serde_json::json!({
                            "id": id,
                            "remote": format!("rem-{id}"),
                            "folder": "INBOX",
                            "subject": format!("Subject {id}"),
                            "from": { "emailAddress": { "name": name, "address": addr } },
                            "receivedDateTime": "2026-12-10T10:00:00Z"
                        }),
                        &[],
                    )
                    .unwrap();
            }

            let worker = Arc::new(Worker::with_backends(
                store.clone(),
                Arc::new(MockDns::new()),
                Arc::new(MockHttpsServer::start(HashMap::new())),
                Arc::new(|_, _| {}),
            ));
            let exp = now_unix_secs() + 3600;
            {
                let mut mc = worker.message_cache.lock().unwrap();
                mc.insert(
                    (acct.into(), "m-1".into()),
                    CachedUiLogo {
                        png_digest: png_digest(&png),
                        rgba_png: Some(png.clone()),
                        verified: true,
                        verified_org: org.into(),
                        sender_address: "a@acme.example".into(),
                        folder_junk: false,
                        expires_at: exp,
                        invalidation_gen: worker.invalidation_generation(),
                        policy_epoch: store.bimi_policy_epoch(),
                        message_stamp: store.bimi_effective_stamp(acct, "m-1", "a@acme.example"),
                    },
                );
            }

            let ui = Desktop::new().unwrap();
            crate::i18n::apply_ui_lang(&ui);
            ui.global::<Tips>().invoke_dismiss();
            ui.set_rtl(rtl);
            ui.global::<crate::Dir>().set_rtl(rtl);
            ui.set_profile_loaded(true);
            ui.set_show_folders(true);
            ui.set_has_account(true);
            ui.set_mode("Mail".into());
            ui.set_show_sender_logos(true);

            let mk_acct = || crate::store::Account {
                id: acct.into(),
                email: "me@gmail.com".into(),
                provider: "imap".into(),
                receiving_provider: ReceivingProvider::Gmail,
                folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
                ..Default::default()
            };
            let ws = std::rc::Rc::new(std::cell::RefCell::new(
                crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
                    .unwrap(),
            ));
            ws.borrow_mut().set_bimi(worker.clone());

            let entries = vec![
                crate::store::Entry {
                    id: "m-0".into(),
                    title: "Subject m-0".into(),
                    subtitle: "Plain Sender".into(),
                    address: "plain@unverified.example".into(),
                    folder: "INBOX".into(),
                    ..Default::default()
                },
                crate::store::Entry {
                    id: "m-1".into(),
                    title: "Subject m-1".into(),
                    subtitle: "Acme".into(),
                    address: "a@acme.example".into(),
                    folder: "INBOX".into(),
                    ..Default::default()
                },
            ];
            let msg0_json = serde_json::json!({
                "id": "m-0",
                "folder": "INBOX",
                "subject": "Subject m-0",
                "from": { "emailAddress": { "name": "Plain Sender", "address": "plain@unverified.example" } },
                "body": "Body 0",
                "receivedDateTime": "2026-12-10T10:00:00Z",
                "categories": []
            });
            let msg1_json = serde_json::json!({
                "id": "m-1",
                "folder": "INBOX",
                "subject": "Subject m-1",
                "from": { "emailAddress": { "name": "Acme", "address": "a@acme.example" } },
                "body": "Body 1",
                "receivedDateTime": "2026-12-10T10:00:00Z",
                "categories": []
            });

            ws.borrow_mut()
                .present(entries, vec![mk_acct()], vec![], (0, 0), &ui)
                .unwrap();
            ws.borrow_mut().show_detail(0, msg0_json, &ui).unwrap();
            assert!(
                ui.get_tools().row_count() > 0,
                "{lang:?}: initial detail must populate toolbar"
            );

            // Wire real production shortcut dispatch to `Workspace::shortcut`.
            let weak = ui.as_weak();
            let ws_cb = ws.clone();
            ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
                let ui = weak.unwrap();
                let (mode, form, search) = (ui.get_mode(), ui.get_form(), ui.get_search());
                let ctx = crate::shortcuts::Context {
                    mode: &mode,
                    form: &form,
                    typing,
                    searching: !search.is_empty(),
                    help: ui.get_help_open(),
                    selecting: false,
                    mac: false,
                };
                let Some(cmd) = crate::shortcuts::command(
                    crate::shortcuts::Press {
                        text: &text,
                        ctrl,
                        shift,
                        alt,
                    },
                    &ctx,
                ) else {
                    return "".into();
                };
                let _ = ws_cb.borrow_mut().shortcut(cmd, &ui);
                cmd.into()
            });

            ui.show().unwrap();
            ui.window().set_size(slint::LogicalSize::new(1180., 740.));
            update_timers_and_animations();

            let press = |key: Key| {
                let text: slint::SharedString = key.into();
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            };

            // 1. Arrow to verified row 1 -> real `open_row` clears toolbar (`tools = []`)
            //    while the badge tooltip is PENDING.
            press(Key::DownArrow);
            update_timers_and_animations();
            assert_eq!(ui.get_picked(), 1);
            assert_eq!(
                ui.get_tools().row_count(),
                0,
                "{lang:?}: real open_row must clear toolbar while detail loads"
            );
            mock_elapsed_time(Duration::from_millis(100));
            update_timers_and_animations();

            // 2. Async detail arrives mid-timer -> real `show_detail` restores toolbar.
            ws.borrow_mut()
                .show_detail(1, msg1_json.clone(), &ui)
                .unwrap();
            update_timers_and_animations();
            assert!(
                ui.get_tools().row_count() > 0,
                "{lang:?}: real show_detail must restore toolbar"
            );

            // Finish the 250ms badge delay -> badge tooltip MUST still appear!
            mock_elapsed_time(Duration::from_millis(200));
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                want_tip,
                "{lang:?}: pending keyboard badge tooltip must survive real open_row -> show_detail toolbar clear/restore"
            );

            // 3. Another toolbar clear + restore while badge tooltip is ALREADY SHOWN must preserve it.
            ui.set_tools(crate::workspace::model(vec![]));
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                want_tip,
                "{lang:?}: shown keyboard badge tooltip must survive toolbar clear"
            );
            ws.borrow_mut().show_detail(1, msg1_json, &ui).unwrap();
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                want_tip,
                "{lang:?}: shown keyboard badge tooltip must survive toolbar restore"
            );

            // 4. Toolbar-owned tips (badge-kind == 0) MUST still be cancelled (both pending & shown)
            //    when `tools` changes.
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            update_timers_and_animations();
            assert_eq!(ui.global::<Tips>().get_badge_kind(), 0);
            // While toolbar tip is pending (<500ms), change `tools` -> timer must be cancelled.
            mock_elapsed_time(Duration::from_millis(150));
            update_timers_and_animations();
            ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
            mock_elapsed_time(Duration::from_millis(600));
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: changing tools must cancel pending toolbar-owned tip"
            );
            // Tab to another toolbar button, let its tip show, then clear tools -> must dismiss immediately.
            let mut showed_toolbar_tip = false;
            for _ in 0..20 {
                press(Key::Tab);
                mock_elapsed_time(Duration::from_millis(1));
                mock_elapsed_time(Duration::from_millis(600));
                update_timers_and_animations();
                if !ui.global::<Tips>().get_message().is_empty()
                    && ui.global::<Tips>().get_badge_kind() == 0
                {
                    showed_toolbar_tip = true;
                    break;
                }
            }
            assert!(showed_toolbar_tip, "{lang:?}: Tab must show a toolbar/control tip");
            ui.set_tools(crate::workspace::model(vec![]));
            update_timers_and_animations();
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: changing tools must dismiss shown toolbar-owned tip"
            );

            ui.hide().unwrap();
        }
    }

    #[test]
    fn tdd_r17_2_wheel_scrolling_list_and_reader_dismisses_badge_tooltips() {
        use crate::{Desktop, Row, Tips};
        use i_slint_backend_testing::{mock_elapsed_time, ElementHandle};
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle, LogicalPosition, ModelRc,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();
        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);

        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
        ui.set_show_sender_logos(true);

        let rows: Vec<Row> = (0..20usize)
            .map(|i| Row {
                title: format!("Message {i}").into(),
                subtitle: format!("Sender {i}").into(),
                meta: "10:00".into(),
                unread: false,
                preview: "Preview".into(),
                count: 1,
                child: false,
                expanded: false,
                chips: crate::workspace::model(vec![]),
                initials: "SE".into(),
                avatar_hue: (i % 6) as i32,
                logo: img.clone(),
                has_logo: true,
                verified: true,
                verified_org: format!("Org {i}").into(),
                ..Default::default()
            })
            .collect();
        ui.set_rows(ModelRc::from(std::rc::Rc::new(slint::VecModel::from(rows))));
        ui.set_picked(0);
        ui.set_thread_focus(0);
        ui.set_subject("Long message".into());
        ui.set_sender("Reader Corp".into());
        ui.set_info("r@reader.example".into());
        ui.set_sender_initials("RC".into());
        ui.set_sender_logo(img.clone());
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ui.set_sender_verified_org("Reader Corp".into());
        let long_body = (0..80)
            .map(|i| format!("Paragraph line {i}: verifying real ScrollView wheel scroll dismissal."))
            .collect::<Vec<_>>()
            .join("\n");
        ui.set_body(long_body.into());

        let weak = ui.as_weak();
        ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
            let ui = weak.unwrap();
            let (mode, form, search) = (ui.get_mode(), ui.get_form(), ui.get_search());
            let ctx = crate::shortcuts::Context {
                mode: &mode,
                form: &form,
                typing,
                searching: !search.is_empty(),
                help: ui.get_help_open(),
                selecting: false,
                mac: false,
            };
            let Some(cmd) = crate::shortcuts::command(
                crate::shortcuts::Press {
                    text: &text,
                    ctrl,
                    shift,
                    alt,
                },
                &ctx,
            ) else {
                return "".into();
            };
            match cmd {
                "Next item" => ui.set_picked((ui.get_picked() + 1).min(19)),
                "Previous item" => ui.set_picked((ui.get_picked() - 1).max(0)),
                _ => {}
            }
            cmd.into()
        });

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let press = |key: Key| {
            let text: slint::SharedString = key.into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };

        let list_scroll = ElementHandle::find_by_element_id(&ui, "Desktop::list-scroll")
            .next()
            .expect("listscroll must exist");
        let list_pos = list_scroll.absolute_position();
        let list_sz = list_scroll.size();
        let list_center = LogicalPosition::new(
            list_pos.x + list_sz.width / 2.0,
            list_pos.y + list_sz.height / 2.0,
        );

        // 1. List wheel scroll dismisses a SHOWN list badge tooltip immediately.
        press(Key::DownArrow);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(ui.global::<Tips>().get_message().as_str(), "Verified brand: Org 1");

        let row2_label = "Sender 2, verified brand Org 2, Message 2";
        let row2_y_before = ElementHandle::find_by_accessible_label(&ui, row2_label)
            .next()
            .expect("row 2 button must exist")
            .absolute_position()
            .y;
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: list_center,
            delta_x: 0.0,
            delta_y: -120.0,
        });
        update_timers_and_animations();
        let row2_y_after = ElementHandle::find_by_accessible_label(&ui, row2_label)
            .next()
            .expect("row 2 button must remain visible after -120px scroll")
            .absolute_position()
            .y;
        assert!(
            row2_y_after < row2_y_before - 10.0,
            "real list ScrollView must actually scroll (before={row2_y_before}, after={row2_y_after})"
        );
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "wheel-scrolling list must dismiss shown list badge tooltip"
        );

        // 2. List wheel scroll cancels a PENDING list badge tooltip, and next arrow re-shows it.
        press(Key::DownArrow);
        mock_elapsed_time(Duration::from_millis(100));
        update_timers_and_animations();
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: list_center,
            delta_x: 0.0,
            delta_y: -120.0,
        });
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "wheel-scrolling list must cancel pending list badge tooltip"
        );
        press(Key::UpArrow);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified brand: Org 1",
            "next arrow key after list scroll must allow list badge tooltip to reappear"
        );

        // 3. Reader wheel scroll dismisses a SHOWN reader badge tooltip AND cancels a PENDING one.
        let mut reached_reader = false;
        for _ in 0..80 {
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            if ui.global::<Tips>().get_message().as_str() == "Verified brand: Reader Corp" {
                reached_reader = true;
                break;
            }
        }
        assert!(reached_reader, "Tab must reach reader header badge tooltip");

        let reader_scroll = ElementHandle::find_by_element_id(&ui, "Desktop::readerscroll")
            .next()
            .expect("readerscroll must exist");
        let rpos = reader_scroll.absolute_position();
        let rsz = reader_scroll.size();
        let reader_center = LogicalPosition::new(rpos.x + rsz.width / 2.0, rpos.y + rsz.height / 2.0);
        let hdr_y_before = ElementHandle::find_by_accessible_label(&ui, "Reader Corp, verified brand Reader Corp")
            .next()
            .expect("reader sender label must exist")
            .absolute_position()
            .y;
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: reader_center,
            delta_x: 0.0,
            delta_y: -40.0,
        });
        update_timers_and_animations();
        let hdr_y_after = ElementHandle::find_by_accessible_label(&ui, "Reader Corp, verified brand Reader Corp")
            .next()
            .expect("reader sender label must remain visible after -40px scroll")
            .absolute_position()
            .y;
        assert!(
            hdr_y_after < hdr_y_before - 10.0,
            "real reader ScrollView must actually scroll (before={hdr_y_before}, after={hdr_y_after})"
        );
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "wheel-scrolling reader must dismiss shown reader badge tooltip"
        );

        // Scroll back to top, re-focus reader header to start a PENDING tip (<250ms),
        // then wheel-scroll reader -> pending tip must be cancelled.
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: reader_center,
            delta_x: 0.0,
            delta_y: 200.0,
        });
        update_timers_and_animations();
        let mut pending_reader = false;
        for _ in 0..80 {
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            update_timers_and_animations();
            if ui.global::<Tips>().get_badge_kind() == 2
                && ui.global::<Tips>().get_message().is_empty()
            {
                pending_reader = true;
                break;
            }
        }
        assert!(pending_reader, "Tab must schedule a pending reader badge tooltip");
        mock_elapsed_time(Duration::from_millis(100));
        update_timers_and_animations();
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: reader_center,
            delta_x: 0.0,
            delta_y: -120.0,
        });
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "wheel-scrolling reader must cancel pending reader badge tooltip"
        );

        ui.hide().unwrap();
    }

    #[test]
    fn tdd_r17_3_rtl_arabic_reveal_keeps_picked_row_in_viewport_on_end_and_pagedown() {
        use crate::{Desktop, Tips};
        use i_slint_backend_testing::ElementHandle;
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle, Model,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_rtl(true);
        ui.global::<crate::Dir>().set_rtl(true);
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_show_sender_logos(true);

        // Shared single source of truth heights in Arabic RTL.
        assert_eq!(ui.get_row_height_mail(), 96.0);
        assert_eq!(ui.get_row_height_child(), 70.0);
        assert_eq!(ui.get_row_height_chips(), 26.0);
        assert_eq!(ui.get_row_height_other(), 68.0);

        let acct_id = "acct-r17-3";
        let mk_acct = || crate::store::Account {
            id: acct_id.into(),
            email: "ar@example.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let ws = std::rc::Rc::new(std::cell::RefCell::new(
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
                .unwrap(),
        ));

        // 24 Arabic rows mixing parents, expanded thread children, and category strips.
        let entries: Vec<crate::store::Entry> = (0..24usize)
            .map(|i| crate::store::Entry {
                id: format!("m-ar-{i}"),
                title: format!("رسالة رقم {i}"),
                subtitle: format!("مرسل {i}"),
                address: format!("s{i}@example.com"),
                folder: "INBOX".into(),
                conversation: format!("conv-{}", i / 3),
                count: if i % 3 == 0 { 3 } else { 1 },
                child: i % 3 != 0,
                categories: if i % 2 == 0 {
                    vec!["عمل".into(), "عاجل".into()]
                } else {
                    vec![]
                },
                ..Default::default()
            })
            .collect();
        let categories = vec![
            crate::categories::Category {
                id: "cat-1".into(),
                name: "عمل".into(),
                color: "preset7".into(),
            },
            crate::categories::Category {
                id: "cat-2".into(),
                name: "عاجل".into(),
                color: "preset0".into(),
            },
        ];
        ws.borrow_mut()
            .present(entries, vec![mk_acct()], categories, (0, 0), &ui)
            .unwrap();

        let weak = ui.as_weak();
        let ws_cb = ws.clone();
        ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
            let ui = weak.unwrap();
            let (mode, form, search) = (ui.get_mode(), ui.get_form(), ui.get_search());
            let ctx = crate::shortcuts::Context {
                mode: &mode,
                form: &form,
                typing,
                searching: !search.is_empty(),
                help: ui.get_help_open(),
                selecting: false,
                mac: false,
            };
            let Some(cmd) = crate::shortcuts::command(
                crate::shortcuts::Press {
                    text: &text,
                    ctrl,
                    shift,
                    alt,
                },
                &ctx,
            ) else {
                return "".into();
            };
            let _ = ws_cb.borrow_mut().shortcut(cmd, &ui);
            cmd.into()
        });

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let press = |key: Key| {
            let text: slint::SharedString = key.into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            update_timers_and_animations();
        };
        let assert_picked_in_viewport = |step: &str| {
            let picked = ui.get_picked();
            assert!(picked >= 0, "{step}: picked must be >= 0");
            let idx = picked as usize;
            let expected_h = (if idx % 3 != 0 {
                ui.get_row_height_child()
            } else {
                ui.get_row_height_mail()
            }) + if idx % 2 == 0 {
                ui.get_row_height_chips()
            } else {
                0.0
            };
            let scroll = ElementHandle::find_by_element_id(&ui, "Desktop::list-scroll")
                .next()
                .expect("listscroll must exist");
            let vp_top = scroll.absolute_position().y;
            let vp_bottom = vp_top + scroll.size().height;
            let r = ui.get_rows().row_data(idx).expect("picked row data");
            let label = if r.count > 1 {
                format!("{} {}، عدد الرسائل {}", r.subtitle, r.title, r.count)
            } else {
                format!("{} {}", r.subtitle, r.title)
            };
            let row = ElementHandle::find_by_accessible_label(&ui, &label)
                .next()
                .expect("picked Arabic row must be visible inside viewport");
            let row_top = row.absolute_position().y;
            let row_h = row.size().height;
            let row_bottom = row_top + row_h;
            assert!(
                (row_h - expected_h).abs() < 1.0,
                "{step}: Arabic row {idx} rendered height {row_h} must match shared height {expected_h}"
            );
            assert!(
                row_top >= vp_top - 1.5 && row_bottom <= vp_bottom + 1.5,
                "{step}: picked Arabic row {idx} [{row_top}..{row_bottom}] must stay inside viewport [{vp_top}..{vp_bottom}]"
            );
            if step == "End" {
                assert!(
                    (row_bottom - vp_bottom).abs() <= 2.0,
                    "End: last Arabic row {idx} bottom ({row_bottom}) must align with viewport bottom ({vp_bottom})"
                );
            }
        };

        press(Key::PageDown);
        assert_picked_in_viewport("PageDown #1");
        press(Key::PageDown);
        assert_picked_in_viewport("PageDown #2");
        press(Key::End);
        assert_eq!(ui.get_picked(), 23);
        assert_picked_in_viewport("End");
        press(Key::Home);
        assert_eq!(ui.get_picked(), 0);
        assert_picked_in_viewport("Home");

        ui.hide().unwrap();
    }

    #[test]
    fn tdd_r17_4_mouse_clicks_outside_rows_clear_kb_nav_across_folder_account_reader() {
        use crate::{Desktop, Nav, Row, Tips};
        use i_slint_backend_testing::{mock_elapsed_time, ElementHandle};
        use slint::{
            platform::{update_timers_and_animations, Key, PointerEventButton, WindowEvent},
            ComponentHandle, LogicalPosition, ModelRc,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();
        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);

        let mk_row = |title: &str, org: &str, img: &slint::Image| Row {
            title: title.into(),
            subtitle: org.into(),
            meta: "10:00".into(),
            unread: false,
            preview: "Preview".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "OR".into(),
            avatar_hue: 0,
            logo: img.clone(),
            has_logo: true,
            verified: true,
            verified_org: org.into(),
            ..Default::default()
        };

        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_account_name("one@example.com".into());
        ui.set_account_names(crate::workspace::model(vec![
            "one@example.com".into(),
            "two@example.com".into(),
        ]));
        ui.set_folders(crate::workspace::model(vec![
            Nav { id: "INBOX".into(), name: "Inbox".into(), icon_index: 0, unread: 0 },
            Nav { id: "Projects".into(), name: "Projects".into(), icon_index: 4, unread: 0 },
        ]));
        ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
        ui.set_show_sender_logos(true);
        ui.set_rows(ModelRc::from(std::rc::Rc::new(slint::VecModel::from(vec![
            mk_row("Inbox 0", "Inbox Corp", &img),
            mk_row("Inbox 1", "Inbox Two", &img),
        ]))));
        ui.set_picked(0);
        ui.set_thread_focus(-1);
        ui.set_subject("Standalone".into());
        ui.set_sender("Inbox Corp".into());
        ui.set_info("a@inbox.example".into());
        ui.set_body("Standalone body".into());

        let img_f = img.clone();
        let weak_f = ui.as_weak();
        ui.on_select_folder(move |i| {
            let ui = weak_f.unwrap();
            if i == 1 {
                ui.set_heading("Projects".into());
                ui.set_rows(ModelRc::from(std::rc::Rc::new(slint::VecModel::from(vec![
                    mk_row("Proj 0", "Projects Corp", &img_f),
                ]))));
                ui.set_picked(0);
            }
        });
        let img_a = img.clone();
        let weak_a = ui.as_weak();
        ui.on_select_account(move |i| {
            let ui = weak_a.unwrap();
            if i == 1 {
                ui.set_account_name("two@example.com".into());
                ui.set_rows(ModelRc::from(std::rc::Rc::new(slint::VecModel::from(vec![
                    mk_row("Acct2 0", "Account Two Corp", &img_a),
                ]))));
                ui.set_picked(0);
            }
        });

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let press = |key: Key| {
            let text: slint::SharedString = key.into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };
        let click_at = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            ui.window().dispatch_event(WindowEvent::PointerMoved { position });
            ui.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            ui.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        };

        // 1. Arrow in Inbox -> tooltip appears -> click "Projects" folder -> NO tooltip on Projects row 0.
        press(Key::DownArrow);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(ui.global::<Tips>().get_message().as_str(), "Verified brand: Inbox Corp");

        let proj_el = ElementHandle::find_by_accessible_label(&ui, "Projects")
            .next()
            .expect("Projects folder button must exist");
        let apos = proj_el.absolute_position();
        let asz = proj_el.size();
        click_at(apos.x + asz.width / 2.0, apos.y + asz.height / 2.0);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(350));
        update_timers_and_animations();
        assert_eq!(ui.get_heading().as_str(), "Projects");
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "clicking folder must clear kb-nav so new folder's selected row does not pop a tooltip"
        );

        // 2. Re-enter kb-nav via arrow -> click reader pane (standalone message) -> clears tooltip immediately.
        press(Key::DownArrow);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(ui.global::<Tips>().get_message().as_str(), "Verified brand: Projects Corp");

        let reader_scroll = ElementHandle::find_by_element_id(&ui, "Desktop::readerscroll")
            .next()
            .expect("readerscroll must exist");
        let rpos = reader_scroll.absolute_position();
        let rsz = reader_scroll.size();
        click_at(rpos.x + rsz.width / 2.0, rpos.y + rsz.height / 2.0);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(350));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "clicking standalone reader pane must clear kb-nav and dismiss list badge tooltip"
        );

        // 3. Re-enter kb-nav via arrow -> invoke row accessible-action-default -> clears kb-nav & tooltip.
        press(Key::DownArrow);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(ui.global::<Tips>().get_message().as_str(), "Verified brand: Projects Corp");

        let proj_row = ElementHandle::find_by_accessible_label(
            &ui,
            "Projects Corp, verified brand Projects Corp, Proj 0",
        )
        .next()
        .expect("Projects row accessible button must exist");
        proj_row.invoke_accessible_default_action();
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(350));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "row accessible-action-default must clear kb-nav and dismiss list badge tooltip"
        );

        // 4. Re-enter kb-nav via arrow -> click second account -> NO tooltip on new account's selected row.
        press(Key::DownArrow);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(ui.global::<Tips>().get_message().as_str(), "Verified brand: Projects Corp");

        let acct_el = ElementHandle::find_by_accessible_label(&ui, "Switch to two@example.com")
            .next()
            .expect("second account button must exist");
        let cpos = acct_el.absolute_position();
        let csz = acct_el.size();
        click_at(cpos.x + csz.width / 2.0, cpos.y + csz.height / 2.0);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(350));
        update_timers_and_animations();
        assert_eq!(ui.get_account_name().as_str(), "two@example.com");
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "clicking account must clear kb-nav so new account's selected row does not pop a tooltip"
        );

        ui.hide().unwrap();
    }

    #[test]
    fn tdd_r17_5_reader_header_button_only_in_thread_not_standalone_en_and_ar() {
        use crate::{Desktop, Tips};
        use i_slint_backend_testing::{mock_elapsed_time, AccessibleRole, ElementHandle};
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();

        let cases = [
            (
                crate::i18n::Lang::En,
                false,
                "Acme",
                "Acme Corp",
                "Collapse message from Acme, verified brand Acme Corp",
                "Expand message from Acme, verified brand Acme Corp",
                "Acme, verified brand Acme Corp",
                "Verified brand: Acme Corp",
            ),
            (
                crate::i18n::Lang::Ar,
                true,
                "شركة أكمي",
                "شركة أكمي الدولية",
                "طيّ الرسالة من شركة أكمي، علامة تجارية موثّقة باسم شركة أكمي الدولية",
                "توسيع الرسالة من شركة أكمي، علامة تجارية موثّقة باسم شركة أكمي الدولية",
                "شركة أكمي، علامة تجارية موثّقة باسم شركة أكمي الدولية",
                "علامة تجارية موثّقة: شركة أكمي الدولية",
            ),
        ];

        for (lang, rtl, sender, org, collapse_lbl, expand_lbl, sender_lbl, want_tip) in cases {
            let _guard = crate::i18n::test_support::ScopedLang::new(lang);
            let ui = Desktop::new().unwrap();
            crate::i18n::apply_ui_lang(&ui);
            ui.global::<Tips>().invoke_dismiss();
            ui.set_rtl(rtl);
            ui.global::<crate::Dir>().set_rtl(rtl);
            ui.set_profile_loaded(true);
            ui.set_show_folders(true);
            ui.set_has_account(true);
            ui.set_mode("Mail".into());
            ui.set_heading("Inbox".into());
            ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
            ui.set_show_sender_logos(true);
            let rows = vec![
                crate::Row {
                    title: "Thread 0".into(),
                    subtitle: sender.into(),
                    meta: "10:00".into(),
                    unread: false,
                    preview: "Preview".into(),
                    count: 2,
                    child: false,
                    expanded: false,
                    chips: crate::workspace::model(vec![]),
                    initials: "AC".into(),
                    avatar_hue: 0,
                    logo: img.clone(),
                    has_logo: true,
                    verified: true,
                    verified_org: org.into(),
                    ..Default::default()
                },
                crate::Row {
                    title: "Standalone 1".into(),
                    subtitle: "Plain 1".into(),
                    meta: "09:00".into(),
                    unread: false,
                    preview: "Preview".into(),
                    count: 1,
                    child: false,
                    expanded: false,
                    chips: crate::workspace::model(vec![]),
                    initials: "P1".into(),
                    avatar_hue: 1,
                    logo: slint::Image::default(),
                    has_logo: false,
                    verified: false,
                    verified_org: "".into(),
                    ..Default::default()
                },
                crate::Row {
                    title: "Standalone 2".into(),
                    subtitle: "Plain 2".into(),
                    meta: "08:00".into(),
                    unread: false,
                    preview: "Preview".into(),
                    count: 1,
                    child: false,
                    expanded: false,
                    chips: crate::workspace::model(vec![]),
                    initials: "P2".into(),
                    avatar_hue: 2,
                    logo: slint::Image::default(),
                    has_logo: false,
                    verified: false,
                    verified_org: "".into(),
                    ..Default::default()
                },
            ];
            ui.set_rows(slint::ModelRc::from(std::rc::Rc::new(slint::VecModel::from(rows))));
            ui.set_picked(0);
            ui.set_thread_focus(-1);
            ui.set_focus_open(true);
            ui.set_subject("Standalone".into());
            ui.set_sender(sender.into());
            ui.set_info("a@acme.example".into());
            ui.set_sender_initials("AC".into());
            ui.set_sender_logo(img.clone());
            ui.set_sender_has_logo(true);
            ui.set_sender_verified(true);
            ui.set_sender_verified_org(org.into());

            let picks = std::rc::Rc::new(std::cell::Cell::new(0usize));
            let picks_cb = picks.clone();
            ui.on_thread_pick(move |_| picks_cb.set(picks_cb.get() + 1));

            let weak_s = ui.as_weak();
            ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
                let ui = weak_s.unwrap();
                let (mode, form, search) = (ui.get_mode(), ui.get_form(), ui.get_search());
                let ctx = crate::shortcuts::Context {
                    mode: &mode,
                    form: &form,
                    typing,
                    searching: !search.is_empty(),
                    help: ui.get_help_open(),
                    selecting: false,
                    mac: false,
                };
                let Some(cmd) = crate::shortcuts::command(
                    crate::shortcuts::Press {
                        text: &text,
                        ctrl,
                        shift,
                        alt,
                    },
                    &ctx,
                ) else {
                    return "".into();
                };
                if cmd == "Next item" {
                    let next = (ui.get_picked() + 1).min(2);
                    ui.set_picked(next);
                    if next >= 1 {
                        ui.set_thread_focus(-1);
                    }
                }
                cmd.into()
            });

            ui.show().unwrap();
            ui.window().set_size(slint::LogicalSize::new(1180., 740.));
            update_timers_and_animations();

            let press = |key: Key| {
                let text: slint::SharedString = key.into();
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            };

            // 1. Standalone message (`thread_focus == -1`): NO inert button, NO Tab stop,
            //    inner sender Label stays accessible Text.
            assert_eq!(
                ElementHandle::find_by_accessible_label(&ui, collapse_lbl).count(),
                0,
                "{lang:?}: standalone message must not expose a collapse button"
            );
            assert_eq!(
                ElementHandle::find_by_accessible_label(&ui, expand_lbl).count(),
                0,
                "{lang:?}: standalone message must not expose an expand button"
            );
            let sender_els: Vec<_> =
                ElementHandle::find_by_accessible_label(&ui, sender_lbl).collect();
            assert_eq!(sender_els.len(), 1);
            assert_eq!(sender_els[0].accessible_role(), Some(AccessibleRole::Text));

            for _ in 0..60 {
                press(Key::Tab);
                mock_elapsed_time(Duration::from_millis(1));
                mock_elapsed_time(Duration::from_millis(300));
                update_timers_and_animations();
                assert_ne!(
                    ui.global::<Tips>().get_message().as_str(),
                    want_tip,
                    "{lang:?}: standalone reader header must not be a Tab stop"
                );
            }

            // 2. Conversation message (`thread_focus >= 0`): button role, expandable + expanded state,
            //    Collapse/Expand labels track `focus_open`, expand action triggers `thread_pick`, and Tab reaches it.
            ui.set_thread_focus(1);
            ui.set_focus_open(true);
            update_timers_and_animations();

            let btn_open: Vec<_> =
                ElementHandle::find_by_accessible_label(&ui, collapse_lbl).collect();
            assert_eq!(
                btn_open.len(),
                1,
                "{lang:?}: expanded thread header must announce {collapse_lbl:?}"
            );
            assert_eq!(btn_open[0].accessible_role(), Some(AccessibleRole::Button));
            assert_eq!(btn_open[0].accessible_expandable(), Some(true));
            assert_eq!(btn_open[0].accessible_expanded(), Some(true));
            btn_open[0].invoke_accessible_expand_action();
            update_timers_and_animations();
            assert_eq!(
                picks.get(),
                1,
                "{lang:?}: accessible expand action on thread header must invoke thread_pick"
            );

            ui.set_focus_open(false);
            update_timers_and_animations();
            let btn_closed: Vec<_> =
                ElementHandle::find_by_accessible_label(&ui, expand_lbl).collect();
            assert_eq!(
                btn_closed.len(),
                1,
                "{lang:?}: collapsed thread header must announce {expand_lbl:?}"
            );
            assert_eq!(btn_closed[0].accessible_role(), Some(AccessibleRole::Button));
            assert_eq!(btn_closed[0].accessible_expandable(), Some(true));
            assert_eq!(btn_closed[0].accessible_expanded(), Some(false));

            let mut reached = false;
            for _ in 0..80 {
                press(Key::Tab);
                mock_elapsed_time(Duration::from_millis(1));
                mock_elapsed_time(Duration::from_millis(300));
                update_timers_and_animations();
                if ui.global::<Tips>().get_message().as_str() == want_tip {
                    reached = true;
                    break;
                }
            }
            assert!(reached, "{lang:?}: Tab must reach conversation reader header button");

            // 3. Round 18 P2 (Opus): pressing Down while conversation header has focus
            //    moves onto a standalone row (`thread_focus` -> -1, destroying `reader-hdr-keys`);
            //    focus MUST return to `shortcuts` so subsequent Down still advances `picked`
            //    and no orphan reader tip lingers.
            press(Key::DownArrow);
            update_timers_and_animations();
            assert_eq!(ui.get_picked(), 1, "{lang:?}: first Down from conversation header must advance to row 1");
            assert_eq!(ui.get_thread_focus(), -1);
            assert_eq!(
                ui.global::<Tips>().get_message().as_str(),
                "",
                "{lang:?}: destroying focused conversation header must dismiss reader tip"
            );
            press(Key::DownArrow);
            update_timers_and_animations();
            assert_eq!(
                ui.get_picked(),
                2,
                "{lang:?}: second Down after focused conversation header disappeared must still advance picked"
            );

            ui.hide().unwrap();
        }
    }

    // -----------------------------------------------------------------------
    // Round 18 regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r18_2_focusing_offscreen_reader_header_shows_tooltip_after_autoscroll() {
        use crate::{Desktop, Tips};
        use i_slint_backend_testing::{mock_elapsed_time, ElementHandle};
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle, LogicalPosition,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();
        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);

        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
        ui.set_show_sender_logos(true);
        ui.set_thread_focus(0);
        ui.set_focus_open(true);
        ui.set_subject("Long verified conversation".into());
        ui.set_sender("Offscreen Corp".into());
        ui.set_info("o@offscreen.example".into());
        ui.set_sender_initials("OC".into());
        ui.set_sender_logo(img);
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ui.set_sender_verified_org("Offscreen Corp".into());
        let long_body = (0..90)
            .map(|i| format!("Long conversation body line {i}: scroll header completely offscreen."))
            .collect::<Vec<_>>()
            .join("\n");
        ui.set_body(long_body.into());

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let press = |key: Key| {
            let text: slint::SharedString = key.into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };

        let sender_lbl = "Offscreen Corp, verified brand Offscreen Corp";
        assert!(
            ElementHandle::find_by_accessible_label(&ui, sender_lbl)
                .next()
                .is_some(),
            "reader sender label must start visible"
        );

        // Scroll reader down far enough that the verified sender header is completely offscreen.
        let reader_scroll = ElementHandle::find_by_element_id(&ui, "Desktop::readerscroll")
            .next()
            .expect("readerscroll must exist");
        let rpos = reader_scroll.absolute_position();
        let rsz = reader_scroll.size();
        let reader_center = LogicalPosition::new(rpos.x + rsz.width / 2.0, rpos.y + rsz.height / 2.0);
        for _ in 0..8 {
            ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position: reader_center,
                delta_x: 0.0,
                delta_y: -120.0,
            });
        }
        update_timers_and_animations();
        assert!(
            ElementHandle::find_by_accessible_label(&ui, sender_lbl)
                .next()
                .is_none(),
            "verified reader sender header must be scrolled offscreen before Tab"
        );

        // Tab until focus reaches `reader-hdr-keys` (which starts Slint's smooth scroll-into-view;
        // once the header enters the viewport, `in-view` becomes true and schedules badge kind 2).
        let mut focused_hdr = false;
        for _ in 0..80 {
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            update_timers_and_animations();
            mock_elapsed_time(Duration::from_millis(120));
            update_timers_and_animations();
            if ui.global::<Tips>().get_badge_kind() == 2 {
                focused_hdr = true;
                break;
            }
        }
        assert!(focused_hdr, "Tab must reach offscreen reader-hdr-keys");

        // Advance frame-by-frame past Slint's smooth scroll animation (~350ms) + 250ms badge delay.
        for _ in 0..14 {
            mock_elapsed_time(Duration::from_millis(50));
            update_timers_and_animations();
        }
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();

        assert!(
            ElementHandle::find_by_accessible_label(&ui, sender_lbl)
                .next()
                .is_some(),
            "focus-driven auto-scroll must bring verified reader header back into view"
        );
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified brand: Offscreen Corp",
            "reader verified badge tooltip must appear after focus-driven auto-scroll finishes"
        );

        // 1. Wheel over Fluent scrollbar (`rpos.x + rsz.width - 7`) must dismiss and stay dismissed
        //    even after >= 350ms (Fluent scrollbar wheel moves content-y without emitting `scrolled`).
        let scrollbar_pt = LogicalPosition::new(rpos.x + rsz.width - 7.0, rpos.y + rsz.height / 2.0);
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: scrollbar_pt,
            delta_x: 0.0,
            delta_y: -120.0,
        });
        update_timers_and_animations();
        mock_elapsed_time(Duration::from_millis(400));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "wheel over scrollbar must dismiss reader badge tooltip and NOT re-show after 400ms"
        );

        // 2. Scroll the still-focused header completely offscreen via scrollbar wheel:
        //    offscreen focused header MUST NOT show a clamped tooltip.
        for _ in 0..8 {
            ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position: scrollbar_pt,
                delta_x: 0.0,
                delta_y: -120.0,
            });
        }
        update_timers_and_animations();
        mock_elapsed_time(Duration::from_millis(400));
        update_timers_and_animations();
        assert!(
            ElementHandle::find_by_accessible_label(&ui, sender_lbl)
                .next()
                .is_none(),
            "focused reader header must be offscreen after scrolling down"
        );
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "offscreen focused reader header must never show a clamped tooltip"
        );

        // 3. Scroll back to top, re-focus reader header to show tooltip, then wheel over content ->
        //    dismisses immediately and stays dismissed after >= 350ms.
        for _ in 0..10 {
            ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position: reader_center,
                delta_x: 0.0,
                delta_y: 120.0,
            });
        }
        update_timers_and_animations();
        let mut re_shown = false;
        for _ in 0..80 {
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            if ui.global::<Tips>().get_message().as_str() == "Verified brand: Offscreen Corp" {
                re_shown = true;
                break;
            }
        }
        assert!(re_shown, "Tab must re-show reader badge tooltip once back at top");
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: reader_center,
            delta_x: 0.0,
            delta_y: -40.0,
        });
        update_timers_and_animations();
        mock_elapsed_time(Duration::from_millis(400));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "subsequent user wheel scroll over content must dismiss reader badge tooltip and keep it dismissed"
        );

        ui.hide().unwrap();
    }

    #[test]
    fn tdd_r18_3_switching_verified_conversations_reanchors_or_dismisses_reader_tip() {
        use crate::{Desktop, ThreadItem, Tips};
        use i_slint_backend_testing::mock_elapsed_time;
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();
        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);

        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
        ui.set_show_sender_logos(true);

        // Conversation A: 2 folded messages above focused message -> lower header y.
        ui.set_thread_before(crate::workspace::model(vec![
            ThreadItem {
                sender: "Prev 1".into(),
                info: "09:00".into(),
                preview: "Earlier message 1".into(),
                text: "Earlier 1".into(),
                open: false,
                unread: false,
                ..Default::default()
            },
            ThreadItem {
                sender: "Prev 2".into(),
                info: "09:30".into(),
                preview: "Earlier message 2".into(),
                text: "Earlier 2".into(),
                open: false,
                unread: false,
                ..Default::default()
            },
        ]));
        ui.set_thread_focus(2);
        ui.set_focus_open(true);
        ui.set_subject("Conversation A".into());
        ui.set_sender("Alpha".into());
        ui.set_info("a@alpha.example".into());
        ui.set_sender_initials("AL".into());
        ui.set_sender_logo(img.clone());
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ui.set_sender_verified_org("Alpha Corp".into());

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let press = |key: Key| {
            let text: slint::SharedString = key.into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };

        let mut reached = false;
        for _ in 0..80 {
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            if ui.global::<Tips>().get_message().as_str() == "Verified brand: Alpha Corp" {
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab must reveal Conversation A reader tooltip");
        let tip_top_a = ui.global::<Tips>().get_top();

        // Switch directly to Conversation B (0 messages above -> much higher header y).
        ui.set_thread_before(crate::workspace::model(vec![]));
        ui.set_thread_focus(0);
        ui.set_subject("Conversation B".into());
        ui.set_sender("Beta".into());
        ui.set_sender_verified_org("Beta Corp".into());
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "switching verified conversations must immediately dismiss old reader tooltip at old coordinates"
        );

        // After 300ms while still focused on reader-hdr-keys, tooltip re-appears at Conversation B's NEW y.
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified brand: Beta Corp"
        );
        let tip_top_b = ui.global::<Tips>().get_top();
        assert!(
            tip_top_b < tip_top_a - 40.0,
            "re-anchored Conversation B tooltip (top={tip_top_b}) must move up from Conversation A (top={tip_top_a})"
        );

        // Toolbar refresh during message switch must also dismiss reader badge kind 2 (only list badge 1 survives).
        ui.set_tools(crate::workspace::model(vec![]));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "toolbar refresh on message change must dismiss reader badge kind 2"
        );

        ui.hide().unwrap();
    }

    #[test]
    fn tdd_r18_5_keyboard_reveal_preserves_offscreen_verified_row_tooltip() {
        use crate::{Desktop, Tips};
        use i_slint_backend_testing::mock_elapsed_time;
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "acct-r18-5";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct,
                    "email": "ar@gmail.com",
                    "provider": "imap",
                    "folders": [{ "id": "INBOX", "name": "Inbox", "role": "inbox" }]
                }),
            )
            .unwrap();
        for (id, name, addr) in [
            ("m-rev-8", "مرسل 8", "p8@page.example"),
            ("m-rev-23", "مرسل 23", "end@end.example"),
        ] {
            store
                .ingest(
                    acct,
                    id,
                    serde_json::json!({
                        "id": id,
                        "remote": format!("rem-{id}"),
                        "folder": "INBOX",
                        "subject": id,
                        "from": { "emailAddress": { "name": name, "address": addr } },
                        "receivedDateTime": "2026-12-10T10:00:00Z"
                    }),
                    &[],
                )
                .unwrap();
        }

        let worker = Arc::new(Worker::with_backends(
            store.clone(),
            Arc::new(MockDns::new()),
            Arc::new(MockHttpsServer::start(HashMap::new())),
            Arc::new(|_, _| {}),
        ));
        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let exp = now_unix_secs() + 3600;
        {
            let mut mc = worker.message_cache.lock().unwrap();
            for (id, addr, org) in [
                ("m-rev-8", "p8@page.example", "شركة الصفحة"),
                ("m-rev-23", "end@end.example", "شركة النهاية"),
            ] {
                mc.insert(
                    (acct.into(), id.into()),
                    CachedUiLogo {
                        png_digest: png_digest(&png),
                        rgba_png: Some(png.clone()),
                        verified: true,
                        verified_org: org.into(),
                        sender_address: addr.into(),
                        folder_junk: false,
                        expires_at: exp,
                        invalidation_gen: worker.invalidation_generation(),
                        policy_epoch: store.bimi_policy_epoch(),
                        message_stamp: store.bimi_effective_stamp(acct, id, addr),
                    },
                );
            }
        }

        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_rtl(true);
        ui.global::<crate::Dir>().set_rtl(true);
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_show_sender_logos(true);

        let mk_acct = || crate::store::Account {
            id: acct.into(),
            email: "ar@gmail.com".into(),
            provider: "imap".into(),
            receiving_provider: ReceivingProvider::Gmail,
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let ws = std::rc::Rc::new(std::cell::RefCell::new(
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![mk_acct()])
                .unwrap(),
        ));
        ws.borrow_mut().set_bimi(worker.clone());

        let entries: Vec<crate::store::Entry> = (0..24usize)
            .map(|i| {
                let addr = match i {
                    8 => "p8@page.example".to_owned(),
                    23 => "end@end.example".to_owned(),
                    _ => format!("s{i}@plain.example"),
                };
                crate::store::Entry {
                    id: format!("m-rev-{i}"),
                    title: format!("رسالة {i}"),
                    subtitle: format!("مرسل {i}"),
                    address: addr,
                    folder: "INBOX".into(),
                    conversation: format!("conv-{}", i / 3),
                    count: if i % 3 == 0 { 3 } else { 1 },
                    child: i % 3 != 0,
                    categories: if i % 2 == 0 { vec!["عمل".into()] } else { vec![] },
                    ..Default::default()
                }
            })
            .collect();
        let cats = vec![crate::categories::Category {
            id: "cat-1".into(),
            name: "عمل".into(),
            color: "preset7".into(),
        }];
        ws.borrow_mut()
            .present(entries, vec![mk_acct()], cats, (0, 0), &ui)
            .unwrap();

        let weak = ui.as_weak();
        let ws_cb = ws.clone();
        ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
            let ui = weak.unwrap();
            let (mode, form, search) = (ui.get_mode(), ui.get_form(), ui.get_search());
            let ctx = crate::shortcuts::Context {
                mode: &mode,
                form: &form,
                typing,
                searching: !search.is_empty(),
                help: ui.get_help_open(),
                selecting: false,
                mac: false,
            };
            let Some(cmd) = crate::shortcuts::command(
                crate::shortcuts::Press {
                    text: &text,
                    ctrl,
                    shift,
                    alt,
                },
                &ctx,
            ) else {
                return "".into();
            };
            let _ = ws_cb.borrow_mut().shortcut(cmd, &ui);
            cmd.into()
        });

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let press = |key: Key| {
            let text: slint::SharedString = key.into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };

        // 1. PageDown triggers production `Workspace::reveal` to offscreen verified row 8;
        //    the reveal scroll MUST NOT cancel the newly focused row's pending badge tooltip.
        press(Key::PageDown);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(ui.get_picked(), 8);
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "علامة تجارية موثّقة: شركة الصفحة",
            "PageDown reveal() must preserve its own newly picked offscreen row's pending badge tooltip"
        );

        // 2. End triggers production `Workspace::reveal` to offscreen verified last row 23;
        //    the reveal scroll MUST preserve row 23's pending badge tooltip.
        press(Key::End);
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(ui.get_picked(), 23);
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "علامة تجارية موثّقة: شركة النهاية",
            "End reveal() must preserve its own newly picked offscreen last row's pending badge tooltip"
        );

        ui.hide().unwrap();
    }

    // -----------------------------------------------------------------------
    // Round 19 regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn tdd_r19_2_row_a11y_action_blocked_while_modal_or_help_open() {
        use crate::{Desktop, Row, Tips};
        use i_slint_backend_testing::ElementHandle;
        use slint::{platform::update_timers_and_animations, ComponentHandle, ModelRc};
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_tools(crate::workspace::model(vec!["Reply".into()]));

        let mk = |title: &str, sub: &str| Row {
            title: title.into(),
            subtitle: sub.into(),
            meta: "10:00".into(),
            unread: false,
            preview: "Preview".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "AB".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        };
        ui.set_rows(ModelRc::from(std::rc::Rc::new(slint::VecModel::from(vec![
            mk("Msg 0", "Alice"),
            mk("Msg 1", "Bob"),
        ]))));
        ui.set_picked(0);

        let selected = std::rc::Rc::new(std::cell::RefCell::new(Vec::<i32>::new()));
        let sel_cb = selected.clone();
        ui.on_select_row(move |i| sel_cb.borrow_mut().push(i));

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let row1 = ElementHandle::find_by_accessible_label(&ui, "Bob Msg 1")
            .next()
            .expect("Row 1 accessible button must exist");

        // 1. Blocked while Help overlay is open.
        ui.set_help_open(true);
        update_timers_and_animations();
        row1.invoke_accessible_default_action();
        update_timers_and_animations();
        assert!(
            selected.borrow().is_empty(),
            "row accessible-action-default must not select or steal focus while Help is open"
        );

        // 2. Blocked while a modal form is open.
        ui.set_help_open(false);
        ui.set_form("New message".into());
        update_timers_and_animations();
        row1.invoke_accessible_default_action();
        update_timers_and_animations();
        assert!(
            selected.borrow().is_empty(),
            "row accessible-action-default must not select or steal focus while a modal form is open"
        );

        // 3. Works once modals are closed.
        ui.set_form("".into());
        update_timers_and_animations();
        row1.invoke_accessible_default_action();
        update_timers_and_animations();
        assert_eq!(
            *selected.borrow(),
            vec![1],
            "row accessible-action-default must select row once modals close"
        );

        ui.hide().unwrap();
    }

    #[test]
    fn tdd_r19_3_window_resize_reanchors_or_dismisses_reader_badge_tooltip() {
        use crate::{Desktop, Tips};
        use i_slint_backend_testing::mock_elapsed_time;
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();
        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);

        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
        ui.set_show_sender_logos(true);
        ui.set_thread_focus(0);
        ui.set_focus_open(true);
        ui.set_subject(
            "Quarterly security audit report and certificate verification summary for all domains"
                .into(),
        );
        ui.set_sender("Resize Corp".into());
        ui.set_info("r@resize.example".into());
        ui.set_sender_initials("RC".into());
        ui.set_sender_logo(img);
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ui.set_sender_verified_org("Resize Corp".into());

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1400., 740.));
        update_timers_and_animations();

        let press = |key: Key| {
            let text: slint::SharedString = key.into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };

        let mut reached = false;
        for _ in 0..80 {
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            if ui.global::<Tips>().get_message().as_str() == "Verified brand: Resize Corp" {
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab must reveal reader badge tooltip at wide window size");
        let top_wide = ui.global::<Tips>().get_top();

        // Narrow the window so the long subject wraps onto multiple lines, shifting readerhdrbox down.
        ui.window().set_size(slint::LogicalSize::new(760., 740.));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "",
            "resizing window to wrap subject must immediately clear stale reader badge tooltip coordinates"
        );

        // After 300ms while still focused, tooltip re-anchors cleanly at the new lower header position.
        mock_elapsed_time(Duration::from_millis(1));
        mock_elapsed_time(Duration::from_millis(300));
        update_timers_and_animations();
        assert_eq!(
            ui.global::<Tips>().get_message().as_str(),
            "Verified brand: Resize Corp"
        );
        let top_narrow = ui.global::<Tips>().get_top();
        assert!(
            top_narrow > top_wide + 15.0,
            "re-anchored tooltip after subject wrap (top={top_narrow}) must shift below wide position (top={top_wide})"
        );

        ui.hide().unwrap();
    }

    #[test]
    fn tdd_r19_4_closing_help_restores_shortcuts_focus_after_thread_disappears() {
        use crate::{Desktop, Row, Tips};
        use i_slint_backend_testing::mock_elapsed_time;
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle, ModelRc,
        };
        i_slint_backend_testing::init_no_event_loop();
        crate::i18n::register_bundled_fonts();

        let png = encode_rendered_png(&render_svg_circle(VALID_SVG, LOGO_BITMAP_SIZE).unwrap()).unwrap();
        let img = decode_png_to_slint_image(&png).unwrap();
        let _guard = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);

        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.global::<Tips>().invoke_dismiss();
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_heading("Inbox".into());
        ui.set_tools(crate::workspace::model(vec!["Reply".into()]));
        ui.set_show_sender_logos(true);
        let mk = |title: &str| Row {
            title: title.into(),
            subtitle: "Sender".into(),
            meta: "10:00".into(),
            unread: false,
            preview: "Preview".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: crate::workspace::model(vec![]),
            initials: "SE".into(),
            avatar_hue: 0,
            logo: slint::Image::default(),
            has_logo: false,
            verified: false,
            verified_org: "".into(),
            ..Default::default()
        };
        ui.set_rows(ModelRc::from(std::rc::Rc::new(slint::VecModel::from(vec![
            mk("R0"),
            mk("R1"),
        ]))));
        ui.set_picked(0);
        ui.set_thread_focus(1);
        ui.set_focus_open(true);
        ui.set_subject("Thread".into());
        ui.set_sender("Acme".into());
        ui.set_info("a@acme.example".into());
        ui.set_sender_initials("AC".into());
        ui.set_sender_logo(img);
        ui.set_sender_has_logo(true);
        ui.set_sender_verified(true);
        ui.set_sender_verified_org("Acme Corp".into());

        let weak = ui.as_weak();
        ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
            let ui = weak.unwrap();
            let (mode, form, search) = (ui.get_mode(), ui.get_form(), ui.get_search());
            let ctx = crate::shortcuts::Context {
                mode: &mode,
                form: &form,
                typing,
                searching: !search.is_empty(),
                help: ui.get_help_open(),
                selecting: false,
                mac: false,
            };
            let Some(cmd) = crate::shortcuts::command(
                crate::shortcuts::Press {
                    text: &text,
                    ctrl,
                    shift,
                    alt,
                },
                &ctx,
            ) else {
                return "".into();
            };
            if cmd == "Next item" {
                ui.set_picked((ui.get_picked() + 1).min(1));
            }
            cmd.into()
        });

        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 740.));
        update_timers_and_animations();

        let press = |key: Key| {
            let text: slint::SharedString = key.into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };

        // 1. Tab focus onto conversation header.
        let mut reached = false;
        for _ in 0..80 {
            press(Key::Tab);
            mock_elapsed_time(Duration::from_millis(1));
            mock_elapsed_time(Duration::from_millis(300));
            update_timers_and_animations();
            if ui.global::<Tips>().get_message().as_str() == "Verified brand: Acme Corp" {
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab must focus conversation header");

        // 2. Open Help, drop `thread_focus` to -1 during sync while Help is open, then close Help.
        ui.set_help_open(true);
        update_timers_and_animations();
        ui.set_thread_focus(-1);
        update_timers_and_animations();
        ui.set_help_open(false);
        update_timers_and_animations();

        // 3. Closing Help must have restored focus to `shortcuts`, so DownArrow advances `picked`.
        press(Key::DownArrow);
        update_timers_and_animations();
        assert_eq!(
            ui.get_picked(),
            1,
            "closing Help after focused conversation header disappeared must restore shortcuts focus"
        );

        ui.hide().unwrap();
    }

    /// SEC-04: List-row BIMI probes (`network_allowed: false`) for unknown senders
    /// must make zero DNS lookups and zero HTTPS fetches (`fetch_count == 0`).
    /// Adding the sender as a contact, correspondent, or allowed sender, or opening
    /// the message (`network_allowed: true`), allows the lookup (`fetch_count == 1`).
    #[test]
    fn sec04_unknown_sender_list_row_never_fetches_until_known_or_opened() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let ca = TestCaFixture::new("Sec04MVA");
        let anchors = Arc::new(vec![ca.anchor()]);
        let acct = "acct-sec04";
        store
            .save_config(
                acct,
                &serde_json::json!({
                    "id": acct, "email": "me@gmail.com", "provider": "imap",
                    "imap": { "host": "imap.gmail.com" },
                    "folders": [["INBOX", "Inbox", "inbox", false]]
                }),
            )
            .unwrap();

        let ingest_msg = |id: &str, sender: &str, domain: &str| {
            store
                .ingest(
                    acct,
                    id,
                    serde_json::json!({
                        "id": id,
                        "folder": "INBOX",
                        "subject": "Hello",
                        "from": { "emailAddress": { "name": "News", "address": sender } },
                        "receivedDateTime": "2026-12-20T10:00:00Z",
                        "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                        "authHeaders": [{
                            "kind": "auth",
                            "value": format!("mx.google.com; spf=pass; dkim=pass header.d={domain}; dmarc=pass header.from={domain}"),
                            "aboveBoundary": true
                        }]
                    }),
                    &[],
                )
                .unwrap();
        };

        ingest_msg("m-evil", "news@evil.example", "evil.example");
        ingest_msg("m-open", "news@opened.example", "opened.example");
        ingest_msg("m-corr", "news@corr.example", "corr.example");
        ingest_msg("m-allow", "news@allowed.example", "allowed.example");

        let vmc_evil = ca.issue_leaf(
            "evil.example",
            "Evil Inc",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let vmc_open = ca.issue_leaf(
            "opened.example",
            "Opened Inc",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let vmc_corr = ca.issue_leaf(
            "corr.example",
            "Corr Inc",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );
        let vmc_allow = ca.issue_leaf(
            "allowed.example",
            "Allowed Inc",
            "Registered Mark",
            VALID_SVG,
            (2024, 1, 1),
            (2028, 1, 1),
        );

        let mut routes = HashMap::new();
        routes.insert("/logo.svg".into(), VALID_SVG.to_vec());
        routes.insert("/evil.pem".into(), vmc_evil.into_bytes());
        routes.insert("/open.pem".into(), vmc_open.into_bytes());
        routes.insert("/corr.pem".into(), vmc_corr.into_bytes());
        routes.insert("/allow.pem".into(), vmc_allow.into_bytes());
        let server = Arc::new(MockHttpsServer::start(routes));

        let mut dns = MockDns::new();
        for (dom, path) in [
            ("evil.example", "/evil.pem"),
            ("opened.example", "/open.pem"),
            ("corr.example", "/corr.pem"),
            ("allowed.example", "/allow.pem"),
        ] {
            dns.insert(&format!("_dmarc.{dom}"), "v=DMARC1; p=reject; pct=100", 86400);
            dns.insert(
                &format!("default._bimi.{dom}"),
                &format!(
                    "v=BIMI1; l={}; a={}",
                    server.url("/logo.svg"),
                    server.url(path)
                ),
                86400,
            );
        }
        let dns = Arc::new(dns);

        let worker = Worker::with_backends_and_anchors(
            store.clone(),
            dns.clone(),
            server.clone(),
            anchors,
            Arc::new(|_, _| {}),
        );

        // 1. Unknown sender on unopened list row -> 0 DNS lookups, 0 HTTPS fetches!
        let probe_evil = RowProbe {
            account: acct.into(),
            message_id: "m-evil".into(),
            folder: "INBOX".into(),
            folder_name: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "news@evil.example".into(),
            network_allowed: false,
        };
        worker.enqueue(vec![probe_evil.clone()]);
        assert!(worker.wait_processed_at_least(1, Duration::from_secs(3)));
        assert_eq!(server.fetch_count(), 0, "unknown list-row sender must make 0 HTTPS fetches");
        assert_eq!(dns.count(), 0, "unknown list-row sender must make 0 DNS lookups");

        // 2. Add news@evil.example as a contact -> list-row probe now fetches.
        store
            .store_item(
                acct,
                "people",
                serde_json::json!({
                    "displayName": "Evil News",
                    "emailAddresses": [{ "address": "news@evil.example" }]
                }),
                false,
            )
            .unwrap();
        worker.enqueue(vec![probe_evil]);
        assert!(worker.wait_processed_at_least(2, Duration::from_secs(3)));
        let after_contact = server.fetch_count();
        assert!(after_contact > 0, "contact sender must allow BIMI fetch");
        assert!(dns.count() > 0, "contact sender must allow BIMI DNS lookup");

        // 3. Unknown sender when the user opens the message (`network_allowed: true`) -> fetches.
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-open".into(),
            folder: "INBOX".into(),
            folder_name: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "news@opened.example".into(),
            network_allowed: true,
        }]);
        assert!(worker.wait_processed_at_least(3, Duration::from_secs(3)));
        let after_open = server.fetch_count();
        assert!(after_open > after_contact, "opened message must allow BIMI fetch");

        // 4. Correspondent -> list-row probe fetches.
        store
            .note_correspondents(acct, &["news@corr.example".into()])
            .unwrap();
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-corr".into(),
            folder: "INBOX".into(),
            folder_name: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "news@corr.example".into(),
            network_allowed: false,
        }]);
        assert!(worker.wait_processed_at_least(4, Duration::from_secs(3)));
        let after_corr = server.fetch_count();
        assert!(after_corr > after_open, "correspondent sender must allow BIMI fetch");

        // 5. Allowed sender -> list-row probe fetches.
        store
            .pictures_allowed(acct, "news@allowed.example", true)
            .unwrap();
        worker.enqueue(vec![RowProbe {
            account: acct.into(),
            message_id: "m-allow".into(),
            folder: "INBOX".into(),
            folder_name: "Inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            sender_address: "news@allowed.example".into(),
            network_allowed: false,
        }]);
        assert!(worker.wait_processed_at_least(5, Duration::from_secs(3)));
        assert!(
            server.fetch_count() > after_corr,
            "allowed sender must allow BIMI fetch"
        );
    }
}
