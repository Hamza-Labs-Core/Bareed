//! Regression and security tests for the hardened, zero-network, bounded
//! open-source document format preview extractor.
use super::*;
use crate::diagnostics::RedactedFileSubscriber;
use crate::viewers::Refusal;
use flate2::{write::DeflateEncoder, Compression};
use std::io::Write;

/// Standard IEEE CRC-32 for building compliant ZIP archives in tests.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

struct ZipSpec<'a> {
    name: &'a str,
    data: &'a [u8],
    deflate: bool,
    flags: u16,
    fake_uncompressed: Option<u32>,
}

impl<'a> ZipSpec<'a> {
    fn stored(name: &'a str, data: &'a [u8]) -> Self {
        Self {
            name,
            data,
            deflate: false,
            flags: 0,
            fake_uncompressed: None,
        }
    }

    fn deflated(name: &'a str, data: &'a [u8]) -> Self {
        Self {
            name,
            data,
            deflate: true,
            flags: 0,
            fake_uncompressed: None,
        }
    }
}

fn build_zip(entries: &[ZipSpec<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for entry in entries {
        let offset = out.len() as u32;
        let checksum = crc32(entry.data);
        let (method, compressed) = if entry.deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
            enc.write_all(entry.data).unwrap();
            (8u16, enc.finish().unwrap())
        } else {
            (0u16, entry.data.to_vec())
        };
        let comp_len = compressed.len() as u32;
        let uncomp_len = entry.fake_uncompressed.unwrap_or(entry.data.len() as u32);
        let name_bytes = entry.name.as_bytes();
        let name_len = name_bytes.len() as u16;

        // Local file header
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&entry.flags.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&comp_len.to_le_bytes());
        out.extend_from_slice(&uncomp_len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&compressed);

        // Central directory file header
        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&entry.flags.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&checksum.to_le_bytes());
        central.extend_from_slice(&comp_len.to_le_bytes());
        central.extend_from_slice(&uncomp_len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);

    // End of central directory record
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn odf_zip(mimetype: &[u8], content_xml: &str, meta_xml: Option<&str>) -> Vec<u8> {
    let mut specs = vec![
        ZipSpec::stored("mimetype", mimetype),
        ZipSpec::deflated("content.xml", content_xml.as_bytes()),
    ];
    if let Some(meta) = meta_xml {
        specs.push(ZipSpec::deflated("meta.xml", meta.as_bytes()));
    }
    build_zip(&specs)
}

