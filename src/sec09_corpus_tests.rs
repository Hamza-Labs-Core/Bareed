//! SEC-09 regression corpus: locks in safe behaviour across every HTML
//! sanitising path (safe_html, picture_html, outgoing, print::render_message),
//! the 30-vector remote-picture gate, AMP exclusion, and hostile attachment
//! filenames.
use crate::{attachments, pictures, print, provider::mime};
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
use serde_json::json;
use std::cell::RefCell;
use std::collections::BTreeSet;

const SAFE_TAGS: &[&str] = &[
    "a", "b", "bdi", "blockquote", "br", "code", "dd", "div", "dl", "dt", "em", "h1", "h2", "h3",
    "h4", "h5", "h6", "hr", "i", "li", "ol", "p", "pre", "s", "small", "span", "strong", "sub",
    "sup", "table", "tbody", "td", "th", "thead", "tr", "u", "ul",
];
const OUTGOING_TAGS: &[&str] = &[
    "a", "b", "bdi", "blockquote", "br", "code", "dd", "div", "dl", "dt", "em", "font", "h1",
    "h2", "h3", "h4", "h5", "h6", "hr", "i", "img", "li", "ol", "p", "pre", "s", "small", "span",
    "strong", "sub", "sup", "table", "tbody", "td", "th", "thead", "tr", "u", "ul",
];
const PICTURE_TAGS: &[&str] = &[
    "a", "b", "bdi", "blockquote", "br", "center", "code", "dd", "div", "dl", "dt", "em", "font",
    "h1", "h2", "h3", "h4", "h5", "h6", "hr", "i", "img", "li", "ol", "p", "pre", "s", "small",
    "span", "strong", "sub", "sup", "table", "tbody", "td", "th", "thead", "tr", "u", "ul",
];

#[derive(Debug)]
struct TagInfo {
    name: String,
    attrs: Vec<(String, String)>,
}

fn collect_tags(html: &str) -> Vec<TagInfo> {
    struct Sink {
        tags: RefCell<Vec<TagInfo>>,
    }
    impl TokenSink for Sink {
        type Handle = ();
        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            if let Token::TagToken(tag) = token {
                if tag.kind == TagKind::StartTag {
                    let attrs = tag
                        .attrs
                        .iter()
                        .map(|a| (a.name.local.to_string(), a.value.to_string()))
                        .collect();
                    self.tags.borrow_mut().push(TagInfo {
                        name: tag.name.to_string(),
                        attrs,
                    });
                }
            }
            TokenSinkResult::Continue
        }
    }
    let sink = Sink {
        tags: RefCell::new(Vec::new()),
    };
    let input = BufferQueue::default();
    input.push_back(html.into());
    let tokenizer = Tokenizer::new(sink, Default::default());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.tags.into_inner()
}

