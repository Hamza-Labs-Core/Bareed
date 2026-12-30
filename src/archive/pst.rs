//! MS-PST 2.2–2.4. ANSI (14/15) and Unicode (23) NDBs, with property
//! contexts, table contexts and by-value attachment subnodes. Data blocks may
//! be plain or use either keyless encoding. Reject other encodings and 4K-page
//! files rather than treating an unreadable object as empty.
use super::*;
use encoding::Encoding;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

#[cfg(test)]
mod encoded_tests;
mod encoding;
mod writer;
pub(super) use writer::write;
type Nodes = BTreeMap<u32, Node>;
#[derive(Default, Clone, Copy)]
struct Node {
    data: u64,
    sub: u64,
    parent: u32,
}
fn u16at(d: &[u8], i: usize) -> Option<usize> {
    Some(u16::from_le_bytes(d.get(i..)?.get(..2)?.try_into().ok()?) as usize)
}
fn u32at(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(i..)?.get(..4)?.try_into().ok()?))
}
fn word(d: &[u8], i: usize, w: usize) -> Option<u64> {
    let mut buf = [0; 8];
    buf[..w].copy_from_slice(d.get(i..)?.get(..w)?);
    Some(u64::from_le_bytes(buf))
}
fn crc(d: &[u8]) -> u32 {
    let mut value = 0;
    for &b in d {
        value ^= u32::from(b);
        for _ in 0..8 {
            value = (value >> 1) ^ if value & 1 == 1 { 0xedb88320 } else { 0 };
        }
    }
    value
}
struct Db<'a> {
    raw: &'a [u8],
    w: usize,
    encoding: Encoding,
    /// The blocks as the file stores them, by ID without the reserved bit.
    blocks: BTreeMap<u64, &'a [u8]>,
    nodes: Nodes,
    visited: HashSet<usize>,
    budget: std::cell::Cell<usize>,
}
impl<'a> Db<'a> {
    fn page(&mut self, offset: u64, kind: u8, depth: u8) -> Option<()> {
        let off = usize::try_from(offset).ok()?;
        if depth > 12 || off % 512 != 0 || !self.visited.insert(off) {
            return None;
        }
        let p = self.raw.get(off..)?.get(..512)?;
        let w = self.w;
        let meta = 504 - 2 * w;
        let trailer = 504 - w;
        if p[trailer] != kind
            || p[trailer + 1] != kind
            || u32at(p, if w == 8 { 500 } else { 508 })? != crc(&p[..trailer])
        {
            return None;
        }
        let n = p[meta] as usize;
        let len = p[meta + 2] as usize;
        if n * len > meta || len < w * 3 {
            return None;
        }
        for entry in p[..n * len].chunks_exact(len) {
            let key = word(entry, 0, w)?;
            if p[meta + 3] != 0 {
                self.page(word(entry, w * 2, w)?, kind, depth + 1)?;
            } else if kind == 0x80 {
                let at = usize::try_from(word(entry, w, w)?).ok()?;
                let size = u16at(entry, w * 2)?;
                if size > 8192 {
                    return None;
                }
                let block = self.raw.get(at..)?.get(..size)?;
                let end = at.checked_add((size + w + 8).next_multiple_of(64))?;
                let tail = self.raw.get(end - w - 8..end)?;
                if u16at(tail, 0)? != size || u32at(tail, if w == 8 { 4 } else { 8 })? != crc(block)
                {
                    return None;
                }
                self.blocks.insert(key & !1, block);
            } else {
                self.nodes.insert(
                    key as u32,
                    Node {
                        data: word(entry, w, w)?,
                        sub: word(entry, w * 2, w)?,
                        parent: u32at(entry, w * 3)?,
                    },
                );
            }
        }
        Some(())
    }
    /// A block's data, decoded when it is an external block. The checksum was
    /// already checked over the stored bytes.
    fn block(&self, id: u64) -> Option<Cow<'a, [u8]>> {
        // Readers ignore the reserved bit, also in the key of the encoding.
        let id = id & !1;
        let b = *self.blocks.get(&id)?;
        self.budget.set(self.budget.get().checked_sub(b.len() + 1)?);
        if id & 2 != 0 || self.encoding == Encoding::None {
            return Some(Cow::Borrowed(b));
        }
        let mut data = b.to_vec();
        self.encoding.decode(&mut data, id);
        Some(Cow::Owned(data))
    }
    fn stream(&self, id: u64, depth: u8, out: &mut Vec<Cow<'a, [u8]>>) -> Option<()> {
        if depth > 2 {
            return None;
        }
        let b = self.block(id)?;
        if id & 2 == 0 {
            out.push(b);
            return Some(());
        }
        if *b.first()? != 1 {
            return None;
        }
        for i in 0..u16at(&b, 2)? {
            self.stream(word(&b, 8 + i * self.w, self.w)?, depth + 1, out)?;
        }
        Some(())
    }
    fn children(&self, id: u64, depth: u8, out: &mut Nodes) -> Option<()> {
        if id == 0 {
            return Some(());
        }
        if depth > 2 {
            return None;
        }
        let b = self.block(id)?;
        if *b.first()? != 2 {
            return None;
        }
        let w = self.w;
        for i in 0..u16at(&b, 2)? {
            if b[1] == 0 {
                let p = w + i * 3 * w;
                out.insert(
                    u32at(&b, p)?,
                    Node {
                        data: word(&b, p + w, w)?,
                        sub: word(&b, p + 2 * w, w)?,
                        parent: 0,
                    },
                );
            } else {
                self.children(word(&b, w + i * 2 * w + w, w)?, depth + 1, out)?;
            }
        }
        Some(())
    }
    fn pc(&self, node: Node) -> Option<Props<'a>> {
        let mut pages = vec![];
        self.stream(node.data, 0, &mut pages)?;
        let head = pages.first()?;
        if head.get(2..4)? != [0xec, 0xbc] {
            return None;
        }
        let root = u32at(head, 4)?;
        let mut p = Props {
            pages,
            sub: Nodes::new(),
            entries: BTreeMap::new(),
        };
        self.children(node.sub, 0, &mut p.sub)?;
        let bth = p.heap(root)?;
        if bth.len() < 8 || bth.get(..3)? != [0xb5, 2, 6] {
            return None;
        }
        let (top, level) = (u32at(bth, 4)?, bth[3]);
        p.btree(top, level, &mut HashSet::new())?;
        Some(p)
    }
    // The row matrix may be a heap allocation or a separate stream. Rows
    // never straddle data blocks. Project only present email address cells.
    fn recipients(&self, node: Node) -> Option<Vec<String>> {
        let mut pages = vec![];
        self.stream(node.data, 0, &mut pages)?;
        let head = pages.first()?;
        if head.get(2..4)? != [0xec, 0x7c] {
            return None;
        }
        let root = u32at(head, 4)?;
        let mut table = Props {
            pages,
            sub: Nodes::new(),
            entries: BTreeMap::new(),
        };
        self.children(node.sub, 0, &mut table.sub)?;
        let info = table.heap(root)?.to_vec();
        let stride = u16at(&info, 8)?;
        let bitmap = u16at(&info, 6)?;
        let rows = u32at(&info, 14)?;
        if rows == 0 {
            return Some(vec![]);
        }
        if stride < 8 || bitmap >= stride {
            return None;
        }
        let mut blocks = vec![];
        if rows & 31 == 0 {
            blocks.push(Cow::Owned(table.heap(rows)?.to_vec()));
        } else {
            self.stream(table.sub.get(&rows)?.data, 0, &mut blocks)?;
        }
        let mut addresses = vec![];
        for block in blocks {
            for row in block.chunks_exact(stride) {
                if u32at(row, 0)? == 0 && row[bitmap..].iter().all(|v| *v == 0) {
                    continue;
                }
                for i in 0..usize::from(info[1]) {
                    let col = info.get(22 + i * 8..)?.get(..8)?;
                    let tag = u32at(col, 0)?;
                    let bit = usize::from(col[7]);
                    if tag >> 16 != 0x3003 || *row.get(bitmap + bit / 8)? & (0x80 >> (bit % 8)) == 0
                    {
                        continue;
                    }
                    let value = u32at(row, u16at(col, 4)?)?;
                    table
                        .entries
                        .insert(0x3003, ((tag & 65535) as usize, value));
                    let addr = table.text(self, 0x3003)?;
                    if addr.contains('@') && !addr.contains(['\r', '\n']) {
                        addresses.push(addr);
                    }
                }
            }
        }
        Some(addresses)
    }
    fn extract(&self) -> Option<Vec<Mail>> {
        let store = self.pc(*self.nodes.get(&0x21)?)?;
        let root = store
            .bytes(self, 0x35e0)
            .and_then(|data| u32at(&data, 20))
            .unwrap_or(0x122);
        let mut folders = BTreeMap::new();
        for (&id, &node) in &self.nodes {
            if id & 31 == 2 {
                folders.insert(id, (self.pc(node)?.text(self, 0x3001)?, node.parent));
            }
        }
        let mut messages = vec![];
        for (&id, &node) in &self.nodes {
            if id & 31 != 4 {
                continue;
            }
            let mut path = vec![];
            let mut parent = node.parent;
            while parent != root && parent != 0x122 && parent != 0 {
                if path.len() > 32 {
                    return None;
                }
                let (name, up) = folders.get(&parent)?;
                path.push(name.as_str());
                parent = *up;
            }
            path.reverse();
            let p = self.pc(node)?;
            let mut subject = p.text(self, 0x37)?;
            if subject.starts_with('\u{1}') {
                subject = subject.chars().skip(2).collect();
            }
            let mut files = vec![];
            for (&nid, &child) in &p.sub {
                if nid & 31 != 5 {
                    continue;
                }
                let f = self.pc(child)?;
                if f.int(0x3705).is_some_and(|v| v != 1) {
                    return None;
                }
                let mut name = f.text(self, 0x3707)?;
                if name.is_empty() {
                    name = f.text(self, 0x3704)?;
                }
                let kind = f.text(self, 0x370e)?;
                files.push(File {
                    name,
                    kind,
                    bytes: f.bytes(self, 0x3701)?,
                });
            }
            if p.int(0xe07).unwrap_or(0) & 0x10 != 0 && files.is_empty() {
                return None;
            }
            let date = p
                .bytes(self, 0xe06)
                .and_then(|v| word(&v, 0, 8))
                .map_or(0, |t| (t / 10000000) as i64 - 11644473600);
            let mut from = p.text(self, 0x5d01)?;
            if from.is_empty() {
                from = p.text(self, 0xc1f)?;
            }
            let html = if p.entries.contains_key(&0x1013) {
                String::from_utf8_lossy(&p.bytes(self, 0x1013)?).into_owned()
            } else {
                String::new()
            };
            let recipients = match p.sub.get(&0x692) {
                Some(node) => self.recipients(*node)?,
                None => vec![],
            };
            let display = p.text(self, 0xe04)?;
            let to = if recipients.is_empty() {
                display
            } else {
                recipients.join(", ")
            };
            messages.push(Mail {
                folder: if path.is_empty() {
                    "Inbox".into()
                } else {
                    path.join("/")
                },
                subject,
                from,
                to,
                body: p.text(self, 0x1000)?,
                mid: p.text(self, 0x1035)?.trim_matches(['<', '>']).to_owned(),
                html,
                date,
                files,
                raw: vec![],
            });
        }
        (!messages.is_empty()).then_some(messages)
    }
}
struct Props<'a> {
    pages: Vec<Cow<'a, [u8]>>,
    sub: Nodes,
    entries: BTreeMap<u16, (usize, u32)>,
}
impl Props<'_> {
    fn heap(&self, hid: u32) -> Option<&[u8]> {
        let block: &[u8] = self.pages.get((hid >> 16) as usize)?;
        let map = u16at(block, 0)?;
        let index = ((hid & 0xffff) >> 5) as usize;
        if index == 0 || index > u16at(block, map)? {
            return None;
        }
        let off = map + 2 + 2 * index;
        block.get(u16at(block, off)?..u16at(block, off + 2)?)
    }
    fn btree(&mut self, hid: u32, level: u8, seen: &mut HashSet<u32>) -> Option<()> {
        if hid == 0 {
            return Some(());
        }
        if level > 12 || !seen.insert(hid) {
            return None;
        }
        let d = self.heap(hid)?.to_vec();
        for e in d.chunks(if level == 0 { 8 } else { 6 }) {
            if level == 0 {
                self.entries
                    .insert(u16at(e, 0)? as u16, (u16at(e, 2)?, u32at(e, 4)?));
            } else {
                self.btree(u32at(e, 2)?, level - 1, seen)?;
            }
        }
        Some(())
    }
    fn int(&self, tag: u16) -> Option<u32> {
        Some(self.entries.get(&tag)?.1)
    }
    fn bytes(&self, db: &Db, tag: u16) -> Option<Vec<u8>> {
        let id = self.int(tag)?;
        if id == 0 {
            return Some(vec![]);
        }
        if id & 31 == 0 {
            return Some(self.heap(id)?.to_vec());
        }
        let mut out = vec![];
        db.stream(self.sub.get(&id)?.data, 0, &mut out)?;
        let mut all = Vec::with_capacity(out.iter().map(|b| b.len()).sum());
        for block in &out {
            all.extend_from_slice(block);
        }
        Some(all)
    }
    fn text(&self, db: &Db, tag: u16) -> Option<String> {
        let Some(&(ty, _)) = self.entries.get(&tag) else {
            return Some(String::new());
        };
        let v = self.bytes(db, tag)?;
        let s = match ty {
            31 => String::from_utf16_lossy(
                &v.chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect::<Vec<_>>(),
            ),
            30 => encoding_rs::WINDOWS_1252.decode(&v).0.into_owned(),
            _ => return None,
        };
        Some(s.trim_end_matches('\0').to_owned())
    }
}
pub(super) fn read(raw: &[u8]) -> Result<Vec<Mail>> {
    fn parse(raw: &[u8]) -> Option<(Vec<Mail>, Encoding)> {
        let (w, root, method) = match u16at(raw, 10)? {
            14 | 15 => (4, 164, 461),
            23 => (8, 180, 513),
            _ => return None,
        };
        let encoding = Encoding::of(*raw.get(method)?)?;
        if word(raw, root + 4, w)? != raw.len() as u64 || u32at(raw, 4)? != crc(raw.get(8..479)?) {
            return None;
        }
        let mut db = Db {
            raw,
            w,
            encoding,
            blocks: BTreeMap::new(),
            nodes: Nodes::new(),
            visited: HashSet::new(),
            budget: std::cell::Cell::new(LIMIT * 2),
        };
        db.page(word(raw, root + 4 + 7 * w, w)?, 0x80, 0)?;
        db.page(word(raw, root + 4 + 5 * w, w)?, 0x81, 0)?;
        Some((db.extract()?, encoding))
    }
    let started = std::time::Instant::now();
    let (mail, encoding) = parse(raw).ok_or(tr(BAD))?;
    tracing::info!(
        event = "archive.pst_read",
        encoding = encoding.name(),
        messages = mail.len(),
        bytes = raw.len(),
        duration_ms = started.elapsed().as_millis() as u64
    );
    Ok(mail)
}
