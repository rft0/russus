//! Minimal read-only UDF (ECMA-167 / OSTA UDF 1.02–2.01) reader.
//!
//! Microsoft's Windows ISOs are UDF-only (the ISO9660 part just holds a
//! README), so we need this to get at the files. Only what those ISOs use is
//! supported: type 1 (and sparable/virtual) partition maps, File Entries and
//! Extended File Entries, short/long/embedded allocation descriptors.

use std::io::{self, Read, Seek, SeekFrom};

use crate::{Error, Result};

const SECTOR: u64 = 2048;
const MAX_DEPTH: usize = 64;
const MAX_ENTRIES: usize = 1_000_000;

const TAG_AVDP: u16 = 2;
const TAG_PD: u16 = 5;
const TAG_LVD: u16 = 6;
const TAG_TD: u16 = 8;
const TAG_FSD: u16 = 256;
const TAG_FID: u16 = 257;
const TAG_AED: u16 = 258;
const TAG_FE: u16 = 261;
const TAG_EFE: u16 = 266;

#[derive(Clone, Copy, Debug)]
struct LongAd {
    lbn: u32,
    part: u16,
}

/// A run of bytes of a file inside the image.
#[derive(Clone, Debug)]
pub struct Extent {
    /// Absolute byte offset in the image (ignored when `sparse`).
    pub offset: u64,
    pub len: u64,
    /// Allocated-but-unrecorded or unallocated: reads as zeros.
    pub sparse: bool,
}

/// A file or directory found in the image.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Path relative to the root, `/`-separated, e.g. `sources/install.wim`.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub extents: Vec<Extent>,
    /// Small files can be stored inside the file entry itself.
    pub embedded: Option<Vec<u8>>,
}

impl Entry {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// A partition as seen through the logical volume's partition maps.
enum Part {
    /// Blocks map directly onto the image, starting at this byte offset.
    Physical(u64),
    /// UDF 2.5+: blocks are positions inside the "metadata file", whose
    /// extents say where they really are in the image.
    Metadata(Vec<Extent>),
}

pub struct Udf<R: Read + Seek> {
    r: R,
    block: u64,
    /// indexed by partition reference number
    parts: Vec<Part>,
    root: LongAd,
    pub volume_id: String,
}

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn long_ad(b: &[u8], o: usize) -> LongAd {
    LongAd { lbn: u32le(b, o + 4), part: u16le(b, o + 8) }
}

/// Checks the descriptor tag checksum and returns the tag identifier.
fn tag_id(b: &[u8]) -> Option<u16> {
    if b.len() < 16 {
        return None;
    }
    let sum = b[..16]
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 4)
        .fold(0u8, |a, (_, v)| a.wrapping_add(*v));
    (sum == b[4]).then(|| u16le(b, 0))
}

