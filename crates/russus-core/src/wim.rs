//! Native WIM splitter (`install.wim` -> `install.swm`, `install2.swm`, ...).
//!
//! FAT32 can't hold files of 4 GiB or more, and modern `install.wim` files are
//! bigger than that. Windows Setup natively understands split WIMs, so we cut
//! the file into parts. Resources are copied verbatim (still compressed): each
//! compressed resource carries its own chunk table with offsets relative to
//! the resource start, so it can be moved anywhere.
//!
//! Layout of each part we write:
//! `header | resources... | blob table | XML data`
//! Part 1 holds all image metadata resources. Every part's blob table lists
//! only the resources stored in that part, tagged with the part number, and
//! all parts share the original GUID and carry the "spanned" header flag.

use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::{Error, Result};

const HEADER_SIZE: usize = 208;
const ENTRY_SIZE: usize = 50;

const HDR_FLAG_SPANNED: u32 = 0x8;
const HDR_FLAG_WRITE_IN_PROGRESS: u32 = 0x40;

const RES_FLAG_METADATA: u8 = 0x02;
const RES_FLAG_COMPRESSED: u8 = 0x04;
const RES_FLAG_SOLID: u8 = 0x10;

/// Parts stay under this size by default (same default as wimlib/Rufus).
pub const DEFAULT_PART_SIZE: u64 = 3800 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ResHdr {
    size: u64,
    flags: u8,
    offset: u64,
    orig: u64,
}

impl ResHdr {
    fn parse(b: &[u8]) -> Self {
        let mut s = [0u8; 8];
        s[..7].copy_from_slice(&b[0..7]);
        ResHdr {
            size: u64::from_le_bytes(s),
            flags: b[7],
            offset: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            orig: u64::from_le_bytes(b[16..24].try_into().unwrap()),
        }
    }

    fn write(&self, b: &mut [u8]) {
        b[0..7].copy_from_slice(&self.size.to_le_bytes()[..7]);
        b[7] = self.flags;
        b[8..16].copy_from_slice(&self.offset.to_le_bytes());
        b[16..24].copy_from_slice(&self.orig.to_le_bytes());
    }
}

#[derive(Clone, Debug)]
struct BlobEntry {
    res: ResHdr,
    part: u16,
    refcnt: u32,
    hash: [u8; 20],
}

impl BlobEntry {
    fn parse(b: &[u8]) -> Self {
        BlobEntry {
            res: ResHdr::parse(&b[0..24]),
            part: u16::from_le_bytes([b[24], b[25]]),
            refcnt: u32::from_le_bytes(b[26..30].try_into().unwrap()),
            hash: b[30..50].try_into().unwrap(),
        }
    }

    fn write(&self, b: &mut [u8]) {
        self.res.write(&mut b[0..24]);
        b[24..26].copy_from_slice(&self.part.to_le_bytes());
        b[26..30].copy_from_slice(&self.refcnt.to_le_bytes());
        b[30..50].copy_from_slice(&self.hash);
    }
}

/// Parsed WIM header fields we care about.
#[derive(Clone, Debug)]
pub struct WimInfo {
    raw: Vec<u8>,
    pub flags: u32,
    pub part_number: u16,
    pub total_parts: u16,
    pub image_count: u32,
    blob_table: ResHdr,
    xml: ResHdr,
    boot_meta: ResHdr,
}

fn wim_err(m: impl Into<String>) -> Error {
    Error::Wim(m.into())
}

/// Reads and validates a WIM header.
pub fn read_header<R: Read + Seek>(r: &mut R) -> Result<WimInfo> {
    let mut raw = vec![0u8; HEADER_SIZE];
    r.seek(SeekFrom::Start(0))?;
    r.read_exact(&mut raw)?;
    if &raw[0..8] == b"WLPWM\0\0\0" {
        return Err(wim_err("pipable WIMs are not supported"));
    }
    if &raw[0..8] != b"MSWIM\0\0\0" {
        return Err(wim_err("not a WIM file"));
    }
    let hsize = u32::from_le_bytes(raw[8..12].try_into().unwrap());
    if hsize as usize != HEADER_SIZE {
        return Err(wim_err(format!("unexpected header size {hsize}")));
    }
    let u16at = |o: usize| u16::from_le_bytes([raw[o], raw[o + 1]]);
    let u32at = |o: usize| u32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
    Ok(WimInfo {
        flags: u32at(16),
        part_number: u16at(40),
        total_parts: u16at(42),
        image_count: u32at(44),
        blob_table: ResHdr::parse(&raw[48..72]),
        xml: ResHdr::parse(&raw[72..96]),
        boot_meta: ResHdr::parse(&raw[96..120]),
        raw,
    })
}

