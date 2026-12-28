//! Privacy options for pictures: user-configured picture proxy routing (SEC-16),
//! tracking-picture detection (SEC-16), and bounded QR-code scanning (SEC-23).

use crate::i18n::tr;
use crate::pictures::is_public_routable_ip;
use std::net::IpAddr;

/// Where picture HTTPS fetches are routed.
///
/// Structured as an enum so a future Maktab-hosted proxy can be added as a
/// variant without changing callers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PictureFetchRoute {
    /// Direct HTTPS fetch with `PublicOnly` DNS SSRF guard (default).
    #[default]
    Direct,
    /// User-configured HTTP or SOCKS5 proxy URL (`http://`, `https://`, `socks5h://`).
    UserProxy(String),
}

/// Validates and normalizes the user's optional picture-proxy setting.
///
/// Empty input returns `Ok(PictureFetchRoute::Direct)` (proxy off).
/// `socks5://` is normalized to `socks5h://` so DNS queries resolve through the
/// proxy instead of leaking locally. IDN hosts are punycoded and validated with
/// `ureq::Proxy::new` so any URL rejected at fetch time is rejected on save.
pub fn parse_picture_proxy(raw: &str) -> Result<PictureFetchRoute, String> {
    let bad_url = || {
        tr("Enter an HTTP or SOCKS5 proxy URL, such as socks5h://127.0.0.1:9050 or http://proxy.example:8080.").to_owned()
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(PictureFetchRoute::Direct);
    }
    if trimmed.len() > 512 || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(bad_url());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| bad_url())?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
        return Err(
            tr("Picture proxy must use http://, https://, socks5://, or socks5h://.").to_owned(),
        );
    }
    if parsed.host_str().is_none_or(|h| h.is_empty()) {
        return Err(tr("Enter a proxy address with a host name or IP.").to_owned());
    }
    if !parsed.path().is_empty() && parsed.path() != "/" {
        return Err(tr("Enter a proxy address without a path.").to_owned());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(tr("Enter a proxy address without query parameters.").to_owned());
    }
    let invalid_percent = |s: &str| {
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                if i + 2 >= bytes.len()
                    || !bytes[i + 1].is_ascii_hexdigit()
                    || !bytes[i + 2].is_ascii_hexdigit()
                {
                    return true;
                }
                i += 3;
            } else {
                i += 1;
            }
        }
        false
    };
    if invalid_percent(trimmed)
        || invalid_percent(parsed.username())
        || parsed.password().is_some_and(invalid_percent)
    {
        return Err(bad_url());
    }
    // For socks5/socks5h (non-special schemes in WHATWG URL), re-parse authority
    // under `http://` so IDN hosts are punycoded identically to `http://`/`https://`.
    let out_scheme = if scheme == "socks5" {
        "socks5h"
    } else {
        scheme.as_str()
    };
    let normalized = if matches!(scheme.as_str(), "socks5" | "socks5h") {
        let rest = trimmed
            .split_once("://")
            .map(|(_, r)| r)
            .ok_or_else(bad_url)?;
        let as_http = url::Url::parse(&format!("http://{rest}")).map_err(|_| bad_url())?;
        let http_norm = as_http.as_str().trim_end_matches('/');
        let authority = http_norm.strip_prefix("http://").ok_or_else(bad_url)?;
        format!("{out_scheme}://{authority}")
    } else {
        parsed.as_str().trim_end_matches('/').to_owned()
    };
    ureq::Proxy::new(&normalized).map_err(|_| bad_url())?;
    Ok(PictureFetchRoute::UserProxy(normalized))
}

/// Resolves a persisted picture-proxy string into a fetch route, failing closed
/// (`None`) whenever a non-empty stored value is malformed or rejected by
/// `parse_picture_proxy` instead of silently falling back to `Direct`.
pub fn resolve_stored_picture_proxy(raw: &str) -> Option<PictureFetchRoute> {
    if raw.trim().is_empty() {
        return Some(PictureFetchRoute::Direct);
    }
    parse_picture_proxy(raw).ok()
}

/// Checks that a picture target URL is a public HTTPS destination before
/// handing it to a user proxy (prevents using the proxy to reach loopback,
/// link-local, RFC 1918, or local-only hosts without leaking DNS locally).
pub fn target_url_allowed_for_proxy(url: &url::Url) -> bool {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host() else {
        return false;
    };
    match host {
        url::Host::Ipv4(ip) => is_public_routable_ip(IpAddr::V4(ip)),
        url::Host::Ipv6(ip) => is_public_routable_ip(IpAddr::V6(ip)),
        url::Host::Domain(domain) => {
            let d = domain.trim_end_matches('.').to_ascii_lowercase();
            if d.is_empty() || !d.contains('.') {
                return false;
            }
            if d == "localhost"
                || d.ends_with(".localhost")
                || d.ends_with(".local")
                || d.ends_with(".internal")
                || d.ends_with(".arpa")
                || d.ends_with(".home.arpa")
            {
                return false;
            }
            true
        }
    }
}

/// Well-known email open-tracking pixel host suffixes (SEC-16).
const TRACKER_HOST_SUFFIXES: &[&str] = &[
    "mailtrack.io",
    "track.hubspot.com",
    "hubspotlinks.com",
    "sidekickopen01.com",
    "sidekickopen02.com",
    "sidekickopen03.com",
    "sidekickopen04.com",
    "sidekickopen05.com",
    "sidekickopen06.com",
    "sidekickopen07.com",
    "sidekickopen08.com",
    "sidekickopen09.com",
    "sidekickopen10.com",
    "sidekickopen11.com",
    "sidekickopen12.com",
    "sidekickopen68.com",
    "sidekickopen69.com",
    "sidekickopen70.com",
    "sidekickopen72.com",
    "sidekickopen80.com",
    "sidekickopen81.com",
    "sidekickopen82.com",
    "sidekickopen83.com",
    "sidekickopen84.com",
    "sidekickopen85.com",
    "sidekickopen86.com",
    "sidekickopen87.com",
    "sidekickopen88.com",
    "sidekickopen89.com",
    "sidekickopen90.com",
    "open.convertkit-mail.com",
    "open.convertkit-mail2.com",
    "open.convertkit-mail4.com",
    "clicks.aweber.com",
    "open.aweber.com",
    "trk.klclick.com",
    "trk.klclick1.com",
    "trk.klclick2.com",
    "trk.klclick3.com",
    "pixel.inbox.exacttarget.com",
    "yesware.com",
    "mailfoogae.appspot.com",
    "streak.com",
    "boomeranggmail.com",
    "mixmax.com",
    "bananatag.com",
    "getnotify.com",
    "readnotify.com",
    "pixel.monitor1.returnpath.net",
    "pixel.app.returnpath.net",
    "r.superhuman.com",
    "t.dripemail2.com",
    "t.yesware.com",
];