#[test]
fn odt_ott_and_fodt_extract_headings_paragraphs_lists_tables_and_arabic_rtl() {
    let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content
    xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
    xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
    xmlns:xlink="http://www.w3.org/1999/xlink">
  <office:body>
    <office:text>
      <text:h text:outline-level="1">Quarterly&#x202E; Summary</text:h>
      <text:p>Read the <text:a xlink:href="https://example.test/report">full report</text:a> and <text:a xlink:href="javascript:alert(1)">blocked link</text:a>.</text:p>
      <text:list>
        <text:list-item><text:p>First milestone</text:p></text:list-item>
        <text:list-item><text:p>Second milestone</text:p></text:list-item>
      </text:list>
      <table:table table:name="Budget">
        <table:table-row>
          <table:table-cell><text:p>Quarter</text:p></table:table-cell>
          <table:table-cell><text:p>Total</text:p></table:table-cell>
        </table:table-row>
        <table:table-row>
          <table:table-cell><text:p>Q4</text:p></table:table-cell>
          <table:table-cell><text:p>4200</text:p></table:table-cell>
        </table:table-row>
      </table:table>
    </office:text>
  </office:body>
</office:document-content>"#;
    let meta = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/">
  <office:meta><dc:title>Annual&#x202E; Plan</dc:title></office:meta>
</office:document-meta>"#;

    let odt = odf_zip(
        b"application/vnd.oasis.opendocument.text",
        content,
        Some(meta),
    );
    let preview = extract_preview("plan.odt", &odt).unwrap();
    assert_eq!(preview.format, "odt");
    assert_eq!(preview.title, "Annual Plan");
    assert!(!preview.plain_text.chars().any(crate::bidi::is_bidi_control));
    assert!(preview.plain_text.contains("Quarterly Summary"));
    assert!(preview.plain_text.contains("full report"));
    assert!(preview.plain_text.contains("First milestone"));
    assert!(preview.plain_text.contains("4200"));
    assert!(!preview.plain_text.contains("javascript:"));

    // Template (.ott) uses the exact same safe extractor.
    let ott = odf_zip(
        b"application/vnd.oasis.opendocument.text-template",
        content,
        Some(meta),
    );
    let preview_ott = extract_preview("template.ott", &ott).unwrap();
    assert_eq!(preview_ott.format, "ott");
    assert!(preview_ott.plain_text.contains("Quarterly Summary"));

    // Flat XML (.fodt) with Arabic RTL content and spoofed bidi controls.
    let fodt = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document
    xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
    office:mimetype="application/vnd.oasis.opendocument.text">
  <office:body>
    <office:text>
      <text:h text:outline-level="1">تقرير&#x202E; الربع الأول</text:h>
      <text:p>مرحبا بكم في بريد.</text:p>
    </office:text>
  </office:body>
</office:document>"#;
    let preview_ar = extract_preview("arabic.fodt", fodt.as_bytes()).unwrap();
    assert_eq!(preview_ar.format, "fodt");
    assert!(preview_ar.rtl);
    assert!(!preview_ar
        .plain_text
        .chars()
        .any(crate::bidi::is_bidi_control));
    assert!(preview_ar.plain_text.contains("تقرير الربع الأول"));
    assert!(preview_ar.plain_text.contains("مرحبا بكم في بريد."));

    // Converts cleanly into a Nosos document for the reading pane.
    let (doc, partial) = write_to_document("arabic.fodt", fodt.as_bytes()).unwrap();
    assert!(!partial);
    assert!(!doc.blocks.is_empty());
}

#[test]
fn ods_ots_and_fods_extract_sheets_and_bound_repeated_cells() {
    let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content
    xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
    xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0">
  <office:body>
    <office:spreadsheet>
      <table:table table:name="Sales&#x202E;2026">
        <table:table-row>
          <table:table-cell><text:p>Item</text:p></table:table-cell>
          <table:table-cell><text:p>Revenue</text:p></table:table-cell>
        </table:table-row>
        <table:table-row table:number-rows-repeated="1048576">
          <table:table-cell table:number-columns-repeated="16384"><text:p>Widget</text:p></table:table-cell>
        </table:table-row>
      </table:table>
    </office:spreadsheet>
  </office:body>
</office:document-content>"#;
    let ods = odf_zip(
        b"application/vnd.oasis.opendocument.spreadsheet",
        content,
        None,
    );
    let preview = extract_preview("sales.ods", &ods).unwrap();
    assert_eq!(preview.format, "ods");
    assert!(
        preview.truncated,
        "huge repeat counts must be bounded and flagged"
    );
    assert!(!preview.plain_text.chars().any(crate::bidi::is_bidi_control));
    assert!(preview.plain_text.contains("Sales2026"));
    assert!(preview.plain_text.contains("Revenue"));
    assert!(preview.plain_text.contains("Widget"));

    let ots = odf_zip(
        b"application/vnd.oasis.opendocument.spreadsheet-template",
        content,
        None,
    );
    assert!(extract_preview("sales.ots", &ots)
        .unwrap()
        .plain_text
        .contains("Revenue"));

    let fods = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" office:mimetype="application/vnd.oasis.opendocument.spreadsheet">
  <office:body><office:spreadsheet><table:table table:name="Sheet1"><table:table-row><table:table-cell><text:p>Alpha</text:p></table:table-cell><table:table-cell><text:p>99</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body>
</office:document>"#;
    let p = extract_preview("sheet.fods", fods.as_bytes()).unwrap();
    assert_eq!(p.format, "fods");
    assert!(p.plain_text.contains("Alpha") && p.plain_text.contains("99"));
}

