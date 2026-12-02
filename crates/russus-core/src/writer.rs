//! The write pipeline: partition, format, copy, split, verify.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::{Duration, Instant};

use crate::blockio::{BlockCache, RawDevice, Slice};
use crate::image::{self, fat_label, ImageInfo, Kind, WindowsInfo};
use crate::partition::{self, Kind as PartKind, Part, Scheme};
use crate::{bios, exfat};
use crate::udf::ExtentReader;
use crate::unattend::{self, Tweaks};
use crate::wim;
use crate::{human_size, Error, Result};

const CHUNK: usize = 4 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Preparing,
    Partitioning,
    Formatting,
    Copying,
    Writing,
    Finalizing,
    Verifying,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Preparing => "Preparing",
            Stage::Partitioning => "Partitioning",
            Stage::Formatting => "Formatting",
            Stage::Copying => "Copying files",
            Stage::Writing => "Writing image",
            Stage::Finalizing => "Flushing to drive",
            Stage::Verifying => "Verifying",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Stage::Preparing => "preparing",
            Stage::Partitioning => "partitioning",
            Stage::Formatting => "formatting",
            Stage::Copying => "copying",
            Stage::Writing => "writing",
            Stage::Finalizing => "finalizing",
            Stage::Verifying => "verifying",
        }
    }

    pub fn from_id(s: &str) -> Option<Stage> {
        [
            Stage::Preparing,
            Stage::Partitioning,
            Stage::Formatting,
            Stage::Copying,
            Stage::Writing,
            Stage::Finalizing,
            Stage::Verifying,
        ]
        .into_iter()
        .find(|st| st.id() == s)
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    Stage(Stage),
    Progress { done: u64, total: u64 },
    Log(String),
}

#[derive(Clone, Debug)]
pub struct Options {
    pub scheme: Scheme,
    /// Volume label; defaults to the image's label.
    pub label: Option<String>,
    pub tweaks: Tweaks,
    pub verify: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { scheme: Scheme::Mbr, label: None, tweaks: Tweaks::default(), verify: false }
    }
}

/// Throttles progress events and turns "cancel" into an error.
struct Reporter<'a> {
    cb: &'a mut dyn FnMut(Event) -> bool,
    done: u64,
    total: u64,
    last: Instant,
}

