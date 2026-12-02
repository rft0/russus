//! exFAT writer, used when an image has a file of 4 GiB or more that can't be
//! split (e.g. a solid-compressed `install.esd`).
//!
//! The whole file list is known before anything is written, so the volume is
//! planned in one go: every file and directory gets one contiguous run of
//! clusters, allocated in order. [`Layout::write_metadata`] writes the boot
//! regions, FAT (with full cluster chains, so every exFAT reader is happy),
//! allocation bitmap, up-case table and directories; the caller then streams
//! each file's data to [`Layout::data_offset`].

use std::io::{self, Seek, SeekFrom, Write};

use crate::{Error, Result};

/// One file or directory to put on the volume (parents before children).
#[derive(Clone, Debug)]
pub struct Item {
    /// `/`-separated path relative to the root.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Clone, Copy, Debug)]
struct Run {
    first: u32,
    count: u32,
}

#[derive(Debug)]
pub struct Layout {
    sector: u64,
    total_sectors: u64,
    partition_offset: u64,
    cluster: u64,
    fat_offset: u64,
    fat_len: u64,
    heap_offset: u64,
    cluster_count: u32,
    serial: u32,
    used: u32,
    bitmap: Run,
    upcase: Run,
    upcase_table: Vec<u8>,
    /// (run, directory contents) — root first.
    dirs: Vec<(Run, Vec<u8>)>,
    /// Per input item: the run holding its data (files with size > 0).
    data: Vec<Option<Run>>,
}

fn err(m: impl Into<String>) -> Error {
    Error::Unsupported(format!("exFAT: {}", m.into()))
}

/// The rotate-right-and-add checksum exFAT uses everywhere.
fn checksum32(sum: u32, b: u8) -> u32 {
    sum.rotate_right(1).wrapping_add(b as u32)
}
fn checksum16(sum: u16, b: u8) -> u16 {
    sum.rotate_right(1).wrapping_add(b as u16)
}

/// Simple upper-case mapping of one UTF-16 unit (identity when the upper
/// case isn't a single BMP character).
fn upcase(u: u16) -> u16 {
    match char::from_u32(u as u32) {
        Some(c) => {
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(x), None) if (x as u32) <= 0xFFFF => x as u16,
                _ => u,
            }
        }
        None => u, // surrogate halves
    }
}

/// Builds the compressed up-case table (runs of identity mappings are stored
/// as 0xFFFF followed by the run length).
fn upcase_table() -> Vec<u8> {
    let mut out: Vec<u16> = Vec::new();
    let mut c: u32 = 0;
    while c <= 0xFFFF {
        let mut run = 0u32;
        while c + run <= 0xFFFF && upcase((c + run) as u16) == (c + run) as u16 {
            run += 1;
        }
        if run > 2 {
            out.push(0xFFFF);
            out.push(run as u16);
            c += run;
        } else if run > 0 {
            // Short identity runs are cheaper stored as themselves, except
            // 0xFFFF which would read as the run marker.
            for k in 0..run {
                let v = (c + k) as u16;
                if v == 0xFFFF {
                    out.push(0xFFFF);
                    out.push(1);
                } else {
                    out.push(v);
                }
            }
            c += run;
        } else {
            out.push(upcase(c as u16));
            c += 1;
        }
    }
    out.iter().flat_map(|u| u.to_le_bytes()).collect()
}

fn name_hash(name: &[u16]) -> u16 {
    name.iter().flat_map(|&u| upcase(u).to_le_bytes()).fold(0u16, checksum16)
}

fn validate_name(name: &str) -> Result<Vec<u16>> {
    if name.is_empty() || name.chars().any(|c| (c as u32) < 0x20 || "\"*/:<>?\\|".contains(c)) {
        return Err(err(format!("'{name}' is not a valid file name")));
    }
    let u: Vec<u16> = name.encode_utf16().collect();
    if u.len() > 255 {
        return Err(err(format!("'{name}' is longer than 255 characters")));
    }
    Ok(u)
}

