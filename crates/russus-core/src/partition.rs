//! MBR and GPT partition tables, written by hand (no OS tools).
//!
//! russus creates one main partition starting at 1 MiB and, when needed, a
//! small partition at the end of the drive (the UEFI:NTFS boot partition).

use std::io::{self, Seek, SeekFrom, Write};

use crate::{Error, Result};

pub const ALIGN: u64 = 1 << 20;
/// FAT32 tops out at 2^32 sectors; stay well clear of the MBR 2 TiB limit too.
const MAX_PART: u64 = 2 * 1024 * 1024 * 1024 * 1024 - ALIGN;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    /// Classic MBR. Most compatible, and the only one that can also boot on legacy BIOS.
    Mbr,
    /// GUID Partition Table (UEFI only).
    Gpt,
}

impl std::str::FromStr for Scheme {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "mbr" => Ok(Scheme::Mbr),
            "gpt" => Ok(Scheme::Gpt),
            _ => Err(format!("unknown partition scheme '{s}' (use mbr or gpt)")),
        }
    }
}

impl std::fmt::Display for Scheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Scheme::Mbr => "MBR",
            Scheme::Gpt => "GPT",
        })
    }
}

/// What a partition holds; decides its MBR type byte and GPT type GUID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Fat32,
    ExFat,
    /// EFI system partition (used for the UEFI:NTFS boot partition).
    Esp,
}

/// Where a partition lives, in bytes.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub start: u64,
    pub len: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Part {
    pub layout: Layout,
    pub kind: Kind,
    /// MBR "active" flag.
    pub active: bool,
}

const GPT_ENTRIES: u64 = 128;
const GPT_ENTRY_SIZE: u64 = 128;

fn gpt_entry_sectors(sector: u64) -> u64 {
    (GPT_ENTRIES * GPT_ENTRY_SIZE).div_ceil(sector)
}

/// Computes the main partition and, if `tail` > 0, a `tail`-byte partition
/// right after it at the end of the drive.
pub fn plan(scheme: Scheme, disk_size: u64, sector: u64, tail: u64) -> Result<(Layout, Option<Layout>)> {
    let reserved_end = match scheme {
        Scheme::Mbr => 0,
        // backup entries + backup header
        Scheme::Gpt => (gpt_entry_sectors(sector) + 1) * sector,
    };
    let tail = tail.div_ceil(ALIGN) * ALIGN;
    let end = (disk_size.saturating_sub(reserved_end) / ALIGN * ALIGN).saturating_sub(tail);
    if end <= ALIGN + 64 * ALIGN {
        return Err(Error::Unsupported("drive is too small (needs at least 66 MiB)".into()));
    }
    let len = (end - ALIGN).min(MAX_PART);
    let main = Layout { start: ALIGN, len };
    let tail = (tail > 0).then_some(Layout { start: ALIGN + len, len: tail });
    Ok((main, tail))
}

fn lba_to_chs(lba: u64) -> [u8; 3] {
    const HEADS: u64 = 255;
    const SPT: u64 = 63;
    if lba >= 1024 * HEADS * SPT {
        return [0xFE, 0xFF, 0xFF];
    }
    let c = lba / (HEADS * SPT);
    let h = (lba / SPT) % HEADS;
    let s = lba % SPT + 1;
    [h as u8, (s as u8) | (((c >> 2) as u8) & 0xC0), c as u8]
}

fn mbr_entry(e: &mut [u8], active: bool, ptype: u8, start: u64, count: u64) {
    e[0] = if active { 0x80 } else { 0 };
    e[1..4].copy_from_slice(&lba_to_chs(start));
    e[4] = ptype;
    e[5..8].copy_from_slice(&lba_to_chs(start + count - 1));
    e[8..12].copy_from_slice(&(start.min(u32::MAX as u64) as u32).to_le_bytes());
    e[12..16].copy_from_slice(&(count.min(u32::MAX as u64) as u32).to_le_bytes());
}

/// Writes an MBR with up to four partitions. Boot code (bytes 0-439) is left
/// zero; [`crate::bios`] fills it in for legacy BIOS boot.
pub fn write_mbr<W: Write + Seek>(w: &mut W, parts: &[Part], sector: u64) -> io::Result<()> {
    let mut mbr = vec![0u8; sector as usize];
    let sig: [u8; 4] = crate::random_bytes();
    mbr[440..444].copy_from_slice(&sig);
    for (i, p) in parts.iter().take(4).enumerate() {
        let ptype = match p.kind {
            Kind::Fat32 => 0x0C, // FAT32 LBA
            Kind::ExFat => 0x07, // exFAT/NTFS
            Kind::Esp => 0xEF,
        };
        let o = 446 + 16 * i;
        mbr_entry(&mut mbr[o..o + 16], p.active, ptype, p.layout.start / sector, p.layout.len / sector);
    }
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    w.seek(SeekFrom::Start(0))?;
    w.write_all(&mbr)
}

/// GUIDs are stored with the first three fields little-endian.
const fn guid_bytes(a: u32, b: u16, c: u16, d: [u8; 8]) -> [u8; 16] {
    let a = a.to_le_bytes();
    let b = b.to_le_bytes();
    let c = c.to_le_bytes();
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]
}

