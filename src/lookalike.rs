//! Look-alike (IDN homograph / confusable) detection and brand display-name
//! impersonation checks (SEC-05 and SEC-22).
//!
//! Design goals:
//! - Detect mixed confusable scripts within a single host label (Latin mixed
//!   with Cyrillic, Greek, Armenian, or Cherokee).
//! - Detect whole-script confusable IDNs whose skeleton matches a well-known
//!   brand or a domain the user already writes to.
//! - Show IDN senders and hosts in both Unicode and Punycode forms, e.g.
//!   `bücher.de (xn--bcher-kva.de)`.
//! - Detect display names using look-alike characters to mimic an existing
//!   contact when the sender address is unknown.
//! - Detect well-known brand names used as a sender display name on an
//!   unrelated domain when the mail is not signed by that brand.
//! - Never false-flag genuine Arabic, Hebrew, CJK, Korean, Devanagari,
//!   single-script Cyrillic/Greek, or accented Latin (e.g. `bücher.de`)
//!   names and domains.

use unicode_normalization::UnicodeNormalization;
use unicode_script::{Script, UnicodeScript};

/// Why a host was flagged as a look-alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookalikeReason {
    /// A single DNS label mixes confusable scripts (e.g. Latin + Cyrillic).
    MixedScript,
    /// An IDN's confusable skeleton matches a well-known brand's domain.
    ConfusableBrand,
    /// An IDN's confusable skeleton matches a domain the user writes to.
    ConfusableKnownDomain,
}

/// A flagged look-alike host formatted with both Unicode and Punycode forms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LookalikeHost {
    pub display: String,
    pub reason: LookalikeReason,
}

/// Reading-pane look-alike info-bar payload (info-only; never blocks mail).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LookalikeFinding {
    pub kind: &'static str,
    pub target: String,
}

fn is_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

fn strip_format_chars(s: &str) -> String {
    s.chars().filter(|&c| !is_format_char(c)).collect()
}

/// Returns `(unicode, ascii)` forms for a domain host, or `None` for IP
/// literals and malformed hosts.
pub fn host_unicode_and_ascii(host: &str) -> Option<(String, String)> {
    let cleaned = strip_format_chars(host);
    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    let ascii = match url::Host::parse(trimmed).ok()? {
        url::Host::Domain(d) => d.trim_end_matches('.').to_ascii_lowercase(),
        url::Host::Ipv4(_) | url::Host::Ipv6(_) => return None,
    };
    if ascii.is_empty() {
        return None;
    }
    let (unicode_raw, _res) = idna::domain_to_unicode(&ascii);
    let unicode = unicode_raw.trim_end_matches('.').to_lowercase();
    if unicode.is_empty() {
        return None;
    }
    Some((unicode, ascii))
}

/// Formats an IDN host in both forms, e.g. `bücher.de (xn--bcher-kva.de)`.
/// Plain ASCII hosts are returned unchanged.
pub fn format_idn_host(host: &str) -> String {
    let cleaned = strip_format_chars(host);
    let trimmed = cleaned.trim().trim_end_matches('.');
    match host_unicode_and_ascii(trimmed) {
        Some((unicode, ascii)) if unicode != ascii => format!("{unicode} ({ascii})"),
        Some((_, ascii)) => ascii,
        None => trimmed.to_owned(),
    }
}

/// Formats an email address so IDN domains show both Unicode and Punycode
/// forms, e.g. `info@bücher.de (xn--bcher-kva.de)`. Plain ASCII addresses are
/// returned unchanged.
pub fn format_sender_address(address: &str) -> String {
    let cleaned = strip_format_chars(address);
    let trimmed = cleaned.trim();
    let Some((local, domain)) = trimmed.rsplit_once('@') else {
        return trimmed.to_owned();
    };
    if local.is_empty() || domain.is_empty() {
        return trimmed.to_owned();
    }
    match host_unicode_and_ascii(domain) {
        Some((unicode, ascii)) if unicode != ascii => {
            format!("{local}@{unicode} ({ascii})")
        }
        _ => trimmed.to_owned(),
    }
}