/// FAT/exFAT timestamp of "now" in UTC, as (timestamp, 10 ms increment).
fn now_timestamp() -> (u32, u8) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (yoe + era * 400 + i64::from(month <= 2)).clamp(1980, 2107);
    let (h, m, s) = (rem / 3600, rem / 60 % 60, rem % 60);
    let ts = ((year - 1980) as u32) << 25 | (month as u32) << 21 | (day as u32) << 16 | (h as u32) << 11 | (m as u32) << 5 | (s as u32 / 2);
    (ts, ((s % 2) * 100) as u8)
}

/// Directory entry set (file + stream extension + names) for one child.
fn entry_set(name: &[u16], is_dir: bool, run: Option<Run>, size: u64, cluster: u64) -> Vec<u8> {
    let name_entries = name.len().div_ceil(15);
    let mut set = vec![0u8; 32 * (2 + name_entries)];
    let (ts, ms10) = now_timestamp();

    let f = &mut set[0..32];
    f[0] = 0x85;
    f[1] = (1 + name_entries) as u8;
    f[4..6].copy_from_slice(&(if is_dir { 0x10u16 } else { 0x20u16 }).to_le_bytes());
    for o in [8, 12, 16] {
        f[o..o + 4].copy_from_slice(&ts.to_le_bytes());
    }
    f[20] = ms10;
    f[21] = ms10;
    f[22] = 0x80; // UTC offsets valid, +00:00
    f[23] = 0x80;
    f[24] = 0x80;

    let (first, len) = match run {
        Some(r) if is_dir => (r.first, r.count as u64 * cluster),
        Some(r) => (r.first, size),
        None => (0, 0),
    };
    let s = &mut set[32..64];
    s[0] = 0xC0;
    s[1] = 0x01; // AllocationPossible; NoFatChain = 0 because we write FAT chains
    s[3] = name.len() as u8;
    s[4..6].copy_from_slice(&name_hash(name).to_le_bytes());
    s[8..16].copy_from_slice(&len.to_le_bytes()); // ValidDataLength
    s[20..24].copy_from_slice(&first.to_le_bytes());
    s[24..32].copy_from_slice(&len.to_le_bytes()); // DataLength

    for (i, chunk) in name.chunks(15).enumerate() {
        let n = &mut set[64 + 32 * i..96 + 32 * i];
        n[0] = 0xC1;
        for (j, u) in chunk.iter().enumerate() {
            n[2 + 2 * j..4 + 2 * j].copy_from_slice(&u.to_le_bytes());
        }
    }

    let sum = set.iter().enumerate().filter(|(i, _)| *i != 2 && *i != 3).fold(0u16, |a, (_, &b)| checksum16(a, b));
    set[2..4].copy_from_slice(&sum.to_le_bytes());
    set
}