impl<'a> Reporter<'a> {
    fn send(&mut self, e: Event) -> Result<()> {
        if (self.cb)(e) {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }

    fn stage(&mut self, s: Stage, total: u64) -> Result<()> {
        self.done = 0;
        self.total = total;
        self.send(Event::Stage(s))?;
        self.send(Event::Progress { done: 0, total })
    }

    fn log(&mut self, msg: impl Into<String>) -> Result<()> {
        self.send(Event::Log(msg.into()))
    }

    fn add(&mut self, n: u64) -> Result<()> {
        self.done = (self.done + n).min(self.total);
        if self.last.elapsed() >= Duration::from_millis(100) || self.done == self.total {
            self.last = Instant::now();
            let (done, total) = (self.done, self.total);
            self.send(Event::Progress { done, total })?;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        self.done = self.total;
        let (done, total) = (self.done, self.total);
        self.send(Event::Progress { done, total })
    }
}

/// Writes `image` to `dev`. `cb` receives progress and returns `false` to cancel.
pub fn write_image(dev: &mut dyn RawDevice, image: &ImageInfo, opts: &Options, cb: &mut dyn FnMut(Event) -> bool) -> Result<()> {
    let mut rep = Reporter { cb, done: 0, total: 0, last: Instant::now() };
    rep.stage(Stage::Preparing, 0)?;
    match &image.kind {
        Kind::Windows(w) => write_windows(dev, image, w, opts, &mut rep),
        Kind::Raw { .. } => write_raw(dev, image, opts, &mut rep),
    }
}

fn zero_range(w: &mut (impl Write + Seek + ?Sized),start: u64, len: u64) -> Result<()> {
    let zeros = vec![0u8; CHUNK];
    w.seek(SeekFrom::Start(start))?;
    let mut left = len;
    while left > 0 {
        let n = left.min(CHUNK as u64) as usize;
        w.write_all(&zeros[..n])?;
        left -= n as u64;
    }
    Ok(())
}

fn split_path(p: &str) -> (&str, &str) {
    match p.rfind('/') {
        Some(i) => (&p[..i], &p[i + 1..]),
        None => ("", p),
    }
}

/// The UEFI:NTFS boot partition (FAT, 1 MiB): a Secure Boot signed boot loader
/// that loads an NTFS/exFAT driver and starts Windows from the main partition.
/// From Rufus; see assets/uefi-ntfs.txt.
const UEFI_NTFS_IMG: &[u8] = include_bytes!("../assets/uefi-ntfs.img");

type Cache<'a> = BlockCache<&'a mut dyn RawDevice>;

fn write_windows(dev: &mut dyn RawDevice, image: &ImageInfo, w: &WindowsInfo, opts: &Options, rep: &mut Reporter) -> Result<()> {
    let size = dev.size();
    let sector = dev.sector_size() as u64;
    let need = w.total_bytes + w.total_bytes / 50 + (64 << 20);
    if need > size {
        return Err(Error::Unsupported(format!(
            "drive is too small: this image needs about {}, the drive has {}",
            human_size(need),
            human_size(size)
        )));
    }
    let exfat = w.needs_exfat();
    if exfat && sector != 512 {
        return Err(Error::Unsupported("this image needs exFAT, which russus only supports on drives with 512-byte sectors".into()));
    }
    let label = fat_label(opts.label.as_deref().unwrap_or(&image.label));

    // 1. Wipe old signatures and write the partition table.
    rep.stage(Stage::Partitioning, 0)?;
    let tail = if exfat { UEFI_NTFS_IMG.len() as u64 } else { 0 };
    let (main, boot) = partition::plan(opts.scheme, size, sector, tail)?;
    let mut cache: Cache = BlockCache::new(dev);
    zero_range(&mut cache, 0, partition::ALIGN)?;
    zero_range(&mut cache, (size / sector * sector) - partition::ALIGN, partition::ALIGN)?;
    zero_range(&mut cache, main.start, partition::ALIGN)?;
    let mut parts = vec![(Part { layout: main, kind: if exfat { PartKind::ExFat } else { PartKind::Fat32 }, active: true }, label.as_str())];
    if let Some(b) = boot {
        parts.push((Part { layout: b, kind: PartKind::Esp, active: false }, "UEFI_NTFS"));
    }
    match opts.scheme {
        Scheme::Mbr => partition::write_mbr(&mut cache, &parts.iter().map(|p| p.0).collect::<Vec<_>>(), sector)?,
        Scheme::Gpt => partition::write_gpt(&mut cache, &parts, sector, size)?,
    }
    rep.log(format!(
        "{} partition table, {} partition of {}",
        opts.scheme,
        if exfat { "exFAT" } else { "FAT32" },
        human_size(main.len)
    ))?;
    // MBR drives also get a boot loader for PCs in legacy BIOS mode. Not on
    // exFAT: Windows' BIOS boot manager can't start Windows from exFAT
    // (tested in QEMU: it hangs after the hand-off), so those drives are UEFI only.
    if opts.scheme == Scheme::Mbr && !exfat {
        match bios::install_grub(&mut cache, sector, main.start) {
            Ok(()) => rep.log("installed the legacy BIOS boot loader")?,
            Err(e) => rep.log(format!("no legacy BIOS boot: {e}"))?,
        }
    }

    let xml = unattend::build(&opts.tweaks, w.arch);
    if exfat {
        let layout = write_exfat_files(&mut cache, image, w, main, sector, &label, xml.as_deref(), rep)?;
        let b = boot.expect("exFAT layout has a boot partition");
        cache.seek(SeekFrom::Start(b.start))?;
        cache.write_all(UEFI_NTFS_IMG)?;
        rep.log("added the UEFI:NTFS boot partition (needs Secure Boot off for exFAT)")?;
        rep.stage(Stage::Finalizing, 0)?;
        cache.sync()?;
        if opts.verify {
            verify_exfat_files(&mut cache, image, w, main, &layout, rep)?;
        }
    } else {
        write_fat32_files(&mut cache, image, w, main, sector, &label, xml.as_deref(), opts, rep)?;
    }
    rep.log("done")?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_fat32_files(
    cache: &mut Cache,
    image: &ImageInfo,
    w: &WindowsInfo,
    main: partition::Layout,
    sector: u64,
    label: &str,
    xml: Option<&str>,
    opts: &Options,
    rep: &mut Reporter,
) -> Result<()> {
    rep.stage(Stage::Formatting, 0)?;
    let mut label11 = [b' '; 11];
    label11[..label.len()].copy_from_slice(label.as_bytes());
    fatfs::format_volume(
        Slice::new(&mut *cache, main.start, main.len),
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_sector(sector as u16)
            .volume_label(label11),
    )?;

    rep.stage(Stage::Copying, w.total_bytes)?;
    let mut split_report = None;
    {
        let fs = fatfs::FileSystem::new(Slice::new(&mut *cache, main.start, main.len), fatfs::FsOptions::new())?;
        let root = fs.root_dir();
        let mut buf = vec![0u8; CHUNK];
        for e in &w.files {
            if e.is_dir {
                root.create_dir(&e.path)?;
                continue;
            }
            let mut src = ExtentReader::for_entry(File::open(&image.path)?, e);
            if e.path == w.install_image && w.needs_split() {
                let (dir, name) = split_path(&e.path);
                let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name).to_string();
                rep.log(format!("{} is {}, splitting it for FAT32", e.path, human_size(e.size)))?;
                let report = wim::split(
                    &mut src,
                    wim::DEFAULT_PART_SIZE,
                    |n| {
                        let mut f = root.create_file(&format!("{dir}/{}", wim::part_name(&stem, n)))?;
                        f.truncate()?;
                        Ok(f)
                    },
                    &mut |n| rep.add(n).is_ok(),
                )?;
                rep.log(format!("split into {} parts", report.parts))?;
                split_report = Some((dir.to_string(), stem, report));
                continue;
            }
            let mut f = root.create_file(&e.path)?;
            f.truncate()?;
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                f.write_all(&buf[..n])?;
                rep.add(n as u64)?;
            }
            f.flush()?;
        }
        if let Some(xml) = xml {
            let mut f = root.create_file("autounattend.xml")?;
            f.truncate()?;
            f.write_all(xml.as_bytes())?;
            f.flush()?;
            rep.log("added autounattend.xml with the selected Windows tweaks")?;
        }
        drop(root);
        fs.unmount()?;
    }
    rep.finish()?;

    rep.stage(Stage::Finalizing, 0)?;
    cache.sync()?;

    if opts.verify {
        rep.stage(Stage::Verifying, w.total_bytes)?;
        cache.flush_and_clear()?;
        let fs = fatfs::FileSystem::new(Slice::new(&mut *cache, main.start, main.len), fatfs::FsOptions::new())?;
        let root = fs.root_dir();
        let mut a = vec![0u8; 1 << 20];
        let mut b = vec![0u8; 1 << 20];
        for e in w.files.iter().filter(|e| !e.is_dir) {
            let mut src = ExtentReader::for_entry(File::open(&image.path)?, e);
            if e.path == w.install_image && w.needs_split() {
                let (dir, stem, report) = split_report.as_ref().unwrap();
                for (i, &psize) in report.part_sizes.iter().enumerate() {
                    let part = i as u16 + 1;
                    let mut f = root.open_file(&format!("{dir}/{}", wim::part_name(stem, part)))?;
                    wim::check_part(&mut f, part, report.parts, psize)?;
                    for m in report.moved.iter().filter(|m| m.part == part) {
                        f.seek(SeekFrom::Start(m.dst_offset))?;
                        src.seek(SeekFrom::Start(m.src_offset))?;
                        let mut left = m.len;
                        while left > 0 {
                            let n = left.min(a.len() as u64) as usize;
                            f.read_exact(&mut a[..n])?;
                            src.read_exact(&mut b[..n])?;
                            if a[..n] != b[..n] {
                                return Err(Error::Verify(format!("{} part {part} differs", e.path)));
                            }
                            left -= n as u64;
                            rep.add(n as u64)?;
                        }
                    }
                }
                continue;
            }
            let mut f = root.open_file(&e.path)?;
            let mut left = e.size;
            while left > 0 {
                let n = left.min(a.len() as u64) as usize;
                f.read_exact(&mut a[..n]).map_err(|_| Error::Verify(format!("{} is truncated", e.path)))?;
                src.read_exact(&mut b[..n])?;
                if a[..n] != b[..n] {
                    return Err(Error::Verify(format!("{} differs from the image", e.path)));
                }
                left -= n as u64;
                rep.add(n as u64)?;
            }
        }
        rep.finish()?;
    }
    Ok(())
}

fn exfat_items(w: &WindowsInfo, xml: Option<&str>) -> Vec<exfat::Item> {
    let mut items: Vec<exfat::Item> =
        w.files.iter().map(|e| exfat::Item { path: e.path.clone(), is_dir: e.is_dir, size: e.size }).collect();
    if let Some(x) = xml {
        items.push(exfat::Item { path: "autounattend.xml".into(), is_dir: false, size: x.len() as u64 });
    }
    items
}

#[allow(clippy::too_many_arguments)]
fn write_exfat_files(
    cache: &mut Cache,
    image: &ImageInfo,
    w: &WindowsInfo,
    main: partition::Layout,
    sector: u64,
    label: &str,
    xml: Option<&str>,
    rep: &mut Reporter,
) -> Result<exfat::Layout> {
    rep.stage(Stage::Formatting, 0)?;
    if let image::Layout::ExFat { file } = &w.layout {
        rep.log(format!("{file} is larger than 4 GiB and can't be split, using exFAT"))?;
    }
    let items = exfat_items(w, xml);
    let layout = exfat::Layout::build(&items, main.len, sector as u32, main.start / sector, label)?;
    let mut vol = Slice::new(&mut *cache, main.start, main.len);
    layout.write_metadata(&mut vol)?;

    rep.stage(Stage::Copying, w.total_bytes)?;
    let mut buf = vec![0u8; CHUNK];
    for (i, e) in w.files.iter().enumerate() {
        let Some(off) = layout.data_offset(i) else { continue };
        let mut src = ExtentReader::for_entry(File::open(&image.path)?, e);
        vol.seek(SeekFrom::Start(off))?;
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            vol.write_all(&buf[..n])?;
            rep.add(n as u64)?;
        }
    }
    if let Some(x) = xml {
        let off = layout.data_offset(items.len() - 1).expect("autounattend.xml has data");
        vol.seek(SeekFrom::Start(off))?;
        vol.write_all(x.as_bytes())?;
        rep.log("added autounattend.xml with the selected Windows tweaks")?;
    }
    rep.finish()?;
    Ok(layout)
}