/// Decodes OSTA CS0 "d-characters" (compression id 8 = Latin-1, 16 = UTF-16BE).
fn decode_dchars(b: &[u8]) -> String {
    match b.first() {
        Some(8) => b[1..].iter().map(|&c| c as char).collect(),
        Some(16) => {
            let units: Vec<u16> =
                b[1..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::new(),
    }
}

/// Decodes a fixed-length dstring field (last byte = used length).
fn decode_dstring(field: &[u8]) -> String {
    let used = *field.last().unwrap_or(&0) as usize;
    if used == 0 || used >= field.len() {
        return String::new();
    }
    decode_dchars(&field[..used]).trim_end().to_string()
}

fn udf_err(msg: impl Into<String>) -> Error {
    Error::Udf(msg.into())
}

impl<R: Read + Seek> Udf<R> {
    /// Parses the volume structures. Fails if the image has no UDF file system.
    pub fn open(mut r: R) -> Result<Self> {
        let mut buf = vec![0u8; SECTOR as usize];
        read_at(&mut r, 256 * SECTOR, &mut buf)?;
        if tag_id(&buf) != Some(TAG_AVDP) {
            return Err(udf_err("no UDF anchor volume descriptor"));
        }
        let vds_len = u32le(&buf, 16) as u64;
        let vds_loc = u32le(&buf, 20) as u64;

        let mut pds: Vec<(u16, u32)> = Vec::new();
        let mut lvd: Option<Vec<u8>> = None;
        for i in 0..(vds_len / SECTOR).min(256) {
            read_at(&mut r, (vds_loc + i) * SECTOR, &mut buf)?;
            match tag_id(&buf) {
                Some(TAG_PD) => pds.push((u16le(&buf, 22), u32le(&buf, 188))),
                Some(TAG_LVD) => lvd = Some(buf.clone()),
                Some(TAG_TD) => break,
                _ => {}
            }
        }
        let lvd = lvd.ok_or_else(|| udf_err("no logical volume descriptor"))?;
        let block = u32le(&lvd, 212) as u64;
        if block != SECTOR {
            return Err(udf_err(format!("unsupported logical block size {block}")));
        }
        let volume_id = decode_dstring(&lvd[84..84 + 128]);
        let fsd_ad = long_ad(&lvd, 248);
        let n_maps = u32le(&lvd, 268) as usize;

        let mut parts = Vec::new();
        // (partition reference, metadata file block, metadata mirror file block)
        let mut metadata_maps = Vec::new();
        let mut p = 440;
        for _ in 0..n_maps {
            if p + 2 > lvd.len() {
                break;
            }
            let (ty, len) = (lvd[p], lvd[p + 1] as usize);
            let number = match ty {
                1 => u16le(&lvd, p + 4),
                2 => {
                    let ident = &lvd[p + 5..p + 28];
                    if ident.starts_with(b"*UDF Metadata Partition") {
                        metadata_maps.push((parts.len(), u32le(&lvd, p + 40), u32le(&lvd, p + 44)));
                    }
                    u16le(&lvd, p + 38)
                }
                _ => return Err(udf_err(format!("unknown partition map type {ty}"))),
            };
            let start = pds
                .iter()
                .find(|(n, _)| *n == number)
                .map(|(_, s)| *s as u64 * SECTOR)
                .ok_or_else(|| udf_err(format!("partition {number} not found")))?;
            parts.push(Part::Physical(start));
            p += len.max(6);
        }
        if parts.is_empty() {
            return Err(udf_err("no partitions"));
        }

        let mut udf = Udf { r, block, parts, root: fsd_ad, volume_id };
        // The metadata file lives in the physical partition the map refers to
        // (still `Physical` at this point); once read, the map is switched to it.
        for (idx, main, mirror) in metadata_maps {
            let read = |udf: &mut Self, lbn| udf.read_icb(LongAd { lbn, part: idx as u16 });
            let (_, _, extents, embedded) = read(&mut udf, main).or_else(|_| read(&mut udf, mirror))?;
            if embedded.is_some() || extents.is_empty() {
                return Err(udf_err("unsupported UDF metadata file layout"));
            }
            udf.parts[idx] = Part::Metadata(extents);
        }
        let fsd = udf.read_block(fsd_ad.lbn, fsd_ad.part)?;
        if tag_id(&fsd) != Some(TAG_FSD) {
            return Err(udf_err("bad file set descriptor"));
        }
        udf.root = long_ad(&fsd, 400);
        Ok(udf)
    }

    fn block_offset(&self, lbn: u32, part: u16) -> Result<u64> {
        let pos = lbn as u64 * self.block;
        match self.parts.get(part as usize) {
            Some(Part::Physical(start)) => Ok(start + pos),
            Some(Part::Metadata(extents)) => {
                let mut base = 0;
                for e in extents {
                    if pos < base + e.len {
                        if e.sparse {
                            return Err(udf_err("block lies in an unrecorded part of the metadata file"));
                        }
                        return Ok(e.offset + (pos - base));
                    }
                    base += e.len;
                }
                Err(udf_err("block lies past the end of the metadata file"))
            }
            None => Err(udf_err(format!("bad partition reference {part}"))),
        }
    }

    fn read_block(&mut self, lbn: u32, part: u16) -> Result<Vec<u8>> {
        let off = self.block_offset(lbn, part)?;
        let mut buf = vec![0u8; self.block as usize];
        read_at(&mut self.r, off, &mut buf)?;
        Ok(buf)
    }

    /// Reads a (Extended) File Entry and returns (is_dir, size, extents, embedded).
    fn read_icb(&mut self, icb: LongAd) -> Result<(bool, u64, Vec<Extent>, Option<Vec<u8>>)> {
        let b = self.read_block(icb.lbn, icb.part)?;
        let (size, l_ea, l_ad, base) = match tag_id(&b) {
            Some(TAG_FE) => (u64le(&b, 56), u32le(&b, 168), u32le(&b, 172), 176usize),
            Some(TAG_EFE) => (u64le(&b, 56), u32le(&b, 208), u32le(&b, 212), 216usize),
            other => return Err(udf_err(format!("expected file entry, found tag {other:?}"))),
        };
        let file_type = b[27];
        let is_dir = file_type == 4;
        let ad_type = u16le(&b, 34) & 7;
        let start = base + l_ea as usize;
        let end = start + l_ad as usize;
        if end > b.len() {
            return Err(udf_err("allocation descriptors overflow file entry"));
        }
        let ads = &b[start..end];
        if ad_type == 3 {
            let data = ads[..(size as usize).min(ads.len())].to_vec();
            return Ok((is_dir, size, Vec::new(), Some(data)));
        }
        let mut extents = Vec::new();
        self.parse_ads(ads, ad_type, icb.part, &mut extents, 0)?;
        Ok((is_dir, size, extents, None))
    }

    fn parse_ads(
        &mut self,
        ads: &[u8],
        ad_type: u16,
        part: u16,
        out: &mut Vec<Extent>,
        depth: usize,
    ) -> Result<()> {
        if depth > 32 {
            return Err(udf_err("allocation descriptor chain too long"));
        }
        let step = match ad_type {
            0 => 8,
            1 => 16,
            _ => return Err(udf_err(format!("unsupported allocation descriptor type {ad_type}"))),
        };
        for ad in ads.chunks_exact(step) {
            let raw = u32le(ad, 0);
            let (kind, len) = (raw >> 30, (raw & 0x3FFF_FFFF) as u64);
            if len == 0 {
                break;
            }
            let (lbn, p) = if step == 8 { (u32le(ad, 4), part) } else { (u32le(ad, 4), u16le(ad, 8)) };
            match kind {
                0 => out.push(Extent { offset: self.block_offset(lbn, p)?, len, sparse: false }),
                1 | 2 => out.push(Extent { offset: 0, len, sparse: true }),
                _ => {
                    // Next extent of allocation descriptors.
                    let b = self.read_block(lbn, p)?;
                    if tag_id(&b) != Some(TAG_AED) {
                        return Err(udf_err("bad allocation extent descriptor"));
                    }
                    let l = (u32le(&b, 20) as usize).min(b.len() - 24);
                    let next = b[24..24 + l].to_vec();
                    return self.parse_ads(&next, ad_type, p, out, depth + 1);
                }
            }
        }
        Ok(())
    }

    fn read_whole(&mut self, extents: &[Extent], embedded: &Option<Vec<u8>>, size: u64) -> Result<Vec<u8>> {
        if size > 64 << 20 {
            return Err(udf_err("directory too large"));
        }
        let mut out = Vec::with_capacity(size as usize);
        ExtentReader::new(&mut self.r, extents.to_vec(), embedded.clone(), size).read_to_end(&mut out)?;
        Ok(out)
    }

    /// Lists every file and directory in the image, parents before children.
    pub fn walk(&mut self) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        let root = self.root;
        self.walk_dir(root, "", 0, &mut out)?;
        Ok(out)
    }

    fn walk_dir(&mut self, icb: LongAd, prefix: &str, depth: usize, out: &mut Vec<Entry>) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(udf_err("directory tree too deep"));
        }
        let (is_dir, size, extents, embedded) = self.read_icb(icb)?;
        if !is_dir {
            return Err(udf_err(format!("'{prefix}' is not a directory")));
        }
        let data = self.read_whole(&extents, &embedded, size)?;
        let mut p = 0usize;
        while p + 38 <= data.len() {
            if tag_id(&data[p..]) != Some(TAG_FID) {
                return Err(udf_err(format!("bad file identifier in '{prefix}'")));
            }
            let flags = data[p + 18];
            let l_fi = data[p + 19] as usize;
            let child = long_ad(&data, p + 20);
            let l_iu = u16le(&data, p + 36) as usize;
            let name_at = p + 38 + l_iu;
            let total = (38 + l_iu + l_fi + 3) & !3;
            if name_at + l_fi > data.len() {
                break;
            }
            let name = decode_dchars(&data[name_at..name_at + l_fi]);
            p += total;
            // bit 2 = deleted, bit 3 = parent directory
            if flags & 0x0C != 0 || name.is_empty() {
                continue;
            }
            if name.contains('/') || name == "." || name == ".." {
                return Err(udf_err(format!("unsafe file name '{name}'")));
            }
            let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            let (child_dir, csize, cext, cemb) = self.read_icb(child)?;
            out.push(Entry {
                path: path.clone(),
                is_dir: child_dir,
                size: if child_dir { 0 } else { csize },
                extents: cext,
                embedded: cemb,
            });
            if out.len() > MAX_ENTRIES {
                return Err(udf_err("too many files"));
            }
            if child_dir {
                self.walk_dir(child, &path, depth + 1, out)?;
            }
        }
        Ok(())
    }
}