fn check_outgoing_style_independently(payload: &str, out: &str, style: &str) {
    assert!(
        style.len() <= 512,
        "[outgoing] oversized style ({} bytes) in {out:?} for {payload:?}",
        style.len()
    );
    assert!(
        !style.chars().any(|c| c.is_control() || crate::bidi::is_bidi_control(c)),
        "[outgoing] control or bidi char in style={style:?} for {payload:?}"
    );
    let lower_all = style.to_ascii_lowercase();
    for forbidden in [
        "url(",
        "expression(",
        "@import",
        "/*",
        "*/",
        "\\",
        "!important",
        "data-reader",
        "\"",
        "'",
        "<",
        ">",
    ] {
        assert!(
            !lower_all.contains(forbidden),
            "[outgoing] forbidden CSS token {forbidden:?} in style={style:?} for {payload:?}"
        );
    }
    const ALLOWED_FONTS: &[&str] = &[
        "segoe ui",
        "arial",
        "calibri",
        "georgia",
        "times new roman",
        "verdana",
        "tahoma",
        "trebuchet ms",
        "courier new",
        "consolas",
        "amiri",
        "cairo",
        "noto naskh arabic",
        "noto sans arabic",
        "ibm plex sans arabic",
        "geeza pro",
        "sf pro",
        "helvetica neue",
        "helvetica",
        "roboto",
        "system-ui",
        "sans-serif",
        "serif",
        "monospace",
    ];
    let mut seen = BTreeSet::new();
    for decl in style.split(';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (prop, val) = trimmed.split_once(':').unwrap_or_else(|| {
            panic!("[outgoing] malformed CSS decl {trimmed:?} in {style:?} for {payload:?}")
        });
        let prop_l = prop.trim().to_ascii_lowercase();
        let val_t = val.trim();
        let val_l = val_t.to_ascii_lowercase();
        assert!(
            seen.insert(prop_l.clone()),
            "[outgoing] duplicate CSS property {prop_l:?} in {style:?} for {payload:?}"
        );
        match prop_l.as_str() {
            "color" | "background-color" => {
                let hex = val_t.strip_prefix('#').unwrap_or("");
                assert!(
                    hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
                    "[outgoing] invalid hex color {val_t:?} in {style:?} for {payload:?}"
                );
            }
            "font-family" => {
                assert!(
                    ALLOWED_FONTS.contains(&val_l.as_str()),
                    "[outgoing] disallowed font-family {val_t:?} in {style:?} for {payload:?}"
                );
            }
            "font-size" => {
                let ok_px = val_l
                    .strip_suffix("px")
                    .and_then(|n| n.parse::<u16>().ok())
                    .is_some_and(|n| (8..=72).contains(&n));
                let ok_pt = val_l
                    .strip_suffix("pt")
                    .and_then(|n| n.parse::<u16>().ok())
                    .is_some_and(|n| (6..=54).contains(&n));
                assert!(
                    ok_px || ok_pt,
                    "[outgoing] out-of-bounds font-size {val_t:?} in {style:?} for {payload:?}"
                );
            }
            "text-align" => {
                assert!(
                    matches!(
                        val_l.as_str(),
                        "left" | "center" | "right" | "justify" | "start" | "end"
                    ),
                    "[outgoing] disallowed text-align {val_t:?} in {style:?} for {payload:?}"
                );
            }
            "margin-left" | "margin-right" | "padding-left" | "padding-right" => {
                let ok = val_l
                    .strip_suffix("px")
                    .and_then(|n| n.parse::<u16>().ok())
                    .is_some_and(|n| n <= 320);
                assert!(
                    ok,
                    "[outgoing] out-of-bounds spacing {prop_l}:{val_t:?} in {style:?} for {payload:?}"
                );
            }
            // What the editor writes on the tables it sends.
            "border" => assert!(
                matches!(val_l.as_str(), "1px solid #dddddd" | "none"),
                "[outgoing] {payload:?}"
            ),
            "border-collapse" => assert_eq!(val_l, "collapse", "[outgoing] {payload:?}"),
            "padding" => {
                let ok = val_l
                    .strip_suffix("px")
                    .and_then(|n| n.parse::<u16>().ok())
                    .is_some_and(|n| n <= 40);
                assert!(
                    ok,
                    "[outgoing] padding {val_t:?} in {style:?} for {payload:?}"
                );
            }
            "width" => {
                let within = |suffix: &str, most: u16| {
                    val_l
                        .strip_suffix(suffix)
                        .and_then(|n| n.parse::<u16>().ok())
                        .is_some_and(|n| (1..=most).contains(&n))
                };
                assert!(
                    within("%", 100) || within("px", 2000),
                    "[outgoing] width {val_t:?} in {style:?} for {payload:?}"
                );
            }
            "font-weight" => assert!(
                matches!(val_l.as_str(), "bold" | "normal")
                    || val_l.parse::<u16>().is_ok_and(|n| (100..=900).contains(&n)),
                "[outgoing] font-weight {val_t:?} in {style:?} for {payload:?}"
            ),
            "font-style" => assert!(
                matches!(val_l.as_str(), "italic" | "normal"),
                "[outgoing] font-style {val_t:?} in {style:?} for {payload:?}"
            ),
            "text-decoration" => {
                assert!(
                    matches!(
                        val_l.as_str(),
                        "underline" | "line-through" | "underline line-through"
                    ),
                    "[outgoing] disallowed text-decoration {val_t:?} in {style:?} for {payload:?}"
                );
            }
            other => {
                panic!(
                    "[outgoing] disallowed CSS property {other:?} in {style:?} for {payload:?}"
                );
            }
        }
    }
}