fn read_blob_table<R: Read + Seek>(r: &mut R, info: &WimInfo) -> Result<Vec<BlobEntry>> {
    let t = info.blob_table;
    if t.flags & RES_FLAG_COMPRESSED != 0 {
        return Err(wim_err("compressed blob table is not supported"));
    }
    if t.size % ENTRY_SIZE as u64 != 0 || t.size > 256 << 20 {
        return Err(wim_err("blob table has an invalid size"));
    }
    let mut buf = vec![0u8; t.size as usize];
    r.seek(SeekFrom::Start(t.offset))?;
    r.read_exact(&mut buf)?;
    Ok(buf.chunks_exact(ENTRY_SIZE).map(BlobEntry::parse).collect())
}

/// Whether [`split`] can handle this file: a single-part, non-pipable WIM
/// with no solid-compressed resources (solid ESDs can't be cut apart).
pub fn can_split<R: Read + Seek>(r: &mut R) -> bool {
    let Ok(info) = read_header(r) else { return false };
    if info.total_parts != 1 || info.part_number != 1 {
        return false;
    }
    match read_blob_table(r, &info) {
        Ok(entries) => !entries.iter().any(|e| e.res.flags & RES_FLAG_SOLID != 0),
        Err(_) => false,
    }
}

/// One copied byte range, used for verification.
#[derive(Clone, Copy, Debug)]
pub struct Moved {
    pub part: u16,
    pub src_offset: u64,
    pub dst_offset: u64,
    pub len: u64,
}

#[derive(Debug, Default)]
pub struct SplitReport {
    pub parts: u16,
    pub part_sizes: Vec<u64>,
    pub moved: Vec<Moved>,
}

/// File name of a split part: `install.swm`, `install2.swm`, ...
pub fn part_name(stem: &str, part: u16) -> String {
    if part == 1 {
        format!("{stem}.swm")
    } else {
        format!("{stem}{part}.swm")
    }
}