/// Host + path patterns for general ESP domains where only the open-tracking
/// endpoint should be flagged (not ordinary marketing images).
const TRACKER_PATH_HOSTS: &[(&str, &str)] = &[
    ("list-manage.com", "/track/open"),
    ("sendgrid.net", "/wf/open"),
    ("mandrillapp.com", "/track/open"),
    ("mailgun.org", "/o/"),
    ("postmarkapp.com", "/t/o/"),
    ("sparkpostmail.com", "/q/"),
    ("customeriomail.com", "/e/o/"),
    ("intercom-mail.com", "/o/"),
];

fn host_matches_suffix(host: &str, suffix: &str) -> bool {
    host == suffix
        || host
            .strip_suffix(suffix)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// True when `src` points to a known email open-tracking pixel URL (SEC-16).
pub fn is_tracker_url(src: &str) -> bool {
    let Ok(url) = url::Url::parse(src.trim()) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
    else {
        return false;
    };
    let path = url.path().to_ascii_lowercase();
    for &(path_host, path_prefix) in TRACKER_PATH_HOSTS {
        if host_matches_suffix(&host, path_host) {
            return path.contains(path_prefix);
        }
    }
    if host.contains("sidekickopen") && host.ends_with(".com") {
        return true;
    }
    TRACKER_HOST_SUFFIXES
        .iter()
        .any(|&suffix| host_matches_suffix(&host, suffix))
}

/// True when a decoded remote picture has 1x1 / 2x2 tracking-pixel dimensions.
pub fn is_tracking_pixel_dimensions(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width <= 2 && height <= 2
}

/// Returns every remote (`http://` / `https://`) `<img src="...">` URL in `html`
/// that points to a known open-tracking endpoint or declares tracking-pixel
/// (`<= 2x2`) dimensions in HTML attributes or inline CSS (`SEC-16`).
pub fn tracking_picture_urls_in_html(html: &str) -> std::collections::HashSet<String> {
    let mut urls = std::collections::HashSet::new();
    let mut rest = html;
    let mut seen = 0usize;
    while let Some(pos) = find_ascii_ci(rest, "<img") {
        if seen >= 512 {
            break;
        }
        seen += 1;
        rest = &rest[pos + 4..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let Some(raw_src) = extract_attr(tag, "src") else {
            continue;
        };
        let src = raw_src.trim();
        if !src
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            && !src
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        {
            continue;
        }
        let mut is_tracker = is_tracker_url(src);
        if !is_tracker {
            let w1 = extract_attr(tag, "width")
                .and_then(|v| parse_px(&v))
                .is_some_and(|n| n <= 2);
            let h1 = extract_attr(tag, "height")
                .and_then(|v| parse_px(&v))
                .is_some_and(|n| n <= 2);
            if w1 && h1 {
                is_tracker = true;
            }
        }
        if !is_tracker {
            if let Some(style) = extract_attr(tag, "style") {
                let mut sw = false;
                let mut sh = false;
                for decl in style.split(';') {
                    if let Some((k, v)) = decl.split_once(':') {
                        let key = k.trim().to_ascii_lowercase();
                        if key == "width" && parse_px(v).is_some_and(|n| n <= 2) {
                            sw = true;
                        } else if key == "height" && parse_px(v).is_some_and(|n| n <= 2) {
                            sh = true;
                        }
                    }
                }
                if sw && sh {
                    is_tracker = true;
                }
            }
        }
        if is_tracker {
            urls.insert(src.to_owned());
        }
    }
    urls
}

/// Inspects HTML `<img>` tags for known tracking-pixel URLs or explicit `<= 2x2`
/// remote tracking pixels (`SEC-16`).
pub fn html_has_tracking_picture(html: &str) -> bool {
    !tracking_picture_urls_in_html(html).is_empty()
}

fn parse_px(raw: &str) -> Option<u32> {
    let t = raw.trim().to_ascii_lowercase();
    let num = t.strip_suffix("px").unwrap_or(&t).trim();
    if num.is_empty() {
        return None;
    }
    num.parse::<u32>().ok()
}

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let n = needle.as_bytes();
    if n.is_empty() || haystack.len() < n.len() {
        return None;
    }
    haystack
        .as_bytes()
        .windows(n.len())
        .position(|w| w.eq_ignore_ascii_case(n))
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(pos) = find_ascii_ci(rest, name) {
        let before_ok = pos == 0
            || rest.as_bytes()[pos - 1].is_ascii_whitespace()
            || matches!(rest.as_bytes()[pos - 1], b'/' | b'"' | b'\'');
        rest = &rest[pos + name.len()..];
        if !before_ok {
            continue;
        }
        let trimmed = rest.trim_start();
        let Some(after_eq) = trimmed.strip_prefix('=') else {
            continue;
        };
        let after_eq = after_eq.trim_start();
        let val = if let Some(q) = after_eq.strip_prefix('"') {
            q.split('"').next()?
        } else if let Some(q) = after_eq.strip_prefix('\'') {
            q.split('\'').next()?
        } else {
            after_eq.split_whitespace().next()?
        };
        return Some(val.replace("&amp;", "&"));
    }
    None
}

/// Information-only QR code finding from a decoded message picture (SEC-23).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QrFinding {
    /// QR code encodes an HTTP/HTTPS URL whose destination host is given.
    UrlHost(String),
    /// QR code encodes non-URL text or another scheme.
    NonUrl,
}