/// Maps single Unicode characters that are visual look-alikes of ASCII Latin
/// letters (UTS #39 confusable subset for Cyrillic, Greek, Armenian, Cherokee,
/// IPA / Latin extensions, and Roman numerals) to their ASCII Latin skeleton.
///
/// Genuine Arabic, Hebrew, CJK, Hangul, Devanagari, and Latin letters with
/// diacritics (such as `ü`, `é`, `ñ`) are deliberately NOT mapped to plain
/// ASCII so they never trigger false look-alike warnings.
fn confusable_to_latin(c: char) -> Option<&'static str> {
    match c {
        // Cyrillic lowercase & uppercase homoglyphs
        '\u{0430}' | '\u{0410}' => Some("a"), // а А
        '\u{0412}' => Some("b"),              // В (uppercase)
        '\u{0441}' | '\u{0421}' => Some("c"), // с С
        '\u{0501}' | '\u{0500}' => Some("d"), // ԁ Ԁ
        '\u{0435}' | '\u{0415}' => Some("e"), // е Е
        '\u{04BB}' | '\u{041D}' => Some("h"), // һ Н
        '\u{0456}' | '\u{0406}' => Some("i"), // і І
        '\u{0458}' | '\u{0408}' => Some("j"), // ј Ј
        '\u{043A}' | '\u{041A}' => Some("k"), // к К
        '\u{04CF}' | '\u{04C0}' => Some("l"), // ӏ Ӏ (palochka)
        '\u{041C}' => Some("m"),              // М (uppercase)
        '\u{043E}' | '\u{041E}' => Some("o"), // о О
        '\u{0440}' | '\u{0420}' => Some("p"), // р Р
        '\u{051B}' | '\u{051A}' => Some("q"), // ԛ Ԛ
        '\u{0455}' | '\u{0405}' => Some("s"), // ѕ Ѕ
        '\u{0422}' => Some("t"),              // Т (uppercase)
        '\u{0475}' | '\u{0474}' => Some("v"), // ѵ Ѵ
        '\u{051D}' | '\u{051C}' => Some("w"), // ԝ Ԝ
        '\u{0445}' | '\u{0425}' => Some("x"), // х Х
        '\u{0443}' | '\u{0423}' | '\u{04AF}' | '\u{04AE}' => Some("y"), // у У ү Ү
        '\u{04D5}' => Some("ae"),             // ӕ

        // Greek lowercase & uppercase homoglyphs
        '\u{03B1}' | '\u{0391}' => Some("a"), // α Α
        '\u{0392}' => Some("b"),              // Β
        '\u{03C2}' => Some("c"),              // ς
        '\u{03B5}' | '\u{0395}' => Some("e"), // ε Ε
        '\u{0397}' => Some("h"),              // Η
        '\u{03B9}' | '\u{0399}' => Some("i"), // ι Ι
        '\u{03BA}' | '\u{039A}' => Some("k"), // κ Κ
        '\u{039C}' => Some("m"),              // Μ
        '\u{039D}' => Some("n"),              // Ν
        '\u{03BD}' => Some("v"),              // ν
        '\u{03BF}' | '\u{039F}' => Some("o"), // ο Ο
        '\u{03C1}' | '\u{03A1}' => Some("p"), // ρ Ρ
        '\u{03C4}' | '\u{03A4}' => Some("t"), // τ Τ
        '\u{03C5}' => Some("u"),              // υ
        '\u{03A5}' => Some("y"),              // Υ
        '\u{03C7}' | '\u{03A7}' => Some("x"), // χ Χ
        '\u{03C9}' => Some("w"),              // ω
        '\u{0396}' => Some("z"),              // Ζ

        // Armenian homoglyphs
        '\u{0561}' => Some("a"),              // ա
        '\u{0581}' => Some("g"),              // ց
        '\u{0570}' => Some("h"),              // հ
        '\u{056C}' => Some("l"),              // լ
        '\u{0578}' => Some("n"),              // ո
        '\u{0585}' | '\u{0555}' => Some("o"), // օ Օ
        '\u{0584}' => Some("p"),              // ք
        '\u{0563}' => Some("q"),              // գ
        '\u{057D}' => Some("u"),              // ս
        '\u{057E}' => Some("v"),              // վ

        // Cherokee look-alikes commonly used in homograph attacks
        '\u{13AA}' => Some("a"), // Ꭺ
        '\u{13F4}' => Some("b"), // Ᏼ
        '\u{13DF}' => Some("c"), // Ꮯ
        '\u{13A0}' => Some("d"), // Ꭰ
        '\u{13AC}' => Some("e"), // Ꭼ
        '\u{13BB}' => Some("h"), // Ꮋ
        '\u{13B3}' => Some("w"), // Ꮃ
        '\u{13C3}' => Some("z"), // Ꮓ

        // Latin extensions, IPA, and letterlike symbols
        '\u{0131}' => Some("i"),                           // ı (dotless i)
        '\u{0237}' => Some("j"),                           // ȷ (dotless j)
        '\u{0261}' => Some("g"),                           // ɡ (script g)
        '\u{026A}' => Some("i"),                           // ɪ
        '\u{0280}' => Some("r"),                           // ʀ
        '\u{1D04}' => Some("c"),                           // ᴄ
        '\u{1D0F}' => Some("o"),                           // ᴏ
        '\u{1D18}' => Some("p"),                           // ᴘ
        '\u{2113}' | '\u{217C}' | '\u{216C}' => Some("l"), // ℓ ⅼ Ⅼ
        '\u{2170}' | '\u{2160}' => Some("i"),              // ⅰ Ⅰ
        '\u{2174}' | '\u{2164}' => Some("v"),              // ⅴ Ⅴ
        '\u{2179}' | '\u{2169}' => Some("x"),              // ⅹ Ⅹ
        '\u{217D}' | '\u{216D}' => Some("c"),              // ⅽ Ⅽ
        '\u{217E}' | '\u{216E}' => Some("d"),              // ⅾ Ⅾ
        '\u{217F}' | '\u{216F}' => Some("m"),              // ⅿ Ⅿ
        _ => None,
    }
}

