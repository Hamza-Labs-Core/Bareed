//! Files Outlook writes by default store their data blocks encoded. These
//! fixtures encode the writer's plain blocks with the MS-PST 5.1 and 5.2
//! tables kept here, apart from the reader's own.
use super::*;

/// `mpbbR` and `mpbbS`, copied from the published specification.
const R: &str = "\
     41361362a8216ebbf416cc047f64e85d1ef2cb2a74c55e35d295479e962d9a884c7d843fdbac31b6485ff6c4\
     d8398be7233b388ec8c1df25b120a546604e9cfbaad35651457c550007c92b9d859b09a08fadb30f63ab894b\
     d7a7155a716642bf264a6b98faea7753b270052cfd593a867ece06eb827857c78d43afb41cd45bcde2e9274f\
     c3087280cfb0eff5286dbe304d3492d50e3c2232e5e4f99fc2d10a8112e1ee918376e397e6618a1779a4b7dc\
     907a5c8c02a6ca69de501a1193b9528758fced1d37491b6ae0293399bd6cd994f340546ff0c673b8d63e6518\
     441fdd6710f10c19ecae03a1147ba90bfff8a3c0a201f72ebc2468750dfeba2fb5d0da3d";
const S: &str = "\
     14530f56b3c87a9ceb65481716159f02cc547c83000d0c0ba262a876dbd9edc7c5a4dcac8574d6d0a79bae9a\
     967166c36399b8dd73928e847da55ed15d93b1575150808952944f4e0a6bbc8d7f6e47464140440111cb033f\
     f7f4e1a98f3c3af9fbf0193082092ec99da08649ee6f4d6dc42d813425871b88aafc06a11238fd4c42726413\
     37246a757743ffe6b44b365ce4d8353d45b92cecb7312b290768a30e697b189e2139be281a5b78f523ca2ab0\
     af3efe048ce7e5983295d3f64ae8a6eae9f3d52f7020f21f0567ad5510cecde3273bdabad7c226d4911dd21c\
     2233f8faf15aefcf90b68bb5bdc0bf08971e6ce261e0c6c159abbb58de5fdf60797eb28a";

fn table(hex: &str) -> [u8; 256] {
    let mut out = [0; 256];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}
fn encode_block(data: &mut [u8], method: u8, key: u32) {
    let (r, s) = (table(R), table(S));
    let mut inverse = [0; 256];
    for (i, &v) in r.iter().enumerate() {
        inverse[usize::from(v)] = i as u8;
    }
    let mut salt = (key ^ (key >> 16)) as u16;
    for b in data {
        if method == 1 {
            *b = r[usize::from(*b)];
            continue;
        }
        let [low, high] = salt.to_le_bytes();
        *b = r[usize::from(b.wrapping_add(low))];
        *b = s[usize::from(b.wrapping_add(high))];
        *b = inverse[usize::from(b.wrapping_sub(high))].wrapping_sub(low);
        salt = salt.wrapping_add(1);
    }
}
fn seal_header(raw: &mut [u8]) {
    let partial = crc(&raw[8..479]);
    raw[4..8].copy_from_slice(&partial.to_le_bytes());
    if raw[10] == 23 {
        let full = crc(&raw[8..524]);
        raw[524..528].copy_from_slice(&full.to_le_bytes());
    }
}
/// Encodes every external data block and nothing else, as Outlook does.
/// Returns the offsets of the encoded and of the internal blocks.
fn encoded(raw: &mut [u8], method: u8) -> (Vec<usize>, Vec<usize>) {
    let (w, root, flag) = if raw[10] == 23 {
        (8, 180, 513)
    } else {
        (4, 164, 461)
    };
    let number = |raw: &[u8], at: usize| word(raw, at, w).unwrap() as usize;
    let (mut data, mut internal) = (vec![], vec![]);
    let mut pages = vec![number(raw, root + 4 + 7 * w)];
    while let Some(page) = pages.pop() {
        let meta = page + 504 - 2 * w;
        let (count, len) = (usize::from(raw[meta]), usize::from(raw[meta + 2]));
        for row in (0..count).map(|i| page + i * len) {
            if raw[meta + 3] != 0 {
                pages.push(number(raw, row + 2 * w));
                continue;
            }
            let (bid, at) = (number(raw, row), number(raw, row + w));
            if bid & 2 != 0 {
                internal.push(at);
                continue;
            }
            let size = u16at(raw, row + 2 * w).unwrap();
            encode_block(&mut raw[at..at + size], method, bid as u32);
            let sum = crc(&raw[at..at + size]);
            let tail = at + (size + w + 8).next_multiple_of(64) - w - 8;
            let slot = tail + if w == 8 { 4 } else { 8 };
            raw[slot..slot + 4].copy_from_slice(&sum.to_le_bytes());
            data.push(at);
        }
    }
    raw[flag] = method;
    seal_header(raw);
    (data, internal)
}
fn mail() -> Vec<Mail> {
    let mail = |folder: &str, subject: &str, mid: &str| Mail {
        folder: folder.into(),
        subject: subject.into(),
        from: "nadia@example.test".into(),
        to: "team@example.test".into(),
        body: "السلام عليكم\r\nThe plan is attached.".into(),
        html: "<p>خطة 2026</p>".into(),
        date: 1_700_000_000,
        mid: mid.into(),
        // Long enough for a data tree: its XBLOCK is internal.
        files: vec![File {
            name: "خطة.bin".into(),
            kind: "application/octet-stream".into(),
            bytes: (0..=255).cycle().take(40_000).collect(),
        }],
        ..Default::default()
    };
    vec![
        mail("Inbox", "Quarterly plan", "one@example.test"),
        mail("مشاريع/2026", "خطة الربع الأول", "two@example.test"),
    ]
}

