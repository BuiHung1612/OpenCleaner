//! NTFS master file table parser: turns raw `$MFT` records into an in-memory tree so a whole
//! volume can be listed in seconds instead of one directory read at a time (same idea as
//! Everything, and Arke's `indexd`). Pure parsing, no I/O, so it is tested with synthetic
//! records on any platform; `fs/win_mft.rs` reads the volume and feeds it.
//!
//! Per record it keeps `$STANDARD_INFORMATION` (times, attributes), every `$FILE_NAME` (one per
//! hard link; the 8.3-only name is skipped), the unnamed `$DATA` sizes and the reparse tag.
//! Extension records (files with many attributes) are merged into their base record.

#![cfg_attr(not(windows), allow(dead_code))]
// the sizes are runtime-checked constants; as_chunks would only add noise
#![allow(clippy::chunks_exact_to_as_chunks)]

/// The root directory is always record 5.
pub const ROOT: u32 = 5;
/// Records below this are the file system's own ($MFT, $LogFile, $Extend...).
const FIRST_USER: u32 = 24;

const ATTR_STANDARD_INFORMATION: u32 = 0x10;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_REPARSE_POINT: u32 = 0xC0;
const ATTR_END: u32 = 0xFFFF_FFFF;

const RECORD_IN_USE: u16 = 0x1;
const RECORD_IS_DIR: u16 = 0x2;
const NAMESPACE_DOS: u8 = 2;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
/// Attribute flags: compressed (0x1) or sparse (0x8000): the size on disk is the compressed one.
const ATTR_COMPRESSED_OR_SPARSE: u16 = 0x8001;

#[derive(Clone, Copy, Default, Debug)]
pub struct Node {
    /// Windows file attributes (directory bit set from the record header)
    pub attrs: u32,
    /// Reparse tag, 0 when none
    pub tag: u32,
    /// FILETIME values
    pub mtime: u64,
    pub atime: u64,
    pub len: u64,
    pub alloc: u64,
    /// Sequence number: with the record number it forms the file id Windows reports
    pub seq: u16,
    pub in_use: bool,
    pub is_dir: bool,
}

impl Node {
    /// The 64-bit file reference (record number in the low 48 bits, sequence above).
    pub fn file_id(&self, recno: u32) -> u64 {
        recno as u64 | (self.seq as u64) << 48
    }
}

/// One name of a record: a directory entry under `parent`.
#[derive(Clone, Copy, Debug)]
struct Link {
    parent: u32,
    recno: u32,
    off: u32,
    len: u16,
}

#[derive(Default)]
pub struct Table {
    nodes: Vec<Node>,
    links: Vec<Link>,
    names: Vec<u16>,
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn le64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Puts back the bytes the update sequence replaced at the end of each 512-byte unit.
/// False when a unit does not carry the sequence number (torn or garbage record).
pub fn apply_fixups(rec: &mut [u8]) -> bool {
    let (Some(off), Some(count)) = (le16(rec, 4), le16(rec, 6)) else {
        return false;
    };
    let (off, count) = (off as usize, count as usize);
    if count < 2 || off + count * 2 > rec.len() {
        return false;
    }
    let usn = [rec[off], rec[off + 1]];
    for i in 1..count {
        let end = i * 512;
        if end > rec.len() || rec[end - 2..end] != usn {
            return false;
        }
        let fix = [rec[off + i * 2], rec[off + i * 2 + 1]];
        rec[end - 2..end].copy_from_slice(&fix);
    }
    true
}

/// A data run of a non-resident attribute: `len` clusters at `lcn` (None = sparse hole).
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub lcn: Option<u64>,
    pub len: u64,
}

/// Decodes a run list (`$MFT`'s own `$DATA` tells where the table lies on disk).
pub fn decode_runs(mut d: &[u8]) -> Option<Vec<Run>> {
    let mut runs = Vec::new();
    let mut lcn: i64 = 0;
    while let Some(&head) = d.first() {
        if head == 0 {
            break;
        }
        let (ls, os) = ((head & 0xF) as usize, (head >> 4) as usize);
        if ls == 0 || ls > 8 || os > 8 || d.len() < 1 + ls + os {
            return None;
        }
        let mut len = 0u64;
        for (i, b) in d[1..1 + ls].iter().enumerate() {
            len |= (*b as u64) << (8 * i);
        }
        if os == 0 {
            runs.push(Run { lcn: None, len });
        } else {
            let mut delta = 0i64;
            for (i, b) in d[1 + ls..1 + ls + os].iter().enumerate() {
                delta |= (*b as i64) << (8 * i);
            }
            if d[ls + os] & 0x80 != 0 && os < 8 {
                delta |= -1i64 << (8 * os); // sign-extend
            }
            lcn += delta;
            runs.push(Run { lcn: Some(u64::try_from(lcn).ok()?), len });
        }
        d = &d[1 + ls + os..];
    }
    Some(runs)
}