/// Computes a confusable skeleton for `s`:
/// - strips invisible format/bidi characters,
/// - applies NFKC (collapsing fullwidth and mathematical alphanumeric spoof
///   letters like `𝐩𝐚𝐲𝐩𝐚𝐥` or `ｐａｙｐａｌ`, while preserving composed Latin
///   diacritics like `ü` as `ü` rather than stripping the diaeresis!),
/// - maps confusable Cyrillic/Greek/Armenian/Cherokee/letterlike characters to
///   ASCII Latin,
/// - lowercases the result.
pub fn skeleton(s: &str) -> String {
    let cleaned = strip_format_chars(s);
    let mut out = String::with_capacity(cleaned.len());
    for c in cleaned.nfkc() {
        if let Some(mapped) = confusable_to_latin(c) {
            out.push_str(mapped);
        } else {
            for lc in c.to_lowercase() {
                if let Some(mapped) = confusable_to_latin(lc) {
                    out.push_str(mapped);
                } else {
                    out.push(lc);
                }
            }
        }
    }
    out
}

/// Normalizes a display name into a whitespace-collapsed confusable skeleton
/// for contact comparison.
pub fn name_skeleton(name: &str) -> String {
    let skel = skeleton(name);
    skel.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normalizes a display name for exact-spelling negative control:
/// NFC-composes combining marks, Unicode-lowercases, and collapses whitespace,
/// without mapping confusable scripts to Latin or stripping invisible format
/// characters.
pub fn normalized_display_name(name: &str) -> String {
    let nfc: String = name.nfc().collect();
    nfc.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_confusable_bicameral_script(s: Script) -> bool {
    matches!(
        s,
        Script::Latin | Script::Cyrillic | Script::Greek | Script::Armenian | Script::Cherokee
    )
}

/// True if a single DNS label mixes confusable scripts (at least two distinct
/// scripts from `{Latin, Cyrillic, Greek, Armenian, Cherokee}`).
///
/// Single-script labels (Latin including `bücher`, pure Cyrillic `почта`,
/// pure Greek `ελλάδα`, pure Arabic `موقع`, Hebrew, CJK, Japanese Han+Kana,
/// Korean Han+Hangul, and even Arabic+Latin labels) all return `false`.
pub fn label_has_mixed_confusable_scripts(label: &str) -> bool {
    let mut first: Option<Script> = None;
    for c in label.chars() {
        let s = c.script();
        if matches!(s, Script::Common | Script::Inherited | Script::Unknown) {
            continue;
        }
        if !is_confusable_bicameral_script(s) {
            continue;
        }
        match first {
            None => first = Some(s),
            Some(prev) if prev != s => return true,
            _ => {}
        }
    }
    false
}

/// True if a display name contains visual look-alike characters (mixed
/// confusable scripts within a word, or mathematical/fullwidth/confusable
/// letters that map to ASCII Latin differently from the lowercased input).
///
/// Plain English, plain Arabic, plain Hebrew, plain CJK, and ordinary
/// non-confusable names return `false`.
pub fn has_lookalike_chars(text: &str) -> bool {
    let cleaned = strip_format_chars(text);
    for word in cleaned.split_whitespace() {
        if label_has_mixed_confusable_scripts(word) {
            return true;
        }
    }
    for c in cleaned.chars() {
        if confusable_to_latin(c).is_some() {
            return true;
        }
        // Fullwidth Latin or mathematical alphanumeric spoof characters.
        let cp = c as u32;
        if (0xFF21..=0xFF3A).contains(&cp)
            || (0xFF41..=0xFF5A).contains(&cp)
            || (0x1D400..=0x1D7FF).contains(&cp)
        {
            return true;
        }
    }
    false
}

struct BrandEntry {
    /// Display name shown in warnings.
    display: &'static str,
    /// Registrable label(s) / tokens matched in host skeletons & display names.
    tokens: &'static [&'static str],
    /// Official registrable domains allowed to use this brand name.
    domains: &'static [&'static str],
    /// When true, the brand name is also an ordinary word or personal name
    /// (e.g. "Chase", "Apple", "Amazon") so in display names it is flagged only
    /// when used alone or paired with an official/service keyword.
    needs_context_in_display_name: bool,
}

