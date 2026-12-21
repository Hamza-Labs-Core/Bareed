//! Finds how much of a message is safe to hand to the parser. Every part,
//! header and address costs the parser far more memory than the few bytes a
//! sender spends on it, and it has no limit of its own.
use mail_parser::parsers::MessageStream;
use mail_parser::{Address, Header, HeaderName, HeaderValue, MessageParser};
use std::sync::OnceLock;

/// The most parts, forwarded messages included.
pub(super) const MAX_PARTS: usize = 20_000;
/// How deep forwarded messages may sit inside each other. The parser's result
/// is freed one level inside the other, so a deep one ends the process.
const MAX_DEPTH: usize = 50;
/// The most headers of all parts, with the addresses and values in them.
const MAX_HEADERS: usize = 100_000;
/// The longest headers of one part, and of all parts together.
const MAX_HEADER_BYTES: usize = 1 << 20;
const MAX_ALL_HEADER_BYTES: usize = 8 << 20;
/// The longest description of a part. Its values are joined pairwise.
const MAX_PART_HEADER: usize = 16 * 1024;
/// The longest boundary. The standard allows 70.
const MAX_BOUNDARY: usize = 256;
/// What may be spent on boundaries that never appear: the parser reads the
/// whole rest of the message for each.
const MAX_SEARCH: usize = 1 << 30;
/// How often the parser opens an encoded message inside another.
const ENCODED_DEPTH: usize = 3;

#[derive(Clone)]
struct Budget {
    parts: usize,
    headers: usize,
    header_bytes: usize,
    search: usize,
}

const FULL: Budget = Budget { parts: MAX_PARTS, headers: MAX_HEADERS, header_bytes: MAX_ALL_HEADER_BYTES, search: MAX_SEARCH };

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Message,
    Digest,
    Other,
}

struct Level {
    kind: Kind,
    boundary: Option<Vec<u8>>,
}

/// The message up to where it has more than the parser may be given, so all
/// of any ordinary message.
pub(crate) fn within(raw: &[u8]) -> &[u8] {
    let cut = measure(raw, ENCODED_DEPTH, &mut FULL.clone()).unwrap_or(raw.len());
    &raw[..cut]
}

/// Walks the message as `MessageParser::parse` does, with its own readers, so
/// both see the same parts, but keeps nothing. Returns where to cut.
fn measure(raw: &[u8], depth: usize, budget: &mut Budget) -> Option<usize> {
    let mut stream = MessageStream::new(raw);
    let mut level = Level { kind: Kind::Message, boundary: None };
    let mut stack: Vec<(Level, bool)> = vec![];
    loop {
        let start = stream.offset();
        let headers = match read_headers(raw, start, budget) {
            Ok(Some(headers)) => headers,
            Ok(None) => {
                budget.parts = budget.parts.saturating_sub(1);
                return None;
            }
            Err(cut) => return Some(cut),
        };
        if budget.parts == 0 {
            return Some(start);
        }
        budget.parts -= 1;
        stream.skip_bytes(headers.end - start);
        let body = headers.end;
        let mut kind = headers.kind.unwrap_or(if level.kind == Kind::Digest { Kind::Message } else { Kind::Other });
        if let Some(boundary) = headers.boundary {
            if boundary.len() > MAX_BOUNDARY {
                return Some(body);
            }
            if stream.seek_next_part(&boundary) {
                stack.push((std::mem::replace(&mut level, Level { kind, boundary: Some(boundary) }), false));
                stream.skip_crlf();
                continue;
            }
            let Some(left) = budget.search.checked_sub((raw.len() - body) * (1 + boundary.len() / 16)) else { return Some(body) };
            budget.search = left;
            kind = Kind::Other;
        }
        if kind == Kind::Message && headers.encoding == Encoding::None {
            if stack.iter().filter(|(_, message)| *message).count() >= MAX_DEPTH {
                return Some(body);
            }
            let boundary = level.boundary.take();
            stack.push((std::mem::replace(&mut level, Level { kind: Kind::Message, boundary }), true));
            continue;
        }
        if headers.encoding == Encoding::Base64 {
            // The parser sets memory aside for the whole rest of the message.
            let Some(left) = budget.search.checked_sub((raw.len() - body) / 64) else { return Some(body) };
            budget.search = left;
        }
        let boundary = level.boundary.as_deref().unwrap_or_default();
        let (end, bytes) = match headers.encoding {
            Encoding::Base64 => stream.decode_base64_mime(boundary),
            Encoding::QuotedPrintable => stream.decode_quoted_printable_mime(boundary),
            Encoding::None => stream.mime_part(boundary),
        };
        if end == usize::MAX {
            if !stream.seek_part_end(level.boundary.as_deref()).1 {
                level.boundary = None;
            }
        } else if kind == Kind::Message && depth > 0 && measure(&bytes, depth - 1, budget).is_some() {
            return Some(body);
        }
        if level.boundary.is_none() {
            if stream.offset() >= raw.len() {
                return None;
            }
            continue;
        }
        loop {
            if level.kind == Kind::Message {
                let Some((mut outer, true)) = stack.pop() else { return None };
                outer.boundary = level.boundary.take();
                level = outer;
            }
            if !stream.is_multipart_end() {
                break;
            }
            let Some((outer, _)) = stack.pop() else { return None };
            level = outer;
            if !level.boundary.as_deref().is_some_and(|boundary| stream.seek_next_part_offset(boundary).is_some()) {
                return None;
            }
        }
    }
}

