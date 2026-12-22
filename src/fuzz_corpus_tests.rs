//! SEC-10 checked-in corpus replay and time-boxed mutation fuzz tests for
//! the four untrusted-input parsers:
//! - `provider::mime::read`
//! - `provider::mime::clean::picture_html`
//! - `pictures::decode`
//! - `bimi::sanitize_svg_tiny_ps`
//!
//! Runs fast (~1s per target) during normal `cargo test`, and for
//! `BAREED_FUZZ_SECS` seconds per target in `.github/workflows/audit.yml`.
use std::path::PathBuf;
use std::time::{Duration, Instant};

const MAX_INPUT_DURATION: Duration = Duration::from_secs(2);

fn fuzz_duration() -> Duration {
    let secs = std::env::var("BAREED_FUZZ_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1)
        .clamp(1, 300);
    Duration::from_secs(secs)
}

fn load_corpus(target: &str) -> Vec<(String, Vec<u8>)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fuzz")
        .join("corpus")
        .join(target);
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("missing fuzz corpus directory {}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .collect();
    entries.sort_by_key(|e| e.file_name());
    assert!(
        !entries.is_empty(),
        "fuzz corpus directory {} must not be empty",
        dir.display()
    );
    entries
        .into_iter()
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let bytes = std::fs::read(e.path()).unwrap();
            (name, bytes)
        })
        .collect()
}

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next() as usize) % bound
        }
    }
}

fn mutate(rng: &mut XorShift64, seeds: &[Vec<u8>]) -> Vec<u8> {
    let mut buf = seeds[rng.usize(seeds.len())].clone();
    if buf.is_empty() {
        buf.push(rng.next() as u8);
    }
    let ops = 1 + rng.usize(4);
    for _ in 0..ops {
        match rng.usize(5) {
            0 if !buf.is_empty() => {
                // Flip a bit.
                let idx = rng.usize(buf.len());
                buf[idx] ^= 1u8 << (rng.next() & 7);
            }
            1 if !buf.is_empty() => {
                // Truncate or delete a slice.
                let a = rng.usize(buf.len());
                let b = (a + 1 + rng.usize(buf.len() - a)).min(buf.len());
                buf.drain(a..b);
            }
            2 if buf.len() < 16_384 => {
                // Insert random or interesting boundary bytes.
                const TOKENS: &[&[u8]] = &[
                    b"<script>",
                    b"<!ENTITY ",
                    b"\r\n--b1\r\n",
                    b"u/**/rl(",
                    b"\x00\xff\xfe",
                    b"<!-->",
                    b"\x89PNG\r\n\x1a\n",
                ];
                let tok = TOKENS[rng.usize(TOKENS.len())];
                let pos = rng.usize(buf.len() + 1);
                buf.splice(pos..pos, tok.iter().copied());
            }
            3 => {
                // Splice with another seed.
                let other = &seeds[rng.usize(seeds.len())];
                if !other.is_empty() && buf.len() < 16_384 {
                    let cut1 = rng.usize(buf.len() + 1);
                    let cut2 = rng.usize(other.len());
                    buf.truncate(cut1);
                    buf.extend_from_slice(&other[cut2..]);
                }
            }
            _ if !buf.is_empty() => {
                // Overwrite a byte with a boundary value.
                let idx = rng.usize(buf.len());
                const EDGE: &[u8] = &[0x00, 0x0a, 0x0d, 0x22, 0x27, 0x3c, 0x3e, 0x7f, 0xff];
                buf[idx] = EDGE[rng.usize(EDGE.len())];
            }
            _ => {}
        }
    }
    if buf.len() > 32_768 {
        buf.truncate(32_768);
    }
    buf
}

fn run_target(target: &str, seed: u64, mut f: impl FnMut(&[u8])) {
    let corpus = load_corpus(target);
    for (name, bytes) in &corpus {
        let start = Instant::now();
        f(bytes);
        let elapsed = start.elapsed();
        assert!(
            elapsed <= MAX_INPUT_DURATION,
            "[{target}] corpus file {name} took {elapsed:?} (> {MAX_INPUT_DURATION:?})"
        );
    }
    let seeds: Vec<Vec<u8>> = corpus.into_iter().map(|(_, b)| b).collect();
    let mut rng = XorShift64(seed);
    let budget = fuzz_duration();
    let deadline = Instant::now() + budget;
    let mut iterations = 0usize;
    while Instant::now() < deadline && iterations < 50_000 {
        let input = mutate(&mut rng, &seeds);
        let start = Instant::now();
        f(&input);
        let elapsed = start.elapsed();
        assert!(
            elapsed <= MAX_INPUT_DURATION,
            "[{target}] mutated input (len={}) took {elapsed:?} (> {MAX_INPUT_DURATION:?})",
            input.len()
        );
        iterations += 1;
    }
    assert!(iterations > 0, "[{target}] expected at least one fuzz iteration");
}

#[test]
fn corpus_and_short_fuzz_mime_read() {
    let when = chrono::DateTime::from_timestamp(1_700_000_000, 0)
        .unwrap()
        .fixed_offset();
    run_target("mime_read", 0x5EED_0001, |data| {
        let _ = crate::provider::mime::read(data, when);
    });
}

#[test]
fn corpus_and_short_fuzz_picture_html() {
    run_target("picture_html", 0x5EED_0002, |data| {
        let html = String::from_utf8_lossy(data);
        let _ = crate::provider::mime::picture_html(&html);
    });
}

#[test]
fn corpus_and_short_fuzz_pictures_decode() {
    run_target("pictures_decode", 0x5EED_0003, |data| {
        let _ = crate::pictures::decode(data);
    });
}

#[test]
fn corpus_and_short_fuzz_bimi_svg() {
    run_target("bimi_svg", 0x5EED_0004, |data| {
        let _ = crate::bimi::sanitize_svg_tiny_ps(data);
    });
}
