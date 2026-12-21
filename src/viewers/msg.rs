//! A message saved by Outlook (.msg): a compound file, which is a small
//! file system of named streams, holding the message's fields one stream
//! each. Only what a preview needs is read: who, when, what about, the
//! text, and the names of the files. Every offset and length comes from the
//! file, so every one is checked, and every chain is followed only as far
//! as the file is long. Runs in the engine process.

/// What a preview shows of a saved message.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub subject: String,
    pub from: String,
    pub address: String,
    pub to: String,
    pub cc: String,
    /// When it was sent, in seconds since 1970.
    pub sent: Option<i64>,
    pub body: String,
    pub html: Option<String>,
    /// The names of its files.
    pub files: Vec<String>,
}

const SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
/// Sector numbers from here up are marks, not sectors.
const LAST: u32 = 0xFFFF_FFFA;
/// The most of one stream that is read, and of the directory.
const MAX_STREAM: usize = 8 << 20;
const MAX_ENTRIES: usize = 16_384;
const MAX_FILES: usize = 200;

/// True for the first bytes of a compound file.
pub fn looks_like(bytes: &[u8]) -> bool {
    bytes.starts_with(&SIGNATURE)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let b = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let b = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

/// One name in the compound file: a stream, or a storage that holds more.
#[derive(Clone, Debug)]
struct Entry {
    name: String,
    /// 1 a storage, 2 a stream, 5 the root.
    kind: u8,
    left: u32,
    right: u32,
    child: u32,
    start: u32,
    size: u64,
}

struct Compound<'a> {
    bytes: &'a [u8],
    /// The size of a sector, and of a small one.
    sector: usize,
    /// Streams shorter than this live in the small sectors.
    cutoff: u64,
    fat: Vec<u32>,
    small_fat: Vec<u32>,
    /// The stream the small sectors are cut from.
    small: Vec<u8>,
    entries: Vec<Entry>,
}