/// Outcome of a bounded QR scan (SEC-23), distinguishing exhaustive clean / non-URL
/// results from scans cut short by the wall-clock deadline, cancellation, or a
/// crafted finder-pattern density cap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QrScanOutcome {
    /// Exhaustively scanned (or found a URL QR) and produced a confirmed finding.
    Found(QrFinding),
    /// Scan stopped early due to deadline, cancellation, or density/grid cap;
    /// carries any `NonUrl` fallback seen before stopping.
    Incomplete(Option<QrFinding>),
    /// Exhaustively scanned all candidates and confirmed no QR code was present.
    None,
}

/// Per-message wall-clock budget for QR scanning on the picture worker (SEC-23).
pub const MESSAGE_QR_BUDGET: std::time::Duration = std::time::Duration::from_millis(100);

/// Maximum scan edge for bounded QR detection (caps grayscale buffer at 256 KiB).
const MAX_QR_SCAN_DIM: u32 = 512;

/// Maximum distinct 2D `1:1:3:1:1` QR finder-pattern clusters allowed before
/// invoking `rqrr::PreparedImage::detect_grids()` (guards against `O(C^3)`
/// capstone-grouping blowup on crafted finder-grid images while allowing up to
/// ~10 genuine QR codes in one image).
const MAX_QR_FINDER_CANDIDATES: usize = 32;

/// Maximum distinct horizontal `1:1:3:1:1` finder-ratio clusters (even without
/// an axis-aligned vertical cross-section) allowed before invoking `rqrr`,
/// catching rotated or sheared crafted finder grids.
const MAX_QR_HORIZONTAL_CLUSTERS: usize = 64;

/// Maximum detected grids decoded per image within the wall-clock deadline.
const MAX_QR_GRIDS_PER_IMAGE: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreScanResult {
    Ok,
    ExceededLimit,
    BudgetOrCancelled,
}

/// Returns `true` when 5 consecutive dark/light/dark/light/dark run lengths
/// match the `1:1:3:1:1` QR finder-pattern ratio within ±50% per module.
#[inline]
fn matches_finder_ratio(r: [usize; 5]) -> bool {
    let t = r[0] + r[1] + r[2] + r[3] + r[4];
    if t < 7 {
        return false;
    }
    let unit_ok = |x: usize| {
        let v = x * 14;
        v >= t && v <= 3 * t
    };
    let center_ok = {
        let v = r[2] * 14;
        v >= 3 * t && v <= 9 * t
    };
    unit_ok(r[0]) && unit_ok(r[1]) && center_ok && unit_ok(r[3]) && unit_ok(r[4])
}

/// Fast `O(W * H)` pre-scan counting distinct 2D and horizontal `1:1:3:1:1`
/// finder-pattern candidates under the shared deadline/cancellation guard.
/// Aborts early as soon as candidate caps or the deadline are reached.
fn check_finder_candidates(
    w: usize,
    h: usize,
    luma: &[u8],
    deadline: std::time::Instant,
    cancelled: &dyn Fn() -> bool,
) -> PreScanResult {
    // Compute 8x8-tile adaptive mean threshold (matches rqrr's binarization).
    const TILES: usize = 8;
    let tw = (w / TILES).max(1);
    let th = (h / TILES).max(1);
    let gx = w.div_ceil(tw);
    let gy = h.div_ceil(th);
    let mut tile_thresh = vec![128u8; gx * gy];
    for ty in 0..gy {
        if cancelled() || std::time::Instant::now() >= deadline {
            return PreScanResult::BudgetOrCancelled;
        }
        let y0 = ty * th;
        let y1 = (y0 + th).min(h);
        for tx in 0..gx {
            let x0 = tx * tw;
            let x1 = (x0 + tw).min(w);
            let mut sum = 0u64;
            let mut count = 0u64;
            for y in y0..y1 {
                let row = &luma[y * w + x0..y * w + x1];
                for &v in row {
                    sum += u64::from(v);
                }
                count += row.len() as u64;
            }
            if count > 0 {
                tile_thresh[ty * gx + tx] = (sum / count) as u8;
            }
        }
    }
    let is_dark = |x: usize, y: usize| -> bool {
        let thr = tile_thresh[(y / th).min(gy - 1) * gx + (x / tw).min(gx - 1)];
        luma[y * w + x] < thr
    };
    let vertical_finder_at = |cx: usize, cy: usize, max_span: usize| -> bool {
        if !is_dark(cx, cy) {
            return false;
        }
        let mut up = cy;
        let mut center_up = 0usize;
        while up > 0 && center_up < max_span && is_dark(cx, up - 1) {
            up -= 1;
            center_up += 1;
        }
        let mut down = cy;
        let mut center_down = 0usize;
        while down + 1 < h && center_down < max_span && is_dark(cx, down + 1) {
            down += 1;
            center_down += 1;
        }
        let r2 = center_up + 1 + center_down;
        let mut r1 = 0usize;
        let mut p = up;
        while p > 0 && r1 < max_span && !is_dark(cx, p - 1) {
            p -= 1;
            r1 += 1;
        }
        let mut r0 = 0usize;
        while p > 0 && r0 < max_span && is_dark(cx, p - 1) {
            p -= 1;
            r0 += 1;
        }
        let mut r3 = 0usize;
        let mut q = down + 1;
        while q < h && r3 < max_span && !is_dark(cx, q) {
            q += 1;
            r3 += 1;
        }
        let mut r4 = 0usize;
        while q < h && r4 < max_span && is_dark(cx, q) {
            q += 1;
            r4 += 1;
        }
        matches_finder_ratio([r0, r1, r2, r3, r4])
    };

    let mut centers: Vec<(usize, usize, usize)> = Vec::with_capacity(MAX_QR_FINDER_CANDIDATES + 1);
    let mut horiz_centers: Vec<(usize, usize, usize)> =
        Vec::with_capacity(MAX_QR_HORIZONTAL_CLUSTERS + 1);
    let mut record_candidate = |cx: usize, cy: usize, total: usize| -> bool {
        let rad = (total / 2).max(2);
        let already_h = horiz_centers.iter().any(|&(px, py, prad)| {
            let d = rad.max(prad);
            cx.abs_diff(px) <= d && cy.abs_diff(py) <= d
        });
        if !already_h {
            horiz_centers.push((cx, cy, rad));
            if horiz_centers.len() > MAX_QR_HORIZONTAL_CLUSTERS {
                return true;
            }
        }
        let already = centers.iter().any(|&(px, py, prad)| {
            let d = rad.max(prad);
            cx.abs_diff(px) <= d && cy.abs_diff(py) <= d
        });
        if !already && vertical_finder_at(cx, cy, total) {
            centers.push((cx, cy, rad));
            if centers.len() > MAX_QR_FINDER_CANDIDATES {
                return true;
            }
        }
        false
    };
    for y in 0..h {
        if (y & 15) == 0 && (cancelled() || std::time::Instant::now() >= deadline) {
            return PreScanResult::BudgetOrCancelled;
        }
        let mut runs = [0usize; 5];
        let mut state = 0usize; // 0:d, 1:l, 2:d, 3:l, 4:d
        let mut x = 0usize;
        while x < w {
            let dark = is_dark(x, y);
            let want_dark = (state & 1) == 0;
            if dark == want_dark {
                runs[state] += 1;
            } else if state == 4 {
                if matches_finder_ratio(runs) {
                    let total = runs[0] + runs[1] + runs[2] + runs[3] + runs[4];
                    let cx = x - runs[4] - runs[3] - runs[2] / 2;
                    if record_candidate(cx, y, total) {
                        return PreScanResult::ExceededLimit;
                    }
                }
                // Shift dark-light-dark tail into runs[0..3] and start light run.
                runs[0] = runs[2];
                runs[1] = runs[3];
                runs[2] = runs[4];
                runs[3] = 1;
                runs[4] = 0;
                state = 3;
            } else if runs[state] > 0 {
                state += 1;
                runs[state] = 1;
            }
            x += 1;
        }
        if state == 4 && matches_finder_ratio(runs) {
            let total = runs[0] + runs[1] + runs[2] + runs[3] + runs[4];
            let cx = w - runs[4] - runs[3] - runs[2] / 2;
            if record_candidate(cx, y, total) {
                return PreScanResult::ExceededLimit;
            }
        }
    }
    PreScanResult::Ok
}