impl Layout {
    /// Plans a volume of `volume_bytes` holding `items`.
    /// `partition_offset` is the partition's first sector on the disk.
    pub fn build(items: &[Item], volume_bytes: u64, sector: u32, partition_offset: u64, label: &str) -> Result<Layout> {
        let sector = sector as u64;
        let total_sectors = volume_bytes / sector;
        let cluster: u64 = match volume_bytes {
            b if b <= 256 << 20 => 4 << 10,
            b if b <= 32 << 30 => 32 << 10,
            _ => 128 << 10,
        };
        let spc = cluster / sector;
        let align = ((1u64 << 20) / sector).max(24);
        let fat_offset = align;
        let mut cluster_count = total_sectors.saturating_sub(fat_offset) / spc;
        let fat_len = ((cluster_count + 2) * 4).div_ceil(sector);
        let heap_offset = (fat_offset + fat_len).div_ceil(align) * align;
        cluster_count = total_sectors.saturating_sub(heap_offset) / spc;
        if cluster_count < 16 {
            return Err(err("partition is too small"));
        }
        if cluster_count > 0xFFFF_FFF5 {
            return Err(err("partition is too large"));
        }
        let cluster_count = cluster_count as u32;

        // Directory tree: index 0 is the root.
        let mut dir_paths: Vec<String> = vec![String::new()];
        let mut children: Vec<Vec<usize>> = vec![Vec::new()];
        let mut names: Vec<Vec<u16>> = Vec::with_capacity(items.len());
        let mut item_dir: Vec<Option<usize>> = vec![None; items.len()];
        for (i, it) in items.iter().enumerate() {
            let (parent, name) = it.path.rsplit_once('/').unwrap_or(("", &it.path));
            let pidx = dir_paths
                .iter()
                .position(|p| p.eq_ignore_ascii_case(parent))
                .ok_or_else(|| err(format!("parent of '{}' comes after it", it.path)))?;
            children[pidx].push(i);
            names.push(validate_name(name)?);
            if it.is_dir {
                item_dir[i] = Some(dir_paths.len());
                dir_paths.push(it.path.clone());
                children.push(Vec::new());
            }
        }

        let label16: Vec<u16> = label.encode_utf16().take(11).collect();
        let dir_clusters = |d: usize| -> u32 {
            let mut entries: usize = children[d].iter().map(|&c| 2 + names[c].len().div_ceil(15)).sum();
            if d == 0 {
                entries += 2 + usize::from(!label16.is_empty());
            }
            ((entries as u64 * 32).div_ceil(cluster)).max(1) as u32
        };

        // Allocate contiguously from cluster 2.
        let mut next: u64 = 2;
        let mut alloc = |clusters: u64| -> Result<Run> {
            if clusters == 0 || next + clusters - 2 > cluster_count as u64 {
                return Err(Error::Unsupported("not enough space on the drive".into()));
            }
            let r = Run { first: next as u32, count: clusters as u32 };
            next += clusters;
            Ok(r)
        };
        let bitmap = alloc((cluster_count as u64).div_ceil(8).div_ceil(cluster))?;
        let upcase_table = upcase_table();
        let upcase = alloc((upcase_table.len() as u64).div_ceil(cluster))?;
        let mut dir_runs = Vec::with_capacity(dir_paths.len());
        for d in 0..dir_paths.len() {
            dir_runs.push(alloc(dir_clusters(d) as u64)?);
        }
        let mut data = vec![None; items.len()];
        for (i, it) in items.iter().enumerate() {
            if !it.is_dir && it.size > 0 {
                data[i] = Some(alloc(it.size.div_ceil(cluster))?);
            }
        }
        let used = (next - 2) as u32;

        // Directory contents.
        let upcase_sum = upcase_table.iter().fold(0u32, |a, &b| checksum32(a, b));
        let mut dirs = Vec::with_capacity(dir_paths.len());
        for (d, run) in dir_runs.iter().enumerate() {
            let mut buf = Vec::new();
            if d == 0 {
                if !label16.is_empty() {
                    let mut e = [0u8; 32];
                    e[0] = 0x83;
                    e[1] = label16.len() as u8;
                    for (j, u) in label16.iter().enumerate() {
                        e[2 + 2 * j..4 + 2 * j].copy_from_slice(&u.to_le_bytes());
                    }
                    buf.extend_from_slice(&e);
                }
                let mut e = [0u8; 32];
                e[0] = 0x81;
                e[20..24].copy_from_slice(&bitmap.first.to_le_bytes());
                e[24..32].copy_from_slice(&(cluster_count as u64).div_ceil(8).to_le_bytes());
                buf.extend_from_slice(&e);
                let mut e = [0u8; 32];
                e[0] = 0x82;
                e[4..8].copy_from_slice(&upcase_sum.to_le_bytes());
                e[20..24].copy_from_slice(&upcase.first.to_le_bytes());
                e[24..32].copy_from_slice(&(upcase_table.len() as u64).to_le_bytes());
                buf.extend_from_slice(&e);
            }
            for &c in &children[d] {
                let it = &items[c];
                let run = match item_dir[c] {
                    Some(sub) => Some(dir_runs[sub]),
                    None => data[c],
                };
                buf.extend_from_slice(&entry_set(&names[c], it.is_dir, run, it.size, cluster));
            }
            buf.resize((run.count as u64 * cluster) as usize, 0);
            dirs.push((*run, buf));
        }

        let serial = u32::from_le_bytes(crate::random_bytes());
        Ok(Layout {
            sector,
            total_sectors,
            partition_offset,
            cluster,
            fat_offset,
            fat_len,
            heap_offset,
            cluster_count,
            serial,
            used,
            bitmap,
            upcase,
            upcase_table,
            dirs,
            data,
        })
    }