/// The attributes of a fixed-up record: (type, name_len, flags, whole attribute bytes).
fn attributes(rec: &[u8]) -> impl Iterator<Item = (u32, u8, u16, &[u8])> {
    let mut at = le16(rec, 0x14).unwrap_or(0) as usize;
    std::iter::from_fn(move || {
        let ty = le32(rec, at)?;
        let len = le32(rec, at + 4)? as usize;
        if ty == ATTR_END || len < 16 || at + len > rec.len() {
            return None;
        }
        let a = &rec[at..at + len];
        at += len;
        Some((ty, a[9], le16(a, 0xC)?, a))
    })
}

/// The `$DATA` of record 0 (`$MFT`): its runs and real size, to know where the table lies.
pub fn mft_runs(rec0: &mut [u8]) -> Option<(Vec<Run>, u64)> {
    if !apply_fixups(rec0) {
        return None;
    }
    let (.., a) = attributes(rec0).find(|(ty, nl, ..)| *ty == ATTR_DATA && *nl == 0)?;
    if a[8] == 0 {
        return None;
    }
    let runs = decode_runs(a.get(le16(a, 0x20)? as usize..)?)?;
    Some((runs, le64(a, 0x30)?))
}

impl Table {
    /// `records`: how many records the table holds (nodes are indexed by record number).
    pub fn new(records: usize) -> Self {
        Table {
            nodes: vec![Node::default(); records],
            links: Vec::new(),
            names: Vec::new(),
        }
    }

    /// Adds one raw record (modified in place by the fixups). Unused records and slots that
    /// never held a record are ignored; false means a record that failed its check (torn).
    pub fn add(&mut self, recno: u32, rec: &mut [u8]) -> bool {
        if rec.get(..4) != Some(b"FILE") {
            return true;
        }
        if !apply_fixups(rec) {
            return false;
        }
        let flags = le16(rec, 0x16).unwrap_or(0);
        if flags & RECORD_IN_USE == 0 {
            return true;
        }
        let base = le64(rec, 0x20).unwrap_or(0) & 0xFFFF_FFFF_FFFF;
        let owner = if base == 0 { recno } else { base as u32 };
        if (owner as usize) >= self.nodes.len() || (owner < FIRST_USER && owner != ROOT) {
            return true;
        }
        if base == 0 {
            let n = &mut self.nodes[owner as usize];
            n.in_use = true;
            n.is_dir = flags & RECORD_IS_DIR != 0;
            n.seq = le16(rec, 0x10).unwrap_or(0);
            if n.is_dir {
                n.attrs |= FILE_ATTRIBUTE_DIRECTORY;
            }
        }
        for (ty, name_len, aflags, a) in attributes(rec) {
            let resident = a[8] == 0;
            let value = resident
                .then(|| {
                    let (len, off) = (le32(a, 0x10)? as usize, le16(a, 0x14)? as usize);
                    a.get(off..off + len)
                })
                .flatten();
            match ty {
                ATTR_STANDARD_INFORMATION if name_len == 0 => {
                    if let Some(v) = value {
                        let n = &mut self.nodes[owner as usize];
                        n.mtime = le64(v, 8).unwrap_or(0);
                        n.atime = le64(v, 24).unwrap_or(0);
                        n.attrs |= le32(v, 32).unwrap_or(0);
                    }
                }
                ATTR_FILE_NAME => {
                    let Some(v) = value else { continue };
                    let (Some(parent), Some(&n), Some(&ns)) =
                        (le64(v, 0), v.get(0x40), v.get(0x41))
                    else {
                        continue;
                    };
                    let units = n as usize;
                    if ns == NAMESPACE_DOS || v.len() < 0x42 + units * 2 {
                        continue;
                    }
                    let off = self.names.len() as u32;
                    self.names.extend(
                        v[0x42..0x42 + units * 2]
                            .chunks_exact(2)
                            .map(|c| u16::from_le_bytes([c[0], c[1]])),
                    );
                    self.links.push(Link {
                        parent: (parent & 0xFFFF_FFFF_FFFF) as u32,
                        recno: owner,
                        off,
                        len: units as u16,
                    });
                }
                ATTR_DATA if name_len == 0 => {
                    let n = &mut self.nodes[owner as usize];
                    if resident {
                        n.len = value.map_or(0, |v| v.len() as u64);
                        n.alloc = 0;
                    } else if le64(a, 0x10) == Some(0) {
                        n.len = le64(a, 0x30).unwrap_or(0);
                        n.alloc = if aflags & ATTR_COMPRESSED_OR_SPARSE != 0 {
                            le64(a, 0x40)
                        } else {
                            le64(a, 0x28)
                        }
                        .unwrap_or(0);
                    }
                }
                ATTR_REPARSE_POINT => {
                    if let Some(tag) = value.and_then(|v| le32(v, 0)) {
                        self.nodes[owner as usize].tag = tag;
                    }
                }
                _ => {}
            }
        }
        true
    }