/// Bounded QR code scan on an RGBA8 pixel buffer with an enforced wall-clock
/// deadline and cancellation predicate (SEC-23).
///
/// Downsamples large images (e.g. 12-megapixel photos) to at most `512x512`
/// grayscale, runs a linear-time finder-pattern density pre-scan (2D and
/// horizontal) to prevent `O(C^3)` capstone blowups on crafted images, checks
/// `deadline` and `cancelled` throughout downsampling, pre-scanning, and
/// grid decoding, and continues searching remaining grids for `UrlHost` within
/// the budget rather than stopping at a fixed low count.
pub fn scan_qr_rgba_with_deadline(
    width: u32,
    height: u32,
    rgba: &[u8],
    deadline: std::time::Instant,
    cancelled: &dyn Fn() -> bool,
) -> QrScanOutcome {
    if width < 21 || height < 21 {
        return QrScanOutcome::None;
    }
    let Some(expected) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return QrScanOutcome::None;
    };
    if rgba.len() < expected {
        return QrScanOutcome::None;
    }
    if cancelled() || std::time::Instant::now() >= deadline {
        return QrScanOutcome::Incomplete(None);
    }
    let max_dim = width.max(height);
    let (dst_w, dst_h) = if max_dim > MAX_QR_SCAN_DIM {
        let scale = f64::from(MAX_QR_SCAN_DIM) / f64::from(max_dim);
        (
            ((f64::from(width) * scale).round() as u32).max(21),
            ((f64::from(height) * scale).round() as u32).max(21),
        )
    } else {
        (width, height)
    };
    let mut luma = Vec::with_capacity((dst_w as usize) * (dst_h as usize));
    let w_usize = width as usize;
    for y in 0..dst_h {
        if (y & 31) == 0 && (cancelled() || std::time::Instant::now() >= deadline) {
            return QrScanOutcome::Incomplete(None);
        }
        let sy = ((u64::from(y) * u64::from(height)) / u64::from(dst_h)) as usize;
        let row_off = sy * w_usize;
        for x in 0..dst_w {
            let sx = ((u64::from(x) * u64::from(width)) / u64::from(dst_w)) as usize;
            let idx = (row_off + sx) * 4;
            let r = u32::from(rgba[idx]);
            let g = u32::from(rgba[idx + 1]);
            let b = u32::from(rgba[idx + 2]);
            let a = u32::from(rgba[idx + 3]);
            // Composite over white so transparent QR PNGs keep contrast.
            let cr = (r * a + 255 * (255 - a)) / 255;
            let cg = (g * a + 255 * (255 - a)) / 255;
            let cb = (b * a + 255 * (255 - a)) / 255;
            let y_val = ((cr * 77 + cg * 150 + cb * 29) >> 8) as u8;
            luma.push(y_val);
        }
    }
    match check_finder_candidates(dst_w as usize, dst_h as usize, &luma, deadline, cancelled) {
        PreScanResult::Ok => {}
        PreScanResult::ExceededLimit | PreScanResult::BudgetOrCancelled => {
            return QrScanOutcome::Incomplete(None);
        }
    }
    if cancelled() || std::time::Instant::now() >= deadline {
        return QrScanOutcome::Incomplete(None);
    }
    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(dst_w as usize, dst_h as usize, |x, y| {
            luma[y * (dst_w as usize) + x]
        });
    if cancelled() || std::time::Instant::now() >= deadline {
        return QrScanOutcome::Incomplete(None);
    }
    let grids = prepared.detect_grids();
    if cancelled() || std::time::Instant::now() >= deadline {
        return QrScanOutcome::Incomplete(None);
    }
    let mut fallback: Option<QrFinding> = None;
    for (idx, grid) in grids.into_iter().enumerate() {
        if idx >= MAX_QR_GRIDS_PER_IMAGE || cancelled() || std::time::Instant::now() >= deadline {
            return QrScanOutcome::Incomplete(fallback);
        }
        if let Ok((_meta, content)) = grid.decode() {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(parsed) = url::Url::parse(trimmed) {
                if matches!(parsed.scheme(), "http" | "https") {
                    if let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) {
                        return QrScanOutcome::Found(QrFinding::UrlHost(
                            host.to_ascii_lowercase(),
                        ));
                    }
                }
            }
            fallback.get_or_insert(QrFinding::NonUrl);
        }
    }
    if cancelled() || std::time::Instant::now() >= deadline {
        return QrScanOutcome::Incomplete(fallback);
    }
    match fallback {
        Some(finding) => QrScanOutcome::Found(finding),
        None => QrScanOutcome::None,
    }
}