/// Reads every file back from where the exFAT layout put it.
fn verify_exfat_files(
    cache: &mut Cache,
    image: &ImageInfo,
    w: &WindowsInfo,
    main: partition::Layout,
    layout: &exfat::Layout,
    rep: &mut Reporter,
) -> Result<()> {
    rep.stage(Stage::Verifying, w.total_bytes)?;
    cache.flush_and_clear()?;
    let mut vol = Slice::new(&mut *cache, main.start, main.len);
    let mut a = vec![0u8; 1 << 20];
    let mut b = vec![0u8; 1 << 20];
    for (i, e) in w.files.iter().enumerate() {
        let Some(off) = layout.data_offset(i) else { continue };
        let mut src = ExtentReader::for_entry(File::open(&image.path)?, e);
        vol.seek(SeekFrom::Start(off))?;
        let mut left = e.size;
        while left > 0 {
            let n = left.min(a.len() as u64) as usize;
            vol.read_exact(&mut a[..n])?;
            src.read_exact(&mut b[..n])?;
            if a[..n] != b[..n] {
                return Err(Error::Verify(format!("{} differs from the image", e.path)));
            }
            left -= n as u64;
            rep.add(n as u64)?;
        }
    }
    rep.finish()
}

fn write_raw(dev: &mut dyn RawDevice, image: &ImageInfo, opts: &Options, rep: &mut Reporter) -> Result<()> {
    let size = dev.size();
    let sector = dev.sector_size() as usize;
    if image.size > size {
        return Err(Error::Unsupported(format!(
            "drive is too small: the image is {}, the drive has {}",
            human_size(image.size),
            human_size(size)
        )));
    }
    // Remove a leftover backup GPT at the end of the drive.
    let tail = (size / sector as u64 * sector as u64).saturating_sub(partition::ALIGN);
    if tail >= image.size {
        zero_range(dev, tail, partition::ALIGN)?;
    }

    rep.stage(Stage::Writing, image.size)?;
    let mut src = File::open(&image.path)?;
    let mut buf = vec![0u8; CHUNK];
    dev.seek(SeekFrom::Start(0))?;
    let mut since_sync = 0u64;
    loop {
        let n = read_full(&mut src, &mut buf)?;
        if n == 0 {
            break;
        }
        let padded = n.div_ceil(sector) * sector;
        buf[n..padded].fill(0);
        dev.write_all(&buf[..padded])?;
        rep.add(n as u64)?;
        since_sync += padded as u64;
        if since_sync >= 128 << 20 {
            dev.sync()?;
            since_sync = 0;
        }
    }
    rep.stage(Stage::Finalizing, 0)?;
    dev.sync()?;

    if opts.verify {
        rep.stage(Stage::Verifying, image.size)?;
        src.seek(SeekFrom::Start(0))?;
        dev.seek(SeekFrom::Start(0))?;
        let mut a = vec![0u8; CHUNK];
        loop {
            let n = read_full(&mut src, &mut buf)?;
            if n == 0 {
                break;
            }
            let padded = n.div_ceil(sector) * sector;
            dev.read_exact(&mut a[..padded])?;
            if a[..n] != buf[..n] {
                return Err(Error::Verify("drive contents differ from the image".into()));
            }
            rep.add(n as u64)?;
        }
    }
    rep.log("done")?;
    Ok(())
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}