/// Splits `src` into parts no larger than `max_part` bytes.
///
/// `open_part(n)` must return a fresh, empty writer for part `n` (1-based).
/// `progress(bytes)` is called with the number of bytes just copied and must
/// return `false` to cancel.
pub fn split<R, W, F, P>(src: &mut R, max_part: u64, mut open_part: F, progress: &mut P) -> Result<SplitReport>
where
    R: Read + Seek,
    W: Write + Seek,
    F: FnMut(u16) -> io::Result<W>,
    P: FnMut(u64) -> bool,
{
    let info = read_header(src)?;
    if info.total_parts != 1 || info.part_number != 1 {
        return Err(wim_err("this WIM is already split"));
    }
    let entries = read_blob_table(src, &info)?;
    if entries.iter().any(|e| e.res.flags & RES_FLAG_SOLID != 0) {
        return Err(wim_err("solid-compressed WIM/ESD files can't be split yet"));
    }

    let mut xml = vec![0u8; info.xml.size as usize];
    src.seek(SeekFrom::Start(info.xml.offset))?;
    src.read_exact(&mut xml)?;

    let metadata: Vec<&BlobEntry> = entries.iter().filter(|e| e.res.flags & RES_FLAG_METADATA != 0).collect();
    let mut blobs: Vec<&BlobEntry> = entries.iter().filter(|e| e.res.flags & RES_FLAG_METADATA == 0).collect();
    blobs.sort_by_key(|e| e.res.offset); // read the source sequentially

    // Assign resources to parts.
    let fixed = HEADER_SIZE as u64 + xml.len() as u64;
    let mut parts: Vec<Vec<&BlobEntry>> = vec![metadata.clone()];
    let mut cur = fixed + metadata.iter().map(|e| e.res.size + ENTRY_SIZE as u64).sum::<u64>();
    if cur > max_part {
        return Err(wim_err("image metadata alone is larger than one part"));
    }
    for b in blobs {
        let need = b.res.size + ENTRY_SIZE as u64;
        if fixed + need > max_part {
            return Err(wim_err(format!("a single resource ({} bytes) is larger than one part", b.res.size)));
        }
        if cur + need > max_part {
            parts.push(Vec::new());
            cur = fixed;
        }
        parts.last_mut().unwrap().push(b);
        cur += need;
    }
    let total_parts = parts.len() as u16;

    let mut report = SplitReport { parts: total_parts, ..Default::default() };
    let mut buf = vec![0u8; 4 << 20];
    for (i, members) in parts.iter().enumerate() {
        let part = i as u16 + 1;
        let mut w = open_part(part)?;
        w.write_all(&[0u8; HEADER_SIZE])?;
        let mut pos = HEADER_SIZE as u64;
        let mut table = Vec::with_capacity(members.len() * ENTRY_SIZE);
        let mut boot_meta = ResHdr::default();

        for e in members {
            src.seek(SeekFrom::Start(e.res.offset))?;
            let mut left = e.res.size;
            while left > 0 {
                let n = left.min(buf.len() as u64) as usize;
                src.read_exact(&mut buf[..n])?;
                w.write_all(&buf[..n])?;
                left -= n as u64;
                if !progress(n as u64) {
                    return Err(Error::Cancelled);
                }
            }
            let mut ne = (*e).clone();
            ne.res.offset = pos;
            ne.part = part;
            if e.res.flags & RES_FLAG_METADATA != 0 && e.res.offset == info.boot_meta.offset && info.boot_meta.size != 0 {
                boot_meta = ne.res;
            }
            let mut eb = [0u8; ENTRY_SIZE];
            ne.write(&mut eb);
            table.extend_from_slice(&eb);
            report.moved.push(Moved { part, src_offset: e.res.offset, dst_offset: pos, len: e.res.size });
            pos += e.res.size;
        }

        let table_hdr = ResHdr { size: table.len() as u64, flags: 0, offset: pos, orig: table.len() as u64 };
        w.write_all(&table)?;
        pos += table.len() as u64;
        let xml_hdr = ResHdr { offset: pos, ..info.xml };
        w.write_all(&xml)?;
        pos += xml.len() as u64;

        let mut h = info.raw.clone();
        let flags = (info.flags | HDR_FLAG_SPANNED) & !HDR_FLAG_WRITE_IN_PROGRESS;
        h[16..20].copy_from_slice(&flags.to_le_bytes());
        h[40..42].copy_from_slice(&part.to_le_bytes());
        h[42..44].copy_from_slice(&total_parts.to_le_bytes());
        table_hdr.write(&mut h[48..72]);
        xml_hdr.write(&mut h[72..96]);
        boot_meta.write(&mut h[96..120]);
        ResHdr::default().write(&mut h[124..148]); // no integrity table
        w.seek(SeekFrom::Start(0))?;
        w.write_all(&h)?;
        w.flush()?;
        report.part_sizes.push(pos);
    }
    Ok(report)
}

