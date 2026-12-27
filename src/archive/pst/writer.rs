//! MS-PST writer. Lay out aligned data and subnodes first, then build
//! B-trees bottom up so no file offset has to be guessed.
use super::*;
const AMAP: usize = 0x4400;
const INTERVAL: usize = 0x3e000;
fn put(b: &mut [u8], i: usize, w: usize, v: u64) {
    b[i..i + w].copy_from_slice(&v.to_le_bytes()[..w]);
}
fn word16(b: &mut [u8], i: usize, v: usize) {
    put(b, i, 2, v as u64)
}
fn word32(b: &mut [u8], i: usize, v: u32) {
    put(b, i, 4, v.into())
}
fn push(b: &mut Vec<u8>, w: usize, v: u64) {
    b.extend_from_slice(&v.to_le_bytes()[..w])
}
fn signature(at: usize, bid: u64) -> usize {
    let v = at ^ (bid as usize);
    (v ^ (v >> 16)) & 65535
}
fn unicode(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

struct Heap(Vec<Vec<u8>>);
impl Heap {
    fn insert(&mut self, data: Vec<u8>) -> u32 {
        self.0.push(data);
        (self.0.len() as u32) << 5
    }
    fn finish(self, kind: u8) -> Result<Vec<u8>> {
        let mut out = vec![0, 0, 0xec, kind, 32, 0, 0, 0, 0, 0, 0, 0];
        let mut offsets = vec![12];
        for a in self.0 {
            out.extend(a);
            offsets.push(out.len());
        }
        let end = out.len();
        word16(&mut out, 0, end);
        push(&mut out, 2, (offsets.len() - 1) as u64);
        push(&mut out, 2, 0);
        for offset in offsets {
            push(&mut out, 2, offset as u64);
        }
        if out.len() > 8176 {
            return Err(tr(LARGE).into());
        }
        Ok(out)
    }
}
#[derive(Default)]
struct Pc {
    values: BTreeMap<u16, (u16, Vec<u8>)>,
    sub: Nodes,
}
impl Pc {
    fn data(&mut self, k: u16, t: u16, v: Vec<u8>) {
        self.values.insert(k, (t, v));
    }
    fn text(&mut self, k: u16, v: &str) {
        self.data(k, 31, unicode(v))
    }
    fn int(&mut self, k: u16, v: u32) {
        self.data(k, 3, v.to_le_bytes().into())
    }
    fn finish(self, db: &mut Writer, parent: u32) -> Result<Node> {
        let mut heap = Heap(vec![vec![0xb5, 2, 6, 0, 64, 0, 0, 0], vec![]]);
        let mut entries = vec![];
        let mut children = self.sub;
        let mut used = 0;
        for (i, (k, (ty, v))) in self.values.into_iter().enumerate() {
            push(&mut entries, 2, k.into());
            push(&mut entries, 2, ty.into());
            let hnid = if ty == 3 || ty == 11 {
                u32at(&v, 0).ok_or(tr(BAD))?
            } else if v.is_empty() {
                0
            } else if v.len() <= 2048 && used + v.len() <= 6000 {
                used += v.len();
                heap.insert(v)
            } else {
                let id = 0x801f + (i as u32) * 32;
                children.insert(
                    id,
                    Node {
                        data: db.stream(&v)?,
                        ..Default::default()
                    },
                );
                id
            };
            push(&mut entries, 4, hnid.into());
        }
        heap.0[1] = entries;
        let data = db.block(&heap.finish(0xbc)?, false)?;
        let sub = db.subnodes(&children)?;
        Ok(Node { data, sub, parent })
    }
}
type Cells = BTreeMap<u32, Vec<u8>>;
impl Pc {
    fn summary(&self) -> Cells {
        self.values
            .iter()
            .filter(|(k, _)| !matches!(**k, 0x3701 | 0x1000 | 0x1013))
            .map(|(&k, (ty, v))| ((u32::from(k) << 16) | u32::from(*ty), v.clone()))
            .collect()
    }
}
// MS-PST 2.4.4. Keep descriptors sorted by property tag, independent of
// physical row order (row ID and row version must occupy the first 8 bytes).
fn columns(kind: u32) -> Vec<u32> {
    let fields: &[u32] = match kind {
        13 => &[
            0x0e300003, 0x0e330014, 0x0e340102, 0x0e380003, 0x3001001f, 0x36020003, 0x36030003,
            0x360a000b, 0x3613001f, 0x66350003, 0x66360003,
        ],
        17 => &[0x0e200003, 0x3704001f, 0x37050003, 0x370b0003],
        18 => &[
            0x0c150003, 0x0e0f000b, 0x0ff90102, 0x0ffe0003, 0x0fff0102, 0x3001001f, 0x3002001f,
            0x3003001f, 0x300b0102, 0x39000003, 0x39ff001f, 0x3a40000b,
        ],
        _ => &[
            0x00170003, 0x001a001f, 0x00360003, 0x0037001f, 0x00390040, 0x0042001f, 0x0057000b,
            0x0058000b, 0x0070001f, 0x00710102, 0x0e03001f, 0x0e04001f, 0x0e060040, 0x0e070003,
            0x0e080003, 0x0e170003, 0x0e300003, 0x0e330014, 0x0e340102, 0x0e380003, 0x0e3c0102,
            0x0e3d0102, 0x10970003, 0x30080040, 0x65c60003,
        ],
    };
    let mut all = fields.to_vec();
    all.extend([0x67f20003, 0x67f30003]);
    all
}
type Index = Vec<(u64, Vec<u8>)>;
struct Writer {
    w: usize,
    raw: Vec<u8>,
    blocks: Index,
    nodes: Nodes,
    summaries: BTreeMap<u32, Cells>,
    next: u64,
    page: u64,
}
impl Writer {
    fn allocate(&mut self, size: usize, align: usize) -> Result<usize> {
        let mut at = self.raw.len().next_multiple_of(align);
        let next_map = AMAP + ((at - AMAP) / INTERVAL + 1) * INTERVAL;
        if (at - AMAP) % INTERVAL == 0 {
            at += 1024;
        } else if at + size > next_map {
            at = next_map + 1024;
        }
        if at + size > LIMIT {
            return Err(tr(LARGE).into());
        }
        self.raw.resize(at + size, 0);
        Ok(at)
    }
    fn block(&mut self, data: &[u8], internal: bool) -> Result<u64> {
        if data.len() > 8176 {
            return Err(tr(LARGE).into());
        }
        let w = self.w;
        let size = (data.len() + w + 8).next_multiple_of(64);
        let at = self.allocate(size, 64)?;
        let id = self.next + if internal { 2 } else { 0 };
        self.next += 4;
        self.raw[at..at + data.len()].copy_from_slice(data);
        let p = at + size - w - 8;
        word16(&mut self.raw, p, data.len());
        word16(&mut self.raw, p + 2, signature(at, id));
        word32(&mut self.raw, p + if w == 8 { 4 } else { 8 }, crc(data));
        put(&mut self.raw, p + if w == 8 { 8 } else { 4 }, w, id);
        let mut row = vec![0; 3 * w];
        put(&mut row, 0, w, id);
        put(&mut row, w, w, at as u64);
        word16(&mut row, 2 * w, data.len());
        word16(&mut row, 2 * w + 2, 2);
        self.blocks.push((id, row));
        Ok(id)
    }
    fn stream(&mut self, bytes: &[u8]) -> Result<u64> {
        let mut refs = vec![];
        for b in bytes.chunks(8176) {
            refs.push((self.block(b, false)?, b.len()));
        }
        for level in 1..=2 {
            if refs.len() == 1 {
                break;
            }
            let mut parents = vec![];
            for chunk in refs.chunks(8168 / self.w) {
                let mut data = vec![1, level];
                push(&mut data, 2, chunk.len() as u64);
                let total: usize = chunk.iter().map(|r| r.1).sum();
                push(&mut data, 4, total as u64);
                for &(id, _) in chunk {
                    push(&mut data, self.w, id)
                }
                parents.push((self.block(&data, true)?, total));
            }
            refs = parents;
        }
        if refs.len() != 1 {
            return Err(tr(LARGE).into());
        }
        Ok(refs[0].0)
    }
    fn subnodes(&mut self, items: &Nodes) -> Result<u64> {
        if items.is_empty() {
            return Ok(0);
        }
        let rows = items.iter().collect::<Vec<_>>();
        let mut branch = vec![0; self.w];
        branch[0] = 2;
        branch[1] = 1;
        let capacity = (8176 - self.w) / (3 * self.w);
        word16(&mut branch, 2, rows.len().div_ceil(capacity));
        for chunk in rows.chunks(capacity) {
            let mut leaf = vec![0; self.w];
            leaf[0] = 2;
            word16(&mut leaf, 2, chunk.len());
            for &(&id, node) in chunk {
                for v in [u64::from(id), node.data, node.sub] {
                    push(&mut leaf, self.w, v)
                }
            }
            let child = self.block(&leaf, true)?;
            if rows.len() <= capacity {
                return Ok(child);
            }
            push(&mut branch, self.w, u64::from(*chunk[0].0));
            push(&mut branch, self.w, child);
        }
        self.block(&branch, true)
    }
    fn pc(&mut self, id: u32, parent: u32, pc: Pc) -> Result<()> {
        self.summaries.insert(id, pc.summary());
        let node = pc.finish(self, parent)?;
        self.nodes.insert(id, node);
        Ok(())
    }
    // TCINFO, its row-index BTH, the row matrix and the cell existence bits.
    fn table(&mut self, kind: u32, ids: &[u32]) -> Result<Node> {
        let tags = columns(kind);
        let mut head = vec![0; 22 + tags.len() * 8];
        head[0] = 0x7c;
        head[1] = tags.len() as u8;
        word32(&mut head, 10, 64);
        let mut offset = 8;
        let mut layout = BTreeMap::from([(0x67f20003, (0usize, 4usize)), (0x67f30003, (4, 4))]);
        for &tag in &tags {
            if layout.contains_key(&tag) || tag & 65535 == 11 {
                continue;
            }
            let len = if matches!(tag & 65535, 64 | 20) { 8 } else { 4 };
            layout.insert(tag, (offset, len));
            offset += len;
        }
        word16(&mut head, 2, offset);
        word16(&mut head, 4, offset);
        for &tag in &tags {
            if tag & 65535 == 11 {
                layout.insert(tag, (offset, 1));
                offset += 1;
            }
        }
        let stride = offset + tags.len().div_ceil(8);
        word16(&mut head, 6, offset);
        word16(&mut head, 8, stride);
        for (i, tag) in tags.iter().enumerate() {
            let (off, len) = layout[tag];
            let p = 22 + i * 8;
            word32(&mut head, p, *tag);
            word16(&mut head, p + 4, off);
            head[p + 6] = len as u8;
            head[p + 7] = i as u8;
        }
        let width = if self.w == 8 { 4 } else { 2 };
        let mut bth = vec![0xb5, 4, width as u8, 0, 0, 0, 0, 0];
        let mut heap = Heap(vec![vec![], vec![]]);
        let mut nodes = Nodes::new();
        let mut index = vec![];
        let mut matrix = vec![];
        let mut used = 0;
        for (i, &id) in ids.iter().enumerate() {
            if i >= 65535 {
                return Err(tr(LARGE).into());
            }
            push(&mut index, 4, id.into());
            push(&mut index, width, i as u64);
            if matrix.len() % 8176 + stride > 8176 {
                matrix.resize(matrix.len().next_multiple_of(8176), 0);
            }
            let mut row = vec![0; stride];
            let mut values = self.summaries.remove(&id).unwrap_or_default();
            values.insert(0x67f20003, id.to_le_bytes().to_vec());
            values.insert(0x67f30003, ((i + 1) as u32).to_le_bytes().to_vec());
            for (bit, tag) in tags.iter().enumerate() {
                let Some(v) = values.remove(tag) else {
                    continue;
                };
                let (off, len) = layout[tag];
                if matches!(tag & 65535, 31 | 258) {
                    if v.is_empty() {
                        continue;
                    }
                    let reference = if used + v.len() + 2 <= 2800 {
                        used += v.len() + 2;
                        heap.insert(v)
                    } else {
                        let nid = 0x803f + nodes.len() as u32 * 32;
                        nodes.insert(
                            nid,
                            Node {
                                data: self.stream(&v)?,
                                ..Default::default()
                            },
                        );
                        nid
                    };
                    word32(&mut row, off, reference);
                } else {
                    row[off..off + len].copy_from_slice(&v[..len]);
                }
                row[offset + bit / 8] |= 0x80 >> (bit % 8);
            }
            matrix.extend(row);
        }
        let mut leaves = vec![];
        if !ids.is_empty() {
            let root = if index.len() <= 3000 {
                heap.insert(index)
            } else {
                bth[3] = 1;
                let mut branch = vec![];
                for chunk in index.chunks((3000 / (4 + width)) * (4 + width)) {
                    branch.extend_from_slice(&chunk[..4]);
                    let page_no = leaves.len() + 1;
                    push(&mut branch, 4, ((page_no << 16) | 32) as u64);
                    let mut leaf = vec![0; if page_no % 128 == 8 { 66 } else { 2 }];
                    let begin = leaf.len();
                    leaf.extend_from_slice(chunk);
                    let end = leaf.len();
                    word16(&mut leaf, 0, end);
                    for n in [1, 0, begin, end] {
                        push(&mut leaf, 2, n as u64)
                    }
                    leaves.push(leaf);
                }
                heap.insert(branch)
            };
            word32(&mut bth, 4, root);
            nodes.insert(
                0x801f,
                Node {
                    data: self.stream(&matrix)?,
                    ..Default::default()
                },
            );
            word32(&mut head, 14, 0x801f);
        }
        heap.0[0] = head;
        heap.0[1] = bth;
        let mut data = heap.finish(0x7c)?;
        for leaf in leaves {
            data.resize(data.len().next_multiple_of(8176), 0);
            data.extend(leaf);
        }
        Ok(Node {
            data: self.stream(&data)?,
            sub: self.subnodes(&nodes)?,
            parent: 0,
        })
    }
    fn tree(&mut self, mut rows: Index, kind: u8) -> Result<(u64, u64)> {
        let w = self.w;
        let meta = 504 - 2 * w;
        for level in 0..12 {
            let len = rows.first().ok_or(tr(BAD))?.1.len();
            let max = meta / len;
            let mut next = vec![];
            for chunk in rows.chunks(max) {
                let at = self.allocate(512, 512)?;
                let bid = self.page;
                self.page += 1;
                let page = &mut self.raw[at..at + 512];
                for (i, (_, row)) in chunk.iter().enumerate() {
                    page[i * len..(i + 1) * len].copy_from_slice(row);
                }
                page[meta..meta + 4].copy_from_slice(&[
                    chunk.len() as u8,
                    max as u8,
                    len as u8,
                    level,
                ]);
                page_tail(page, w, kind, at, bid);
                if rows.len() <= max {
                    return Ok((bid, at as u64));
                }
                let key = chunk[0].0;
                let mut parent = vec![];
                for n in [key, bid, at as u64] {
                    push(&mut parent, w, n)
                }
                next.push((key, parent));
            }
            rows = next;
        }
        Err(tr(BAD).into())
    }
    fn finish(mut self) -> Result<Vec<u8>> {
        let w = self.w;
        let mut rows = vec![];
        for (&id, n) in &self.nodes {
            let mut row = vec![];
            for v in [id.into(), n.data, n.sub, n.parent.into()] {
                push(&mut row, w, v)
            }
            rows.push((u64::from(id), row));
        }
        let (nid, nat) = self.tree(rows, 0x81)?;
        let blocks = std::mem::take(&mut self.blocks);
        let (bid, bat) = self.tree(blocks, 0x80)?;
        let size = self.raw.len();
        let mut last = AMAP;
        for map in (AMAP..size).step_by(INTERVAL) {
            last = map;
            let page = &mut self.raw[map..map + 512];
            page[..((size - map).min(INTERVAL)).div_ceil(512)].fill(0xff);
            page_tail(page, w, 0x84, map, map as u64);
            if (map - AMAP) / INTERVAL % 8 == 0 {
                let p = &mut self.raw[map + 512..map + 1024];
                p[..496].fill(0xff);
                page_tail(p, w, 0x83, map + 512, (map + 512) as u64);
            }
        }
        let h = &mut self.raw[..564];
        let (root, sentinel) = if w == 8 { (180, 512) } else { (164, 460) };
        h[..4].copy_from_slice(b"!BDN");
        h[8..10].copy_from_slice(b"SM");
        h[10] = if w == 8 { 23 } else { 14 };
        h[12] = 19;
        h[14] = 1;
        h[15] = 1;
        put(h, if w == 8 { 516 } else { 24 }, w, self.next);
        put(h, 24 + w, w, self.page);
        word32(h, 24 + 2 * w, 1);
        for i in 0..32 {
            let max = self
                .nodes
                .keys()
                .filter(|&&k| k & 31 == i as u32)
                .map(|&k| k >> 5)
                .max()
                .unwrap_or(0);
            word32(
                h,
                28 + 2 * w + 4 * i,
                max.max(match i {
                    4 => 65536,
                    3 => 16384,
                    8 => 32768,
                    _ => 1024,
                }),
            );
        }
        for (i, v) in [size as u64, last as u64, 0, 0, nid, nat, bid, bat]
            .into_iter()
            .enumerate()
        {
            put(h, root + 4 + i * w, w, v)
        }
        // Request an allocation-map rebuild on the next writable open.
        h[sentinel - 256..sentinel].fill(0xff);
        h[sentinel] = 0x80;
        let partial = crc(&h[8..479]);
        word32(h, 4, partial);
        if w == 8 {
            let full = crc(&h[8..524]);
            word32(h, 524, full);
        }
        Ok(self.raw)
    }
}
fn page_tail(p: &mut [u8], w: usize, kind: u8, at: usize, id: u64) {
    let off = 504 - w;
    let sum = crc(&p[..off]);
    p[off] = kind;
    p[off + 1] = kind;
    word16(p, off + 2, if kind >= 0x82 { 0 } else { signature(at, id) });
    word32(p, if w == 8 { 500 } else { 508 }, sum);
    // Both layouts put the BID at byte 504. ANSI stores its CRC after
    // the four-byte BID, Unicode before the eight-byte BID.
    put(p, 504, w, id);
}
pub(in crate::archive) fn write(items: &[Mail], unicode_format: bool) -> Result<Vec<u8>> {
    let mut db = Writer {
        w: if unicode_format { 8 } else { 4 },
        raw: vec![0; AMAP],
        blocks: vec![],
        nodes: Nodes::new(),
        summaries: BTreeMap::new(),
        next: 4,
        page: 1,
    };
    let guid = uuid::Uuid::new_v4();
    let mut store = Pc::default();
    store.data(0xff9, 258, guid.as_bytes().to_vec());
    store.text(0x3001, "Bareed");
    store.int(0x35df, 0);
    for (tag, id) in [(0x35e0, 0x8022), (0x35e3, 0x8062), (0x35e7, 0x8042)] {
        let mut entry = vec![0; 4];
        entry.extend(guid.as_bytes());
        push(&mut entry, 4, id);
        store.data(tag, 258, entry);
    }
    db.pc(0x21, 0, store)?;
    let mut names = Pc::default();
    names.int(1, 251);
    for k in 2..=4 {
        names.data(k, 258, vec![]);
    }
    db.pc(0x61, 0, names)?;
    for id in [0x1e1, 0x201] {
        db.nodes.insert(id, Node::default());
    }
    for id in [0x60d, 0x60e, 0x60f, 0x610, 0x671, 0x692] {
        let table = db.table(id & 31, &[])?;
        db.nodes.insert(id, table);
    }
    let mut search = Pc::default();
    search.text(0x3001, "Spam");
    search.int(0x3601, 2);
    search.int(0x3602, 0);
    search.int(0x3603, 0);
    db.pc(0x2223, 0x8042, search)?;
    let mut folders: BTreeMap<u32, (u32, String)> = BTreeMap::from([
        (0x122, (0, "Root".into())),
        (0x8022, (0x122, "IPM_SUBTREE".into())),
        (0x8042, (0x122, "Search".into())),
        (0x8062, (0x8022, "Deleted Items".into())),
    ]);
    let mut paths = BTreeMap::new();
    let mut contents: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (i, m) in items.iter().enumerate() {
        let mut parent = 0x8022;
        for part in m.folder.split('/') {
            parent = *paths.entry((parent, part)).or_insert_with(|| {
                let id = 0x8022 + 32 * folders.len() as u32;
                folders.insert(id, (parent, part.into()));
                id
            });
        }
        let mid = 0x200004 + i as u32 * 32;
        contents.entry(parent).or_default().push(mid);
        let mut pc = Pc::default();
        for (tag, value) in [
            (0x1a, "IPM.Note"),
            (0x37, m.subject.as_str()),
            (0xc1f, &m.from),
            (0x5d01, &m.from),
            (0xe04, &m.to),
            (0x1000, &m.body),
            (0x1035, &m.mid),
        ] {
            pc.text(tag, value);
        }
        pc.int(0xe07, if m.files.is_empty() { 1 } else { 17 });
        pc.int(
            0xe08,
            (m.body.len() + m.files.iter().map(|f| f.bytes.len()).sum::<usize>()) as u32,
        );
        let stamp = ((m.date + 11644473600).max(0) as u64).saturating_mul(10000000);
        for tag in [0xe06, 0x39, 0x3007, 0x3008] {
            pc.data(tag, 64, stamp.to_le_bytes().to_vec());
        }
        pc.int(0x17, 1);
        pc.int(0x36, 0);
        pc.int(0xe17, 0);
        pc.int(0xe38, 0);
        pc.text(0x42, &m.from);
        pc.text(0x70, &m.subject);
        pc.text(0xc1e, "SMTP");
        if !m.html.is_empty() {
            pc.data(0x1013, 258, m.html.as_bytes().to_vec());
            pc.int(0x3fde, 65001);
        }
        let mut attachments = vec![];
        for (index, f) in m.files.iter().enumerate() {
            let mut file = Pc::default();
            file.text(0x3707, &f.name);
            file.text(0x3704, &f.name);
            file.text(0x370e, &f.kind);
            file.int(0x3705, 1);
            file.int(0xe20, f.bytes.len() as u32);
            file.int(0xe21, index as u32);
            file.data(0x3701, 258, f.bytes.clone());
            let id = 0x8005 + index as u32 * 32;
            file.int(0x370b, u32::MAX);
            db.summaries.insert(id, file.summary());
            attachments.push(id);
            pc.sub.insert(id, file.finish(&mut db, 0)?);
        }
        if !attachments.is_empty() {
            pc.sub.insert(0x671, db.table(17, &attachments)?);
        }
        let mut recipients = vec![];
        for (i, addr) in
            m.to.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .enumerate()
        {
            let mut to = Pc::default();
            to.text(0x3001, addr);
            to.text(0x3002, "SMTP");
            to.text(0x3003, addr);
            to.int(0xc15, 1);
            to.int(0xffe, 6);
            let id = (i + 1) as u32;
            recipients.push(id);
            db.summaries.insert(id, to.summary());
        }
        pc.sub.insert(0x692, db.table(18, &recipients)?);
        db.pc(mid, parent, pc)?;
    }
    for (&id, (parent, name)) in folders.iter().rev() {
        let mut folder = Pc::default();
        let mut children: Vec<_> = folders
            .iter()
            .filter_map(|(&k, (up, _))| (*up == id).then_some(k))
            .collect();
        if id == 0x8042 {
            children.push(0x2223);
        }
        let mail = contents.remove(&id).unwrap_or_default();
        folder.text(0x3001, name);
        folder.int(0x3602, mail.len() as u32);
        folder.int(0x3603, 0);
        folder.int(0x3601, 1);
        folder.data(0x360a, 11, vec![u8::from(!children.is_empty()), 0, 0, 0]);
        folder.text(0x3613, "IPF.Note");
        db.pc(id, *parent, folder)?;
        for (kind, rows) in [
            (13, children.as_slice()),
            (14, mail.as_slice()),
            (15, &[][..]),
        ] {
            let node = db.table(kind, rows)?;
            db.nodes.insert((id & !31) | kind, node);
        }
    }
    db.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_id_preserves_the_type_signature_and_checksum_in_both_pst_formats() {
        for (width, trailer, checksum) in [(4, 500, 508), (8, 496, 500)] {
            let mut page = [0u8; 512];
            page[0] = 1;
            let sum = crc(&page[..trailer]);
            let id = 0x1234_5678;
            page_tail(&mut page, width, 0x80, 0x6000, id);
            assert_eq!(&page[trailer..trailer + 2], &[0x80, 0x80]);
            assert_eq!(u16at(&page, trailer + 2), Some(signature(0x6000, id)));
            assert_eq!(word(&page, 504, width), Some(id));
            assert_eq!(u32at(&page, checksum), Some(sum));
        }
    }
}