    fn cluster_offset(&self, c: u32) -> u64 {
        self.heap_offset * self.sector + (c as u64 - 2) * self.cluster
    }

    /// Byte offset (within the volume) where item `i`'s data goes, if it has any.
    pub fn data_offset(&self, i: usize) -> Option<u64> {
        self.data.get(i).copied().flatten().map(|r| self.cluster_offset(r.first))
    }

    /// Bytes of the volume that hold metadata plus all file data.
    pub fn used_bytes(&self) -> u64 {
        self.used as u64 * self.cluster
    }

    fn boot_region(&self) -> Vec<u8> {
        let s = self.sector as usize;
        let mut r = vec![0u8; 12 * s];
        let b = &mut r[..s];
        b[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
        b[3..11].copy_from_slice(b"EXFAT   ");
        b[64..72].copy_from_slice(&self.partition_offset.to_le_bytes());
        b[72..80].copy_from_slice(&self.total_sectors.to_le_bytes());
        b[80..84].copy_from_slice(&(self.fat_offset as u32).to_le_bytes());
        b[84..88].copy_from_slice(&(self.fat_len as u32).to_le_bytes());
        b[88..92].copy_from_slice(&(self.heap_offset as u32).to_le_bytes());
        b[92..96].copy_from_slice(&self.cluster_count.to_le_bytes());
        b[96..100].copy_from_slice(&self.dirs[0].0.first.to_le_bytes());
        b[100..104].copy_from_slice(&self.serial.to_le_bytes());
        b[104..106].copy_from_slice(&0x0100u16.to_le_bytes());
        b[108] = self.sector.trailing_zeros() as u8;
        b[109] = (self.cluster / self.sector).trailing_zeros() as u8;
        b[110] = 1; // number of FATs
        b[111] = 0x80;
        b[112] = (self.used as u64 * 100 / self.cluster_count as u64) as u8;
        b[120..510].fill(0xF4); // boot code: hlt
        b[510] = 0x55;
        b[511] = 0xAA;
        // Extended boot sectors 1-8 end with the 0xAA550000 signature.
        for i in 1..=8 {
            r[(i + 1) * s - 2] = 0x55;
            r[(i + 1) * s - 1] = 0xAA;
        }
        // Sector 11: checksum of sectors 0-10, skipping VolumeFlags and PercentInUse.
        let sum = r[..11 * s]
            .iter()
            .enumerate()
            .filter(|(i, _)| !matches!(*i, 106 | 107 | 112))
            .fold(0u32, |a, (_, &b)| checksum32(a, b));
        for chunk in r[11 * s..].chunks_exact_mut(4) {
            chunk.copy_from_slice(&sum.to_le_bytes());
        }
        r
    }

    /// Writes everything except file data. `w` is positioned over the volume.
    pub fn write_metadata<W: Write + Seek>(&self, w: &mut W) -> io::Result<()> {
        let boot = self.boot_region();
        w.seek(SeekFrom::Start(0))?;
        w.write_all(&boot)?;
        w.write_all(&boot)?; // backup boot region

        // FAT: media entry, end-of-chain marker, then one chain per run.
        let mut runs: Vec<Run> = vec![self.bitmap, self.upcase];
        runs.extend(self.dirs.iter().map(|d| d.0));
        runs.extend(self.data.iter().flatten().copied());
        runs.sort_by_key(|r| r.first);
        w.seek(SeekFrom::Start(self.fat_offset * self.sector))?;
        let fat_bytes = self.fat_len * self.sector;
        let mut buf: Vec<u8> = Vec::with_capacity(1 << 20);
        let mut written = 0u64;
        let flush = |buf: &mut Vec<u8>, w: &mut W, written: &mut u64| -> io::Result<()> {
            w.write_all(buf)?;
            *written += buf.len() as u64;
            buf.clear();
            Ok(())
        };
        buf.extend_from_slice(&0xFFFF_FFF8u32.to_le_bytes());
        buf.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        for r in &runs {
            for k in 0..r.count {
                let v = if k + 1 == r.count { 0xFFFF_FFFF } else { r.first + k + 1 };
                buf.extend_from_slice(&v.to_le_bytes());
                if buf.len() >= 1 << 20 {
                    flush(&mut buf, w, &mut written)?;
                }
            }
        }
        // Free clusters and the rest of the FAT region are zero.
        while written + (buf.len() as u64) < fat_bytes {
            let n = ((fat_bytes - written - buf.len() as u64) as usize).min((1 << 20) - buf.len());
            buf.resize(buf.len() + n, 0);
            flush(&mut buf, w, &mut written)?;
        }
        flush(&mut buf, w, &mut written)?;
        // Zero the gap between the FAT and the cluster heap.
        let gap = self.heap_offset * self.sector - (self.fat_offset * self.sector + written);
        w.write_all(&vec![0u8; gap as usize])?;

        // Allocation bitmap: clusters 2 .. 2+used are in use.
        let mut bitmap = vec![0u8; (self.bitmap.count as u64 * self.cluster) as usize];
        for c in 0..self.used as usize {
            bitmap[c / 8] |= 1 << (c % 8);
        }
        w.seek(SeekFrom::Start(self.cluster_offset(self.bitmap.first)))?;
        w.write_all(&bitmap)?;

        let mut up = self.upcase_table.clone();
        up.resize((self.upcase.count as u64 * self.cluster) as usize, 0);
        w.seek(SeekFrom::Start(self.cluster_offset(self.upcase.first)))?;
        w.write_all(&up)?;

        for (run, data) in &self.dirs {
            w.seek(SeekFrom::Start(self.cluster_offset(run.first)))?;
            w.write_all(data)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn upcase_table_round_trips() {
        let t = upcase_table();
        let units: Vec<u16> = t.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let mut map = Vec::with_capacity(0x10000);
        let mut i = 0;
        while i < units.len() {
            if units[i] == 0xFFFF {
                let n = units[i + 1] as usize;
                for _ in 0..n {
                    map.push(map.len() as u16);
                }
                i += 2;
            } else {
                map.push(units[i]);
                i += 1;
            }
        }
        assert_eq!(map.len(), 0x10000);
        assert_eq!(map[b'a' as usize], b'A' as u16);
        assert_eq!(map[0xE9], 0xC9); // é -> É
        assert_eq!(map[0xFFFF], 0xFFFF);
    }

    #[test]
    fn small_volume_layout() {
        let items = vec![
            Item { path: "efi".into(), is_dir: true, size: 0 },
            Item { path: "efi/boot".into(), is_dir: true, size: 0 },
            Item { path: "efi/boot/bootx64.efi".into(), is_dir: false, size: 70_000 },
            Item { path: "empty.txt".into(), is_dir: false, size: 0 },
        ];
        let size = 64u64 << 20;
        let l = Layout::build(&items, size, 512, 2048, "TEST").unwrap();
        let mut vol = Cursor::new(vec![0u8; size as usize]);
        l.write_metadata(&mut vol).unwrap();
        let v = vol.into_inner();
        assert_eq!(&v[3..11], b"EXFAT   ");
        assert_eq!(&v[510..512], &[0x55, 0xAA]);
        assert_eq!(&v[..512], &v[12 * 512..13 * 512], "backup boot sector");
        assert!(l.data_offset(2).unwrap() >= l.heap_offset * 512);
        assert_eq!(l.data_offset(3), None);
        assert!(Layout::build(&items, 1 << 20, 512, 0, "X").is_err());
    }
}