impl<'a> Compound<'a> {
    fn open(bytes: &'a [u8]) -> Option<Compound<'a>> {
        if !looks_like(bytes) || bytes.len() < 512 {
            return None;
        }
        let sector = match (u16_at(bytes, 26)?, u16_at(bytes, 30)?) {
            (3, 9) => 512,
            (4, 12) => 4096,
            _ => return None,
        };
        if u16_at(bytes, 32)? != 6 {
            return None;
        }
        let (directory, cutoff) = (u32_at(bytes, 48)?, u32_at(bytes, 56)? as u64);
        let (small_fat_start, difat_start) = (u32_at(bytes, 60)?, u32_at(bytes, 68)?);
        let most = bytes.len() / sector + 1;
        let mut file = Compound { bytes, sector, cutoff, fat: Vec::new(), small_fat: Vec::new(), small: Vec::new(), entries: Vec::new() };
        // Where the table of sectors is kept: the first 109 places are in
        // the header, the rest in a chain of sectors of their own.
        let mut tables: Vec<u32> = (0..109).filter_map(|i| u32_at(bytes, 76 + 4 * i)).filter(|s| *s < LAST).collect();
        let mut next = difat_start;
        let mut followed = 0;
        while next < LAST && followed < most {
            let more = file.sector(next)?;
            let places = sector / 4 - 1;
            tables.extend((0..places).filter_map(|i| u32_at(more, 4 * i)).filter(|s| *s < LAST));
            next = u32_at(more, 4 * places)?;
            followed += 1;
        }
        tables.truncate(most);
        for table in tables {
            let table = file.sector(table)?;
            file.fat.extend(table.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        }
        let listing = file.chain(directory, MAX_ENTRIES * 128)?;
        for raw in listing.chunks_exact(128).take(MAX_ENTRIES) {
            let length = (u16_at(raw, 64)? as usize).clamp(2, 64) - 2;
            let units: Vec<u16> = raw[..length].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
            file.entries.push(Entry {
                name: String::from_utf16_lossy(&units),
                kind: raw[66],
                left: u32_at(raw, 68)?,
                right: u32_at(raw, 72)?,
                child: u32_at(raw, 76)?,
                start: u32_at(raw, 116)?,
                size: u64_at(raw, 120)?,
            });
        }
        let root = file.entries.first()?.clone();
        if root.kind != 5 {
            return None;
        }
        // An old writer may leave rubbish in the high half of a size.
        let root_size = (root.size & 0xFFFF_FFFF) as usize;
        file.small = if root.start < LAST { file.chain(root.start, root_size.min(4 * MAX_STREAM))? } else { Vec::new() };
        if small_fat_start < LAST {
            let table = file.chain(small_fat_start, 4 * (file.small.len() / 64 + 1))?;
            file.small_fat = table.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        }
        Some(file)
    }

    fn sector(&self, number: u32) -> Option<&'a [u8]> {
        let start = (number as usize).checked_add(1)?.checked_mul(self.sector)?;
        self.bytes.get(start..start.checked_add(self.sector)?)
    }

    /// The sectors of a chain, one after another, up to `limit` bytes. A
    /// chain that runs off the file, or round in a ring, is not read.
    fn chain(&self, start: u32, limit: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut next = start;
        let mut followed = 0;
        while next < LAST && out.len() < limit {
            if followed > self.fat.len() {
                return None;
            }
            out.extend_from_slice(self.sector(next)?);
            next = *self.fat.get(next as usize)?;
            followed += 1;
        }
        out.truncate(limit);
        Some(out)
    }

    /// What a stream holds, up to `limit` bytes.
    fn stream(&self, entry: &Entry, limit: usize) -> Option<Vec<u8>> {
        let size = usize::try_from(entry.size & 0xFFFF_FFFF).ok()?.min(limit);
        if entry.kind != 2 {
            return None;
        }
        if entry.size >= self.cutoff {
            let mut out = self.chain(entry.start, size)?;
            out.truncate(size);
            return (out.len() == size).then_some(out);
        }
        let mut out = Vec::with_capacity(size);
        let mut next = entry.start;
        let mut followed = 0;
        while next < LAST && out.len() < size {
            if followed > self.small_fat.len() {
                return None;
            }
            let start = (next as usize).checked_mul(64)?;
            out.extend_from_slice(self.small.get(start..start.checked_add(64)?)?);
            next = *self.small_fat.get(next as usize)?;
            followed += 1;
        }
        out.truncate(size);
        (out.len() == size).then_some(out)
    }

    /// The entries a storage holds. They hang off it as a tree; each is
    /// visited once, whatever the tree says.
    fn inside(&self, storage: usize) -> Vec<usize> {
        let mut seen = vec![false; self.entries.len()];
        let mut found = Vec::new();
        let mut waiting = vec![self.entries.get(storage).map_or(u32::MAX, |entry| entry.child)];
        while let Some(next) = waiting.pop() {
            let at = next as usize;
            let Some(entry) = self.entries.get(at) else { continue };
            if std::mem::replace(&mut seen[at], true) {
                continue;
            }
            found.push(at);
            waiting.push(entry.left);
            waiting.push(entry.right);
        }
        found
    }
}

/// The field a stream holds, from its name: `__substg1.0_` then four hex
/// digits of which field and four of what kind of value.
fn field(name: &str) -> Option<(u16, u16)> {
    let digits = name.strip_prefix("__substg1.0_")?;
    if digits.len() != 8 || !digits.is_ascii() {
        return None;
    }
    Some((u16::from_str_radix(&digits[..4], 16).ok()?, u16::from_str_radix(&digits[4..], 16).ok()?))
}

/// A text field of the entries given: the Unicode one if there is one,
/// else the one in an older encoding.
fn text(file: &Compound, among: &[usize], wanted: u16, limit: usize) -> String {
    let find = |kind: u16| {
        among.iter().map(|at| &file.entries[*at]).find(|entry| field(&entry.name) == Some((wanted, kind)))
    };
    if let Some(bytes) = find(0x001F).and_then(|entry| file.stream(entry, limit)) {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        return String::from_utf16_lossy(&units).trim_end_matches('\0').to_owned();
    }
    find(0x001E)
        .or_else(|| find(0x0102))
        .and_then(|entry| file.stream(entry, limit))
        .map(|bytes| super::text::decode(&bytes).trim_end_matches('\0').to_owned())
        .unwrap_or_default()
}

/// When the message was sent, from the stream of its short fields: after a
/// header, sixteen bytes a field, the last eight its value.
fn sent(file: &Compound, among: &[usize]) -> Option<i64> {
    let entry = among.iter().map(|at| &file.entries[*at]).find(|entry| entry.name == "__properties_version1.0")?;
    let fields = file.stream(entry, 1 << 20)?;
    // Sent, or else delivered: both a count of 100 ns since 1601.
    for wanted in [0x0039_0040u32, 0x0E06_0040] {
        for one in fields.get(32..)?.chunks_exact(16) {
            if u32_at(one, 0) == Some(wanted) {
                let ticks = u64_at(one, 8)?;
                return Some((ticks / 10_000_000) as i64 - 11_644_473_600);
            }
        }
    }
    None
}

/// Reads a saved message. `None` if it is not one, or is damaged.
pub fn read(bytes: &[u8]) -> Option<Message> {
    let file = Compound::open(bytes)?;
    let top = file.inside(0);
    // A compound file that is something else (an old Word or Excel file)
    // has none of a message's fields.
    if !top.iter().any(|at| field(&file.entries[*at].name).is_some() || file.entries[*at].name == "__properties_version1.0") {
        return None;
    }
    let limit = super::text::MAX_TEXT * 4;
    let mut files = Vec::new();
    for at in &top {
        let entry = &file.entries[*at];
        if entry.kind == 1 && entry.name.starts_with("__attach_version1.0_") && files.len() < MAX_FILES {
            let inside = file.inside(*at);
            // The long name, else the short one.
            let name = [0x3707, 0x3704].iter().map(|wanted| text(&file, &inside, *wanted, 1024)).find(|name| !name.is_empty());
            files.extend(name);
        }
    }
    let address = [0x5D01, 0x0C1F, 0x0065]
        .iter()
        .map(|wanted| text(&file, &top, *wanted, 1024))
        .find(|address| address.contains('@'))
        .unwrap_or_default();
    let html = text(&file, &top, 0x1013, limit);
    Some(Message {
        subject: text(&file, &top, 0x0037, 4096),
        from: text(&file, &top, 0x0C1A, 1024),
        address,
        to: text(&file, &top, 0x0E04, 16 << 10),
        cc: text(&file, &top, 0x0E03, 16 << 10),
        sent: sent(&file, &top),
        body: text(&file, &top, 0x1000, limit),
        html: (!html.is_empty()).then_some(html),
        files,
    })
}

#[cfg(test)]
pub(super) mod tests;