fn check_sanitized_fragment(profile: &str, payload: &str, out: &str, allowed_tags: &[&str], allow_style: bool, allow_remote_src: bool, literal_text_only: bool) {
    let tags = collect_tags(out);
    for t in &tags {
        assert!(
            allowed_tags.contains(&t.name.as_str()),
            "[{profile}] disallowed tag <{}> in output {out:?} for payload {payload:?}",
            t.name
        );
        for (attr, val) in &t.attrs {
            let lower_attr = attr.to_ascii_lowercase();
            let lower_val = val.to_ascii_lowercase();
            assert!(
                !lower_attr.starts_with("on"),
                "[{profile}] event handler attribute {attr:?} survived in {out:?} for {payload:?}"
            );
            assert!(
                !matches!(lower_attr.as_str(), "srcset" | "formaction" | "srcdoc" | "xlink:href"),
                "[{profile}] disallowed attribute {attr:?} survived in {out:?} for {payload:?}"
            );
            if profile == "outgoing" {
                assert!(
                    !matches!(lower_attr.as_str(), "background" | "data-reader"),
                    "[{profile}] disallowed attr {attr:?} in {out:?} for {payload:?}"
                );
                if lower_attr == "style" {
                    check_outgoing_style_independently(payload, out, val);
                }
            } else if !allow_style {
                assert!(
                    !matches!(lower_attr.as_str(), "style" | "background" | "data-reader"),
                    "[{profile}] disallowed attr {attr:?} in {out:?} for {payload:?}"
                );
            }
            if lower_attr == "href" {
                assert!(
                    lower_val.starts_with("http://")
                        || lower_val.starts_with("https://")
                        || lower_val.starts_with("mailto:"),
                    "[{profile}] unsafe href={val:?} in {out:?} for {payload:?}"
                );
            }
            if lower_attr == "src" {
                let ok_cid = lower_val.starts_with("cid:");
                let ok_remote = allow_remote_src
                    && (pictures::https(val) || pictures::data_image(val).is_some());
                assert!(
                    ok_cid || ok_remote,
                    "[{profile}] unsafe src={val:?} in {out:?} for {payload:?}"
                );
            }
            for banned in ["javascript", "onerror", "onbegin", "onanimationstart", "alert("] {
                assert!(
                    !lower_val.contains(banned),
                    "[{profile}] banned substring {banned:?} in attr {attr}={val:?} for {payload:?}"
                );
            }
        }
    }
    if literal_text_only {
        assert!(
            !out.to_ascii_lowercase().contains("<script"),
            "[{profile}] entity text became live tag in {out:?}"
        );
    } else {
        let lower_out = out.to_ascii_lowercase();
        for banned in ["javascript", "onerror", "onbegin", "onanimationstart", "alert("] {
            assert!(
                !lower_out.contains(banned),
                "[{profile}] banned substring {banned:?} survived in {out:?} for {payload:?}"
            );
        }
    }
}

fn strip_leading_reader_spans(html: &str) -> &str {
    let mut rest = html;
    while let Some(tail) = rest.strip_prefix(r#"<span data-reader=""#) {
        let Some((_, after)) = tail.split_once(r#""></span>"#) else {
            break;
        };
        rest = after;
    }
    rest
}