#[test]
fn odp_otp_fodp_and_odg_otg_fodg_extract_slides_notes_and_shapes() {
    let odp_content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content
    xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"
    xmlns:presentation="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0"
    xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
  <office:body>
    <office:presentation>
      <draw:page draw:name="Intro">
        <draw:frame><draw:text-box><text:p>Welcome to Open Formats</text:p></draw:text-box></draw:frame>
        <presentation:notes><draw:frame><draw:text-box><text:p>Speaker note reminder</text:p></draw:text-box></draw:frame></presentation:notes>
      </draw:page>
    </office:presentation>
  </office:body>
</office:document-content>"#;
    let odp = odf_zip(
        b"application/vnd.oasis.opendocument.presentation",
        odp_content,
        None,
    );
    let preview = extract_preview("deck.odp", &odp).unwrap();
    assert_eq!(preview.format, "odp");
    assert!(preview.plain_text.contains("Welcome to Open Formats"));
    assert!(preview.plain_text.contains("Speaker note reminder"));

    let fodp = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:mimetype="application/vnd.oasis.opendocument.presentation">
  <office:body><office:presentation><draw:page draw:name="Slide 1"><draw:frame><draw:text-box><text:p>Flat slide text</text:p></draw:text-box></draw:frame></draw:page></office:presentation></office:body>
</office:document>"#;
    assert!(extract_preview("deck.fodp", fodp.as_bytes())
        .unwrap()
        .plain_text
        .contains("Flat slide text"));

    let odg_content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
  <office:body><office:drawing><draw:page draw:name="Architecture"><draw:custom-shape><text:p>Gateway Node</text:p></draw:custom-shape></draw:page></office:drawing></office:body>
</office:document-content>"#;
    let odg = odf_zip(
        b"application/vnd.oasis.opendocument.graphics",
        odg_content,
        None,
    );
    let p_odg = extract_preview("arch.odg", &odg).unwrap();
    assert_eq!(p_odg.format, "odg");
    assert!(p_odg.plain_text.contains("Architecture") && p_odg.plain_text.contains("Gateway Node"));

    let fodg = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:mimetype="application/vnd.oasis.opendocument.graphics">
  <office:body><office:drawing><draw:page draw:name="Flow"><draw:custom-shape><text:p>Flat Diagram Box</text:p></draw:custom-shape></draw:page></office:drawing></office:body>
</office:document>"#;
    assert!(extract_preview("flow.fodg", fodg.as_bytes())
        .unwrap()
        .plain_text
        .contains("Flat Diagram Box"));
}

#[test]
fn epub_extracts_spine_chapters_sanitized_without_scripts_or_remote_resources() {
    let container = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>كتاب&#x202E; مفتوح</dc:title>
    <dc:creator>Nadia Writer</dc:creator>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#;
    let ch1 = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><script>fetch("https://tracker.test/epub")</script></head><body><h1>الفصل الأول</h1><p>نص عربي آمن بدون نصوص برمجية.</p><img src="https://tracker.test/pixel.png" alt="px"/></body></html>"#;
    let ch2 = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h2>Chapter Two</h2><p>Read <a href="https://example.test/docs">docs</a> and <a href="javascript:steal()">trap</a>.</p></body></html>"#;

    let epub = build_zip(&[
        ZipSpec::stored("mimetype", b"application/epub+zip"),
        ZipSpec::deflated("META-INF/container.xml", container.as_bytes()),
        ZipSpec::deflated("OEBPS/content.opf", opf.as_bytes()),
        ZipSpec::deflated("OEBPS/ch1.xhtml", ch1.as_bytes()),
        ZipSpec::deflated("OEBPS/ch2.xhtml", ch2.as_bytes()),
    ]);
    let preview = extract_preview("book.epub", &epub).unwrap();
    assert_eq!(preview.format, "epub");
    assert_eq!(preview.title, "كتاب مفتوح");
    assert!(preview.rtl);
    assert!(!preview.plain_text.chars().any(crate::bidi::is_bidi_control));
    assert!(preview.plain_text.contains("الفصل الأول"));
    assert!(preview.plain_text.contains("نص عربي آمن"));
    assert!(preview.plain_text.contains("Chapter Two"));
    for forbidden in ["tracker.test", "fetch", "javascript", "steal"] {
        assert!(
            !preview.plain_text.contains(forbidden),
            "{forbidden} leaked"
        );
    }
}