const BRANDS: &[BrandEntry] = &[
    BrandEntry {
        display: "PayPal",
        tokens: &["paypal"],
        domains: &["paypal.com", "paypal.me", "paypal-communication.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Microsoft",
        tokens: &["microsoft", "outlook", "office365"],
        domains: &[
            "microsoft.com",
            "outlook.com",
            "office.com",
            "office365.com",
            "live.com",
            "hotmail.com",
            "msn.com",
            "microsoftonline.com",
        ],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Google",
        tokens: &["google", "gmail"],
        domains: &["google.com", "gmail.com", "googlemail.com", "youtube.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Apple",
        tokens: &["apple"],
        domains: &["apple.com", "icloud.com", "me.com"],
        needs_context_in_display_name: true,
    },
    BrandEntry {
        display: "iCloud",
        tokens: &["icloud"],
        domains: &["icloud.com", "apple.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Amazon",
        tokens: &["amazon"],
        domains: &[
            "amazon.com",
            "amazon.co.uk",
            "amazon.de",
            "amazon.fr",
            "amazon.es",
            "amazon.it",
            "amazon.ca",
            "amazon.co.jp",
            "amazon.in",
            "amazon.com.au",
            "amazon.sa",
            "amazon.ae",
            "amazon.eg",
            "amazon.nl",
            "amazon.se",
            "amazon.pl",
        ],
        needs_context_in_display_name: true,
    },
    BrandEntry {
        display: "Netflix",
        tokens: &["netflix"],
        domains: &["netflix.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Facebook",
        tokens: &["facebook"],
        domains: &["facebook.com", "facebookmail.com", "meta.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Instagram",
        tokens: &["instagram"],
        domains: &["instagram.com", "facebookmail.com", "meta.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "WhatsApp",
        tokens: &["whatsapp"],
        domains: &["whatsapp.com", "meta.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "LinkedIn",
        tokens: &["linkedin"],
        domains: &["linkedin.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "GitHub",
        tokens: &["github"],
        domains: &["github.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Dropbox",
        tokens: &["dropbox"],
        domains: &["dropbox.com", "dropboxmail.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "DocuSign",
        tokens: &["docusign"],
        domains: &["docusign.com", "docusign.net"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Adobe",
        tokens: &["adobe"],
        domains: &["adobe.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Stripe",
        tokens: &["stripe"],
        domains: &["stripe.com"],
        needs_context_in_display_name: true,
    },
    BrandEntry {
        display: "Coinbase",
        tokens: &["coinbase"],
        domains: &["coinbase.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Binance",
        tokens: &["binance"],
        domains: &["binance.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Chase",
        tokens: &["chase"],
        domains: &["chase.com", "jpmorgan.com", "jpmchase.com"],
        needs_context_in_display_name: true,
    },
    BrandEntry {
        display: "Bank of America",
        tokens: &["bankofamerica"],
        domains: &["bankofamerica.com", "bofa.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Wells Fargo",
        tokens: &["wellsfargo"],
        domains: &["wellsfargo.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Citibank",
        tokens: &["citibank"],
        domains: &["citi.com", "citibank.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "American Express",
        tokens: &["americanexpress"],
        domains: &["americanexpress.com", "aexp.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "HSBC",
        tokens: &["hsbc"],
        domains: &["hsbc.com", "hsbc.co.uk"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Barclays",
        tokens: &["barclays"],
        domains: &["barclays.co.uk", "barclays.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "DHL",
        tokens: &["dhl"],
        domains: &["dhl.com", "dhl.de"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "FedEx",
        tokens: &["fedex"],
        domains: &["fedex.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Proton",
        tokens: &["protonmail"],
        domains: &["proton.me", "protonmail.com", "proton.ch"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "eBay",
        tokens: &["ebay"],
        domains: &["ebay.com", "ebay.co.uk", "ebay.de"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Shopify",
        tokens: &["shopify"],
        domains: &["shopify.com"],
        needs_context_in_display_name: false,
    },
    BrandEntry {
        display: "Cloudflare",
        tokens: &["cloudflare"],
        domains: &["cloudflare.com"],
        needs_context_in_display_name: false,
    },
];

const BRAND_CONTEXT_WORDS: &[&str] = &[
    "support",
    "security",
    "account",
    "accounts",
    "billing",
    "team",
    "service",
    "services",
    "alert",
    "alerts",
    "verify",
    "verification",
    "help",
    "helpdesk",
    "admin",
    "notification",
    "notifications",
    "pay",
    "payment",
    "payments",
    "id",
    "store",
    "prime",
    "bank",
    "banking",
    "card",
    "delivery",
    "order",
    "orders",
    "customer",
    "care",
    "center",
    "official",
    "noreply",
    "no-reply",
    "الدعم",
    "الأمان",
    "الحساب",
    "الفواتير",
    "فريق",
    "خدمة",
    "تنبيه",
];

fn registrable_ascii(ascii_host: &str) -> String {
    psl::domain_str(ascii_host)
        .map(str::to_owned)
        .unwrap_or_else(|| ascii_host.to_owned())
}

fn brand_owns_domain(brand: &BrandEntry, domain: &str) -> bool {
    let reg = registrable_ascii(domain);
    brand.domains.iter().any(|&official| reg == official)
}

/// Checks if `host` (Unicode or Punycode) is a look-alike host:
/// 1. Any label mixes confusable scripts (e.g. Latin + Cyrillic/Greek/Armenian).
/// 2. An IDN whose registrable domain's SLD skeleton matches a bundled top
///    brand while the host does not belong to that brand.
/// 3. An IDN whose registrable domain skeleton matches a domain the user
///    already writes to (`known_domain_match(skeleton_reg_domain, ascii_reg_domain)`).
///
/// Returns `None` for legitimate single-script IDNs (`bücher.de`,
/// `موقع.السعودية`, `почта.рф`, `ελλάδα.gr`, `例え.jp`, `한국.kr`, etc.) and
/// normal ASCII hosts (`paypal.com`).
pub fn lookalike_host(
    host: &str,
    known_domain_match: impl FnOnce(&str, &str) -> bool,
) -> Option<LookalikeHost> {
    let (unicode, ascii) = host_unicode_and_ascii(host)?;
    let display = if unicode != ascii {
        format!("{unicode} ({ascii})")
    } else {
        ascii.clone()
    };

    // 1. Mixed confusable scripts inside any single label.
    for label in unicode.split('.') {
        if label_has_mixed_confusable_scripts(label) {
            return Some(LookalikeHost {
                display,
                reason: LookalikeReason::MixedScript,
            });
        }
    }

    // Whole-script confusable checks apply only to IDNs (`unicode != ascii`).
    if unicode == ascii {
        return None;
    }

    let ascii_reg = registrable_ascii(&ascii);
    let (unicode_reg_raw, _) = idna::domain_to_unicode(&ascii_reg);
    let unicode_reg = unicode_reg_raw.trim_end_matches('.').to_lowercase();
    // Whole-script confusable checks apply only when the registrable domain
    // itself is an IDN (not an ASCII registrable domain under an IDN subdomain
    // such as `أخبار.chase.org`).
    if unicode_reg == ascii_reg {
        return None;
    }
    let sld_unicode = unicode_reg.split('.').next().unwrap_or("");
    let sld_skel = skeleton(sld_unicode);

    // 2. Whole-script confusable of a bundled top brand.
    // Only flag when the registrable label itself uses non-ASCII confusable
    // letters (not when the SLD is already literal ASCII).
    if !sld_unicode.is_ascii() && !sld_skel.is_empty() && sld_skel.is_ascii() {
        for brand in BRANDS {
            if brand.tokens.contains(&sld_skel.as_str()) && !brand_owns_domain(brand, &ascii_reg) {
                return Some(LookalikeHost {
                    display,
                    reason: LookalikeReason::ConfusableBrand,
                });
            }
        }
    }

    // 3. Skeleton matches a domain the user already writes to.
    let reg_skel = skeleton(&unicode_reg);
    if !reg_skel.is_empty() && known_domain_match(&reg_skel, &ascii_reg) {
        return Some(LookalikeHost {
            display,
            reason: LookalikeReason::ConfusableKnownDomain,
        });
    }

    None
}

/// Computes the registrable domain's `(skeleton, ascii)` pair for indexing
/// known correspondent/contact domains.
pub fn domain_skeleton_and_ascii(host: &str) -> Option<(String, String)> {
    let (_, ascii) = host_unicode_and_ascii(host)?;
    let ascii_reg = registrable_ascii(&ascii);
    let (unicode_reg_raw, _) = idna::domain_to_unicode(&ascii_reg);
    let unicode_reg = unicode_reg_raw.trim_end_matches('.').to_lowercase();
    let skel = skeleton(&unicode_reg);
    (!skel.is_empty()).then_some((skel, ascii_reg))
}

/// Checks if a sender's display name impersonates a well-known brand on an
/// unrelated domain without a matching DKIM signature (SEC-22).
///
/// Returns `Some(brand_display_name)` when flagged, or `None` when the sender
/// domain or `signed_domain` belongs to that brand or when no brand is
/// impersonated.
pub fn brand_impersonated(
    display_name: &str,
    sender_address: &str,
    signed_domain: Option<&str>,
) -> Option<&'static str> {
    let cleaned = strip_format_chars(display_name);
    if cleaned.trim().is_empty() {
        return None;
    }
    let sender_domain = sender_address
        .trim()
        .rsplit_once('@')
        .and_then(|(_, d)| host_unicode_and_ascii(d))
        .map(|(_, a)| registrable_ascii(&a));
    let signed_reg = signed_domain
        .and_then(host_unicode_and_ascii)
        .map(|(_, a)| registrable_ascii(&a));

    // Normalize display name via skeleton so look-alike brand names
    // (e.g. "PаyPal Support") are also caught.
    let skel = skeleton(&cleaned);
    let words: Vec<&str> = skel
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return None;
    }
    let joined_no_space = words.join("");

    // Multi-word brand phrases.
    let phrase_match = |brand: &BrandEntry| -> bool {
        match brand.display {
            "Bank of America" => {
                words.windows(3).any(|w| w == ["bank", "of", "america"])
                    || joined_no_space.contains("bankofamerica")
            }
            "Wells Fargo" => {
                words.windows(2).any(|w| w == ["wells", "fargo"]) || words.contains(&"wellsfargo")
            }
            "American Express" => {
                words.windows(2).any(|w| w == ["american", "express"])
                    || words.contains(&"americanexpress")
            }
            "Proton" => {
                words.contains(&"protonmail") || words.windows(2).any(|w| w == ["proton", "mail"])
            }
            _ => false,
        }
    };

    let has_context = words.len() == 1 || words.iter().any(|w| BRAND_CONTEXT_WORDS.contains(w));

    for brand in BRANDS {
        let matched = phrase_match(brand)
            || brand
                .tokens
                .iter()
                .any(|tok| words.iter().any(|w| w == tok));
        if !matched {
            continue;
        }
        if brand.needs_context_in_display_name && !has_context {
            continue;
        }
        let sender_ok = sender_domain
            .as_deref()
            .is_some_and(|d| brand_owns_domain(brand, d));
        let signed_ok = signed_reg
            .as_deref()
            .is_some_and(|d| brand_owns_domain(brand, d));
        if !sender_ok && !signed_ok {
            return Some(brand.display);
        }
    }
    None
}

/// Checks if a display name uses look-alike characters to mimic one of the
/// user's contacts when the sender address is unknown (SEC-05).
pub fn display_name_matches_contact_lookalike<'a>(
    display_name: &str,
    is_known_address: bool,
    contact_names: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    if is_known_address || !has_lookalike_chars(display_name) {
        return None;
    }
    let target = name_skeleton(display_name);
    if target.is_empty() {
        return None;
    }
    let sender_norm = normalized_display_name(display_name);
    for contact in contact_names {
        let trimmed = contact.trim();
        if trimmed.is_empty() {
            continue;
        }
        if name_skeleton(trimmed) == target && normalized_display_name(trimmed) != sender_norm {
            return Some(trimmed.to_owned());
        }
    }
    None
}

/// Extracts hosts from `http://` / `https://` URLs inside HTML `href`
/// attributes and (when HTML is empty) plain text, returning the first
/// look-alike host found.
pub fn first_lookalike_link(
    html: &str,
    plain: &str,
    known_domain_match: impl Fn(&str, &str) -> bool,
) -> Option<LookalikeHost> {
    if !html.is_empty() {
        let mut rest = html;
        let mut checked = 0usize;
        while let Some(pos) = find_ascii_ci(rest, "href") {
            if checked >= 512 {
                break;
            }
            rest = &rest[pos + 4..];
            let trimmed = rest.trim_start();
            let Some(after_eq) = trimmed.strip_prefix('=') else {
                continue;
            };
            let after_eq = after_eq.trim_start();
            let (raw_url, next) = if let Some(q) = after_eq.strip_prefix('"') {
                match q.find('"') {
                    Some(end) => (&q[..end], &q[end + 1..]),
                    None => break,
                }
            } else if let Some(q) = after_eq.strip_prefix('\'') {
                match q.find('\'') {
                    Some(end) => (&q[..end], &q[end + 1..]),
                    None => break,
                }
            } else {
                let end = after_eq
                    .find(|c: char| c.is_whitespace() || c == '>')
                    .unwrap_or(after_eq.len());
                (&after_eq[..end], &after_eq[end..])
            };
            rest = next;
            checked += 1;
            if let Some(host) = extract_url_host(raw_url) {
                if let Some(hit) = lookalike_host(&host, |s, a| known_domain_match(s, a)) {
                    return Some(hit);
                }
            }
        }
    } else if !plain.is_empty() {
        let mut checked = 0usize;
        for token in plain.split_whitespace() {
            if checked >= 512 {
                break;
            }
            let cleaned = token.trim_matches(|c: char| {
                matches!(
                    c,
                    '<' | '>' | '(' | ')' | '[' | ']' | '"' | '\'' | ',' | ';' | '.'
                )
            });
            if cleaned
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                || cleaned
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            {
                checked += 1;
                if let Some(host) = extract_url_host(cleaned) {
                    if let Some(hit) = lookalike_host(&host, |s, a| known_domain_match(s, a)) {
                        return Some(hit);
                    }
                }
            }
        }
    }
    None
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

fn extract_url_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let decoded = trimmed.replace("&amp;", "&");
    let parsed = url::Url::parse(&decoded).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    parsed.host_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_script_homographs_are_flagged() {
        // Cyrillic 'а' (U+0430) in paypal.com
        let hit = lookalike_host("p\u{0430}ypal.com", |_, _| false);
        assert!(hit.is_some(), "mixed Latin+Cyrillic paypal must be flagged");
        let hit = hit.unwrap();
        assert_eq!(hit.reason, LookalikeReason::MixedScript);
        assert!(
            hit.display.contains("xn--"),
            "display must include punycode: {}",
            hit.display
        );

        // Punycode form of the exact same domain is also flagged.
        let puny = lookalike_host("xn--pypal-4ve.com", |_, _| false);
        assert!(puny.is_some(), "punycode mixed-script host must be flagged");

        // Greek omicron in google.com
        assert!(lookalike_host("g\u{03BF}\u{03BF}gle.com", |_, _| false).is_some());

        // Plain ASCII paypal.com is NOT flagged.
        assert!(lookalike_host("paypal.com", |_, _| false).is_none());
    }

    #[test]
    fn whole_script_confusable_of_brand_is_flagged() {
        // 100% Cyrillic: р (0440) а (0430) у (0443) р (0440) а (0430) ӏ (04CF)
        let cyrillic_paypal = "\u{0440}\u{0430}\u{0443}\u{0440}\u{0430}\u{04CF}.com";
        let hit = lookalike_host(cyrillic_paypal, |_, _| false);
        assert!(
            hit.is_some(),
            "whole-script Cyrillic paypal must be flagged"
        );
        assert_eq!(hit.unwrap().reason, LookalikeReason::ConfusableBrand);
    }

    #[test]
    fn known_domain_skeleton_match_is_flagged_only_when_different() {
        let (acme_skel, acme_ascii) = domain_skeleton_and_ascii("acme.com").unwrap();
        // Whole-script Cyrillic "асо.com" matching a user correspondent domain "aco.com"
        let (aco_skel, aco_ascii) = domain_skeleton_and_ascii("aco.com").unwrap();
        let spoof = "\u{0430}\u{0441}\u{043E}.com"; // Cyrillic а с о
        let hit = lookalike_host(spoof, |s, a| s == aco_skel && a != aco_ascii);
        assert!(hit.is_some());
        assert_eq!(hit.unwrap().reason, LookalikeReason::ConfusableKnownDomain);

        // Legitimate exact match to known domain is not flagged.
        assert!(lookalike_host("acme.com", |s, a| s == acme_skel && a != acme_ascii).is_none());
    }

    #[test]
    fn genuine_arabic_and_non_latin_domains_never_false_warn() {
        let legitimate_domains = [
            "bücher.de",
            "xn--bcher-kva.de",
            "café.fr",
            "münchen.de",
            "españa.es",
            // Real Arabic domains (both pure Arabic and Arabic label + ASCII TLD)
            "موقع.السعودية",
            "بريد.مصر",
            "مثال.إمارات",
            "موقع.com",
            "شركة24.com",
            "بريد-سريع.net",
            // Real Russian / Cyrillic (non-brand)
            "почта.рф",
            "президент.рф",
            // Real Greek (non-brand)
            "ελλάδα.gr",
            "παράδειγμα.ελ",
            // Real Japanese, Chinese, Korean, Hebrew, Devanagari
            "例え.jp",
            "メール郵便.jp",
            "例子.中国",
            "한국.kr",
            "דוגמה.il",
            "उदाहरण.भारत",
        ];
        for domain in legitimate_domains {
            assert!(
                lookalike_host(domain, |_, _| false).is_none(),
                "legitimate domain {domain} must NOT trigger a look-alike warning"
            );
        }
    }

    #[test]
    fn idn_formatting_shows_both_forms() {
        assert_eq!(format_idn_host("bücher.de"), "bücher.de (xn--bcher-kva.de)");
        assert_eq!(
            format_idn_host("xn--bcher-kva.de"),
            "bücher.de (xn--bcher-kva.de)"
        );
        assert_eq!(format_idn_host("example.com"), "example.com");

        assert_eq!(
            format_sender_address("info@bücher.de"),
            "info@bücher.de (xn--bcher-kva.de)"
        );
        assert_eq!(
            format_sender_address("info@xn--bcher-kva.de"),
            "info@bücher.de (xn--bcher-kva.de)"
        );
        assert_eq!(format_sender_address("ann@example.com"), "ann@example.com");
    }

    #[test]
    fn lookalike_link_flagged_even_when_text_equals_href() {
        let html = "<a href=\"https://p\u{0430}ypal.com\">https://p\u{0430}ypal.com</a>";
        let hit = first_lookalike_link(html, "", |_, _| false);
        assert!(
            hit.is_some(),
            "look-alike link must be flagged even when text == href"
        );
        assert!(hit.unwrap().display.contains("xn--"));

        // Legitimate Arabic and German links are NOT flagged.
        let arabic_html = "<a href=\"https://موقع.السعودية/help\">موقع.السعودية</a>";
        assert!(first_lookalike_link(arabic_html, "", |_, _| false).is_none());
        let german_html = "<a href=\"https://bücher.de/shop\">bücher.de</a>";
        assert!(first_lookalike_link(german_html, "", |_, _| false).is_none());

        // Plain-text Arabic paragraphs with multi-byte words never panic or false-warn.
        let arabic_plain =
            "مرحباً بكم في بريد، هذا تقرير المبيعات الشهري للمؤسسة https://موقع.السعودية/help";
        assert!(first_lookalike_link("", arabic_plain, |_, _| false).is_none());
    }

    #[test]
    fn contact_display_name_lookalike_only_when_unknown_address() {
        let contacts = ["Alice Smith", "أحمد محمد"];
        // Cyrillic 'А' (U+0410) in "Аlice Smith" from an unknown sender -> flagged.
        let spoof_name = "\u{0410}lice Smith";
        assert_eq!(
            display_name_matches_contact_lookalike(spoof_name, false, contacts),
            Some("Alice Smith".into())
        );
        // Same look-alike name when sender IS a known address -> NOT flagged.
        assert_eq!(
            display_name_matches_contact_lookalike(spoof_name, true, contacts),
            None
        );
        // Real Arabic name (no look-alike characters) from unknown address -> NOT flagged.
        assert_eq!(
            display_name_matches_contact_lookalike("أحمد محمد", false, contacts),
            None
        );
        // Plain Latin name (no look-alike characters) from unknown address -> NOT flagged.
        assert_eq!(
            display_name_matches_contact_lookalike("Alice Smith", false, contacts),
            None
        );
    }

    #[test]
    fn brand_impersonation_flags_unrelated_and_allows_real_brands_and_arabic_names() {
        assert_eq!(
            brand_impersonated("PayPal Support", "x@evil.test", None),
            Some("PayPal")
        );
        assert_eq!(
            brand_impersonated("P\u{0430}yPal Support", "x@evil.test", None),
            Some("PayPal")
        );
        assert_eq!(
            brand_impersonated("PayPal", "service@paypal.com", Some("paypal.com")),
            None
        );
        assert_eq!(
            brand_impersonated("PayPal", "bounce@mailer.test", Some("paypal.com")),
            None
        );
        assert_eq!(
            brand_impersonated("Apple Support", "phish@evil.test", None),
            Some("Apple")
        );
        // Real person named Chase Miller must NOT be flagged.
        assert_eq!(
            brand_impersonated("Chase Miller", "chase@miller.example", None),
            None
        );
        // Real Arabic names must NOT be flagged.
        assert_eq!(
            brand_impersonated("أحمد محمد", "ahmed@company.sa", None),
            None
        );
        assert_eq!(
            brand_impersonated("فريق الدعم الفني", "support@موقع.السعودية", None),
            None
        );
    }

    #[test]
    fn identical_cyrillic_and_greek_contact_names_do_not_false_flag() {
        let contacts = ["Анна", "Αλέξης", "Anna"];
        // Exact same Cyrillic and Greek spellings (including case/whitespace variations)
        // must NOT trigger a look-alike warning.
        assert_eq!(
            display_name_matches_contact_lookalike("Анна", false, contacts),
            None
        );
        assert_eq!(
            display_name_matches_contact_lookalike("  анна  ", false, contacts),
            None
        );
        assert_eq!(
            display_name_matches_contact_lookalike("Αλέξης", false, contacts),
            None
        );
        assert_eq!(
            display_name_matches_contact_lookalike("αλέξης", false, contacts),
            None
        );

        // Genuine cross-script spoofs MUST still be flagged:
        // Latin 'A' + Cyrillic 'нна' spoofing Cyrillic 'Анна'.
        assert_eq!(
            display_name_matches_contact_lookalike("A\u{043D}\u{043D}\u{0430}", false, contacts),
            Some("Анна".into())
        );
        // Cyrillic 'А' + Latin 'nna' spoofing Latin 'Anna'.
        assert_eq!(
            display_name_matches_contact_lookalike("\u{0410}nna", false, contacts),
            Some("Anna".into())
        );
        // Latin 'A' + Greek 'λέξης' spoofing Greek 'Αλέξης'.
        assert_eq!(
            display_name_matches_contact_lookalike("A\u{03BB}\u{03AD}\u{03BE}\u{03B7}\u{03C2}", false, contacts),
            Some("Αλέξης".into())
        );
    }

    #[test]
    fn arabic_subdomain_on_ascii_registrable_brand_domain_not_flagged() {
        // Legitimate Arabic subdomain on a literal ASCII registrable domain
        // must NOT report confusable letters.
        assert_eq!(lookalike_host("أخبار.chase.org", |_, _| false), None);
        assert_eq!(lookalike_host("أخبار.paypal.org", |_, _| false), None);
        assert_eq!(lookalike_host("chase.рф", |_, _| false), None);

        // Real confusable registrable label MUST still be flagged:
        // Mixed-script Cyrillic 'с' + Latin 'h' + Cyrillic 'а' + Latin 'se.org'.
        let mixed = lookalike_host("\u{0441}h\u{0430}se.org", |_, _| false);
        assert!(mixed.is_some());
        assert_eq!(mixed.unwrap().reason, LookalikeReason::MixedScript);

        // Whole-script Cyrillic confusable 'сһаѕе.org' -> ConfusableBrand.
        let whole = lookalike_host("\u{0441}\u{04BB}\u{0430}\u{0455}\u{0435}.org", |_, _| false);
        assert!(whole.is_some());
        assert_eq!(whole.unwrap().reason, LookalikeReason::ConfusableBrand);
    }
}