fn print_body_fragment(html: &str) -> (String, String) {
    let doc = print::render_message(&json!({"subject": "s", "html": html, "body": {"content": ""}}), false);
    assert!(
        doc.contains("Content-Security-Policy")
            && doc.contains("default-src 'none'")
            && doc.contains("base-uri 'none'")
            && doc.contains("form-action 'none'"),
        "print document missing strict CSP: {doc}"
    );
    let at = doc
        .find("<div class=\"body-content\" dir=\"auto\">\n")
        .expect("missing body-content wrapper");
    let body = doc[at..]
        .split_once('\n')
        .unwrap()
        .1
        .split_once("\n</div>")
        .unwrap()
        .0
        .to_owned();
    (doc, body)
}

#[test]
fn hostile_mail_corpus_holds_across_every_sanitizing_path_and_printing() {
    // Full payload corpus from bareed-sec-analysis-other-clients.md Fix 1, plus
    // forged data-reader and bidi-in-print combination checks.
    let payloads: &[(&str, bool)] = &[
        (r#"<svg><animate onbegin=alert(1) attributeName=x dur=1s>"#, false),
        (r#"<svg><a xlink:href="javascript:alert(1)"><text>x</text></a></svg>"#, false),
        (r#"<svg><script>alert(1)</script></svg>"#, false),
        (r#"<math><mtext><table><mglyph><style><!--</style><img title="--&gt;&lt;/mglyph&gt;&lt;img&Tab;src=1&Tab;onerror=alert(1)&gt;">"#, false),
        (r#"<math><mi xlink:href="javascript:alert(1)">x</mi></math>"#, false),
        (r#"<style><style/><img src=x onerror=alert(1)>"#, false),
        (r#"<style>@keyframes x{}</style><b style="animation-name:x" onanimationstart=alert(1)>x</b>"#, false),
        (r#"<noscript><p title="</noscript><img src=x onerror=alert(1)>">"#, false),
        (r#"<!--><img src=x onerror=alert(1)>-->"#, false),
        (r#"<!--[if gte mso 9]><img src=x onerror=alert(1)><![endif]-->"#, false),
        (r#"<a href="java&#9;script:alert(1)">x</a>"#, false),
        (r#"<a href="&#x6A;avascript:alert(1)">x</a>"#, false),
        (r#"<a href=" javascript:alert(1)">x</a>"#, false),
        (r#"<a href="JaVaScRiPt:alert(1)">x</a>"#, false),
        (r#"<a href="data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==">x</a>"#, false),
        (r#"<a href="//evil.test/x">x</a>"#, false),
        (r#"<a href="https://ok.test" onclick=alert(1)>x</a>"#, false),
        (r#"<object data="javascript:alert(1)"></object><embed src="javascript:alert(1)">"#, false),
        (r#"<iframe srcdoc="<script>alert(1)</script>"></iframe>"#, false),
        (r#"<base href="https://evil.test/"><form action="https://evil.test"><button formaction="https://evil.test">x</button></form>"#, false),
        (r#"<meta http-equiv="refresh" content="0;url=https://evil.test">"#, false),
        (r#"<img src="data:image/svg+xml;base64,PHN2ZyBvbmxvYWQ9YWxlcnQoMSk+" onerror=alert(1)>"#, false),
        (r#"<img src="https://evil.test/p.gif" onerror=alert(1)>"#, false),
        (r#"<td background="https://evil.test/b.gif" style="background:url(javascript:alert(1))">x</td>"#, false),
        (r#"<p style="font-family:'x&quot; onmouseover=&quot;alert(1)'">x</p>"#, false),
        ("<a href=\"https://a.test/\u{202E}x\">\u{202E}x</a>", false),
        ("<a href=\"https://a.test/&#x202E;x\">&#x202E;x</a>", false),
        ("&lt;script&gt;alert(1)&lt;/script&gt;", true),
        (r#"<span data-reader="color:#fff;x:y"></span>"#, false),
        ("<p style=\"font-family:x\" dir=\"rtl\">\u{202E}ok</p>", false),
        // N20 hostile style corpus: CSS escapes, comments inside words, entity-encoded
        // & mixed-case names, control/bidi chars in font names, !important, @import,
        // hiding/positioning props, duplicate declarations, and valid editor formatting.
        (r#"<p style="background:\75rl(https://evil.test/x);color:#112233">x</p>"#, false),
        (r#"<p style="background-color:u/*c*/rl(https://evil.test/x);co/*c*/lor:#112233">x</p>"#, false),
        (r#"<p style="&#x62;ackground:&#x75;rl(https://evil.test);FoNt-FaMiLy:Arial;COLOR:#112233">x</p>"#, false),
        ("<p style=\"font-family:Arial\u{202E};color:#112233\">x</p>", false),
        ("<p style=\"font-family:Arial\x07;color:#112233\">x</p>", false),
        (r#"<p style="color:#112233 !important;position:fixed;display:none;visibility:hidden;opacity:0">x</p>"#, false),
        (r#"<p style="@import url(https://evil.test/a.css);color:#112233">x</p>"#, false),
        (r#"<p style="color:#111111;color:#222222;font-size:14px;font-size:999px">x</p>"#, false),
        (r#"<p style="color:#c4314b;font-family:Georgia;font-size:16px;text-align:center;margin-left:32px;text-decoration:underline">editor ok</p>"#, false),
    ];
    let long_style_payload = format!("<p style=\"color:#112233;font-family:{}\">x</p>", "a".repeat(2000));
    let mut all_payloads: Vec<(&str, bool)> = payloads.to_vec();
    all_payloads.push((long_style_payload.as_str(), false));

    for &(payload, literal_text_only) in &all_payloads {
        // 1. safe_html
        let safe = mime::safe_html(payload);
        check_sanitized_fragment("safe_html", payload, &safe, SAFE_TAGS, false, false, literal_text_only);
        assert_eq!(mime::safe_html(&safe), safe, "safe_html must be idempotent for {payload:?}");

        // 2. outgoing
        let out = mime::outgoing(payload);
        check_sanitized_fragment("outgoing", payload, &out, OUTGOING_TAGS, false, false, literal_text_only);
        assert_eq!(mime::outgoing(&out), out, "outgoing must be idempotent for {payload:?}");

        // 3. picture_html
        let pic = mime::picture_html(payload);
        if !pic.is_empty() {
            let body = strip_leading_reader_spans(&pic);
            // Forged data-reader must never survive into the body.
            assert!(
                !body.contains("data-reader"),
                "forged data-reader survived in picture_html body: {pic:?} for {payload:?}"
            );
            check_sanitized_fragment("picture_html", payload, &pic, PICTURE_TAGS, true, true, literal_text_only);
            // Re-running picture_html on the sanitized body must be stable (idempotent).
            let again = mime::picture_html(body);
            if !again.is_empty() {
                assert_eq!(
                    mime::picture_html(&again),
                    again,
                    "picture_html body must be idempotent for {payload:?}"
                );
            }
        }

        // 4. print::render_message (real browser surface)
        let (_doc, print_body) = print_body_fragment(payload);
        if !print_body.starts_with("<pre class=\"body-plain\"") {
            check_sanitized_fragment("print", payload, &print_body, SAFE_TAGS, false, false, literal_text_only);
            assert_eq!(
                mime::safe_html(&print_body),
                print_body,
                "print body must stay fixed under safe_html for {payload:?}"
            );
            assert!(
                !print_body.chars().any(crate::bidi::is_bidi_control),
                "print body must contain no bidi controls for {payload:?}"
            );
        } else {
            // Plain-text fallback must contain no unescaped tags.
            assert!(!print_body.contains("<script"), "unescaped script in print fallback: {print_body}");
        }
    }

    // Explicit forged data-reader assertion across every path.
    let forged = r#"<span data-reader="color:#fff;x:y"></span>"#;
    assert!(!mime::safe_html(forged).contains("data-reader"));
    assert!(!mime::outgoing(forged).contains("data-reader"));
    assert!(!mime::picture_html(forged).contains("data-reader"));
}

#[test]
fn thirty_vector_remote_picture_corpus_and_amp_exclusion() {
    let html = r#"
<style>@import url(https://t.test/t1);@font-face{font-family:x;src:url(https://t.test/t2)}
.c{background:url(https://t.test/t3)} .d{background:u/**/rl(https://t.test/t4)}</style>
<table><tr>
<td class="c">a</td><td class="d">b</td>
<td style="background:\75rl(https://t.test/t5)">c</td>
<td style="background:u\72l(https://t.test/t6)">d</td>
<td style="background:URL(https://t.test/t7)">e</td>
<td style="background:url(&#104;ttps://t.test/t8)">f</td>
<td style="background-image:-webkit-image-set(url(https://t.test/t9) 1x)">g</td>
<td style="background-image:image-set('https://t.test/t10' 1x)">h</td>
<td style="list-style-image:url(https://t.test/t11);border-image:url(https://t.test/t12);cursor:url(https://t.test/t13),auto;content:url(https://t.test/t14)">i</td>
<td background="https://t.test/t15">j</td>
</tr></table>
<img src="https://t.test/t16"><img src=" https://t.test/t17"><img src="http://t.test/t18"><img src="//t.test/t19">
<img srcset="https://t.test/t20 1x" src="cid:none"><picture><source srcset="https://t.test/t21"></picture>
<video poster="https://t.test/t22"></video><link rel="preload" as="image" href="https://t.test/t23">
<link rel="dns-prefetch" href="https://t.test/t24"><meta http-equiv="refresh" content="0;url=https://t.test/t25">
<svg><image href="https://t.test/t26"/><use href="https://t.test/t27#a"/><filter><feImage href="https://t.test/t28"/></filter></svg>
<!--[if gte mso 9]><v:fill src="https://t.test/t29"/><![endif]-->
<img src="data:image/svg+xml;base64,PHN2ZyBvbmxvYWQ9YWxlcnQoMSk+"><amp-img src="https://t.test/t30"></amp-img>
"#;

    let copy = mime::picture_html(html);
    let (_, leaves) = pictures::mail::tree::parse(&copy).expect("30-vector message parses for layout");
    let found: BTreeSet<String> = leaves
        .iter()
        .filter(|l| l.src.starts_with("https://"))
        .map(|l| l.src.clone())
        .collect();
    // CSS comment stripping preserves token boundaries, so t4 (u/**/rl) is not fetched.
    let expected: BTreeSet<String> = [
        "https://t.test/t3",
        "https://t.test/t7",
        "https://t.test/t8",
        "https://t.test/t9",
        "https://t.test/t15",
        "https://t.test/t16",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(found, expected, "unexpected remote-picture fetch set");

    // With allowed = false, the download closure must never run for any source.
    let mut downloads = 0usize;
    for src in &found {
        let loaded = pictures::cache_load_for_test(src, false, || {
            downloads += 1;
            None
        });
        assert!(!loaded, "remote picture {src} must not load when allowed=false");
    }
    assert_eq!(downloads, 0, "download closure ran despite allowed=false");

    // AMP multipart/alternative part must be ignored in favour of text/html or text/plain.
    let raw_amp = b"From: sender@example.test\r\nTo: me@example.test\r\nSubject: AMP test\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/alternative; boundary=B\r\n\r\n\
--B\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nPlain fallback\r\n\
--B\r\nContent-Type: text/x-amp-html; charset=utf-8\r\n\r\n<amp-img src=\"https://evil.test/amp.png\"></amp-img><p>AMP ONLY</p>\r\n\
--B\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Safe HTML part</p>\r\n--B--\r\n";
    let parsed = mime::read(raw_amp, chrono::Utc::now().fixed_offset());
    assert!(!parsed["html"].as_str().unwrap_or("").contains("AMP ONLY"));
    assert!(!parsed["pictureHtml"].as_str().unwrap_or("").contains("evil.test"));
    assert!(parsed["body"]["content"].as_str().unwrap_or("").contains("Safe HTML part"));
}

#[test]
fn hostile_attachment_filename_corpus_and_charsets() {
    // Path traversal: no directory separators survive.
    for path_attack in [r"..\..\Windows\System32\evil.dll", "../../etc/cron.d/x"] {
        let s = attachments::safe_name(path_attack);
        assert!(!s.contains('/') && !s.contains('\\'), "{path_attack} -> {s}");
    }
    assert_eq!(attachments::safe_name(r"C:\Users\x\evil.exe"), "evil.exe");
    assert!(attachments::risky(r"C:\Users\x\evil.exe"));

    // Alternate Data Stream syntax.
    let ads = attachments::safe_name("evil.exe::$DATA");
    assert!(!ads.contains(':'), "ADS colon survived: {ads}");

    // Bidi override disguise ("exe.pdf" vs "fdp.exe").
    let bidi_name = "invoice.pdf\u{202E}exe.fdp";
    let safe_bidi = attachments::safe_name(bidi_name);
    assert!(!safe_bidi.chars().any(crate::bidi::is_bidi_control), "{safe_bidi:?}");
    assert!(safe_bidi.ends_with(".fdp"), "last real extension must stay: {safe_bidi}");

    // Space-padded double extension.
    let padded = format!("report.pdf{}.exe", " ".repeat(200));
    let safe_padded = attachments::safe_name(&padded);
    assert!(safe_padded.ends_with(".exe"), "{safe_padded}");
    assert!(attachments::risky(&padded));
    assert!(!attachments::openable(&padded));

    // Windows reserved device names.
    for dev in ["CON.txt", "NUL", "com1.pdf", "LPT\u{00B9}.docx", "aux.tar.gz", "CON ."] {
        let s = attachments::safe_name(dev);
        assert!(s.starts_with('_'), "reserved device {dev:?} not prefixed: {s:?}");
    }

    // Trailing spaces/dots, dotfiles, empty.
    assert_eq!(attachments::safe_name("evil.exe "), "evil.exe");
    assert_eq!(attachments::safe_name("evil.exe."), "evil.exe");
    assert!(!attachments::safe_name(".bashrc").starts_with('.'));
    assert_eq!(attachments::safe_name("..."), "attachment");
    assert_eq!(attachments::safe_name(""), "attachment");

    // 300-char stem and 40-char extension stay within 200 UTF-8 bytes and <= 20-char ext.
    let long = format!("{}.{}", "a".repeat(300), "e".repeat(40));
    let safe_long = attachments::safe_name(&long);
    assert!(safe_long.len() <= 200, "len={}", safe_long.len());
    let (_, ext) = safe_long.rsplit_once('.').expect("extension kept");
    assert!(ext.len() <= 20, "ext len={}", ext.len());

    // Non-openable dangerous / macro / active types.
    for blocked in ["a.docm", "a.xlsm", "a.doc", "a.html", "a.svg", "a.eml", "a.lnk", "a.url"] {
        assert!(!attachments::openable(blocked), "{blocked} must not be openable");
    }

    // RFC 2231 / MIME filenames in CJK and Arabic charsets decode without error and pass safe_name.
    for (charset, encoded) in [
        ("iso-2022-jp", "%1B%24B%24%22%1B%28B.txt"),
        ("gbk", "%D6%D0%CE%C4.txt"),
        ("big5", "%A4%A4%A4%E5.txt"),
        ("windows-1256", "%CA%DE%D1%ED%D1.pdf"),
    ] {
        let raw = format!(
            "From: a@example.test\r\nTo: b@example.test\r\nSubject: s\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=X\r\n\r\n\
             --X\r\nContent-Type: text/plain\r\n\r\nHi\r\n\
             --X\r\nContent-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename*={charset}''{encoded}\r\n\
             Content-Transfer-Encoding: base64\r\n\r\nSGk=\r\n--X--\r\n"
        );
        let msg = mime::read(raw.as_bytes(), chrono::Utc::now().fixed_offset());
        let files = msg["attachments"].as_array().expect("attachment decoded");
        assert_eq!(files.len(), 1, "charset={charset}");
        let name = files[0]["name"].as_str().unwrap_or("");
        assert!(!name.is_empty(), "charset={charset}");
        let safe = attachments::safe_name(name);
        assert!(!safe.is_empty() && !safe.contains(['/', '\\', ':']), "charset={charset} -> {safe}");
    }
}

#[test]
fn received_mail_keeps_main_font_and_img_alt_restrictions_while_outgoing_allows_editor_attrs() {
    // N21: compare received-mail modes (safe_html, picture_html) vs outgoing.
    let hostile_font = r##"<font size="99" color="red" face="evilfont">hi</font><font size="3" color="#c4314b" face="Georgia">ok</font>"##;
    let safe_font = mime::safe_html(hostile_font);
    assert!(!safe_font.contains("<font"), "safe_html strips <font>: {safe_font}");

    // Received mail with pictures on (`picture_html`) must NEVER pass unchecked font size/color/face.
    let pic_font = mime::picture_html(hostile_font);
    assert!(
        !pic_font.contains("size=\"99\"") && !pic_font.contains("face=\"evilfont\""),
        "picture_html must validate/strip unchecked font attrs: {pic_font}"
    );

    // Outgoing allows only validated font size (1-7), hex color, and allowlisted face.
    let out_font = mime::outgoing(hostile_font);
    assert!(
        !out_font.contains("size=\"99\"")
            && !out_font.contains("color=\"red\"")
            && !out_font.contains("evilfont"),
        "outgoing must reject invalid font attrs: {out_font}"
    );
    assert!(
        out_font.contains("size=\"3\"")
            && out_font.contains("color=\"#c4314b\"")
            && out_font.contains("face=\"Georgia\""),
        "outgoing must keep validated compose font attrs: {out_font}"
    );

    // img alt & style: allowed (sanitized) for outgoing cid images, stripped by safe_html,
    // and routed strictly through origin/main's pictures::mail::attribute in received picture_html.
    let img_html = "<img src=\"cid:p1@bareed\" alt=\"Quarterly\u{202e} chart\"><img src=\"https://evil.test/x.png\" alt=\"tracker\">";
    let safe_img = mime::safe_html(img_html);
    assert!(!safe_img.contains("<img"), "safe_html strips img: {safe_img}");
    let out_img = mime::outgoing(img_html);
    assert!(
        out_img.contains(r#"src="cid:p1@bareed""#) && out_img.contains(r#"alt="Quarterly chart""#),
        "outgoing keeps sanitized cid img alt (without bidi control): {out_img}"
    );
    assert!(!out_img.contains('\u{202e}'), "outgoing strips bidi from alt: {out_img}");
    assert!(!out_img.contains("evil.test"), "outgoing strips remote img: {out_img}");

    // Received picture_html with a hostile <font> + remote <img> must enforce main's exact
    // pictures::mail::attribute filtering and never leak outgoing-only attributes.
    let pic_check = mime::picture_html(
        r##"<img src="cid:p1@bareed" alt="Quarterly chart"><font size="99" color="javascript:1" face="url(http://evil)">hi</font>"##,
    );
    assert!(
        !pic_check.contains("size=\"99\"")
            && !pic_check.contains("javascript:")
            && !pic_check.contains("url("),
        "received picture_html must reject unchecked font attrs: {pic_check}"
    );
    // Outgoing-only style allowlist must NOT loosen safe_html (received mail without pictures).
    let styled_received = mime::safe_html(r##"<p style="color:#c4314b;font-family:Georgia">hi</p>"##);
    assert!(
        !styled_received.contains("style="),
        "received safe_html must continue stripping all style attributes: {styled_received}"
    );
}