#[test]
fn drawio_extracts_plain_and_compressed_diagrams() {
    let plain = r#"<mxfile><diagram name="Network&#x202E;Map"><mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="2" value="&lt;b&gt;API Server&lt;/b&gt;&lt;script&gt;steal()&lt;/script&gt;" vertex="1" parent="1"/><mxCell id="3" value="Database" vertex="1" parent="1"/></root></mxGraphModel></diagram></mxfile>"#;
    let p1 = extract_preview("net.drawio", plain.as_bytes()).unwrap();
    assert_eq!(p1.format, "drawio");
    assert!(!p1.plain_text.chars().any(crate::bidi::is_bidi_control));
    assert!(p1.plain_text.contains("NetworkMap"));
    assert!(p1.plain_text.contains("API Server"));
    assert!(p1.plain_text.contains("Database"));
    assert!(!p1.plain_text.contains("steal()"));

    // Standard compressed draw.io payload: percent-encoded XML -> raw deflate -> base64.
    let inner_xml = r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="2" value="Compressed Box" vertex="1" parent="1"/></root></mxGraphModel>"#;
    let encoded_xml =
        percent_encoding::utf8_percent_encode(inner_xml, percent_encoding::NON_ALPHANUMERIC)
            .to_string();
    let mut deflater = DeflateEncoder::new(Vec::new(), Compression::default());
    deflater.write_all(encoded_xml.as_bytes()).unwrap();
    let deflated = deflater.finish().unwrap();
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(deflated);
    let compressed_drawio = format!(r#"<mxfile><diagram name="Page-1">{b64}</diagram></mxfile>"#);
    let p2 = extract_preview("compressed.drawio", compressed_drawio.as_bytes()).unwrap();
    assert!(p2.plain_text.contains("Compressed Box"));
}

#[test]
fn markdown_csv_tsv_xfdf_mbox_ics_and_vcf_extract_clean_previews() {
    let md = "# Release\u{202E} Notes\n\n- Item **one**\n- [Safe](https://example.test/ok) and [Bad](javascript:alert(1))\n\n| ColA | ColB |\n| --- | --- |\n| 1 | 2 |\n\n<script>steal()</script>\n";
    let p_md = extract_preview("README.md", md.as_bytes()).unwrap();
    assert_eq!(p_md.format, "md");
    assert!(!p_md.plain_text.chars().any(crate::bidi::is_bidi_control));
    assert!(p_md.plain_text.contains("Release Notes"));
    assert!(p_md.plain_text.contains("Item one"));
    assert!(p_md.plain_text.contains("ColA"));
    assert!(!p_md.plain_text.contains("javascript:"));

    let p_csv =
        extract_preview("data.csv", b"Name,Score\r\n\"Alice, A\",100\r\nBob,95\r\n").unwrap();
    assert_eq!(p_csv.format, "csv");
    assert!(p_csv.plain_text.contains("Alice, A") && p_csv.plain_text.contains("100"));

    let p_tsv = extract_preview("data.tsv", b"Key\tVal\nalpha\t42\n").unwrap();
    assert_eq!(p_tsv.format, "tsv");
    assert!(p_tsv.plain_text.contains("alpha") && p_tsv.plain_text.contains("42"));

    let xfdf = r#"<?xml version="1.0" encoding="UTF-8"?><xfdf xmlns="http://ns.adobe.com/xfdf/"><fields><field name="Applicant"><value>Samira&#x202E; Haddad</value></field></fields><annots><text subject="Review"><contents>Approved</contents></text></annots></xfdf>"#;
    let p_xfdf = extract_preview("form.xfdf", xfdf.as_bytes()).unwrap();
    assert_eq!(p_xfdf.format, "xfdf");
    assert!(!p_xfdf.plain_text.chars().any(crate::bidi::is_bidi_control));
    assert!(
        p_xfdf.plain_text.contains("Applicant")
            && p_xfdf.plain_text.contains("Samira Haddad")
            && p_xfdf.plain_text.contains("Approved")
    );

    let mbox = b"From sender@example.test Mon Dec 22 12:00:00 2025\nFrom: Sender <sender@example.test>\nSubject: Archive Note\n\nHello from mbox\n\n";
    let p_mbox = extract_preview("saved.mbox", mbox).unwrap();
    assert_eq!(p_mbox.format, "mbox");
    assert!(
        p_mbox.plain_text.contains("Archive Note") && p_mbox.plain_text.contains("Hello from mbox")
    );

    let ics = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:evt-1@example.test\r\nDTSTART:20261220T100000Z\r\nDTEND:20261220T110000Z\r\nSUMMARY:Design Review\r\nLOCATION:Room 4\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let p_ics = extract_preview("invite.ics", ics).unwrap();
    assert_eq!(p_ics.format, "ics");
    assert!(p_ics.plain_text.contains("Design Review") && p_ics.plain_text.contains("Room 4"));

    let vcf = b"BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Omar\xE2\x80\xAE Mansour\r\nEMAIL:omar@example.test\r\nORG:Bareed Labs\r\nEND:VCARD\r\n";
    let p_vcf = extract_preview("contact.vcf", vcf).unwrap();
    assert_eq!(p_vcf.format, "vcf");
    assert!(!p_vcf.plain_text.chars().any(crate::bidi::is_bidi_control));
    assert!(p_vcf.plain_text.contains("Omar Mansour") && p_vcf.plain_text.contains("Bareed Labs"));
}

#[test]
fn security_rejects_zip_bombs_dtd_xxe_traversal_and_encrypted_entries() {
    // 1. Zip bomb: 6 MiB of zeroes compressed to a few KB (exceeds entry uncompressed limit & ratio).
    let huge = vec![b'A'; MAX_ENTRY_UNCOMPRESSED_BYTES + 256 * 1024];
    let bomb = build_zip(&[
        ZipSpec::stored("mimetype", b"application/vnd.oasis.opendocument.text"),
        ZipSpec::deflated("content.xml", &huge),
    ]);
    assert!(matches!(
        extract_preview("bomb.odt", &bomb),
        Err(Refusal::TooMuch | Refusal::Unreadable)
    ));

    // 2. Forged header size (claims 10 bytes, actually inflates past limit).
    let forged = build_zip(&[
        ZipSpec::stored("mimetype", b"application/vnd.oasis.opendocument.text"),
        ZipSpec {
            name: "content.xml",
            data: &huge,
            deflate: true,
            flags: 0,
            fake_uncompressed: Some(10),
        },
    ]);
    assert!(matches!(
        extract_preview("forged.odt", &forged),
        Err(Refusal::TooMuch | Refusal::Unreadable)
    ));

    // 3. Too many ZIP entries (> MAX_ZIP_ENTRIES).
    let names: Vec<String> = (0..=MAX_ZIP_ENTRIES).map(|i| format!("f{i}.txt")).collect();
    let mut many: Vec<ZipSpec<'_>> = vec![ZipSpec::stored(
        "mimetype",
        b"application/vnd.oasis.opendocument.text",
    )];
    for name in &names {
        many.push(ZipSpec::stored(name, b"x"));
    }
    let too_many = build_zip(&many);
    assert_eq!(
        extract_preview("many.odt", &too_many).err(),
        Some(Refusal::TooMuch)
    );

    // 4. Path traversal inside ZIP entry name.
    let traversal = build_zip(&[
        ZipSpec::stored("mimetype", b"application/vnd.oasis.opendocument.text"),
        ZipSpec::stored("../content.xml", b"<office:document-content/>"),
    ]);
    assert!(extract_preview("trav.odt", &traversal).is_err());

    // 5. Encrypted ZIP entry (general-purpose bit 0 set).
    let encrypted = build_zip(&[
        ZipSpec::stored("mimetype", b"application/vnd.oasis.opendocument.text"),
        ZipSpec {
            name: "content.xml",
            data: b"encrypted",
            deflate: false,
            flags: 0x0001,
            fake_uncompressed: None,
        },
    ]);
    assert_eq!(
        extract_preview("locked.odt", &encrypted).err(),
        Some(Refusal::Protected)
    );

    // 6. DTD / XXE / Billion Laughs XML attacks in flat ODF, XFDF, and draw.io.
    let xxe = br#"<?xml version="1.0"?><!DOCTYPE foo [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]><office:document xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" office:mimetype="application/vnd.oasis.opendocument.text"><office:body><office:text><text:p xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">&xxe;</text:p></office:body></office:document>"#;
    assert_eq!(
        extract_preview("xxe.fodt", xxe).err(),
        Some(Refusal::Unreadable)
    );

    let xxe_xfdf = br#"<?xml version="1.0"?><!DOCTYPE xfdf [ <!ENTITY a "lol"> ]><xfdf><fields><field name="x"><value>&a;</value></field></fields></xfdf>"#;
    assert_eq!(
        extract_preview("xxe.xfdf", xxe_xfdf).err(),
        Some(Refusal::Unreadable)
    );

    let xxe_drawio = br#"<?xml version="1.0"?><!DOCTYPE mxfile [ <!ENTITY x SYSTEM "http://127.0.0.1/steal"> ]><mxfile><diagram name="d"><mxGraphModel/></diagram></mxfile>"#;
    assert_eq!(
        extract_preview("xxe.drawio", xxe_drawio).err(),
        Some(Refusal::Unreadable)
    );
}