#[test]
fn outlook_default_and_cyclic_encodings_read_like_the_plain_file() {
    let items = mail();
    for format in ["pst", "ansi"] {
        let plain = encode(&items, format).unwrap();
        for method in [1, 2] {
            let mut raw = plain.clone();
            let (data, internal) = encoded(&mut raw, method);
            assert!(data.len() > 10 && internal.len() > 2);
            assert!(data.iter().all(|&at| raw[at..at + 4] != plain[at..at + 4]));
            assert!(internal
                .iter()
                .all(|&at| raw[at..at + 4] == plain[at..at + 4]));
            let read = decode(&raw, "Inbox")
                .unwrap_or_else(|e| panic!("{format} with encoding {method}: {e}"));
            verify(&items, &read)
                .unwrap_or_else(|e| panic!("{format} with encoding {method}: {e}"));
            assert_eq!(read[0].files, items[0].files);
            assert_eq!(read[1].subject, "خطة الربع الأول");
        }
    }
}

#[test]
fn unknown_encodings_and_damaged_encoded_blocks_are_refused() {
    let plain = encode(&mail(), "pst").unwrap();
    // 0x10 is Windows Information Protection, which needs the owner's keys.
    for method in [3, 0x10, 0xff] {
        let mut raw = plain.clone();
        raw[513] = method;
        seal_header(&mut raw);
        assert!(decode(&raw, "Inbox").is_err(), "encoding {method}");
    }
    for method in [1, 2] {
        let mut raw = plain.clone();
        let (data, _) = encoded(&mut raw, method);
        raw[data[data.len() / 2]] ^= 1;
        assert!(decode(&raw, "Inbox").is_err(), "encoding {method}");
        // Plain blocks under a header that says they are encoded.
        let mut raw = plain.clone();
        raw[513] = method;
        seal_header(&mut raw);
        assert!(decode(&raw, "Inbox").is_err(), "encoding {method}");
    }
}

#[test]
fn an_encoded_archive_is_logged_without_its_contents() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let path = tmp.path().join("private-archive.pst");
    let mut raw = encode(&mail(), "pst").unwrap();
    encoded(&mut raw, 1);
    fs::write(&path, raw).unwrap();
    let sub = crate::diagnostics::RedactedFileSubscriber::for_profile(tmp.path()).unwrap();
    let preview = tracing::subscriber::with_default(sub, || {
        transfer(
            &store,
            crate::calendar::LOCAL,
            &json!({"format":"import","path":path}),
        )
        .unwrap()
    });
    assert_eq!(preview["messages"], 2);
    let log = fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap();
    assert!(log.contains("event=archive.pst_read"), "{log}");
    assert!(log.contains("encoding=\"permute\""), "{log}");
    for leaked in [
        "nadia",
        "example.test",
        "Quarterly",
        "خطة",
        "private-archive",
    ] {
        assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
    }
}