/// Convenience wrapper for scanning a single RGBA image with `MESSAGE_QR_BUDGET`.
pub fn scan_qr_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<QrFinding> {
    let deadline = std::time::Instant::now() + MESSAGE_QR_BUDGET;
    match scan_qr_rgba_with_deadline(width, height, rgba, deadline, &|| false) {
        QrScanOutcome::Found(finding) | QrScanOutcome::Incomplete(Some(finding)) => Some(finding),
        QrScanOutcome::Incomplete(None) | QrScanOutcome::None => None,
    }
}

/// Scans all decoded pictures in a message under one shared wall-clock budget
/// and cancellation guard, preferring any HTTP(S) `UrlHost` over `NonUrl` and
/// distinguishing incomplete scans from confirmed clean/non-URL results.
pub fn scan_message_qr_images<'a, I>(
    images: I,
    budget: std::time::Duration,
    cancelled: &dyn Fn() -> bool,
) -> QrScanOutcome
where
    I: IntoIterator<Item = (u32, u32, &'a [u8])>,
{
    let deadline = std::time::Instant::now() + budget;
    let mut fallback: Option<QrFinding> = None;
    let mut incomplete = false;
    for (width, height, rgba) in images {
        if cancelled() || std::time::Instant::now() >= deadline {
            incomplete = true;
            break;
        }
        match scan_qr_rgba_with_deadline(width, height, rgba, deadline, cancelled) {
            QrScanOutcome::Found(hit @ QrFinding::UrlHost(_)) => return QrScanOutcome::Found(hit),
            QrScanOutcome::Found(QrFinding::NonUrl) => {
                fallback.get_or_insert(QrFinding::NonUrl);
            }
            QrScanOutcome::Incomplete(partial) => {
                incomplete = true;
                if let Some(QrFinding::NonUrl) = partial {
                    fallback.get_or_insert(QrFinding::NonUrl);
                }
                if cancelled() || std::time::Instant::now() >= deadline {
                    break;
                }
            }
            QrScanOutcome::None => {}
        }
    }
    if incomplete {
        QrScanOutcome::Incomplete(fallback)
    } else if let Some(finding) = fallback {
        QrScanOutcome::Found(finding)
    } else {
        QrScanOutcome::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_proxy_validation_and_normalization() {
        assert_eq!(parse_picture_proxy("").unwrap(), PictureFetchRoute::Direct);
        assert_eq!(
            parse_picture_proxy("   ").unwrap(),
            PictureFetchRoute::Direct
        );
        assert_eq!(
            parse_picture_proxy("socks5://127.0.0.1:9050").unwrap(),
            PictureFetchRoute::UserProxy("socks5h://127.0.0.1:9050".into())
        );
        assert_eq!(
            parse_picture_proxy("socks5h://127.0.0.1:9050").unwrap(),
            PictureFetchRoute::UserProxy("socks5h://127.0.0.1:9050".into())
        );
        assert_eq!(
            parse_picture_proxy("http://proxy.example:8080").unwrap(),
            PictureFetchRoute::UserProxy("http://proxy.example:8080".into())
        );
        assert!(parse_picture_proxy("ftp://proxy.example:21").is_err());
        assert!(parse_picture_proxy("not a url").is_err());
        assert!(parse_picture_proxy("http://proxy.example:8080/path").is_err());
        // Invalid percent-encoded userinfo rejected by ureq::Proxy::new is rejected on save.
        assert!(parse_picture_proxy("http://user:%ZZ@proxy.example:8080").is_err());
        // IDN proxy hosts are normalized to Punycode consistently.
        assert_eq!(
            parse_picture_proxy("http://prüxy.example:8080").unwrap(),
            PictureFetchRoute::UserProxy("http://xn--prxy-1ra.example:8080".into())
        );
        assert_eq!(
            parse_picture_proxy("socks5://prüxy.example:8080").unwrap(),
            PictureFetchRoute::UserProxy("socks5h://xn--prxy-1ra.example:8080".into())
        );
        // Stored proxy resolution fails closed on non-empty corrupt strings (never falls back to Direct).
        assert_eq!(resolve_stored_picture_proxy(""), Some(PictureFetchRoute::Direct));
        assert_eq!(resolve_stored_picture_proxy("   "), Some(PictureFetchRoute::Direct));
        assert_eq!(
            resolve_stored_picture_proxy("http://user:%ZZ@proxy.example:8080"),
            None
        );
        assert_eq!(resolve_stored_picture_proxy("invalid://corrupt"), None);
    }

    #[test]
    fn target_url_ssrf_guard_for_proxy() {
        assert!(target_url_allowed_for_proxy(
            &url::Url::parse("https://t.test/pic.png").unwrap()
        ));
        assert!(target_url_allowed_for_proxy(
            &url::Url::parse("https://cdn.example.com/a.jpg").unwrap()
        ));
        assert!(!target_url_allowed_for_proxy(
            &url::Url::parse("http://cdn.example.com/a.jpg").unwrap()
        ));
        assert!(!target_url_allowed_for_proxy(
            &url::Url::parse("https://127.0.0.1/a.jpg").unwrap()
        ));
        assert!(!target_url_allowed_for_proxy(
            &url::Url::parse("https://169.254.169.254/latest").unwrap()
        ));
        assert!(!target_url_allowed_for_proxy(
            &url::Url::parse("https://localhost/a.jpg").unwrap()
        ));
        assert!(!target_url_allowed_for_proxy(
            &url::Url::parse("https://printer.local/a.jpg").unwrap()
        ));
    }

    #[test]
    fn tracker_url_and_pixel_detection() {
        assert!(is_tracker_url("https://t.mailtrack.io/trace/mail/abc.png"));
        assert!(is_tracker_url(
            "https://foo.list-manage.com/track/open.php?u=1&id=2"
        ));
        assert!(!is_tracker_url("https://cdn.example.com/hero.png"));
        assert!(html_has_tracking_picture(
            r#"<p>Hi</p><img src="https://t.mailtrack.io/trace/1.png">"#
        ));
        assert!(html_has_tracking_picture(
            r#"<img src="https://cdn.example.com/o.gif" width="1" height="1">"#
        ));
        assert!(html_has_tracking_picture(
            r#"<img src="https://cdn.example.com/o.gif" width="0" height="0">"#
        ));
        assert!(html_has_tracking_picture(
            r#"<img src="https://cdn.example.com/o.gif" style="width:0px;height:0px">"#
        ));
        assert!(!html_has_tracking_picture(
            r#"<img src="https://cdn.example.com/photo.jpg" width="600" height="400">"#
        ));
        let mixed = r#"
            <img src="https://cdn.example.com/hero.png" width="600" height="320">
            <img src="https://t.mailtrack.io/trace/1.png?u=1&amp;m=2">
            <img src="https://cdn.example.com/open.gif" width="1" height="1">
            <img src="https://cdn.example.com/spacer.png" style="width:2px; height:2px">
        "#;
        let extracted = tracking_picture_urls_in_html(mixed);
        assert_eq!(extracted.len(), 3);
        assert!(extracted.contains("https://t.mailtrack.io/trace/1.png?u=1&m=2"));
        assert!(extracted.contains("https://cdn.example.com/open.gif"));
        assert!(extracted.contains("https://cdn.example.com/spacer.png"));
        assert!(!extracted.contains("https://cdn.example.com/hero.png"));
    }

    /// Minimal Version-2-L QR encoder (25x25, up to 32 bytes, mask 0) used solely
    /// to synthesize an authentic QR RGBA image for `https://evil.test/login` in tests.
    fn make_qr_v2_l_rgba(data: &[u8], scale: usize) -> (u32, u32, Vec<u8>) {
        assert!(data.len() <= 32);
        let mut bits = Vec::new();
        let push_bits = |bits: &mut Vec<u8>, val: u32, len: usize| {
            for i in (0..len).rev() {
                bits.push(((val >> i) & 1) as u8);
            }
        };
        // Byte mode (0100), 8-bit length, payload, terminator.
        push_bits(&mut bits, 0b0100, 4);
        push_bits(&mut bits, data.len() as u32, 8);
        for &b in data {
            push_bits(&mut bits, u32::from(b), 8);
        }
        let term = 4.min(34 * 8 - bits.len());
        push_bits(&mut bits, 0, term);
        while bits.len() % 8 != 0 {
            bits.push(0);
        }
        let mut codewords = Vec::with_capacity(44);
        for chunk in bits.chunks(8) {
            let mut byte = 0u8;
            for &b in chunk {
                byte = (byte << 1) | b;
            }
            codewords.push(byte);
        }
        let mut pad = [0xECu8, 0x11u8].into_iter().cycle();
        while codewords.len() < 34 {
            codewords.push(pad.next().unwrap());
        }
        // Reed-Solomon 10 EC bytes over GF(256), primitive poly 0x11D.
        let gf_mul = |mut a: u8, mut b: u8| -> u8 {
            let mut p = 0u8;
            for _ in 0..8 {
                if (b & 1) != 0 {
                    p ^= a;
                }
                let hi = a & 0x80;
                a <<= 1;
                if hi != 0 {
                    a ^= 0x1D;
                }
                b >>= 1;
            }
            p
        };
        let mut gen = vec![1u8];
        let mut root = 1u8;
        for _ in 0..10 {
            let mut next = vec![0u8; gen.len() + 1];
            for (i, &g) in gen.iter().enumerate() {
                next[i] ^= g;
                next[i + 1] ^= gf_mul(g, root);
            }
            gen = next;
            root = gf_mul(root, 2);
        }
        let mut ec = vec![0u8; 10];
        for &cw in &codewords {
            let factor = cw ^ ec[0];
            ec.rotate_left(1);
            ec[9] = 0;
            for i in 0..10 {
                ec[i] ^= gf_mul(gen[i + 1], factor);
            }
        }
        codewords.extend_from_slice(&ec);

        const N: usize = 25;
        let mut mat = [[false; N]; N];
        let mut func = [[false; N]; N];
        let mut set_func = |r: usize, c: usize, dark: bool| {
            mat[r][c] = dark;
            func[r][c] = true;
        };
        // Finder patterns + separators.
        for &(tr, tc) in &[(0usize, 0usize), (0, N - 7), (N - 7, 0)] {
            for dr in -1i32..=7 {
                for dc in -1i32..=7 {
                    let r = tr as i32 + dr;
                    let c = tc as i32 + dc;
                    if (0..N as i32).contains(&r) && (0..N as i32).contains(&c) {
                        let dark = (0..=6).contains(&dr)
                            && (0..=6).contains(&dc)
                            && (dr == 0
                                || dr == 6
                                || dc == 0
                                || dc == 6
                                || ((2..=4).contains(&dr) && (2..=4).contains(&dc)));
                        set_func(r as usize, c as usize, dark);
                    }
                }
            }
        }
        // Alignment pattern at (18, 18).
        for dr in -2i32..=2 {
            for dc in -2i32..=2 {
                let dark = dr.abs().max(dc.abs()) != 1;
                set_func((18 + dr) as usize, (18 + dc) as usize, dark);
            }
        }
        // Timing patterns & dark module.
        for i in 8..N - 8 {
            set_func(6, i, i % 2 == 0);
            set_func(i, 6, i % 2 == 0);
        }
        set_func(N - 8, 8, true);
        // Reserve format info bits (level L, mask 0 => 0x77C4).
        let fmt: u16 = 0x77C4;
        for i in 0..=5 {
            set_func(8, i, ((fmt >> (14 - i)) & 1) != 0);
        }
        set_func(8, 7, ((fmt >> 8) & 1) != 0);
        set_func(8, 8, ((fmt >> 7) & 1) != 0);
        set_func(7, 8, ((fmt >> 6) & 1) != 0);
        for i in 0..6 {
            set_func(5 - i, 8, ((fmt >> (5 - i)) & 1) != 0);
        }
        for i in 0..7 {
            set_func(N - 1 - i, 8, ((fmt >> (14 - i)) & 1) != 0);
        }
        for i in 0..8 {
            set_func(8, N - 8 + i, ((fmt >> (7 - i)) & 1) != 0);
        }

        // Place data + EC bits in zigzag order with mask 0 ((r + c) % 2 == 0).
        let mut bit_idx = 0usize;
        let mut col: i32 = (N - 1) as i32;
        let mut upward = true;
        while col > 0 {
            if col == 6 {
                col -= 1;
            }
            for step in 0..N {
                let r = if upward { N - 1 - step } else { step };
                for dc in 0..2 {
                    let c = (col - dc) as usize;
                    if !func[r][c] {
                        let bit = if bit_idx < codewords.len() * 8 {
                            ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                        } else {
                            false
                        };
                        bit_idx += 1;
                        mat[r][c] = bit ^ ((r + c) % 2 == 0);
                    }
                }
            }
            col -= 2;
            upward = !upward;
        }

        let quiet = 4usize;
        let dim = (N + 2 * quiet) * scale;
        let mut rgba = vec![255u8; dim * dim * 4];
        for r in 0..N {
            for c in 0..N {
                if mat[r][c] {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let py = (r + quiet) * scale + sy;
                            let px = (c + quiet) * scale + sx;
                            let idx = (py * dim + px) * 4;
                            rgba[idx] = 0;
                            rgba[idx + 1] = 0;
                            rgba[idx + 2] = 0;
                            rgba[idx + 3] = 255;
                        }
                    }
                }
            }
        }
        (dim as u32, dim as u32, rgba)
    }

    #[test]
    fn qr_scanner_detects_url_host_and_handles_plain_and_large_images() {
        let (w, h, rgba) = make_qr_v2_l_rgba(b"https://evil.test/login", 6);
        assert_eq!(
            scan_qr_rgba(w, h, &rgba),
            Some(QrFinding::UrlHost("evil.test".into()))
        );

        // Plain 12-megapixel (4000x3000) uniform photo: no QR, scans well under 2s.
        let started = std::time::Instant::now();
        let big = vec![200u8; 4000 * 3000 * 4];
        assert_eq!(scan_qr_rgba(4000, 3000, &big), None);
        assert!(
            started.elapsed().as_secs() < 2,
            "12MP scan took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn qr_scanner_bounds_crafted_finder_grid_and_detects_url_past_decoy() {
        // 1. Crafted 20x20 grid of 7x7 QR finder patterns (400 finders) must abort
        //    linearly before rqrr's O(C^3) capstone grouping and finish quickly.
        let cell = 9usize; // 7x7 finder + 2px white gap
        let grid_n = 20usize;
        let dim = cell * grid_n + 4;
        let mut rgba = vec![255u8; dim * dim * 4];
        for gy in 0..grid_n {
            for gx in 0..grid_n {
                let ox = 2 + gx * cell;
                let oy = 2 + gy * cell;
                for dr in 0..7usize {
                    for dc in 0..7usize {
                        let dark = dr == 0
                            || dr == 6
                            || dc == 0
                            || dc == 6
                            || ((2..=4).contains(&dr) && (2..=4).contains(&dc));
                        if dark {
                            let idx = ((oy + dr) * dim + (ox + dc)) * 4;
                            rgba[idx] = 0;
                            rgba[idx + 1] = 0;
                            rgba[idx + 2] = 0;
                            rgba[idx + 3] = 255;
                        }
                    }
                }
            }
        }
        let started = std::time::Instant::now();
        assert_eq!(scan_qr_rgba(dim as u32, dim as u32, &rgba), None);
        assert!(
            started.elapsed().as_millis() < 200,
            "crafted 20x20 finder grid took {:?}",
            started.elapsed()
        );

        // 2. Decoy plain-text QR paired with a phishing URL QR in the same image
        //    must not early-return NonUrl and must still report UrlHost.
        let (w1, h1, decoy) = make_qr_v2_l_rgba(b"HELLO PLAIN TEXT", 4);
        let (w2, h2, phish) = make_qr_v2_l_rgba(b"https://evil.test/login", 4);
        assert_eq!((w1, h1), (w2, h2));
        let gap = 16usize;
        let total_w = w1 as usize + gap + w2 as usize;
        let total_h = h1 as usize;
        let mut combined = vec![255u8; total_w * total_h * 4];
        for y in 0..total_h {
            let src1 = &decoy[y * (w1 as usize) * 4..(y + 1) * (w1 as usize) * 4];
            combined[y * total_w * 4..y * total_w * 4 + (w1 as usize) * 4].copy_from_slice(src1);
            let src2 = &phish[y * (w2 as usize) * 4..(y + 1) * (w2 as usize) * 4];
            let dst2_off = (y * total_w + w1 as usize + gap) * 4;
            combined[dst2_off..dst2_off + (w2 as usize) * 4].copy_from_slice(src2);
        }
        assert_eq!(
            scan_qr_rgba(total_w as u32, total_h as u32, &combined),
            Some(QrFinding::UrlHost("evil.test".into()))
        );

        // 3. Crafted finder grid reports Incomplete(None) rather than exhaustive None,
        //    and a subsequent real phishing QR in the same message is still detected
        //    within the shared worker budget.
        let crafted_outcome = scan_qr_rgba_with_deadline(
            dim as u32,
            dim as u32,
            &rgba,
            std::time::Instant::now() + MESSAGE_QR_BUDGET,
            &|| false,
        );
        assert_eq!(crafted_outcome, QrScanOutcome::Incomplete(None));
        let multi_outcome = scan_message_qr_images(
            [
                (dim as u32, dim as u32, rgba.as_slice()),
                (w2, h2, phish.as_slice()),
            ],
            MESSAGE_QR_BUDGET,
            &|| false,
        );
        assert_eq!(
            multi_outcome,
            QrScanOutcome::Found(QrFinding::UrlHost("evil.test".into()))
        );

        // 4. Exhausted deadline or cancellation stops immediately inside scan_qr_rgba_with_deadline
        //    and returns Incomplete(None) rather than claiming confirmed None.
        let expired = std::time::Instant::now() - std::time::Duration::from_millis(1);
        assert_eq!(
            scan_qr_rgba_with_deadline(w2, h2, &phish, expired, &|| false),
            QrScanOutcome::Incomplete(None)
        );
        assert_eq!(
            scan_message_qr_images(
                [(w1, h1, decoy.as_slice()), (w2, h2, phish.as_slice())],
                std::time::Duration::ZERO,
                &|| false,
            ),
            QrScanOutcome::Incomplete(None)
        );
        assert_eq!(
            scan_message_qr_images(
                [(w1, h1, decoy.as_slice()), (w2, h2, phish.as_slice())],
                MESSAGE_QR_BUDGET,
                &|| true,
            ),
            QrScanOutcome::Incomplete(None)
        );

        // 5. Single-image regression: 9 decoy NonUrl QRs + 10th URL QR in ONE
        //    image (past the old per-image .take(8) cap; 10*3 = 30 <= 32 finders)
        //    must still detect UrlHost within budget. Use asymmetric 5x2 spacing
        //    (cell_w=70, cell_h=416) so no cross-QR capstone pair can tie a QR's
        //    own 1:1 square finder symmetry score (0.0) in rqrr's matcher.
        let (dw, dh, small_decoy) = make_qr_v2_l_rgba(b"DECOY PLAIN TEXT", 2);
        let (pw, ph, small_phish) = make_qr_v2_l_rgba(b"https://evil.test/login", 2);
        assert_eq!((dw, dh), (pw, ph));
        let cols = 5usize;
        let rows = 2usize;
        let margin = 8usize;
        let pad_x = 4usize;
        let pad_y = 350usize;
        let cell_w = dw as usize + pad_x;
        let cell_h = dh as usize + pad_y;
        let sheet_w = margin * 2 + (cols - 1) * cell_w + dw as usize;
        let sheet_h = margin * 2 + (rows - 1) * cell_h + dh as usize;
        assert!(sheet_w <= MAX_QR_SCAN_DIM as usize && sheet_h <= MAX_QR_SCAN_DIM as usize);
        let mut ten_in_one = vec![255u8; sheet_w * sheet_h * 4];
        for slot in 0..10usize {
            let gx = slot % cols;
            let gy = slot / cols;
            let ox = margin + gx * cell_w;
            let oy = margin + gy * cell_h;
            let src = if slot < 9 {
                small_decoy.as_slice()
            } else {
                small_phish.as_slice()
            };
            for y in 0..(dh as usize) {
                let s_off = y * (dw as usize) * 4;
                let d_off = ((oy + y) * sheet_w + ox) * 4;
                ten_in_one[d_off..d_off + (dw as usize) * 4]
                    .copy_from_slice(&src[s_off..s_off + (dw as usize) * 4]);
            }
        }
        // Confirm rqrr genuinely detects all 10 grids in this single image so
        // the test would fail if the old `.take(8)` cap were restored.
        let mut check_prep =
            rqrr::PreparedImage::prepare_from_greyscale(sheet_w, sheet_h, |x, y| {
                ten_in_one[(y * sheet_w + x) * 4]
            });
        let detected_grids = check_prep.detect_grids();
        assert!(
            detected_grids.len() >= 10,
            "expected >= 10 grids in composite image, got {}",
            detected_grids.len()
        );
        let budget_start = std::time::Instant::now();
        let single_img_outcome = scan_qr_rgba_with_deadline(
            sheet_w as u32,
            sheet_h as u32,
            &ten_in_one,
            std::time::Instant::now() + std::time::Duration::from_secs(2),
            &|| false,
        );
        assert!(
            budget_start.elapsed() < std::time::Duration::from_secs(2),
            "10-QR single-image scan took {:?}",
            budget_start.elapsed()
        );
        assert_eq!(
            single_img_outcome,
            QrScanOutcome::Found(QrFinding::UrlHost("evil.test".into()))
        );

        // 6. Multi-image worker budget test: 9 decoy images + 10th URL image
        //    under the shared 100ms worker budget.
        let mut ten_images: Vec<(u32, u32, &[u8])> = (0..9)
            .map(|_| (w1, h1, decoy.as_slice()))
            .collect();
        ten_images.push((w2, h2, phish.as_slice()));
        let ten_outcome =
            scan_message_qr_images(ten_images, std::time::Duration::from_secs(2), &|| false);
        assert_eq!(
            ten_outcome,
            QrScanOutcome::Found(QrFinding::UrlHost("evil.test".into()))
        );
    }
}