#[test]
fn security_rejects_excessive_xml_tag_attributes() {
    use std::fmt::Write as _;
    let mut attrs = String::new();
    for i in 0..=MAX_XML_TAG_ATTRIBUTES {
        let _ = write!(attrs, " a{i}=\"1\"");
    }
    let bomb_xfdf = format!(r#"<?xml version="1.0"?><xfdf{attrs}><fields/></xfdf>"#);
    assert_eq!(
        extract_preview("attrs.xfdf", bomb_xfdf.as_bytes()).err(),
        Some(Refusal::TooMuch)
    );

    // Quoted `=` characters inside a single attribute value do not trip the guard.
    let quoted_eqs = "k=1;".repeat(MAX_XML_TAG_ATTRIBUTES + 10);
    let ok_xfdf = format!(
        r#"<?xml version="1.0"?><xfdf><fields><field name="{quoted_eqs}"><value>ok</value></field></fields></xfdf>"#
    );
    assert!(extract_preview("ok.xfdf", ok_xfdf.as_bytes()).is_ok());
}

#[test]
fn preview_extraction_emits_redacted_file_log_events() {
    let tmp = tempfile::tempdir().unwrap();
    let sub = RedactedFileSubscriber::for_profile(tmp.path()).unwrap();
    let canary_name = "canary-private-report-7731.md";
    let canary_body = "# Canary Confidential Heading 7731\nContact canary.user@example.test\n";
    tracing::subscriber::with_default(sub, || {
        let preview = extract_preview(canary_name, canary_body.as_bytes()).unwrap();
        assert!(preview
            .plain_text
            .contains("Canary Confidential Heading 7731"));
        let _ = extract_preview("canary-bad-9912.fodt", b"<!DOCTYPE x><office:document/>");
    });
    let log = std::fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap();
    assert!(log.contains("event=attachment.preview.extracted"), "{log}");
    assert!(log.contains("event=attachment.preview.rejected"), "{log}");
    for leaked in [
        canary_name,
        "canary-private-report-7731",
        "Canary Confidential Heading 7731",
        "canary.user@example.test",
        "canary-bad-9912",
    ] {
        assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
    }
}

#[test]
fn large_bounded_open_formats_stay_within_memory_and_output_limits() {
    use std::fmt::Write as _;

    // 1. Multi-sheet .fods with huge repeat counts (exercises overflow/repeat clamping in debug & release).
    let mut fods = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
    xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
    office:mimetype="application/vnd.oasis.opendocument.spreadsheet"><office:body><office:spreadsheet>"#,
    );
    for sheet in 0..8 {
        let _ = write!(
            fods,
            r#"<table:table table:name="Budget-{sheet}"><table:table-row><table:table-cell><text:p>Sheet{sheet}</text:p></table:table-cell><table:table-cell><text:p>Total</text:p></table:table-cell></table:table-row><table:table-row table:number-rows-repeated="1048576"><table:table-cell table:number-columns-repeated="16384"><text:p>Cell</text:p></table:table-cell></table:table-row></table:table>"#
        );
    }
    fods.push_str("</office:spreadsheet></office:body></office:document>");

    // 2. Large .odt with 1,500 paragraphs (exceeds small documents, tests bounded plain text & layout blocks).
    let mut odt_body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text>"#,
    );
    for i in 0..1_500 {
        let _ = write!(
            odt_body,
            "<text:p>Paragraph {i}: bounded memory check for open document preview.</text:p>"
        );
    }
    odt_body.push_str("</office:text></office:body></office:document-content>");
    let odt = odf_zip(b"application/vnd.oasis.opendocument.text", &odt_body, None);

    // 3. Large .epub with 160 chapters (> MAX_EPUB_CHAPTERS = 128).
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut epub_entries: Vec<(String, Vec<u8>)> = vec![
        (
            "mimetype".to_owned(),
            b"application/epub+zip".to_vec(),
        ),
        (
            "META-INF/container.xml".to_owned(),
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec(),
        ),
    ];
    for ch in 0..160 {
        let _ = write!(
            manifest,
            r#"<item id="c{ch}" href="c{ch}.xhtml" media-type="application/xhtml+xml"/>"#
        );
        let _ = write!(spine, r#"<itemref idref="c{ch}"/>"#);
        epub_entries.push((
            format!("OEBPS/c{ch}.xhtml"),
            format!(
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter {ch}</h1><p>Bounded EPUB chapter body {ch}.</p></body></html>"#
            )
            .into_bytes(),
        ));
    }
    let opf = format!(
        r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Large Bounded Book</dc:title></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
    );
    epub_entries.push(("OEBPS/content.opf".to_owned(), opf.into_bytes()));
    let epub_refs: Vec<ZipSpec<'_>> = epub_entries
        .iter()
        .map(|(k, v)| ZipSpec::deflated(k.as_str(), v.as_slice()))
        .collect();
    let epub = build_zip(&epub_refs);

    // 4. Large .mbox with 80 messages (> MAX_MBOX_PREVIEW_MESSAGES = 50).
    let mut mbox = String::new();
    for m in 0..80 {
        let _ = write!(
            mbox,
            "From sender{m}@example.test Mon Jan 01 00:00:00 2026\nFrom: sender{m}@example.test\nSubject: Bounded Mail {m}\n\nBody line for message {m}.\n\n"
        );
    }

    for (name, bytes, expect_truncated) in [
        ("large.fods", fods.as_bytes(), true),
        ("large.odt", odt.as_slice(), false),
        ("large.epub", epub.as_slice(), true),
        ("large.mbox", mbox.as_bytes(), true),
    ] {
        let preview = extract_preview(name, bytes).unwrap();
        assert!(
            preview.plain_text.len() <= MAX_PREVIEW_BYTES,
            "{name} plain_text exceeded MAX_PREVIEW_BYTES: {}",
            preview.plain_text.len()
        );
        let block_count: usize = preview.sections.iter().map(|s| s.blocks.len()).sum();
        assert!(
            block_count <= MAX_PREVIEW_BLOCKS,
            "{name} blocks exceeded MAX_PREVIEW_BLOCKS: {block_count}"
        );
        assert!(
            !preview.plain_text.chars().any(crate::bidi::is_bidi_control),
            "{name} leaked bidi control characters"
        );
        if expect_truncated {
            assert!(preview.truncated, "{name} should be flagged as truncated");
        }
        let (doc, doc_truncated) = write_to_document(name, bytes).unwrap();
        assert!(
            doc.blocks.len() <= MAX_PREVIEW_BLOCKS,
            "{name} layout blocks exceeded MAX_PREVIEW_BLOCKS: {}",
            doc.blocks.len()
        );
        assert_eq!(doc_truncated, preview.truncated, "{name}");
    }
}