    /// Call once after every record is added: drops names of unused records and sorts the
    /// rest by parent so `children` is a binary search.
    pub fn finish(&mut self) {
        let nodes = &self.nodes;
        self.links.retain(|l| nodes[l.recno as usize].in_use);
        self.links.sort_unstable_by_key(|l| l.parent);
    }

    pub fn node(&self, recno: u32) -> Option<&Node> {
        self.nodes.get(recno as usize).filter(|n| n.in_use)
    }

    /// Entries of directory `dir`: (record number, name).
    pub fn children(&self, dir: u32) -> impl Iterator<Item = (u32, &[u16])> {
        let start = self.links.partition_point(|l| l.parent < dir);
        self.links[start..]
            .iter()
            .take_while(move |l| l.parent == dir)
            // the root lists itself as its own parent
            .filter(move |l| l.recno != dir)
            .map(|l| (l.recno, &self.names[l.off as usize..l.off as usize + l.len as usize]))
    }

    /// The record of a path below the volume root (components in order), case-insensitive.
    /// Only directories can be passed through.
    pub fn lookup<'a>(&self, comps: impl IntoIterator<Item = &'a str>) -> Option<u32> {
        let mut cur = ROOT;
        for comp in comps {
            let want = comp.to_lowercase();
            cur = self
                .children(cur)
                .find(|(_, n)| String::from_utf16_lossy(n).to_lowercase() == want)?
                .0;
        }
        Some(cur)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr_res(ty: u32, value: &[u8]) -> Vec<u8> {
        let len = (24 + value.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[0x14..0x16].copy_from_slice(&24u16.to_le_bytes());
        a[24..24 + value.len()].copy_from_slice(value);
        a
    }

    fn attr_nonres(ty: u32, real: u64, alloc: u64) -> Vec<u8> {
        let mut a = vec![0u8; 0x48];
        a[0..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&0x48u32.to_le_bytes());
        a[8] = 1;
        a[0x28..0x30].copy_from_slice(&alloc.to_le_bytes());
        a[0x30..0x38].copy_from_slice(&real.to_le_bytes());
        a
    }

    fn file_name(parent: u64, name: &str, ns: u8) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut v = vec![0u8; 0x42 + units.len() * 2];
        v[0..8].copy_from_slice(&parent.to_le_bytes());
        v[0x40] = units.len() as u8;
        v[0x41] = ns;
        for (i, u) in units.iter().enumerate() {
            v[0x42 + i * 2..0x44 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        attr_res(ATTR_FILE_NAME, &v)
    }

    fn std_info(mtime: u64, attrs: u32) -> Vec<u8> {
        let mut v = vec![0u8; 48];
        v[8..16].copy_from_slice(&mtime.to_le_bytes());
        v[32..36].copy_from_slice(&attrs.to_le_bytes());
        attr_res(ATTR_STANDARD_INFORMATION, &v)
    }

    /// A 1024-byte record with a valid update sequence.
    fn record(flags: u16, base: u64, seq: u16, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        r[0..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        r[6..8].copy_from_slice(&3u16.to_le_bytes());
        r[0x10..0x12].copy_from_slice(&seq.to_le_bytes());
        r[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
        r[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        r[0x20..0x28].copy_from_slice(&base.to_le_bytes());
        let mut at = 0x38;
        for a in attrs {
            r[at..at + a.len()].copy_from_slice(a);
            at += a.len();
        }
        r[at..at + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        // update sequence: usn 0xBEEF, saved tails are zero (nothing was there)
        r[0x30..0x32].copy_from_slice(&0xBEEFu16.to_le_bytes());
        r[510..512].copy_from_slice(&0xBEEFu16.to_le_bytes());
        r[1022..1024].copy_from_slice(&0xBEEFu16.to_le_bytes());
        r
    }

    fn build() -> Table {
        let mut t = Table::new(40);
        let mut add = |n: u32, mut r: Vec<u8>| t.add(n, &mut r);
        // root, \Users (dir, 24), \Users\a.txt (25, hard link also \b.txt), big file 26
        add(5, record(3, 0, 5, &[std_info(1, 0), file_name(5, ".", 1)]));
        add(24, record(3, 0, 2, &[std_info(2, 0), file_name(5, "Users", 1)]));
        add(
            25,
            record(
                1,
                0,
                7,
                &[
                    std_info(3, 0x20),
                    file_name(24, "a.txt", 1),
                    file_name(5, "b.txt", 1),
                    file_name(24, "A~1.TXT", 2),
                    attr_res(ATTR_DATA, &[0u8; 10]),
                ],
            ),
        );
        add(26, record(1, 0, 1, &[file_name(24, "Big.bin", 3), attr_nonres(ATTR_DATA, 5000, 8192)]));
        // an extension record of 25 carrying one more name
        add(27, record(1, 25 | 7 << 48, 1, &[file_name(24, "c.txt", 1)]));
        // an unused record and garbage
        add(28, record(0, 0, 1, &[file_name(24, "gone", 1)]));
        t.add(29, &mut vec![7u8; 1024]);
        t.finish();
        t
    }

    #[test]
    fn lists_children_and_merges_extension_records() {
        let t = build();
        let names = |dir| {
            let mut v: Vec<String> =
                t.children(dir).map(|(_, n)| String::from_utf16_lossy(n)).collect();
            v.sort();
            v
        };
        assert_eq!(names(5), ["Users", "b.txt"]);
        // DOS-only name skipped, unused record dropped, extension name merged
        assert_eq!(names(24), ["Big.bin", "a.txt", "c.txt"]);
    }

    #[test]
    fn sizes_ids_and_kinds() {
        let t = build();
        let a = t.node(25).unwrap();
        assert_eq!((a.len, a.alloc, a.attrs, a.mtime), (10, 0, 0x20, 3));
        assert_eq!(a.file_id(25), 25 | 7 << 48);
        let big = t.node(26).unwrap();
        assert_eq!((big.len, big.alloc), (5000, 8192));
        let users = t.node(24).unwrap();
        assert!(users.is_dir && users.attrs & FILE_ATTRIBUTE_DIRECTORY != 0);
        assert!(t.node(28).is_none() && t.node(29).is_none());
    }

    #[test]
    fn looks_up_paths_case_insensitively() {
        let t = build();
        assert_eq!(t.lookup(["users"]), Some(24));
        assert_eq!(t.lookup(["USERS", "A.TXT"]), Some(25));
        assert_eq!(t.lookup(["nope"]), None);
        assert_eq!(t.lookup([]), Some(ROOT));
    }

    #[test]
    fn torn_record_is_rejected() {
        let mut r = record(1, 0, 1, &[]);
        r[510] ^= 1;
        assert!(!apply_fixups(&mut r));
    }

    #[test]
    fn decodes_runs_with_negative_offsets() {
        // 0x21: 1-byte len, 2-byte offset: len 4 at lcn 0x1000, then len 2 at lcn -0x10 relative
        let runs = decode_runs(&[0x21, 0x04, 0x00, 0x10, 0x11, 0x02, 0xF0, 0x00]).unwrap();
        assert_eq!(
            runs,
            [Run { lcn: Some(0x1000), len: 4 }, Run { lcn: Some(0x0FF0), len: 2 }]
        );
    }
}