fn read_at<R: Read + Seek>(r: &mut R, off: u64, buf: &mut [u8]) -> io::Result<()> {
    r.seek(SeekFrom::Start(off))?;
    r.read_exact(buf)
}

/// Reads a file's content by following its extents. Implements `Read + Seek`.
pub struct ExtentReader<R> {
    r: R,
    extents: Vec<Extent>,
    embedded: Option<Vec<u8>>,
    size: u64,
    pos: u64,
}

impl<R: Read + Seek> ExtentReader<R> {
    pub fn new(r: R, extents: Vec<Extent>, embedded: Option<Vec<u8>>, size: u64) -> Self {
        ExtentReader { r, extents, embedded, size, pos: 0 }
    }

    pub fn for_entry(r: R, e: &Entry) -> Self {
        Self::new(r, e.extents.clone(), e.embedded.clone(), e.size)
    }
}

impl<R: Read + Seek> Read for ExtentReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.size - self.pos) as usize;
        if let Some(data) = &self.embedded {
            let s = self.pos as usize;
            let n = want.min(data.len().saturating_sub(s));
            if n == 0 {
                return Ok(0);
            }
            buf[..n].copy_from_slice(&data[s..s + n]);
            self.pos += n as u64;
            return Ok(n);
        }
        let mut base = 0u64;
        for ext in &self.extents {
            if self.pos < base + ext.len {
                let within = self.pos - base;
                let n = want.min((ext.len - within) as usize);
                if ext.sparse {
                    buf[..n].fill(0);
                } else {
                    self.r.seek(SeekFrom::Start(ext.offset + within))?;
                    self.r.read_exact(&mut buf[..n])?;
                }
                self.pos += n as u64;
                return Ok(n);
            }
            base += ext.len;
        }
        // Recorded extents shorter than the file size: treat the rest as zeros.
        buf[..want].fill(0);
        self.pos += want as u64;
        Ok(want)
    }
}

impl<R: Read + Seek> Seek for ExtentReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new = match pos {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.size as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}