/// "Microsoft basic data" partition type.
const BASIC_DATA: [u8; 16] = guid_bytes(0xEBD0A0A2, 0xB9E5, 0x4433, [0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7]);
/// "EFI system partition" type.
const EFI_SYSTEM: [u8; 16] = guid_bytes(0xC12A7328, 0xF81F, 0x11D2, [0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B]);

fn random_guid() -> [u8; 16] {
    let mut g: [u8; 16] = crate::random_bytes();
    g[7] = (g[7] & 0x0F) | 0x40; // version 4 (field 3 is little-endian)
    g[8] = (g[8] & 0x3F) | 0x80; // variant
    g
}

/// Writes a protective MBR, primary and backup GPT. `names` are the
/// partition names shown by partitioning tools.
pub fn write_gpt<W: Write + Seek>(w: &mut W, parts: &[(Part, &str)], sector: u64, disk_size: u64) -> io::Result<()> {
    let total = disk_size / sector;
    let es = gpt_entry_sectors(sector);
    let last = total - 1;

    // Protective MBR
    let mut mbr = vec![0u8; sector as usize];
    mbr_entry(&mut mbr[446..462], false, 0xEE, 1, (total - 1).min(u32::MAX as u64));
    mbr[447..450].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[451..454].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    w.seek(SeekFrom::Start(0))?;
    w.write_all(&mbr)?;

    // Partition entry array
    let mut entries = vec![0u8; (es * sector) as usize];
    for (i, (p, name)) in parts.iter().enumerate() {
        let e = &mut entries[i * GPT_ENTRY_SIZE as usize..(i + 1) * GPT_ENTRY_SIZE as usize];
        e[0..16].copy_from_slice(if p.kind == Kind::Esp { &EFI_SYSTEM } else { &BASIC_DATA });
        e[16..32].copy_from_slice(&random_guid());
        let first_lba = p.layout.start / sector;
        let last_lba = first_lba + p.layout.len / sector - 1;
        e[32..40].copy_from_slice(&first_lba.to_le_bytes());
        e[40..48].copy_from_slice(&last_lba.to_le_bytes());
        for (j, u) in name.encode_utf16().take(36).enumerate() {
            e[56 + j * 2..58 + j * 2].copy_from_slice(&u.to_le_bytes());
        }
    }
    let entries_crc = crc32fast::hash(&entries[..(GPT_ENTRIES * GPT_ENTRY_SIZE) as usize]);

    let disk_guid = random_guid();
    let header = |my_lba: u64, alt_lba: u64, entries_lba: u64| {
        let mut h = vec![0u8; sector as usize];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&my_lba.to_le_bytes());
        h[32..40].copy_from_slice(&alt_lba.to_le_bytes());
        h[40..48].copy_from_slice(&(2 + es).to_le_bytes());
        h[48..56].copy_from_slice(&(last - es - 1).to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&(GPT_ENTRIES as u32).to_le_bytes());
        h[84..88].copy_from_slice(&(GPT_ENTRY_SIZE as u32).to_le_bytes());
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let crc = crc32fast::hash(&h[..92]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    };

    w.seek(SeekFrom::Start(sector))?;
    w.write_all(&header(1, last, 2))?;
    w.write_all(&entries)?;
    w.seek(SeekFrom::Start((last - es) * sector))?;
    w.write_all(&entries)?;
    w.write_all(&header(last, 1, last - es))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn gpt_headers_have_valid_crcs() {
        let small = 128u64 << 20;
        let (main, tail) = plan(Scheme::Gpt, small, 512, 1 << 20).unwrap();
        let tail = tail.unwrap();
        let mut disk = Cursor::new(vec![0u8; small as usize]);
        let parts = [
            (Part { layout: main, kind: Kind::ExFat, active: false }, "WIN"),
            (Part { layout: tail, kind: Kind::Esp, active: false }, "UEFI_NTFS"),
        ];
        write_gpt(&mut disk, &parts, 512, small).unwrap();
        let d = disk.into_inner();
        let h = &d[512..1024];
        assert_eq!(&h[0..8], b"EFI PART");
        let mut copy = h[..92].to_vec();
        copy[16..20].fill(0);
        assert_eq!(crc32fast::hash(&copy), u32::from_le_bytes(h[16..20].try_into().unwrap()));
        assert_eq!(&d[d.len() - 512..d.len() - 504], b"EFI PART");
        assert_eq!(main.start, 1 << 20);
        assert_eq!(tail.start, main.start + main.len);
        assert!(tail.start + tail.len <= small - 33 * 512);
        assert_eq!(&d[1024..1040], &BASIC_DATA);
        assert_eq!(&d[1024 + 128..1024 + 144], &EFI_SYSTEM);
    }

    #[test]
    fn mbr_partitions_fit() {
        let size = 16u64 << 30;
        let (l, t) = plan(Scheme::Mbr, size, 512, 0).unwrap();
        assert!(t.is_none());
        assert_eq!(l.start, 1 << 20);
        assert!(l.start + l.len <= size);
        let mut disk = Cursor::new(vec![0u8; 512]);
        write_mbr(&mut disk, &[Part { layout: l, kind: Kind::Fat32, active: true }], 512).unwrap();
        let d = disk.into_inner();
        assert_eq!(d[446], 0x80);
        assert_eq!(d[450], 0x0C);
        assert_eq!(u32::from_le_bytes(d[454..458].try_into().unwrap()), 2048);
    }
}