/// Checks a written split part: header fields, and that every listed resource
/// lies inside the part. Returns the number of resources in it.
pub fn check_part<R: Read + Seek>(r: &mut R, part: u16, total: u16, size: u64) -> Result<usize> {
    let info = read_header(r)?;
    if info.part_number != part || info.total_parts != total || info.flags & HDR_FLAG_SPANNED == 0 {
        return Err(wim_err(format!("part {part}: bad header")));
    }
    let entries = read_blob_table(r, &info)?;
    for e in &entries {
        if e.part != part || e.res.offset + e.res.size > size {
            return Err(wim_err(format!("part {part}: resource out of bounds")));
        }
    }
    if info.xml.offset + info.xml.size > size {
        return Err(wim_err(format!("part {part}: XML out of bounds")));
    }
    Ok(entries.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Builds a small synthetic WIM: 1 metadata resource + `n` blobs.
    fn synthetic_wim(n: usize, blob_size: usize) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_SIZE];
        let mut entries = Vec::new();
        let mut add = |out: &mut Vec<u8>, flags: u8, fill: u8, size: usize| {
            let off = out.len() as u64;
            out.extend(std::iter::repeat_n(fill, size));
            let mut hash = [0u8; 20];
            hash[0] = fill;
            entries.push(BlobEntry { res: ResHdr { size: size as u64, flags, offset: off, orig: size as u64 }, part: 1, refcnt: 1, hash });
        };
        add(&mut out, RES_FLAG_METADATA, 0xEE, 1000);
        for i in 0..n {
            add(&mut out, 0, i as u8, blob_size);
        }
        let table_off = out.len() as u64;
        for e in &entries {
            let mut b = [0u8; ENTRY_SIZE];
            e.write(&mut b);
            out.extend_from_slice(&b);
        }
        let table = ResHdr { size: (entries.len() * ENTRY_SIZE) as u64, flags: 0, offset: table_off, orig: (entries.len() * ENTRY_SIZE) as u64 };
        let xml_bytes: Vec<u8> = "\u{feff}<WIM></WIM>".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let xml = ResHdr { size: xml_bytes.len() as u64, flags: 0, offset: out.len() as u64, orig: xml_bytes.len() as u64 };
        out.extend_from_slice(&xml_bytes);
        let h = &mut out[..HEADER_SIZE];
        h[0..8].copy_from_slice(b"MSWIM\0\0\0");
        h[8..12].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        h[12..16].copy_from_slice(&0x10d00u32.to_le_bytes());
        h[16..20].copy_from_slice(&0x40002u32.to_le_bytes());
        h[20..24].copy_from_slice(&32768u32.to_le_bytes());
        h[40..42].copy_from_slice(&1u16.to_le_bytes());
        h[42..44].copy_from_slice(&1u16.to_le_bytes());
        h[44..48].copy_from_slice(&1u32.to_le_bytes());
        table.write(&mut h[48..72]);
        xml.write(&mut h[72..96]);
        let boot = entries[0].res;
        boot.write(&mut h[96..120]);
        h[120..124].copy_from_slice(&1u32.to_le_bytes());
        out
    }

    /// A writer whose buffer stays reachable after `split` drops it.
    #[derive(Clone, Default)]
    struct Shared(std::rc::Rc<std::cell::RefCell<Cursor<Vec<u8>>>>);
    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Seek for Shared {
        fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
            self.0.borrow_mut().seek(p)
        }
    }

    #[test]
    fn split_roundtrip() {
        let src = synthetic_wim(20, 10_000);
        let mut parts: Vec<Shared> = Vec::new();
        let mut copied = 0u64;
        let report = split(
            &mut Cursor::new(&src),
            50_000,
            |_n| {
                let s = Shared::default();
                parts.push(s.clone());
                Ok(s)
            },
            &mut |n| {
                copied += n;
                true
            },
        )
        .unwrap();
        let parts: Vec<Vec<u8>> = parts.iter().map(|p| p.0.borrow().get_ref().clone()).collect();
        assert!(report.parts > 1);
        assert_eq!(parts.len(), report.parts as usize);
        let mut total_entries = 0;
        for (i, p) in parts.iter().enumerate() {
            let size = p.len() as u64;
            assert!(size <= 50_000, "part {} too big: {size}", i + 1);
            total_entries += check_part(&mut Cursor::new(p), i as u16 + 1, report.parts, size).unwrap();
        }
        assert_eq!(total_entries, 21);
        for m in &report.moved {
            let part = &parts[m.part as usize - 1];
            assert_eq!(
                &part[m.dst_offset as usize..(m.dst_offset + m.len) as usize],
                &src[m.src_offset as usize..(m.src_offset + m.len) as usize]
            );
        }
        let h1 = read_header(&mut Cursor::new(&parts[0])).unwrap();
        assert_ne!(h1.boot_meta.size, 0);
        let h2 = read_header(&mut Cursor::new(&parts[1])).unwrap();
        assert_eq!(h2.boot_meta.size, 0);
        assert_eq!(copied, 1000 + 20 * 10_000);
    }
}