#[derive(PartialEq)]
enum Encoding {
    None,
    Base64,
    QuotedPrintable,
}

struct PartHeaders {
    end: usize,
    /// Nothing when the part does not say what it is.
    kind: Option<Kind>,
    boundary: Option<Vec<u8>>,
    encoding: Encoding,
}

/// The headers at `start`, nothing when the message ends in them, or where to
/// cut when they pass a limit.
fn read_headers(raw: &[u8], start: usize, budget: &mut Budget) -> Result<Option<PartHeaders>, usize> {
    let limit = MAX_HEADER_BYTES.min(budget.header_bytes);
    let window = &raw[..raw.len().min(start + limit)];
    let at = |header: &Header| start + header.offset_field as usize;
    // First only where each header is, which is cheap whatever is in them.
    // Populate `header_map` with one entry: `mail-parser` ignores
    // `default_header_*` when `header_map` is empty and falls back to full
    // structured parsing (including `parse_content_type()`).
    let mut stream = MessageStream::new(&window[start..]);
    let mut places = vec![];
    static PLAIN: OnceLock<MessageParser> = OnceLock::new();
    let plain = PLAIN.get_or_init(|| {
        MessageParser::new()
            .ignore_header(HeaderName::MimeVersion)
            .default_header_ignore()
    });
    let complete = stream.parse_headers(plain, &mut places);
    if !complete && window.len() < raw.len() {
        return Err(places.last().map_or(start, at));
    }
    for (n, header) in places.iter().enumerate() {
        let long = (header.offset_end - header.offset_start) as usize > MAX_PART_HEADER;
        if n >= budget.headers || long && matches!(header.name, HeaderName::ContentType | HeaderName::ContentDisposition) {
            return Err(at(header));
        }
    }
    budget.header_bytes -= stream.offset();
    let mut stream = MessageStream::new(&window[start..]);
    let mut headers = vec![];
    let complete = stream.parse_headers(&MessageParser::default(), &mut headers);
    for header in &headers {
        let cost = 1 + match &header.value {
            HeaderValue::Address(Address::List(list)) => list.len(),
            HeaderValue::Address(Address::Group(groups)) => groups.iter().map(|group| 1 + group.addresses.len()).sum(),
            HeaderValue::TextList(list) => list.len(),
            HeaderValue::ContentType(kind) => kind.attributes().map_or(0, |list| list.len()),
            _ => 0,
        };
        budget.headers = budget.headers.checked_sub(cost).ok_or_else(|| at(header))?;
    }
    if !complete {
        return Ok(None);
    }
    let last = |name: HeaderName| headers.iter().rev().find(|header| header.name == name).map(|header| &header.value);
    let content = last(HeaderName::ContentType).and_then(HeaderValue::as_content_type);
    let multipart = content.is_some_and(|c| c.ctype() == "multipart");
    let kind = content.map(|c| match (c.ctype(), c.subtype()) {
        ("multipart", Some("digest")) => Kind::Digest,
        ("message", Some("rfc822" | "global")) => Kind::Message,
        _ => Kind::Other,
    });
    let boundary = content.filter(|_| multipart).and_then(|c| c.attribute("boundary")).map(|b| b.as_bytes().to_vec());
    let encoding = match last(HeaderName::ContentTransferEncoding) {
        Some(HeaderValue::Text(name)) if name.eq_ignore_ascii_case("base64") => Encoding::Base64,
        Some(HeaderValue::Text(name)) if name.eq_ignore_ascii_case("quoted-printable") => Encoding::QuotedPrintable,
        _ => Encoding::None,
    };
    Ok(Some(PartHeaders { end: start + stream.offset(), kind, boundary, encoding }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_parser::{Message, PartType};
    use std::time::{Duration, Instant};

    const HEAD: &str = "From: a@b.test\r\nSubject: s\r\n";

    fn repeated(head: &str, piece: &str, bytes: usize) -> Vec<u8> {
        let mut raw = head.as_bytes().to_vec();
        while raw.len() < bytes {
            raw.extend_from_slice(piece.as_bytes());
        }
        raw
    }
    fn parts(message: &Message) -> usize {
        message
            .parts
            .iter()
            .map(|part| 1 + if let PartType::Message(inner) = &part.body { parts(inner) } else { 0 })
            .sum()
    }
    fn parsed(raw: &[u8]) -> usize {
        MessageParser::default().parse(raw).map_or(0, |message| parts(&message))
    }
    /// The parser checks itself in debug builds and stops on some broken
    /// messages; those say nothing about the count.
    fn parsed_checked(raw: &[u8]) -> Option<usize> {
        std::panic::catch_unwind(|| parsed(raw)).ok()
    }

    #[test]
    fn no_way_to_write_a_boundary_hides_parts_from_the_count() {
        let start = Instant::now();
        // Boundaries that are none, of every length up to 64.
        let decoys: String = (1..65).map(|n| format!("X-{n}: boundary={}\r\n", "-".repeat(n))).collect();
        for boundary in [
            "boundary=X", "BOUNDARY=\"X\"", "boundary*=us-ascii''X", "boundary*0=X", "boundary*0*=us-ascii''X",
            "boundary =X", "boundary=\"\\X\"", "boundary=(note) X",
        ] {
            let head = format!("{HEAD}{decoys}Content-Type: multipart/mixed; {boundary}\r\n\r\n");
            let raw = repeated(&head, "--X\r\n\r\na\r\n", 2 << 20);
            let safe = within(&raw);
            assert!(safe.len() < raw.len(), "{boundary}");
            let count = parsed(safe);
            assert!((2..=MAX_PARTS + 1).contains(&count), "{boundary}: {count}");
        }
        // A boundary of 2,000 characters, and parts inside parts.
        let long = "b".repeat(2000);
        let raw = repeated(
            &format!("{HEAD}Content-Type: multipart/mixed; boundary={long}\r\n\r\n"),
            &format!("--{long}\r\n\r\na\r\n"),
            2 << 20,
        );
        assert!(parsed(within(&raw)) <= 2);
        let raw = repeated(HEAD, "Content-Type: message/rfc822\r\n\r\n", 2 << 20);
        assert!((10..=MAX_DEPTH + 2).contains(&parsed(within(&raw))));
        // 2 MB of dashes took 27 seconds.
        let raw = repeated(&format!("{HEAD}{decoys}\r\n"), "-", 2 << 20);
        assert_eq!(within(&raw).len(), raw.len());
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", start.elapsed());
    }

    #[test]
    fn headers_without_end_are_cut() {
        let start = Instant::now();
        for (first, piece) in [(HEAD, "a:\r\n"), ("To: ", "a,"), ("To: ", "g:a;"), ("To: ", "a,\r\n ")] {
            let raw = repeated(first, piece, 4 << 20);
            let safe = within(&raw);
            assert!(safe.len() <= MAX_HEADER_BYTES, "{piece:?}");
        }
        // Enough of a description's values to be slow to join.
        let values: String = (0..5000).map(|n| format!("; x*{n}=a")).collect();
        let raw = format!("{HEAD}Content-Type: a/b{values}\r\n\r\nhi");
        assert_eq!(within(raw.as_bytes()), HEAD.as_bytes());
        // Many recipients and long headers are ordinary.
        let people: String = (0..3000).map(|n| format!("Person {n} <person{n}@example.test>,\r\n ")).collect();
        let raw = format!("{HEAD}To: {people}z@b.test\r\nX-Long: {}\r\n\r\nhi", "x".repeat(200_000));
        assert_eq!(within(raw.as_bytes()).len(), raw.len());
        assert!(start.elapsed() < Duration::from_secs(30), "{:?}", start.elapsed());
    }

    #[test]
    fn long_content_type_continuations_are_cut_without_quadratic_blowup() {
        // A ~1 MiB Content-Type header (under MAX_HEADER_BYTES so the whole
        // header fits in the pass-1 window) with a large x*0 value and 50,000
        // tiny continuations. Pass 1 must skip structured parsing so
        // `MAX_PART_HEADER` cuts it in milliseconds instead of blowing up.
        let mut raw = format!("{HEAD}Content-Type: text/plain; x*0={}", "a".repeat(400_000));
        for n in 1..=50_000 {
            raw.push_str(&format!("; x*{n}=a"));
        }
        raw.push_str("\r\n\r\nhi");
        assert!(raw.len() < MAX_HEADER_BYTES, "whole header must fit in pass-1 window: {}", raw.len());
        let start = Instant::now();
        assert_eq!(within(raw.as_bytes()), HEAD.as_bytes());
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
    }

    #[test]
    fn searching_for_boundaries_that_never_come_ends() {
        let head = format!("{HEAD}Content-Type: multipart/mixed; boundary=X\r\n\r\n");
        let raw = repeated(&head, "--X\r\nContent-Type: multipart/mixed; boundary=NONE\r\n\r\na\r\n", 100_000);
        let cut = measure(&raw, ENCODED_DEPTH, &mut Budget { search: 1_000_000, ..FULL }).unwrap();
        assert!(cut < 2000 && parsed(&raw[..cut]) < 20, "{cut}");
        // One that never comes is a mistake in an ordinary message.
        assert_eq!(within(&raw[..500]).len(), 500);
        // As does setting memory aside for every small encoded part.
        let raw = repeated(&head, "--X\r\nContent-Transfer-Encoding: base64\r\n\r\nYQ==\r\n", 100_000);
        let cut = measure(&raw, ENCODED_DEPTH, &mut Budget { search: 20_000, ..FULL }).unwrap();
        assert!(cut < 2000, "{cut}");
        assert_eq!(within(&raw).len(), raw.len());
    }

    /// What is counted is what the parser finds, however the message is put
    /// together.
    #[test]
    fn the_count_and_the_parser_see_the_same_parts() {
        const PIECES: &[&str] = &[
            "\r\n", "\n", "\r\n\r\n", "--", "-", "X", " ", "\t", ":", "a", "YWJj", "=41", "\"", "(", "\\", ";", "--X", "--Y", "--X--", "--Y--",
            "\r\n--X\r\n", "\r\n--X\r\n", "\r\n--X\r\n\r\n", "\r\n--Y\r\n", "\r\n--Y\r\n", "\r\n--Y--\r\n", "\r\n--X--\r\n",
            "Content-Type: multipart/mixed; boundary=Y\r\n\r\n--Y\r\n",
            "Content-Type: multipart/digest; boundary*0=Y\r\n\r\n--Y\r\n",
            "Content-Type: multipart/alternative; boundary=\"X\"\r\n\r\n--X\r\n",
            "Content-Type: multipart/mixed; boundary=NONE\r\n\r\n", "Content-Type: message/rfc822\r\n\r\n",
            "Content-Type: ", "multipart/mixed\r\n", "text/html\r\n", "Subject: hi\r\n", "From: a <a@b>, c\r\n", "Date: Tue\r\n",
            "To: g: a, b;\r\n", "Message-ID: <a>\r\n", "Received: from x by y; z\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n\r\n", "Content-Transfer-Encoding: base64\r\n\r\nYWJj",
            // A message in base64: two parts.
            "Content-Type: message/rfc822\r\nContent-Transfer-Encoding: base64\r\n\r\nQ29udGVudC1UeXBlOiBtdWx0aXBhcnQvbWl4ZWQ7IGJvdW5kYXJ5PVgNCg0KLS1YDQoNCmENCi0tWA0KDQpiDQo=\r\n",
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let mut large = 0;
        for _ in 0..20_000 {
            let mut raw = String::new();
            if next(4) > 0 {
                raw.push_str("Content-Type: multipart/mixed; boundary=X\r\n\r\n--X\r\n");
            }
            for _ in 0..5 + next(45) {
                raw.push_str(PIECES[next(PIECES.len())]);
            }
            let mut budget = FULL;
            assert_eq!(measure(raw.as_bytes(), ENCODED_DEPTH, &mut budget), None);
            let Some(found) = parsed_checked(raw.as_bytes()) else { continue };
            let counted = MAX_PARTS - budget.parts;
            // Where a message ends in headers, they may count as one more.
            assert!(found <= counted && counted <= 2 * found + 1, "{counted} {found} {raw:?}");
            large += usize::from(found > 5);
        }
        assert!(large > 1000, "{large}");
    }
}
