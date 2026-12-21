//! What reading a saved Outlook message promises: its fields, wherever in
//! the file they are kept, and nothing but a plain "no" for a file that is
//! damaged, cut short or something else.
use super::*;

const NONE: u32 = 0xFFFF_FFFF;
const END: u32 = 0xFFFF_FFFE;

/// A stream, or a storage with streams inside.
pub enum Node {
    Stream(&'static str, Vec<u8>),
    Storage(&'static str, Vec<(&'static str, Vec<u8>)>),
}

/// Text as a message keeps it: two bytes a unit.
pub fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// The stream of short fields, saying when the message was sent.
pub fn sent_at(seconds: i64) -> Vec<u8> {
    let mut out = vec![0u8; 32];
    out.extend_from_slice(&0x0039_0040u32.to_le_bytes());
    out.extend_from_slice(&6u32.to_le_bytes());
    out.extend_from_slice(&(((seconds + 11_644_473_600) as u64) * 10_000_000).to_le_bytes());
    out
}

/// A compound file holding these, laid out as Outlook lays one out: short
/// streams in the small sectors, long ones in sectors of their own.
pub fn compound(nodes: &[Node]) -> Vec<u8> {
    struct Line {
        name: String,
        kind: u8,
        right: u32,
        child: u32,
        data: Vec<u8>,
    }
    let mut lines = vec![Line { name: "Root Entry".into(), kind: 5, right: NONE, child: NONE, data: Vec::new() }];
    for node in nodes {
        let (name, kind, data) = match node {
            Node::Stream(name, data) => (*name, 2, data.clone()),
            Node::Storage(name, _) => (*name, 1, Vec::new()),
        };
        lines.push(Line { name: name.into(), kind, right: NONE, child: NONE, data });
    }
    let top = nodes.len();
    for at in 1..top {
        lines[at].right = at as u32 + 1;
    }
    if top > 0 {
        lines[0].child = 1;
    }
    for (at, node) in nodes.iter().enumerate() {
        let Node::Storage(_, inside) = node else { continue };
        let first = lines.len();
        for (number, (name, data)) in inside.iter().enumerate() {
            let right = if number + 1 < inside.len() { (first + number + 1) as u32 } else { NONE };
            lines.push(Line { name: (*name).into(), kind: 2, right, child: NONE, data: data.clone() });
        }
        if !inside.is_empty() {
            lines[at + 1].child = first as u32;
        }
    }
    // Where every stream goes: (first sector, in the small sectors).
    let mut small = Vec::new();
    let mut small_fat: Vec<u32> = Vec::new();
    let mut large: Vec<Vec<u8>> = Vec::new();
    let mut places = vec![(END, false); lines.len()];
    for (at, line) in lines.iter().enumerate() {
        if line.kind != 2 || line.data.is_empty() {
            continue;
        }
        if line.data.len() < 4096 {
            let first = small_fat.len() as u32;
            let count = line.data.len().div_ceil(64);
            for number in 0..count {
                small_fat.push(if number + 1 < count { first + number as u32 + 1 } else { END });
            }
            small.extend_from_slice(&line.data);
            small.resize(small_fat.len() * 64, 0);
            places[at] = (first, true);
        } else {
            places[at] = (large.len() as u32, false);
            large.push(line.data.clone());
        }
    }
    let sectors = |bytes: usize| bytes.div_ceil(512);
    let directory_sectors = sectors(lines.len() * 128);
    let small_fat_sectors = sectors(small_fat.len() * 4);
    let small_sectors = sectors(small.len());
    // Sector 0 is the table; then the directory, the small table, the small
    // sectors' stream, and the long streams.
    let directory_at = 1;
    let small_fat_at = directory_at + directory_sectors;
    let small_at = small_fat_at + small_fat_sectors;
    let mut large_at = Vec::new();
    let mut next = small_at + small_sectors;
    for data in &large {
        large_at.push(next);
        next += sectors(data.len());
    }
    assert!(next <= 128, "too much for one table sector");
    let mut fat = vec![NONE; 128];
    fat[0] = 0xFFFF_FFFD;
    let run = |fat: &mut Vec<u32>, first: usize, count: usize| {
        for number in 0..count {
            fat[first + number] = if number + 1 < count { (first + number + 1) as u32 } else { END };
        }
    };
    run(&mut fat, directory_at, directory_sectors);
    run(&mut fat, small_fat_at, small_fat_sectors);
    run(&mut fat, small_at, small_sectors);
    for (data, first) in large.iter().zip(&large_at) {
        run(&mut fat, *first, sectors(data.len()));
    }

    let mut out = vec![0u8; 512];
    out[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    out[24..26].copy_from_slice(&0x3Eu16.to_le_bytes());
    out[26..28].copy_from_slice(&3u16.to_le_bytes());
    out[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
    out[30..32].copy_from_slice(&9u16.to_le_bytes());
    out[32..34].copy_from_slice(&6u16.to_le_bytes());
    out[44..48].copy_from_slice(&1u32.to_le_bytes());
    out[48..52].copy_from_slice(&(directory_at as u32).to_le_bytes());
    out[56..60].copy_from_slice(&4096u32.to_le_bytes());
    let small_fat_first = if small_fat_sectors > 0 { small_fat_at as u32 } else { END };
    out[60..64].copy_from_slice(&small_fat_first.to_le_bytes());
    out[64..68].copy_from_slice(&(small_fat_sectors as u32).to_le_bytes());
    out[68..72].copy_from_slice(&END.to_le_bytes());
    out[76..80].copy_from_slice(&0u32.to_le_bytes());
    for place in 1..109 {
        out[76 + 4 * place..80 + 4 * place].copy_from_slice(&NONE.to_le_bytes());
    }
    for entry in &fat {
        out.extend_from_slice(&entry.to_le_bytes());
    }
    for (at, line) in lines.iter().enumerate() {
        let mut raw = [0u8; 128];
        let name = wide(&line.name);
        raw[..name.len()].copy_from_slice(&name);
        raw[64..66].copy_from_slice(&(name.len() as u16 + 2).to_le_bytes());
        raw[66] = line.kind;
        raw[67] = 1;
        raw[68..72].copy_from_slice(&NONE.to_le_bytes());
        raw[72..76].copy_from_slice(&line.right.to_le_bytes());
        raw[76..80].copy_from_slice(&line.child.to_le_bytes());
        let (start, size) = if at == 0 {
            (if small_sectors > 0 { small_at as u32 } else { END }, small.len())
        } else {
            let (first, is_small) = places[at];
            (if is_small || first == END { first } else { large_at[first as usize] as u32 }, line.data.len())
        };
        raw[116..120].copy_from_slice(&start.to_le_bytes());
        raw[120..128].copy_from_slice(&(size as u64).to_le_bytes());
        out.extend_from_slice(&raw);
    }
    // The rest of the directory's last sector: empty places.
    while out.len() % 512 != 0 {
        let mut raw = [0u8; 128];
        for field in [68, 72, 76] {
            raw[field..field + 4].copy_from_slice(&NONE.to_le_bytes());
        }
        out.extend_from_slice(&raw);
    }
    for entry in &small_fat {
        out.extend_from_slice(&entry.to_le_bytes());
    }
    while out.len() % 512 != 0 {
        out.extend_from_slice(&NONE.to_le_bytes());
    }
    out.extend_from_slice(&small);
    out.resize(out.len().div_ceil(512) * 512, 0);
    for data in &large {
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out
}

/// Sunday 20 December 2026, 09:00 UTC.
pub const WHEN: i64 = 1_797_757_200;

/// A message with one of everything a preview shows.
pub fn sample(body: &str) -> Vec<u8> {
    compound(&[
        Node::Stream("__properties_version1.0", sent_at(WHEN)),
        Node::Stream("__substg1.0_0037001F", wide("Quarterly numbers")),
        Node::Stream("__substg1.0_0C1A001F", wide("Ann Example")),
        Node::Stream("__substg1.0_5D01001F", wide("ann@example.test")),
        Node::Stream("__substg1.0_0E04001F", wide("Bob; Carol")),
        Node::Stream("__substg1.0_0E03001F", wide("Dan")),
        Node::Stream("__substg1.0_1000001F", wide(body)),
        Node::Storage("__attach_version1.0_#00000000", vec![
            ("__substg1.0_3704001F", wide("NUMBER~1.XLS")),
            ("__substg1.0_3707001F", wide("numbers 2026.xlsx")),
            ("__substg1.0_37010102", vec![1, 2, 3]),
        ]),
        Node::Storage("__attach_version1.0_#00000001", vec![("__substg1.0_3704001F", wide("notes.txt"))]),
        Node::Storage("__recip_version1.0_#00000000", vec![("__substg1.0_3001001F", wide("Bob"))]),
    ])
}

#[test]
fn a_saved_message_gives_up_its_fields() {
    let message = read(&sample("Hello from Outlook.\r\nSecond line.")).expect("a message");
    assert_eq!(
        message,
        Message {
            subject: "Quarterly numbers".into(),
            from: "Ann Example".into(),
            address: "ann@example.test".into(),
            to: "Bob; Carol".into(),
            cc: "Dan".into(),
            sent: Some(WHEN),
            body: "Hello from Outlook.\r\nSecond line.".into(),
            html: None,
            // The long name where there is one, else the short one.
            files: vec!["numbers 2026.xlsx".into(), "notes.txt".into()],
        }
    );
}

#[test]
fn a_long_text_is_read_from_sectors_of_its_own() {
    // Past 4096 bytes a stream leaves the small sectors.
    let long: String = (0..600).map(|n| format!("Line {n} of the report.\r\n")).collect();
    assert!(wide(&long).len() > 8192);
    let message = read(&sample(&long)).expect("a message");
    assert_eq!(message.body, long);
    assert_eq!(message.subject, "Quarterly numbers");
}

#[test]
fn older_encodings_and_a_web_text_are_read_too() {
    let bytes = compound(&[
        Node::Stream("__substg1.0_0037001E", b"Plain subject".to_vec()),
        Node::Stream("__substg1.0_1000001E", b"Plain body".to_vec()),
        Node::Stream("__substg1.0_10130102", b"<p>Web <b>body</b></p>".to_vec()),
        Node::Stream("__substg1.0_0C1F001E", b"old@example.test".to_vec()),
    ]);
    let message = read(&bytes).expect("a message");
    assert_eq!((message.subject.as_str(), message.body.as_str()), ("Plain subject", "Plain body"));
    assert_eq!(message.html.as_deref(), Some("<p>Web <b>body</b></p>"));
    assert_eq!(message.address, "old@example.test");
    assert_eq!((message.sent, message.files.len()), (None, 0));
}

#[test]
fn a_compound_file_that_is_not_a_message_is_not_read_as_one() {
    // An old Word file is a compound file too.
    let word = compound(&[Node::Stream("WordDocument", vec![7; 5000]), Node::Stream("1Table", vec![1; 100])]);
    assert!(looks_like(&word));
    assert_eq!(read(&word), None);
    assert_eq!(read(&compound(&[])), None);
    assert_eq!(read(b"not a compound file at all"), None);
    assert_eq!(read(&[]), None);
    assert!(!looks_like(b"PK\x03\x04"));
}

#[test]
fn a_damaged_file_is_refused_without_a_crash_or_a_hang() {
    let whole = sample(&"A long enough text to need sectors of its own. ".repeat(200));
    // Cut short anywhere.
    for cut in (0..whole.len()).step_by(61) {
        let _ = read(&whole[..cut]);
    }
    // Any one byte wrong, through the header, the tables and the directory.
    for at in 0..2048.min(whole.len()) {
        let mut bad = whole.clone();
        bad[at] ^= 0xFF;
        let _ = read(&bad);
    }
    // A chain that goes round in a ring: sector 1 points at itself.
    let mut ring = whole.clone();
    ring[512 + 4..512 + 8].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(read(&ring), None);
    // A directory whose entries all point at each other.
    let mut tangled = whole.clone();
    for entry in 0..8 {
        let at = 1024 + entry * 128;
        for field in [68, 72, 76] {
            tangled[at + field..at + field + 4].copy_from_slice(&((entry as u32 + 1) % 8).to_le_bytes());
        }
    }
    let _ = read(&tangled);
    // A stream that says it is longer than the file.
    let mut greedy = whole.clone();
    greedy[1024 + 128 + 120..1024 + 128 + 128].copy_from_slice(&u64::MAX.to_le_bytes());
    let _ = read(&greedy);
}
